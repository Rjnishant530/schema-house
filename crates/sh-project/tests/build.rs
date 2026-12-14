//! U10 build orchestrator: every plan scenario against the fake engine, the
//! real engine over in-process SQLite, and (gated) a Docker PostgreSQL build.
//!
//! Docker test: `SCHEMAHOUSE_DOCKER_TESTS=1 cargo test -p sh-project --test build -- --ignored`

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{mig, repo_root};
use sh_engine::{DriverError, EngineError, INTROSPECTOR_VERSION, SessionOptions};
use sh_model::{Dialect, QualifiedName, SchemaModel, Snapshot, SourceKind, Table, TableKind};
use sh_project::testing::FakeEngine;
use sh_project::{
    BuildError, BuildInput, BuildMode, BuildProgress, BuildResult, BuildSource, CancelToken,
    EngineUnavailableReason, INLINE_DDL_UNIT_ID, MissingValues, PARSER_VERSION, PREAMBLE_UNIT_ID,
    SessionEngine, build, prepare_units,
};
use sh_sources::{
    AdapterError, AtlasAdapter, DbmateAdapter, DieselAdapter, DrizzleAdapter, FlywayAdapter,
    GolangMigrateAdapter, GooseAdapter, MigrationAdapter, MigrationUnit, PlainSqlAdapter,
    SourceFolder, default_registry,
};

// ------------------------------------------------------------------ helpers

fn fixture_folder(name: &str) -> SourceFolder {
    SourceFolder::open(
        &repo_root()
            .join("fixtures")
            .join(name)
            .join("db/migrations"),
    )
    .expect("open fixture")
}

/// `fixtures/<name>/<rel>`, for fixtures whose migrations are not in
/// `db/migrations` (sqlx keeps them in `migrations`).
fn fixture_folder_at(name: &str, rel: &str) -> SourceFolder {
    SourceFolder::open(&repo_root().join("fixtures").join(name).join(rel)).expect("open fixture")
}

/// Table names without their schema.
fn bare_table_names(schema: &SchemaModel) -> BTreeSet<&str> {
    schema.tables.keys().map(|q| q.name.as_str()).collect()
}

/// Records progress events.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<BuildProgress>>>);

impl Events {
    fn sink(&self) -> impl Fn(BuildProgress) + Send + Sync + use<> {
        let events = self.0.clone();
        move |p| events.lock().unwrap().push(p)
    }
    fn all(&self) -> Vec<BuildProgress> {
        self.0.lock().unwrap().clone()
    }
    /// Events with `Pulling` removed (their number depends on the network).
    fn steps(&self) -> Vec<BuildProgress> {
        self.all()
            .into_iter()
            .filter(|p| !matches!(p, BuildProgress::Pulling { .. }))
            .collect()
    }
}

fn applying(units: &[MigrationUnit]) -> Vec<BuildProgress> {
    units
        .iter()
        .enumerate()
        .map(|(i, u)| BuildProgress::Applying {
            n: i + 1,
            total: units.len(),
            unit_id: u.id.clone(),
        })
        .collect()
}

fn one_table_schema() -> SchemaModel {
    let mut s = SchemaModel::new();
    s.insert_table(Table::new(QualifiedName::new("public", "users")));
    s
}

/// A temp dbmate project `<tmp>/proj` (with `.git`) and migrations in
/// `proj/db/migrations`.
struct Project {
    tmp: tempfile::TempDir,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let p = Project { tmp };
        std::fs::create_dir_all(p.root().join(".git")).unwrap();
        std::fs::create_dir_all(p.migrations()).unwrap();
        for (name, contents) in files {
            let path = p.root().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        p
    }

    /// Five-plus dbmate migrations creating one table each.
    fn numbered(n: usize) -> Self {
        let files: Vec<(String, String)> = (1..=n)
            .map(|i| {
                (
                    format!("db/migrations/2024010100000{i}_t{i}.sql"),
                    mig(&format!("CREATE TABLE t{i} (id integer PRIMARY KEY);")),
                )
            })
            .collect();
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        Self::new(&refs)
    }

    fn root(&self) -> PathBuf {
        self.tmp.path().join("proj")
    }
    fn migrations(&self) -> PathBuf {
        self.root().join("db").join("migrations")
    }
    fn folder(&self) -> SourceFolder {
        SourceFolder::open_with_home(&self.migrations(), Some(self.tmp.path())).unwrap()
    }
    fn units(&self) -> Vec<MigrationUnit> {
        DbmateAdapter.units(&self.folder()).unwrap()
    }
    fn input(&self, dialect: Dialect) -> BuildInput<'static> {
        BuildInput::migrations(self.folder(), &DbmateAdapter, dialect)
    }
    /// Every file under the project, with its contents.
    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push((p.clone(), std::fs::read(&p).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(self.tmp.path(), &mut out);
        out.sort();
        out
    }
}

async fn run<E: sh_project::BuildEngine>(
    input: &BuildInput<'_>,
    mode: BuildMode,
    engine: &E,
    events: &Events,
) -> Result<BuildResult, BuildError> {
    build(input, mode, engine, &CancelToken::new(), events.sink()).await
}

fn load_golden(rel: &str) -> SchemaModel {
    let path = repo_root().join(rel);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str::<SchemaModel>(&text)
        .unwrap()
        .normalized()
}

fn assert_matches_golden(actual: &SchemaModel, rel: &str) {
    let expected = load_golden(rel);
    let actual = actual.normalized();
    if actual != expected {
        let a = serde_json::to_string_pretty(&actual).unwrap();
        let e = serde_json::to_string_pretty(&expected).unwrap();
        let line = a
            .lines()
            .zip(e.lines())
            .position(|(x, y)| x != y)
            .unwrap_or(0);
        panic!(
            "model differs from {rel} at line {}:\n expected: {:?}\n actual:   {:?}",
            line + 1,
            e.lines().nth(line),
            a.lines().nth(line)
        );
    }
}

fn table_names(schema: &SchemaModel) -> BTreeSet<QualifiedName> {
    schema.tables.keys().cloned().collect()
}

// ------------------------------------------------------------ happy path

#[tokio::test]
async fn happy_path_reports_progress_in_order_with_fingerprints_and_provenance() {
    let folder = fixture_folder("dbmate-postgres");
    let units = DbmateAdapter.units(&folder).unwrap();
    let input = BuildInput::migrations(folder, &DbmateAdapter, Dialect::PostgreSql);
    let engine = FakeEngine::new(one_table_schema());
    let events = Events::default();

    let result = run(&input, BuildMode::Auto, &engine, &events)
        .await
        .expect("build");

    let mut expected = vec![
        BuildProgress::ImageCheck {
            image: "fake/db:1".into(),
        },
        BuildProgress::ContainerStarting,
        BuildProgress::Ready,
    ];
    expected.extend(applying(&units));
    expected.extend([BuildProgress::Introspecting, BuildProgress::Done]);
    assert_eq!(events.all(), expected);

    assert_eq!(result.built_from.len(), units.len());
    for (b, u) in result.built_from.iter().zip(&units) {
        assert_eq!(b.unit_id, u.id);
        assert_eq!(b.fingerprint, u.fingerprint);
        assert_eq!(b.fingerprint, sh_model::fingerprint(&u.up_sql));
    }
    assert!(result.executed());
    assert_eq!(result.provenance.source, SourceKind::Database);
    assert_eq!(result.provenance.dialect, Dialect::PostgreSql);
    assert!(
        result
            .provenance
            .image_digest
            .as_deref()
            .unwrap()
            .starts_with("sha256:")
    );
    assert_eq!(
        result.provenance.introspector_version,
        "fake-introspector/1"
    );
    assert_eq!(result.schema, one_table_schema());
    assert!(result.warnings.is_empty());

    let log = engine.log();
    let ids: Vec<String> = units.iter().map(|u| u.id.clone()).collect();
    assert_eq!(log.started, [Dialect::PostgreSql]);
    assert_eq!(log.prepared, ids);
    assert_eq!(log.applied, ids);
    assert_eq!(log.introspected, 1);
    assert_eq!(log.removed, 1);

    // Directly convertible into a snapshot.
    let snapshot: Snapshot = result.clone().into();
    assert_eq!(snapshot.built_from, result.built_from);
    let round = Snapshot::from_json_str(&snapshot.to_json_string()).unwrap();
    assert_eq!(round, snapshot);
}

#[tokio::test]
async fn sqlite_skips_image_and_container_steps() {
    let project = Project::numbered(2);
    let engine = FakeEngine::default().with_image_digest(None);
    let events = Events::default();
    let result = run(
        &project.input(Dialect::Sqlite),
        BuildMode::Auto,
        &engine,
        &events,
    )
    .await
    .unwrap();
    let mut expected = vec![BuildProgress::Ready];
    expected.extend(applying(&project.units()));
    expected.extend([BuildProgress::Introspecting, BuildProgress::Done]);
    assert_eq!(events.all(), expected);
    assert_eq!(result.provenance.image_digest, None);
}

// ------------------------------------------------------------- failures

#[tokio::test]
async fn failure_at_unit_5_returns_unit_failed_and_persists_nothing() {
    let project = Project::numbered(7);
    let before = project.files();
    let units = project.units();
    let engine = FakeEngine::default().fail_unit(
        5,
        DriverError::UnitFailed {
            unit_id: units[4].id.clone(),
            db_message: "ERROR: syntax error at or near \"TABLEE\" (postgres://u:secret@h/db)"
                .into(),
        },
    );
    let events = Events::default();

    let err = run(
        &project.input(Dialect::PostgreSql),
        BuildMode::Auto,
        &engine,
        &events,
    )
    .await
    .unwrap_err();

    let BuildError::UnitFailed {
        unit_id,
        file,
        db_message,
    } = &err
    else {
        panic!("expected UnitFailed, got {err:?}");
    };
    assert_eq!(unit_id, &units[4].id);
    assert_eq!(file.as_deref(), Some(units[4].source_path.as_path()));
    assert!(db_message.contains("syntax error"));
    let text = err.to_string();
    assert!(text.contains("20240101000005_t5.sql"), "{text}");
    assert!(!text.contains("secret"), "credential leaked: {text}");

    let log = engine.log();
    assert_eq!(log.applied.len(), 5, "stops at the failing unit");
    assert_eq!(log.introspected, 0);
    assert_eq!(log.removed, 1, "the database is released");
    let steps = events.all();
    assert!(!steps.contains(&BuildProgress::Introspecting));
    assert!(!steps.contains(&BuildProgress::Done));
    assert_eq!(project.files(), before, "a failed build writes nothing");
}

#[tokio::test]
async fn unit_exceeding_its_timeout_returns_timeout() {
    let project = Project::numbered(4);
    let units = project.units();
    let engine = FakeEngine::default().fail_unit(
        3,
        DriverError::Timeout {
            unit_id: Some(units[2].id.clone()),
            what: format!("migration {} (command `psql`)", units[2].id),
            after: Duration::from_secs(300),
        },
    );
    let err = run(
        &project.input(Dialect::PostgreSql),
        BuildMode::Auto,
        &engine,
        &Events::default(),
    )
    .await
    .unwrap_err();
    match &err {
        BuildError::Timeout {
            unit_id,
            file,
            after,
            ..
        } => {
            assert_eq!(unit_id.as_deref(), Some(units[2].id.as_str()));
            assert_eq!(file.as_deref(), Some(units[2].source_path.as_path()));
            assert_eq!(*after, Duration::from_secs(300));
        }
        other => panic!("expected Timeout, got {other:?}"),
    }
    assert_eq!(err.kind(), "timeout");
    assert!(err.to_string().contains("timed out after 5 min"), "{err}");
    assert_eq!(engine.log().removed, 1);
}

#[tokio::test]
async fn whole_build_wall_clock_returns_timeout_and_releases_the_database() {
    let project = Project::numbered(3);
    let units = project.units();
    let engine = FakeEngine::default().apply_delay(Duration::from_secs(30));
    let input = project
        .input(Dialect::PostgreSql)
        .with_timeout(Duration::from_millis(200));
    let started = std::time::Instant::now();
    let err = run(&input, BuildMode::Auto, &engine, &Events::default())
        .await
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(10));
    match &err {
        BuildError::Timeout { unit_id, what, .. } => {
            assert_eq!(unit_id.as_deref(), Some(units[0].id.as_str()));
            assert_eq!(what, "the build");
        }
        other => panic!("expected Timeout, got {other:?}"),
    }
    assert_eq!(engine.log().removed, 1);
}

#[tokio::test]
async fn cancelling_between_units_returns_cancelled_and_removes_the_container() {
    let project = Project::numbered(5);
    let cancel = CancelToken::new();
    let engine = FakeEngine::default().after_apply({
        let cancel = cancel.clone();
        move |n, _| {
            if n == 2 {
                cancel.cancel();
            }
        }
    });
    let events = Events::default();
    let err = build(
        &project.input(Dialect::PostgreSql),
        BuildMode::Auto,
        &engine,
        &cancel,
        events.sink(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, BuildError::Cancelled), "{err:?}");
    assert_eq!(err.to_string(), "the build was cancelled");
    let log = engine.log();
    assert_eq!(log.applied.len(), 2);
    assert_eq!(log.introspected, 0);
    assert_eq!(log.removed, 1, "container removed after cancel");
    assert!(!events.all().contains(&BuildProgress::Done));
}

#[tokio::test]
async fn cancelling_while_the_database_starts_returns_promptly() {
    let project = Project::numbered(2);
    let cancel = CancelToken::new();
    let engine = FakeEngine::default().start_delay(Duration::from_secs(30));
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel.cancel();
        })
    };
    let started = std::time::Instant::now();
    let err = build(
        &project.input(Dialect::PostgreSql),
        BuildMode::Auto,
        &engine,
        &cancel,
        |_| {},
    )
    .await
    .unwrap_err();
    canceller.await.unwrap();
    assert!(matches!(err, BuildError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(engine.log().applied.is_empty());
}

#[tokio::test]
async fn cancelling_while_a_unit_runs_stops_it_and_removes_the_container() {
    let project = Project::numbered(2);
    let cancel = CancelToken::new();
    let engine = FakeEngine::default().apply_delay(Duration::from_secs(30));
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel.cancel();
        })
    };
    let started = std::time::Instant::now();
    let err = build(
        &project.input(Dialect::PostgreSql),
        BuildMode::Auto,
        &engine,
        &cancel,
        |_| {},
    )
    .await
    .unwrap_err();
    canceller.await.unwrap();
    assert!(matches!(err, BuildError::Cancelled), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    let log = engine.log();
    assert_eq!(log.applied.len(), 1, "the second unit never starts");
    assert_eq!(log.introspected, 0);
    assert_eq!(log.removed, 1, "container removed after cancel");
}

#[tokio::test]
async fn an_already_cancelled_token_starts_nothing() {
    let project = Project::numbered(1);
    let cancel = CancelToken::new();
    cancel.cancel();
    let engine = FakeEngine::default();
    let err = build(
        &project.input(Dialect::PostgreSql),
        BuildMode::Auto,
        &engine,
        &cancel,
        |_| {},
    )
    .await
    .unwrap_err();
    assert!(matches!(err, BuildError::Cancelled));
    assert!(engine.log().started.is_empty());
}

#[tokio::test]
async fn introspection_failure_is_classified_and_releases_the_database() {
    let project = Project::numbered(2);
    let engine =
        FakeEngine::default().fail_introspect(DriverError::Introspection("bad JSON".into()));
    let err = run(
        &project.input(Dialect::MySql),
        BuildMode::Auto,
        &engine,
        &Events::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, BuildError::IntrospectionFailed(_)), "{err:?}");
    assert_eq!(engine.log().removed, 1);
}

#[tokio::test]
async fn engine_failures_map_to_r11_classes() {
    let project = Project::numbered(2);
    let units = project.units();
    let cases: Vec<(FakeEngine, &str)> = vec![
        (
            FakeEngine::default().fail_start(DriverError::Engine(
                EngineError::ImageUnavailableOffline {
                    image: "postgres:17-alpine".into(),
                    detail: "no network".into(),
                },
            )),
            "image_unavailable_offline",
        ),
        (
            FakeEngine::default().fail_start(DriverError::Engine(EngineError::NeedsTrust {
                repo_id: "repo".into(),
                image: "evil/postgres:1".into(),
            })),
            "needs_image_trust",
        ),
        (
            FakeEngine::default().fail_start(DriverError::Engine(EngineError::RemoteNotAllowed {
                endpoint: "tcp://10.0.0.1:2375".into(),
            })),
            "engine_unavailable",
        ),
        (
            FakeEngine::default().fail_unit(
                1,
                DriverError::ExtensionNotAvailable {
                    unit_id: units[0].id.clone(),
                    name: "postgis".into(),
                },
            ),
            "extension_not_available",
        ),
        (
            FakeEngine::default().fail_unit(
                2,
                DriverError::DiskLimitExceeded {
                    unit_id: Some(units[1].id.clone()),
                    detail: "No space left on device".into(),
                },
            ),
            "disk_limit_exceeded",
        ),
        (
            FakeEngine::default().fail_start(DriverError::Engine(EngineError::Timeout {
                what: "database readiness".into(),
                after: Duration::from_secs(180),
            })),
            "timeout",
        ),
    ];
    for (engine, kind) in cases {
        let err = run(
            &project.input(Dialect::PostgreSql),
            BuildMode::Auto,
            &engine,
            &Events::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), kind, "{err:?}");
        assert!(!err.to_string().is_empty());
    }
}

// ----------------------------------------------- Docker missing → parse-only

#[tokio::test]
async fn docker_missing_returns_engine_unavailable_then_parse_only_is_not_executed() {
    let project = Project::numbered(3);
    let input = project.input(Dialect::PostgreSql);
    let engine = FakeEngine::default().fail_start(DriverError::Engine(EngineError::EngineMissing(
        "no Docker installation found".into(),
    )));

    let err = run(&input, BuildMode::Auto, &engine, &Events::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            BuildError::EngineUnavailable {
                reason: EngineUnavailableReason::Missing,
                ..
            }
        ),
        "{err:?}"
    );
    assert!(err.offers_parse_only());

    let events = Events::default();
    let result = run(&input, BuildMode::ParseOnly, &engine, &events)
        .await
        .unwrap();
    assert!(!result.provenance.executed);
    assert_eq!(result.provenance.source, SourceKind::MigrationReplay);
    assert_eq!(result.provenance.image_digest, None);
    assert_eq!(result.provenance.introspector_version, PARSER_VERSION);
    assert_eq!(result.built_from.len(), 3);
    assert_eq!(
        table_names(&result.schema),
        ["t1", "t2", "t3"]
            .iter()
            .map(|t| QualifiedName::new("public", *t))
            .collect()
    );
    assert_eq!(
        events.all(),
        [
            BuildProgress::Parsing {
                source: SourceKind::MigrationReplay
            },
            BuildProgress::Done
        ]
    );
    assert_eq!(
        engine.log().started.len(),
        1,
        "parse-only starts no database"
    );
}

#[tokio::test]
async fn real_engine_without_docker_is_engine_unavailable_for_server_dialects() {
    let project = Project::numbered(1);
    let engine = SessionEngine::new(
        Err(EngineError::EngineNotRunning(
            "npipe:////./pipe/docker_engine".into(),
        )),
        SessionOptions::default(),
    );
    let err = build(
        &project.input(Dialect::PostgreSql),
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            err,
            BuildError::EngineUnavailable {
                reason: EngineUnavailableReason::NotRunning,
                ..
            }
        ),
        "{err:?}"
    );
    assert!(
        err.to_string().starts_with("Docker is not running"),
        "{err}"
    );
}

/// The SQL Server EULA gate runs before Docker is touched: no image check, no
/// pull, no container, and a dedicated error (not "Docker is not running").
#[tokio::test]
async fn real_engine_refuses_sql_server_without_the_eula_before_any_image_step() {
    let project = Project::numbered(1);
    let engine = SessionEngine::without_docker(SessionOptions::default());
    let events = Events::default();
    let err = build(
        &project.input(Dialect::SqlServer),
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        events.sink(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&err, BuildError::EulaNotAccepted { product } if product.contains("SQL Server")),
        "{err:?}"
    );
    assert_eq!(err.kind(), "eula_not_accepted");
    assert_eq!(
        err.to_string(),
        "SQL Server requires accepting Microsoft's EULA in Settings before it can run"
    );
    assert!(!err.offers_parse_only());
    assert!(
        !events.all().iter().any(|p| matches!(
            p,
            BuildProgress::ImageCheck { .. }
                | BuildProgress::Pulling { .. }
                | BuildProgress::ContainerStarting
        )),
        "{:?}",
        events.all()
    );

    // Accepted: the gate passes and the build reaches the Docker step.
    let accepted = SessionEngine::without_docker(SessionOptions {
        accept_mssql_eula: true,
        ..SessionOptions::default()
    });
    let err = build(
        &project.input(Dialect::SqlServer),
        BuildMode::Auto,
        &accepted,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind(), "engine_unavailable", "{err:?}");
}

/// Oracle's pinned image exits during start-up in the network-less sandbox
/// (`ORA-00600 ksipc: no private ips avail`); that is a classified
/// "database cannot start" failure that offers parse-only.
#[tokio::test]
async fn oracle_that_cannot_start_in_the_sandbox_offers_parse_only() {
    let project = Project::numbered(1);
    let engine = FakeEngine::default().fail_start(DriverError::Engine(
        sh_engine::drivers::oracle::explain_start_failure(EngineError::start_failed(
            "container exited with code 88 before becoming ready: ORA-00600: internal error              code, arguments: [ksipc: no private ips avail for use]",
        )),
    ));
    let err = run(
        &project.input(Dialect::Oracle),
        BuildMode::Auto,
        &engine,
        &Events::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind(), "database_cannot_start", "{err:?}");
    assert!(err.offers_parse_only());
    let text = err.to_string();
    assert!(text.contains("could not start"), "{text}");
    assert!(text.contains("network-less sandbox"), "{text}");
}

// ------------------------------------------------------------- parse-only

const DUMP_HEAD: &str = "\
--
-- PostgreSQL database dump
--

SET statement_timeout = 0;
SELECT pg_catalog.set_config('search_path', '', false);

CREATE TABLE public.schema_migrations (
    version character varying(128) NOT NULL
);

CREATE TABLE public.from_dump (
    id bigint NOT NULL
);

--
-- Dbmate schema migrations
--

INSERT INTO public.schema_migrations (version) VALUES
";

fn dump(versions: &[&str]) -> String {
    let rows: Vec<String> = versions.iter().map(|v| format!("    ('{v}')")).collect();
    format!("{DUMP_HEAD}{};\n", rows.join(",\n"))
}

#[tokio::test]
async fn parse_only_uses_a_current_schema_dump() {
    let project = Project::new(&[
        (
            "db/migrations/20240101000001_a.sql",
            &mig("CREATE TABLE from_migrations (id int);"),
        ),
        (
            "db/migrations/20240101000002_b.sql",
            &mig("CREATE TABLE also_migrations (id int);"),
        ),
        (
            "db/schema.sql",
            &dump(&["20240101000001", "20240101000002"]),
        ),
    ]);
    let events = Events::default();
    let result = run(
        &project.input(Dialect::PostgreSql),
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &events,
    )
    .await
    .unwrap();
    assert_eq!(result.provenance.source, SourceKind::SchemaDump);
    assert!(!result.provenance.executed);
    // Built from the dump, without dbmate's own bookkeeping table.
    assert_eq!(
        table_names(&result.schema),
        BTreeSet::from([QualifiedName::new("public", "from_dump")])
    );
    // Fingerprints still describe the migration units (drift detection).
    assert_eq!(result.built_from.len(), 2);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(
        events.all()[0],
        BuildProgress::Parsing {
            source: SourceKind::SchemaDump
        }
    );
}

#[tokio::test]
async fn parse_only_with_a_stale_dump_replays_the_migrations() {
    let project = Project::new(&[
        (
            "db/migrations/20240101000001_a.sql",
            &mig("CREATE TABLE from_migrations (id int);"),
        ),
        (
            "db/migrations/20240101000002_b.sql",
            &mig("CREATE TABLE also_migrations (id int);"),
        ),
        ("db/schema.sql", &dump(&["20240101000001"])),
    ]);
    let result = run(
        &project.input(Dialect::PostgreSql),
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.provenance.source, SourceKind::MigrationReplay);
    assert_eq!(
        table_names(&result.schema),
        BTreeSet::from([
            QualifiedName::new("public", "also_migrations"),
            QualifiedName::new("public", "from_migrations"),
        ])
    );
    assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
    let w = &result.warnings[0];
    assert!(w.message.contains("out of date"), "{w}");
    assert!(w.message.contains("20240101000002"), "{w}");
    assert_eq!(
        w.file.as_deref().and_then(Path::file_name),
        Some("schema.sql".as_ref())
    );
}

#[tokio::test]
async fn parse_only_warnings_point_at_the_unit_and_its_line() {
    let project = Project::new(&[
        (
            "db/migrations/20240101000001_a.sql",
            &mig("CREATE TABLE a (id int);"),
        ),
        (
            "db/migrations/20240101000002_b.sql",
            &mig("CREATE TABLE b (id int);\nTHIS IS NOT SQL;"),
        ),
    ]);
    let result = run(
        &project.input(Dialect::PostgreSql),
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.schema.tables.len(), 2);
    assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
    let w = &result.warnings[0];
    assert_eq!(w.unit_id.as_deref(), Some("20240101000002"));
    assert_eq!(
        w.file.as_deref().and_then(Path::file_name),
        Some("20240101000002_b.sql".as_ref())
    );
    // Line 1 is `-- migrate:up`, line 2 the CREATE, line 3 the bad statement.
    assert_eq!(w.line, 3, "{w}");
    assert!(w.to_string().starts_with("20240101000002_b.sql:3: "), "{w}");
}

/// The fixture's real pg_dump (`fixtures/dbmate-postgres/db/schema.sql`) is
/// current, so parse-only reads it and finds the tables and views of the
/// executed build (sh-engine's golden model), including the materialized view
/// `sales.daily_revenue`, with no warnings.
#[tokio::test]
async fn parse_only_reads_the_postgres_fixture_dump() {
    let input = BuildInput::migrations(
        fixture_folder("dbmate-postgres"),
        &DbmateAdapter,
        Dialect::PostgreSql,
    );
    let result = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.provenance.source, SourceKind::SchemaDump);
    let golden = load_golden("crates/sh-engine/tests/golden/postgres_dbmate.json");
    let parsed = table_names(&result.schema);
    let expected = table_names(&golden);
    assert_eq!(parsed, expected);
    assert!(!parsed.iter().any(|q| q.name == "schema_migrations"));
    let daily_revenue = result
        .schema
        .tables
        .get(&QualifiedName::new("sales", "daily_revenue"))
        .expect("the materialized view sales.daily_revenue is parsed");
    assert_eq!(daily_revenue.kind, TableKind::MaterializedView);
    assert!(
        result.warnings.is_empty(),
        "unexpected warnings: {:?}",
        result
            .warnings
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
}

/// Without a dump, parse-only replays the SQLite fixture's migrations and
/// finds the tables and views of the executed build.
#[tokio::test]
async fn parse_only_replays_the_sqlite_fixture() {
    let input = BuildInput::migrations(
        fixture_folder("dbmate-sqlite"),
        &DbmateAdapter,
        Dialect::Sqlite,
    );
    let result = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.provenance.source, SourceKind::MigrationReplay);
    let golden = load_golden("crates/sh-engine/tests/golden/sqlite_dbmate.json");
    assert_eq!(table_names(&result.schema), table_names(&golden));
}

/// R14: parse-only replays the same golang-migrate units the executed
/// build applies: up files only, so no down file drops a table.
#[tokio::test]
async fn parse_only_replays_only_the_up_files_of_the_sqlx_fixture() {
    let input = BuildInput::migrations(
        fixture_folder_at("sqlx-sqlite", "migrations"),
        &GolangMigrateAdapter,
        Dialect::Sqlite,
    );
    let result = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.provenance.source, SourceKind::MigrationReplay);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["posts", "users"])
    );
    let ids: Vec<&str> = result
        .built_from
        .iter()
        .map(|b| b.unit_id.as_str())
        .collect();
    assert_eq!(ids, ["20240101120000", "20240101120100", "20240101120200"]);
}

/// R14, KTD7: parse-only replays the goose fixture's up sections with the
/// ENVSUB defaults rendered, and no down section drops a table.
#[tokio::test]
async fn parse_only_replays_the_up_sections_of_the_goose_fixture() {
    let input = BuildInput::migrations(
        fixture_folder("goose-postgres"),
        &GooseAdapter,
        Dialect::PostgreSql,
    );
    let result = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.provenance.source, SourceKind::MigrationReplay);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["audit_log", "orders", "users"])
    );
    assert_eq!(result.built_from.len(), 4);
}

/// R14: parse-only replays the Drizzle journal fixture's units in journal
/// order, breakpoint comments included.
#[tokio::test]
async fn parse_only_replays_the_drizzle_journal_fixture() {
    let input = BuildInput::migrations(
        fixture_folder_at("drizzle-journal-postgres", "drizzle"),
        &DrizzleAdapter,
        Dialect::PostgreSql,
    );
    let result = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.provenance.source, SourceKind::MigrationReplay);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["post_tags", "posts", "tags", "users"])
    );
    let ids: Vec<&str> = result
        .built_from
        .iter()
        .map(|b| b.unit_id.as_str())
        .collect();
    assert_eq!(ids, ["0000_init", "0001_posts", "0002_tags_and_roles"]);
}

/// R14: parse-only replays the Atlas fixture's files in lexical order,
/// the `txmode none` index and the `atlas:delimiter` function included.
#[tokio::test]
async fn parse_only_replays_the_atlas_fixture() {
    let input = BuildInput::migrations(
        fixture_folder_at("atlas-postgres", "migrations"),
        &AtlasAdapter,
        Dialect::PostgreSql,
    );
    let result = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.provenance.source, SourceKind::MigrationReplay);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["order_items", "orders", "users"])
    );
    let ids: Vec<&str> = result
        .built_from
        .iter()
        .map(|b| b.unit_id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "20261209172717_init.sql",
            "20261209173134_order_items.sql",
            "20261209173136_orders_user_index.sql",
            "20261209173200_keep_created_at.sql",
        ]
    );
}

/// R14: parse-only replays the Drizzle v1 fixture's `migration.sql`
/// subfolders in timestamp order.
#[tokio::test]
async fn parse_only_replays_the_drizzle_v1_fixture() {
    let input = BuildInput::migrations(
        fixture_folder_at("drizzle-v1-sqlite", "drizzle"),
        &DrizzleAdapter,
        Dialect::Sqlite,
    );
    let result = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["posts", "users"])
    );
    let ids: Vec<&str> = result
        .built_from
        .iter()
        .map(|b| b.unit_id.as_str())
        .collect();
    assert_eq!(ids, ["20261209163928_init", "20261209163952_posts"]);
}

const DIESEL_IDS: [&str; 4] = [
    "00000000000000_diesel_initial_setup",
    "2026-12-09-174411-0000_create_users",
    "2026-12-09-174412-0000_create_posts",
    "2026-12-09-174413-0000_posts_title_index",
];

/// R14: parse-only replays the Diesel fixture's `up.sql` subfolders in
/// version order, the setup migration's functions included.
#[tokio::test]
async fn parse_only_replays_the_diesel_fixture() {
    let input = BuildInput::migrations(
        fixture_folder_at("diesel-postgres", "migrations"),
        &DieselAdapter,
        Dialect::PostgreSql,
    );
    let result = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["posts", "users"])
    );
    let ids: Vec<&str> = result
        .built_from
        .iter()
        .map(|b| b.unit_id.as_str())
        .collect();
    assert_eq!(ids, DIESEL_IDS);
}

// ------------------------------------------------------------ U8 Flyway

const FLYWAY_SESSION: &str = "SET search_path TO \"app\", \"$user\", public; ";

fn flyway_schemas() -> SourceFolder {
    fixture_folder_at("flyway-schemas-postgres", "sql")
}

fn flyway_spring() -> SourceFolder {
    fixture_folder_at("flyway-spring-postgres", "src/main/resources/db/migration")
}

fn spring_values() -> std::collections::BTreeMap<String, String> {
    [("reporting_team".to_string(), "analytics".to_string())]
        .into_iter()
        .collect()
}

/// U8 7a: the preamble's setup runs first as its own script, every unit
/// runs with the session setting on its first line, and neither is part of
/// `built_from`.
#[tokio::test]
async fn flyway_preamble_runs_first_and_every_unit_gets_the_search_path() {
    let folder = flyway_schemas();
    let units = FlywayAdapter.units(&folder).unwrap();
    let input = BuildInput::migrations(folder, &FlywayAdapter, Dialect::PostgreSql);
    let engine = FakeEngine::new(one_table_schema());
    let events = Events::default();
    let result = run(&input, BuildMode::Auto, &engine, &events)
        .await
        .unwrap();
    let log = engine.log();
    assert_eq!(
        log.applied,
        [
            PREAMBLE_UNIT_ID,
            "V1__users.sql",
            "V2__audit.sql",
            "R__user_names.sql"
        ]
    );
    assert_eq!(log.prepared, log.applied);
    assert_eq!(
        log.applied_sql[0],
        "CREATE SCHEMA IF NOT EXISTS \"app\";\nCREATE SCHEMA IF NOT EXISTS \"audit\";\n"
    );
    for (sql, unit) in log.applied_sql[1..].iter().zip(&units) {
        assert_eq!(
            sql.strip_prefix(FLYWAY_SESSION),
            Some(
                unit.up_sql
                    .replace("${flyway:defaultSchema}", "app")
                    .as_str()
            )
        );
    }
    let ids: Vec<&str> = result
        .built_from
        .iter()
        .map(|b| b.unit_id.as_str())
        .collect();
    assert_eq!(ids, ["V1__users.sql", "V2__audit.sql", "R__user_names.sql"]);
    let applied: Vec<BuildProgress> = events
        .all()
        .into_iter()
        .filter(|e| matches!(e, BuildProgress::Applying { .. }))
        .collect();
    assert_eq!(applied, applying(&units));
    // The preamble follows the config, which is a context file (KTD14).
    assert!(result.provenance.context_fingerprint.is_some());
}

/// R14: parse-only replays the same preamble, so unqualified tables land in
/// `defaultSchema`.
#[tokio::test]
async fn parse_only_replays_the_flyway_schemas_fixture_in_its_default_schema() {
    let input = BuildInput::migrations(flyway_schemas(), &FlywayAdapter, Dialect::PostgreSql);
    let result = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.provenance.source, SourceKind::MigrationReplay);
    let names = table_names(&result.schema);
    for (schema, name) in [("app", "users"), ("audit", "events"), ("app", "user_names")] {
        assert!(
            names.contains(&QualifiedName::new(schema, name)),
            "{schema}.{name} missing: {names:?}"
        );
    }
    assert_eq!(result.built_from.len(), 3);
}

/// The schema preamble is PostgreSQL-only; elsewhere the build stops before
/// any database starts, naming the key.
#[tokio::test]
async fn flyway_schemas_on_mysql_fail_before_any_database_starts() {
    let input = BuildInput::migrations(flyway_schemas(), &FlywayAdapter, Dialect::MySql);
    let engine = FakeEngine::default();
    for mode in [BuildMode::Auto, BuildMode::ParseOnly] {
        let err = run(&input, mode, &engine, &Events::default())
            .await
            .unwrap_err();
        assert!(
            matches!(&err, BuildError::Adapter(AdapterError::Unsupported { .. })),
            "{err:?}"
        );
        assert!(err.to_string().contains("defaultSchema"), "{err}");
    }
    assert!(engine.log().started.is_empty());
}

/// AE2, AE7: the Spring Boot fixture asks for its undefined placeholder,
/// then replays V1, V2, V2.1, V3 and the repeatable, never the undo script.
#[tokio::test]
async fn flyway_spring_fixture_needs_its_placeholder_then_replays_without_undo() {
    let input = BuildInput::migrations(flyway_spring(), &FlywayAdapter, Dialect::PostgreSql);
    let err = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap_err();
    let BuildError::NeedsValues { names } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(names, &["reporting_team"]);

    let input = input.with_values(spring_values());
    let engine = FakeEngine::new(one_table_schema());
    let result = run(&input, BuildMode::Auto, &engine, &Events::default())
        .await
        .unwrap();
    let log = engine.log();
    assert_eq!(
        log.applied,
        [
            "V1__init.sql",
            "V2__orders.sql",
            "V2_1__order_status.sql",
            "V3__orders_user_index.sql",
            "R__reporting_views.sql",
            "afterMigrate.sql"
        ]
    );
    assert!(log.applied_sql[4].contains("Owned by analytics"));
    assert!(log.applied_sql[5].contains("(flyway_schema_history)"));
    assert!(log.applied_sql.iter().all(|s| !s.contains("DROP TABLE")));
    assert_eq!(result.built_from.len(), 6);

    let result = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["order_totals", "orders", "users"])
    );
}

/// Schema history U5: `prepare_units` yields exactly the scripts a build
/// applies (setup, then each unit with its placeholders rendered and the
/// session settings prepended), and a parse-only reader may keep the
/// committed text of a unit that misses a local value.
#[tokio::test]
async fn prepare_units_returns_the_text_the_build_applies() {
    let folder = flyway_schemas();
    let input = BuildInput::migrations(folder.clone(), &FlywayAdapter, Dialect::PostgreSql);
    let engine = FakeEngine::new(one_table_schema());
    run(&input, BuildMode::Auto, &engine, &Events::default())
        .await
        .unwrap();
    let log = engine.log();
    let prepared = prepare_units(
        &folder,
        &FlywayAdapter,
        Dialect::PostgreSql,
        &Default::default(),
        MissingValues::Fail,
    )
    .unwrap();
    assert_eq!(prepared.setup, log.applied_sql[0]);
    let ids: Vec<&str> = prepared.units.iter().map(|p| p.unit.id.as_str()).collect();
    assert_eq!(ids, log.applied[1..]);
    let sql: Vec<&str> = prepared.units.iter().map(|p| p.sql.as_str()).collect();
    assert_eq!(sql, log.applied_sql[1..]);

    // A missing local value fails a build, but a reader may keep the text.
    let spring = flyway_spring();
    let err = prepare_units(
        &spring,
        &FlywayAdapter,
        Dialect::PostgreSql,
        &Default::default(),
        MissingValues::Fail,
    )
    .unwrap_err();
    assert!(matches!(err, BuildError::NeedsValues { .. }), "{err:?}");
    let kept = prepare_units(
        &spring,
        &FlywayAdapter,
        Dialect::PostgreSql,
        &Default::default(),
        MissingValues::KeepText,
    )
    .unwrap();
    let views = kept
        .units
        .iter()
        .find(|p| p.unit.id == "R__reporting_views.sql")
        .unwrap();
    assert_eq!(views.sql, views.unit.up_sql, "kept as committed");
    let after = kept
        .units
        .iter()
        .find(|p| p.unit.id == "afterMigrate.sql")
        .unwrap();
    assert!(
        after.sql.contains("(flyway_schema_history)"),
        "built-ins still render"
    );
}

// --------------------------------------------------------- adapter errors

#[tokio::test]
async fn adapter_unsupported_surfaces_before_any_container_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("migrations");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("001_init.sql"), "CREATE TABLE a (id int);").unwrap();
    std::fs::write(dir.join("002_backfill.go"), "package main").unwrap();
    let folder = SourceFolder::open_with_home(&dir, Some(tmp.path())).unwrap();
    let input = BuildInput::migrations(folder, &PlainSqlAdapter, Dialect::PostgreSql);
    let engine = FakeEngine::default();
    let events = Events::default();

    for mode in [BuildMode::Auto, BuildMode::ParseOnly] {
        let err = run(&input, mode, &engine, &events).await.unwrap_err();
        assert!(
            matches!(err, BuildError::Adapter(AdapterError::Unsupported { .. })),
            "{err:?}"
        );
    }
    assert!(engine.log().started.is_empty(), "no container was started");
    assert!(events.all().is_empty());
}

#[tokio::test]
async fn unknown_adapter_ids_and_empty_folders_are_adapter_errors() {
    let project = Project::new(&[]);
    let registry = default_registry();
    let err = BuildSource::from_registry(&registry, "no-such-tool", project.folder()).unwrap_err();
    assert!(err.to_string().contains("no-such-tool"), "{err}");

    let source = BuildSource::from_registry(&registry, "dbmate", project.folder()).unwrap();
    let engine = FakeEngine::default();
    let err = run(
        &BuildInput::new(source, Dialect::PostgreSql),
        BuildMode::Auto,
        &engine,
        &Events::default(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, BuildError::Adapter(AdapterError::NoMigrations { .. })),
        "{err:?}"
    );
    assert!(engine.log().started.is_empty());
}

// ------------------------------------------------------------- inline DDL

const PASTED: &str = "CREATE TABLE authors (id integer PRIMARY KEY, name text NOT NULL);\n\
CREATE TABLE books (id integer PRIMARY KEY, author_id integer REFERENCES authors (id));\n";

#[tokio::test]
async fn inline_ddl_verified_in_database_runs_as_one_unit() {
    let engine = FakeEngine::new(one_table_schema());
    let events = Events::default();
    let input = BuildInput::inline_ddl(PASTED, Dialect::PostgreSql);
    let result = run(&input, BuildMode::Auto, &engine, &events)
        .await
        .unwrap();
    assert!(result.executed());
    assert_eq!(result.provenance.source, SourceKind::Database);
    assert_eq!(engine.log().applied, [INLINE_DDL_UNIT_ID]);
    assert_eq!(result.built_from.len(), 1);
    assert_eq!(result.built_from[0].unit_id, INLINE_DDL_UNIT_ID);
    assert_eq!(
        result.built_from[0].fingerprint,
        sh_model::fingerprint(PASTED)
    );
    assert!(events.all().contains(&BuildProgress::Applying {
        n: 1,
        total: 1,
        unit_id: INLINE_DDL_UNIT_ID.into()
    }));
}

#[tokio::test]
async fn inline_ddl_parse_only_is_pasted_ddl() {
    let sql = format!("{PASTED}GARBAGE STATEMENT;\n");
    let result = run(
        &BuildInput::inline_ddl(sql, Dialect::PostgreSql),
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &Events::default(),
    )
    .await
    .unwrap();
    assert!(!result.executed());
    assert_eq!(result.provenance.source, SourceKind::PastedDdl);
    assert_eq!(result.schema.tables.len(), 2);
    assert_eq!(result.warnings.len(), 1);
    assert_eq!(
        result.warnings[0].unit_id.as_deref(),
        Some(INLINE_DDL_UNIT_ID)
    );
    assert_eq!(result.warnings[0].line, 3);
}

#[test]
fn build_future_is_send() {
    fn assert_send<T: Send>(_: T) {}
    let input = BuildInput::inline_ddl("", Dialect::Sqlite);
    let engine = FakeEngine::default();
    let cancel = CancelToken::new();
    assert_send(build(&input, BuildMode::Auto, &engine, &cancel, |_| {}));
    let real = SessionEngine::without_docker(SessionOptions::default());
    assert_send(build(&input, BuildMode::Auto, &real, &cancel, |_| {}));
}

// ------------------------------------------------- real engine (no Docker)

/// The SQLite fixture builds end to end in-process through the real engine
/// and matches sh-engine's golden model.
#[tokio::test(flavor = "multi_thread")]
async fn sqlite_fixture_builds_end_to_end_with_the_real_engine() {
    let folder = fixture_folder("dbmate-sqlite");
    let units = DbmateAdapter.units(&folder).unwrap();
    let input = BuildInput::migrations(folder, &DbmateAdapter, Dialect::Sqlite);
    let engine = SessionEngine::without_docker(SessionOptions::default());
    let events = Events::default();
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        events.sink(),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    assert_matches_golden(
        &result.schema,
        "crates/sh-engine/tests/golden/sqlite_dbmate.json",
    );
    assert!(result.provenance.executed);
    assert_eq!(result.provenance.source, SourceKind::Database);
    assert_eq!(result.provenance.image_digest, None);
    assert_eq!(result.provenance.introspector_version, INTROSPECTOR_VERSION);
    assert_eq!(result.built_from.len(), units.len());
    let mut expected = vec![BuildProgress::Ready];
    expected.extend(applying(&units));
    expected.extend([BuildProgress::Introspecting, BuildProgress::Done]);
    assert_eq!(events.all(), expected);
}

/// The sqlx up/down fixture builds for real: only the up files run (the
/// last down file would drop `users`), the `-- no-transaction` unit
/// included.
#[tokio::test(flavor = "multi_thread")]
async fn sqlx_sqlite_fixture_builds_end_to_end_with_the_real_engine() {
    let folder = fixture_folder_at("sqlx-sqlite", "migrations");
    let units = GolangMigrateAdapter.units(&folder).unwrap();
    assert!(!units[2].transactional);
    let input = BuildInput::migrations(folder, &GolangMigrateAdapter, Dialect::Sqlite);
    let engine = SessionEngine::without_docker(SessionOptions::default());
    let events = Events::default();
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        events.sink(),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    assert!(result.provenance.executed);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["posts", "users"])
    );
    assert_eq!(result.built_from.len(), units.len());
    let mut expected = vec![BuildProgress::Ready];
    expected.extend(applying(&units));
    expected.extend([BuildProgress::Introspecting, BuildProgress::Done]);
    assert_eq!(events.all(), expected);
}

/// The Drizzle v1 fixture builds for real: each `<timestamp>_<name>/
/// migration.sql` runs in order, and the later `ALTER TABLE ... ADD`
/// lands on `users`.
#[tokio::test(flavor = "multi_thread")]
async fn drizzle_v1_sqlite_fixture_builds_end_to_end_with_the_real_engine() {
    let folder = fixture_folder_at("drizzle-v1-sqlite", "drizzle");
    let units = DrizzleAdapter.units(&folder).unwrap();
    let input = BuildInput::migrations(folder, &DrizzleAdapter, Dialect::Sqlite);
    let engine = SessionEngine::without_docker(SessionOptions::default());
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    assert!(result.provenance.executed);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["posts", "users"])
    );
    let users = result
        .schema
        .tables
        .iter()
        .find(|(q, _)| q.name == "users")
        .map(|(_, t)| t)
        .unwrap();
    assert!(
        users.columns.iter().any(|c| c.name == "display_name"),
        "{users:?}"
    );
    assert_eq!(result.built_from.len(), units.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_unit_failure_names_the_file_with_the_real_engine() {
    let project = Project::new(&[
        (
            "db/migrations/20240101000001_a.sql",
            &mig("CREATE TABLE a (id integer PRIMARY KEY);"),
        ),
        (
            "db/migrations/20240101000002_b.sql",
            &mig("CREATE TABLE b (id integer REFERENCES a (id),;"),
        ),
    ]);
    let before = project.files();
    let engine = SessionEngine::without_docker(SessionOptions::default());
    let err = build(
        &project.input(Dialect::Sqlite),
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_err();
    match &err {
        BuildError::UnitFailed { unit_id, file, .. } => {
            assert_eq!(unit_id, "20240101000002");
            assert_eq!(
                file.as_deref().and_then(Path::file_name),
                Some("20240101000002_b.sql".as_ref())
            );
        }
        other => panic!("expected UnitFailed, got {other:?}"),
    }
    assert_eq!(project.files(), before);
}

// ------------------------------------------------------- Docker (gated)

fn docker_enabled() -> bool {
    std::env::var("SCHEMAHOUSE_DOCKER_TESTS").as_deref() == Ok("1")
}

async fn docker_engine() -> (SessionEngine, String) {
    let session = uuid::Uuid::new_v4();
    let rt = sh_engine::DockerRuntime::connect(
        &sh_engine::DiscoveryEnv::from_process(),
        &sh_engine::EngineConfig::default(),
        session,
    )
    .await
    .expect("Docker must be running for SCHEMAHOUSE_DOCKER_TESTS=1");
    (
        SessionEngine::new(Ok(rt), SessionOptions::default()),
        session.to_string(),
    )
}

async fn session_containers(engine: &SessionEngine, session: &str) -> usize {
    let rt = engine.docker().unwrap();
    sh_engine::reaper::list_schemahouse_containers(rt.docker())
        .await
        .unwrap()
        .into_iter()
        .filter(|c| {
            c.labels
                .as_ref()
                .and_then(|l| l.get(sh_engine::sandbox::LABEL_SESSION))
                .is_some_and(|s| s == session)
        })
        .count()
}

/// Integration (Docker): the dbmate PostgreSQL fixture builds end to end and
/// matches sh-engine's golden model; the container is gone afterwards.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_postgres_fixture_builds_end_to_end() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let (engine, session) = docker_engine().await;
    let folder = fixture_folder("dbmate-postgres");
    let units = DbmateAdapter.units(&folder).unwrap();
    let input = BuildInput::migrations(folder, &DbmateAdapter, Dialect::PostgreSql);
    let events = Events::default();
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        events.sink(),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    assert_matches_golden(
        &result.schema,
        "crates/sh-engine/tests/golden/postgres_dbmate.json",
    );
    assert!(result.provenance.executed);
    let pinned = sh_engine::default_image(sh_engine::ServerDialect::Postgres);
    assert_eq!(
        result.provenance.image_digest.as_deref(),
        Some(pinned.digest)
    );
    assert_eq!(result.provenance.introspector_version, INTROSPECTOR_VERSION);
    assert_eq!(result.built_from.len(), units.len());
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);

    let mut expected = vec![
        BuildProgress::ImageCheck {
            image: pinned.image_ref().to_string(),
        },
        BuildProgress::ContainerStarting,
        BuildProgress::Ready,
    ];
    expected.extend(applying(&units));
    expected.extend([BuildProgress::Introspecting, BuildProgress::Done]);
    assert_eq!(events.steps(), expected);
    assert_eq!(
        session_containers(&engine, &session).await,
        0,
        "container left behind"
    );
}

/// Integration (Docker): the golang-migrate PostgreSQL fixture builds end to
/// end from its up files; the last down file (which drops `users`) never
/// runs.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_golang_migrate_postgres_fixture_builds_end_to_end() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let (engine, session) = docker_engine().await;
    let folder = fixture_folder("golang-migrate-postgres");
    let units = GolangMigrateAdapter.units(&folder).unwrap();
    let input = BuildInput::migrations(folder, &GolangMigrateAdapter, Dialect::PostgreSql);
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(result.provenance.executed);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["orders", "users"])
    );
    assert_eq!(result.built_from.len(), units.len());
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(
        session_containers(&engine, &session).await,
        0,
        "container left behind"
    );
}

/// Integration (Docker): the goose PostgreSQL fixture builds end to end from
/// its up sections: a `StatementBegin` PL/pgSQL function, a `NO
/// TRANSACTION` concurrent index and an `ENVSUB` table with defaults. No
/// down section runs.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_goose_postgres_fixture_builds_end_to_end() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let (engine, session) = docker_engine().await;
    let folder = fixture_folder("goose-postgres");
    let units = GooseAdapter.units(&folder).unwrap();
    let input = BuildInput::migrations(folder, &GooseAdapter, Dialect::PostgreSql);
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(result.provenance.executed);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["audit_log", "orders", "users"])
    );
    assert_eq!(result.built_from.len(), units.len());
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(
        session_containers(&engine, &session).await,
        0,
        "container left behind"
    );
}

/// Integration (Docker): the Atlas PostgreSQL fixture builds end to end: an
/// enum, foreign keys, a `-- atlas:txmode none` concurrent index (which
/// fails inside a transaction) and a trigger function written under
/// `-- atlas:delimiter`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_atlas_postgres_fixture_builds_end_to_end() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let (engine, session) = docker_engine().await;
    let folder = fixture_folder_at("atlas-postgres", "migrations");
    let units = AtlasAdapter.units(&folder).unwrap();
    let input = BuildInput::migrations(folder, &AtlasAdapter, Dialect::PostgreSql);
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(result.provenance.executed);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["order_items", "orders", "users"])
    );
    assert_eq!(result.built_from.len(), units.len());
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(
        session_containers(&engine, &session).await,
        0,
        "container left behind"
    );
}

/// Integration (Docker): the Drizzle journal PostgreSQL fixture builds end to
/// end in journal order: an enum, a later `ALTER TYPE ... ADD VALUE`, a
/// composite primary key and foreign keys, with breakpoint comments left in.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_drizzle_journal_postgres_fixture_builds_end_to_end() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let (engine, session) = docker_engine().await;
    let folder = fixture_folder_at("drizzle-journal-postgres", "drizzle");
    let units = DrizzleAdapter.units(&folder).unwrap();
    let input = BuildInput::migrations(folder, &DrizzleAdapter, Dialect::PostgreSql);
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(result.provenance.executed);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["post_tags", "posts", "tags", "users"])
    );
    assert_eq!(result.built_from.len(), units.len());
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(
        session_containers(&engine, &session).await,
        0,
        "container left behind"
    );
}

/// Integration (Docker): the Diesel PostgreSQL fixture builds end to end:
/// Diesel's setup functions, a table using `diesel_manage_updated_at`, a
/// foreign key, and a `CREATE INDEX CONCURRENTLY` that only works because
/// its `metadata.toml` sets `run_in_transaction = false`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_diesel_postgres_fixture_builds_end_to_end() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let (engine, session) = docker_engine().await;
    let folder = fixture_folder_at("diesel-postgres", "migrations");
    let units = DieselAdapter.units(&folder).unwrap();
    assert!(!units[3].transactional);
    let input = BuildInput::migrations(folder, &DieselAdapter, Dialect::PostgreSql);
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(result.provenance.executed);
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["posts", "users"])
    );
    assert_eq!(result.built_from.len(), DIESEL_IDS.len());
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(
        session_containers(&engine, &session).await,
        0,
        "container left behind"
    );
}

/// Integration (Docker): the Flyway schemas fixture builds with Flyway's
/// schemas and search path (U8 7a).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_flyway_schemas_postgres_fixture_builds_end_to_end() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let (engine, session) = docker_engine().await;
    let input = BuildInput::migrations(flyway_schemas(), &FlywayAdapter, Dialect::PostgreSql);
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let names = table_names(&result.schema);
    for (schema, name) in [("app", "users"), ("audit", "events"), ("app", "user_names")] {
        assert!(
            names.contains(&QualifiedName::new(schema, name)),
            "{schema}.{name} missing: {names:?}"
        );
    }
    assert_eq!(result.built_from.len(), 3);
    assert_eq!(
        session_containers(&engine, &session).await,
        0,
        "container left behind"
    );
}

/// Integration (Docker): the Spring Boot Flyway fixture builds with its
/// throwaway placeholder value, the non-transactional script and the
/// callback (AE2).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_flyway_spring_postgres_fixture_builds_end_to_end() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let (engine, session) = docker_engine().await;
    let input = BuildInput::migrations(flyway_spring(), &FlywayAdapter, Dialect::PostgreSql)
        .with_values(spring_values());
    let result = build(
        &input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        bare_table_names(&result.schema),
        BTreeSet::from(["order_totals", "orders", "users"])
    );
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(
        session_containers(&engine, &session).await,
        0,
        "container left behind"
    );
}

/// Integration (Docker): cancelling mid-build removes the real container.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_cancel_removes_the_container() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let (engine, session) = docker_engine().await;
    let input = BuildInput::migrations(
        fixture_folder("dbmate-postgres"),
        &DbmateAdapter,
        Dialect::PostgreSql,
    );
    let cancel = CancelToken::new();
    let progress = {
        let cancel = cancel.clone();
        move |p: BuildProgress| {
            if let BuildProgress::Applying { n: 2, .. } = p {
                cancel.cancel();
            }
        }
    };
    let err = build(&input, BuildMode::Auto, &engine, &cancel, progress)
        .await
        .unwrap_err();
    assert!(matches!(err, BuildError::Cancelled), "{err:?}");
    assert_eq!(session_containers(&engine, &session).await, 0);
}

/// Integration (Docker): a failing unit names the file and the database's
/// error, and the container is removed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_unit_failure_reports_file_and_database_error() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let (engine, session) = docker_engine().await;
    let project = Project::new(&[
        (
            "db/migrations/20240101000001_a.sql",
            &mig("CREATE TABLE a (id integer PRIMARY KEY);"),
        ),
        (
            "db/migrations/20240101000002_b.sql",
            &mig("CREATE TABLEE b (id integer);"),
        ),
    ]);
    let err = build(
        &project.input(Dialect::PostgreSql),
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    )
    .await
    .unwrap_err();
    let text = err.to_string();
    assert_eq!(err.unit_id(), Some("20240101000002"), "{text}");
    assert!(text.contains("20240101000002_b.sql"), "{text}");
    assert!(text.contains("syntax error"), "{text}");
    assert_eq!(session_containers(&engine, &session).await, 0);
}

// ------------------------------------------- placeholder values (U4, KTD7)

/// Plain SQL whose units carry Flyway placeholders, standing in for the
/// Flyway and goose adapters.
struct Placeholders(sh_sources::Substitution);

impl MigrationAdapter for Placeholders {
    fn id(&self) -> &'static str {
        "placeholders-test"
    }
    fn display_name(&self) -> &'static str {
        "Placeholders"
    }
    fn detect(&self, folder: &SourceFolder) -> sh_sources::Confidence {
        PlainSqlAdapter.detect(folder)
    }
    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        Ok(PlainSqlAdapter
            .units(folder)?
            .into_iter()
            .map(|u| u.with_substitution(Some(self.0.clone())))
            .collect())
    }
    fn dialect_hints(&self, folder: &SourceFolder) -> sh_sources::DialectHints {
        PlainSqlAdapter.dialect_hints(folder)
    }
    fn sidecar_location(&self, folder: &SourceFolder) -> sh_sources::SidecarLocation {
        PlainSqlAdapter.sidecar_location(folder)
    }
    fn is_migration_file(&self, path: &Path) -> bool {
        PlainSqlAdapter.is_migration_file(path)
    }
    fn schema_dump(
        &self,
        folder: &SourceFolder,
    ) -> Result<Option<sh_sources::SchemaDump>, AdapterError> {
        PlainSqlAdapter.schema_dump(folder)
    }
}

fn flyway_placeholders() -> Placeholders {
    Placeholders(
        sh_sources::Substitution::flyway(sh_sources::FlywayPlaceholders::default()).unwrap(),
    )
}

/// `<tmp>/migrations` holding `files`.
fn placeholder_folder(files: &[(&str, &str)]) -> (tempfile::TempDir, SourceFolder) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("migrations");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let folder = SourceFolder::open_with_home(&dir, Some(tmp.path())).unwrap();
    (tmp, folder)
}

fn values(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// AE7: a placeholder with no value fails with `NeedsValues` before any
/// database starts, in both modes; once stored the value is rendered into
/// the applied script; changing it never reports drift (R11).
#[tokio::test(flavor = "multi_thread")]
async fn missing_placeholder_values_fail_before_the_engine_and_render_once_stored() {
    let adapter = flyway_placeholders();
    let (_tmp, folder) = placeholder_folder(&[
        (
            "001_users.sql",
            "CREATE TABLE ${app_schema}_users (id integer PRIMARY KEY);",
        ),
        (
            "002_plain.sql",
            "CREATE TABLE plain (id integer PRIMARY KEY);",
        ),
    ]);
    let input = BuildInput::migrations(folder.clone(), &adapter, Dialect::Sqlite);
    let engine = FakeEngine::default();
    let events = Events::default();
    for mode in [BuildMode::Auto, BuildMode::ParseOnly] {
        let err = run(&input, mode, &engine, &events).await.unwrap_err();
        match &err {
            BuildError::NeedsValues { names } => assert_eq!(names, &["app_schema"]),
            other => panic!("{other:?}"),
        }
        assert_eq!(err.kind(), "needs_values");
        assert!(!err.offers_parse_only());
    }
    assert!(engine.log().started.is_empty(), "no database was started");
    assert!(events.all().is_empty());

    let real = SessionEngine::without_docker(SessionOptions::default());
    let first = run(
        &input.clone().with_values(values(&[("app_schema", "app")])),
        BuildMode::Auto,
        &real,
        &events,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        bare_table_names(&first.schema),
        BTreeSet::from(["app_users", "plain"])
    );

    let changed = run(
        &input
            .clone()
            .with_values(values(&[("app_schema", "other")])),
        BuildMode::Auto,
        &real,
        &events,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(bare_table_names(&changed.schema).contains("other_users"));
    assert_eq!(
        first.built_from, changed.built_from,
        "fingerprints follow the files"
    );
    let units = adapter.units(&folder).unwrap();
    assert_eq!(
        sh_project::detect_drift(&first.built_from, &units),
        sh_project::Drift::InSync
    );
}

/// R14: the parse-only fallback replays the same rendered text.
#[tokio::test(flavor = "multi_thread")]
async fn parse_only_builds_render_placeholders_like_executed_builds() {
    let adapter = flyway_placeholders();
    let (_tmp, folder) = placeholder_folder(&[(
        "001_users.sql",
        "CREATE TABLE ${flyway:defaultSchema}.${p}_users (id integer PRIMARY KEY);",
    )]);
    let input = BuildInput::migrations(folder, &adapter, Dialect::Sqlite)
        .with_values(values(&[("p", "app")]));
    let events = Events::default();
    let parsed = run(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &events,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let executed = run(
        &input,
        BuildMode::Auto,
        &SessionEngine::without_docker(SessionOptions::default()),
        &events,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(!parsed.executed());
    assert_eq!(
        bare_table_names(&parsed.schema),
        BTreeSet::from(["app_users"])
    );
    assert_eq!(
        bare_table_names(&executed.schema),
        BTreeSet::from(["app_users"])
    );
    assert_eq!(parsed.built_from, executed.built_from);
}

/// A malformed goose expression is an adapter error naming the file.
#[tokio::test]
async fn malformed_placeholders_are_adapter_errors() {
    let adapter = Placeholders(sh_sources::Substitution::goose());
    let (_tmp, folder) = placeholder_folder(&[(
        "001_a.sql",
        "-- +goose ENVSUB ON\nCREATE TABLE ${X?unset} (id int);\n",
    )]);
    let input = BuildInput::migrations(folder, &adapter, Dialect::Sqlite);
    let engine = FakeEngine::default();
    let err = run(&input, BuildMode::Auto, &engine, &Events::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err, BuildError::Adapter(AdapterError::Malformed { .. })),
        "{err:?}"
    );
    assert!(err.to_string().contains("001_a.sql"), "{err}");
    assert!(engine.log().started.is_empty());
}
