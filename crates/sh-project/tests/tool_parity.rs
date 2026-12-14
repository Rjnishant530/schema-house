//! U11 tool parity (KTD13): for every fixture with a `tool-schema.sql`, the
//! schema SchemaHouse builds from the migrations equals the schema of the
//! real tool's dump replayed through the same engine and introspector, once
//! the tool's own bookkeeping is removed. How each dump was recorded is in
//! `fixtures/tool-parity/README.md`.
//!
//! SQLite fixtures run in-process on every `cargo test`. Server fixtures
//! need Docker:
//! `SCHEMAHOUSE_DOCKER_TESTS=1 cargo test -p sh-project -j 4 --test tool_parity -- --ignored`

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use common::{copy_dir, repo_root};
use sh_engine::SessionOptions;
use sh_model::{Dialect, QualifiedName, SchemaModel};
use sh_project::testing::FakeEngine;
use sh_project::{
    BuildEngine, BuildError, BuildInput, BuildMode, BuildResult, CancelToken, SessionEngine, build,
};
use sh_sources::{Detection, SourceFolder, default_registry};

// ---------------------------------------------------------------- fixtures

/// One fixture with a recorded tool dump.
struct Fixture {
    /// Folder under `fixtures/`.
    name: &'static str,
    /// The migrations folder, relative to the fixture.
    migrations: &'static str,
    /// The adapter the registry must detect for that folder.
    adapter_id: &'static str,
    dialect: Dialect,
}

const FIXTURES: &[Fixture] = &[
    Fixture {
        name: "golang-migrate-postgres",
        migrations: "db/migrations",
        adapter_id: "golang-migrate",
        dialect: Dialect::PostgreSql,
    },
    Fixture {
        name: "sqlx-sqlite",
        migrations: "migrations",
        adapter_id: "golang-migrate",
        dialect: Dialect::Sqlite,
    },
    Fixture {
        name: "prisma-postgres",
        migrations: "prisma/migrations",
        adapter_id: "prisma",
        dialect: Dialect::PostgreSql,
    },
    Fixture {
        name: "drizzle-journal-postgres",
        migrations: "drizzle",
        adapter_id: "drizzle",
        dialect: Dialect::PostgreSql,
    },
    Fixture {
        name: "drizzle-v1-sqlite",
        migrations: "drizzle",
        adapter_id: "drizzle",
        dialect: Dialect::Sqlite,
    },
    Fixture {
        name: "flyway-spring-postgres",
        migrations: "src/main/resources/db/migration",
        adapter_id: "flyway",
        dialect: Dialect::PostgreSql,
    },
    Fixture {
        name: "flyway-cli-mysql",
        migrations: "sql",
        adapter_id: "flyway",
        dialect: Dialect::MySql,
    },
    Fixture {
        name: "flyway-schemas-postgres",
        migrations: "sql",
        adapter_id: "flyway",
        dialect: Dialect::PostgreSql,
    },
    Fixture {
        name: "atlas-postgres",
        migrations: "migrations",
        adapter_id: "atlas",
        dialect: Dialect::PostgreSql,
    },
    Fixture {
        name: "diesel-postgres",
        migrations: "migrations",
        adapter_id: "diesel",
        dialect: Dialect::PostgreSql,
    },
];

/// Tables each tool creates to record what it applied.
const BOOKKEEPING_TABLES: &[&str] = &[
    "schema_migrations",
    "_sqlx_migrations",
    "goose_db_version",
    "_prisma_migrations",
    "__drizzle_migrations",
    "flyway_schema_history",
    "atlas_schema_revisions",
    "__diesel_schema_migrations",
];

/// Schemas a tool creates only for its bookkeeping: `drizzle` (Drizzle on
/// PostgreSQL) and `atlas_schema_revisions` (Atlas without a schema-bound
/// URL).
const BOOKKEEPING_SCHEMAS: &[&str] = &["drizzle", "atlas_schema_revisions"];

const SQLITE_SEQUENCE: &str = "CREATE TABLE sqlite_sequence(name,seq);";

fn fixture(name: &str) -> &'static Fixture {
    FIXTURES
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("{name} is not a parity fixture"))
}

impl Fixture {
    fn root(&self) -> PathBuf {
        repo_root().join("fixtures").join(self.name)
    }

    fn dump(&self) -> String {
        let path = self.root().join("tool-schema.sql");
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// The local values from `tool-values.toml`, the same ones the real tool
    /// was run with; empty when the fixture has none.
    fn values(&self) -> BTreeMap<String, String> {
        tool_values(&self.root())
    }
}

fn tool_values(root: &Path) -> BTreeMap<String, String> {
    let path = root.join("tool-values.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    let table: toml::Table = toml::from_str(&text).unwrap_or_else(|e| panic!("{e}"));
    table
        .into_iter()
        .map(|(k, v)| match v {
            toml::Value::String(s) => (k, s),
            other => panic!("{}: {k} is not a string: {other}", path.display()),
        })
        .collect()
}

/// The dump as it is replayed: SQLite refuses `CREATE TABLE sqlite_sequence`
/// (it creates that table itself for `AUTOINCREMENT`), so that statement is
/// removed.
fn replayable(dump: &str, dialect: Dialect) -> String {
    if dialect == Dialect::Sqlite {
        dump.replace(SQLITE_SEQUENCE, "")
    } else {
        dump.to_string()
    }
}

/// `schema` without the tool's bookkeeping tables and schemas.
fn without_bookkeeping(schema: &SchemaModel) -> SchemaModel {
    let dropped_schema = |s: &str| BOOKKEEPING_SCHEMAS.contains(&s);
    let dropped = |q: &QualifiedName| {
        BOOKKEEPING_TABLES.contains(&q.name.as_str()) || dropped_schema(&q.schema)
    };
    let mut out = schema.clone();
    out.schemas.retain(|s| !dropped_schema(s));
    out.tables.retain(|q, _| !dropped(q));
    out.enums.retain(|q, _| !dropped_schema(&q.schema));
    out.composites.retain(|q, _| !dropped_schema(&q.schema));
    out.unrepresented
        .retain(|o| !dropped_schema(&o.schema) && !o.table.as_ref().is_some_and(&dropped));
    out
}

// ------------------------------------------------------------------ builds

async fn run<E: BuildEngine>(
    input: &BuildInput<'_>,
    mode: BuildMode,
    engine: &E,
) -> Result<BuildResult, BuildError> {
    build(input, mode, engine, &CancelToken::new(), |_| {}).await
}

/// The migrations folder of `root`, detected the way the app detects it.
fn detected_folder(root: &Path, fx: &Fixture) -> SourceFolder {
    match default_registry()
        .detect(&root.join(fx.migrations))
        .unwrap()
    {
        Detection::Detected {
            folder, adapter_id, ..
        } => {
            assert_eq!(adapter_id, fx.adapter_id, "{}", fx.name);
            folder
        }
        other => panic!("{}: {other:?}", fx.name),
    }
}

/// Builds the migrations under `root` (the fixture or a copy of it).
async fn build_migrations<E: BuildEngine>(
    root: &Path,
    fx: &Fixture,
    mode: BuildMode,
    engine: &E,
) -> Result<BuildResult, BuildError> {
    let registry = default_registry();
    let adapter = registry.get(fx.adapter_id).unwrap();
    let input = BuildInput::migrations(detected_folder(root, fx), adapter, fx.dialect)
        .with_values(tool_values(root));
    run(&input, mode, engine).await
}

/// Builds the tool's dump as pasted DDL in the same engine.
async fn build_dump<E: BuildEngine>(fx: &Fixture, engine: &E) -> SchemaModel {
    let input = BuildInput::inline_ddl(replayable(&fx.dump(), fx.dialect), fx.dialect);
    let result = run(&input, BuildMode::Auto, engine)
        .await
        .unwrap_or_else(|e| panic!("{}: tool dump: {e}", fx.name));
    assert!(result.executed(), "{}: dump not executed", fx.name);
    result.schema
}

fn names(schema: &SchemaModel) -> BTreeSet<QualifiedName> {
    schema.tables.keys().cloned().collect()
}

/// Every difference between the two models, or `None` when they are equal.
fn diff(schemahouse: &SchemaModel, tool: &SchemaModel) -> Option<String> {
    let (ours, theirs) = (schemahouse.normalized(), tool.normalized());
    if ours == theirs {
        return None;
    }
    let mut out = Vec::new();
    for (q, table) in &theirs.tables {
        match ours.tables.get(q) {
            None => out.push(format!("table {q} missing from the SchemaHouse build")),
            Some(t) if t != table => out.push(format!(
                "table {q} differs:\n  schemahouse: {t:?}\n  tool:        {table:?}"
            )),
            Some(_) => {}
        }
    }
    for q in ours
        .tables
        .keys()
        .filter(|q| !theirs.tables.contains_key(q))
    {
        out.push(format!("table {q} only in the SchemaHouse build"));
    }
    if ours.schemas != theirs.schemas {
        out.push(format!(
            "schemas: schemahouse {:?}, tool {:?}",
            ours.schemas, theirs.schemas
        ));
    }
    if ours.enums != theirs.enums {
        out.push(format!(
            "enums: schemahouse {:?}, tool {:?}",
            ours.enums, theirs.enums
        ));
    }
    if ours.composites != theirs.composites {
        out.push(format!(
            "composites: schemahouse {:?}, tool {:?}",
            ours.composites, theirs.composites
        ));
    }
    if ours.unrepresented != theirs.unrepresented {
        out.push(format!(
            "unrepresented: schemahouse {:?}, tool {:?}",
            ours.unrepresented, theirs.unrepresented
        ));
    }
    Some(out.join("\n"))
}

fn ids(result: &BuildResult) -> Vec<&str> {
    result
        .built_from
        .iter()
        .map(|b| b.unit_id.as_str())
        .collect()
}

/// KTD13 for one fixture: the executed SchemaHouse build equals the dump's
/// build without the tool's bookkeeping, and the parse-only build replays
/// the same units in the same order with the same tables (R14). Returns the
/// compared (bookkeeping-free) tool model.
async fn assert_parity<E: BuildEngine>(name: &str, engine: &E) -> SchemaModel {
    let fx = fixture(name);
    let ours = build_migrations(&fx.root(), fx, BuildMode::Auto, engine)
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(ours.executed(), "{name}: not executed");
    let raw = build_dump(fx, engine).await;
    let tool = without_bookkeeping(&raw);
    assert!(
        tool.tables.len() < raw.tables.len(),
        "{name}: the dump has no bookkeeping table to drop"
    );
    if let Some(d) = diff(&ours.schema, &tool) {
        panic!("{name}: SchemaHouse and the tool disagree:\n{d}");
    }

    let parsed = build_migrations(&fx.root(), fx, BuildMode::ParseOnly, engine)
        .await
        .unwrap_or_else(|e| panic!("{name}: parse-only: {e}"));
    assert!(!parsed.executed());
    assert_eq!(ids(&parsed), ids(&ours), "{name}: parse-only units");
    assert_eq!(
        names(&parsed.schema),
        names(&ours.schema),
        "{name}: parse-only tables"
    );
    for w in &parsed.warnings {
        eprintln!("{name}: parse-only warning: {w:?}");
    }
    tool
}

fn sqlite_engine() -> SessionEngine {
    SessionEngine::without_docker(SessionOptions::default())
}

fn docker_enabled() -> bool {
    std::env::var("SCHEMAHOUSE_DOCKER_TESTS").as_deref() == Ok("1")
}

async fn docker_engine() -> SessionEngine {
    let rt = sh_engine::DockerRuntime::connect(
        &sh_engine::DiscoveryEnv::from_process(),
        &sh_engine::EngineConfig::default(),
        uuid::Uuid::new_v4(),
    )
    .await
    .expect("Docker must be running for SCHEMAHOUSE_DOCKER_TESTS=1");
    SessionEngine::new(Ok(rt), SessionOptions::default())
}

// ------------------------------------------------------ fixture bookkeeping

/// Every `fixtures/*/tool-schema.sql` is in [`FIXTURES`], and every entry
/// has its dump, with a header naming the tool, the database and the dump
/// command.
#[test]
fn every_tool_dump_is_a_parity_fixture_with_a_recording_header() {
    let mut dumps = BTreeSet::new();
    for entry in std::fs::read_dir(repo_root().join("fixtures")).unwrap() {
        let dir = entry.unwrap().path();
        if dir.join("tool-schema.sql").is_file() {
            dumps.insert(dir.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    let listed: BTreeSet<String> = FIXTURES.iter().map(|f| f.name.to_string()).collect();
    assert_eq!(dumps, listed);
    for fx in FIXTURES {
        let dump = fx.dump();
        let header: Vec<&str> = dump.lines().take_while(|l| l.starts_with("-- ")).collect();
        for key in ["-- Tool: ", "-- Database: ", "-- Dump: "] {
            assert!(
                header.iter().any(|l| l.starts_with(key)),
                "{}: header has no {key:?}",
                fx.name
            );
        }
    }
}

/// Each fixture's migrations folder is detected as its tool, and opening
/// the fixture root still offers that folder: the dump beside it never
/// takes its place.
#[test]
fn every_parity_fixture_is_detected_as_its_tool() {
    for fx in FIXTURES {
        let expected = detected_folder(&fx.root(), fx);
        let offered = match default_registry().detect(&fx.root()).unwrap() {
            Detection::MemberOfProject { project, .. } => vec![project],
            Detection::NotFound {
                candidate_folders, ..
            } => candidate_folders
                .into_iter()
                .filter(|c| c.matches[0].adapter_id == fx.adapter_id)
                .map(|c| c.folder)
                .collect(),
            other => panic!("{}: root: {other:?}", fx.name),
        };
        assert!(
            offered.iter().any(|f| f.dir() == expected.dir()),
            "{}: root does not offer {}",
            fx.name,
            fx.migrations
        );
    }
}

/// R14 for every fixture, without a database: the parse-only build replays
/// the same unit ids in the same order as the executed build.
#[tokio::test]
async fn parse_only_replays_the_units_of_the_executed_build_for_every_fixture() {
    for fx in FIXTURES {
        let executed = build_migrations(&fx.root(), fx, BuildMode::Auto, &FakeEngine::default())
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", fx.name));
        let parsed = build_migrations(&fx.root(), fx, BuildMode::ParseOnly, &FakeEngine::default())
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", fx.name));
        assert!(executed.executed() && !parsed.executed());
        assert!(!executed.built_from.is_empty(), "{}", fx.name);
        assert_eq!(ids(&parsed), ids(&executed), "{}", fx.name);
    }
}

/// The Flyway fixture with `tool-values.toml` builds without `NeedsValues`;
/// a copy without that file needs its placeholder.
#[tokio::test]
async fn flyway_values_come_from_tool_values_toml() {
    let fx = fixture("flyway-spring-postgres");
    assert!(!fx.values().is_empty());
    build_migrations(&fx.root(), fx, BuildMode::ParseOnly, &FakeEngine::default())
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join(fx.name);
    copy_dir(&fx.root(), &root);
    std::fs::remove_file(root.join("tool-values.toml")).unwrap();
    let err = build_migrations(&root, fx, BuildMode::ParseOnly, &FakeEngine::default())
        .await
        .unwrap_err();
    let BuildError::NeedsValues { names } = err else {
        panic!("{err:?}");
    };
    assert_eq!(names, ["reporting_team"]);
}

/// Bookkeeping is removed by name and by schema, and nothing else is.
#[test]
fn bookkeeping_removal_drops_only_tool_objects() {
    let mut schema = SchemaModel::new();
    for (s, n) in [
        ("public", "users"),
        ("public", "schema_migrations"),
        ("app", "flyway_schema_history"),
        ("drizzle", "anything"),
    ] {
        let q = QualifiedName::new(s, n);
        schema.tables.insert(q.clone(), sh_model::Table::new(q));
    }
    schema.schemas = ["public", "app", "drizzle"].map(String::from).into();
    let kept = without_bookkeeping(&schema);
    assert_eq!(
        names(&kept),
        BTreeSet::from([QualifiedName::new("public", "users")])
    );
    assert_eq!(kept.schemas, ["app", "public"].map(String::from).into());
}

// ------------------------------------------------- SQLite (no Docker needed)

/// The sqlx fixture matches sqlx-cli's database.
#[tokio::test(flavor = "multi_thread")]
async fn sqlx_sqlite_matches_the_tool() {
    assert_parity("sqlx-sqlite", &sqlite_engine()).await;
}

/// The Drizzle v1 fixture matches drizzle-kit's database; its dump holds
/// `sqlite_sequence`, which is removed before replay.
#[tokio::test(flavor = "multi_thread")]
async fn drizzle_v1_sqlite_matches_the_tool_and_its_sqlite_sequence_is_skipped() {
    let fx = fixture("drizzle-v1-sqlite");
    assert!(fx.dump().contains(SQLITE_SEQUENCE));
    assert!(!replayable(&fx.dump(), fx.dialect).contains("sqlite_sequence"));
    assert_parity(fx.name, &sqlite_engine()).await;
}

/// The harness can fail: a copy of a fixture with its last migration
/// removed differs from the dump, and the diff names the missing table.
#[tokio::test(flavor = "multi_thread")]
async fn a_fixture_missing_a_migration_fails_naming_the_missing_table() {
    let fx = fixture("drizzle-v1-sqlite");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join(fx.name);
    copy_dir(&fx.root(), &root);
    std::fs::remove_dir_all(root.join("drizzle/20261209163952_posts")).unwrap();

    let engine = sqlite_engine();
    let ours = build_migrations(&root, fx, BuildMode::Auto, &engine)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let tool = without_bookkeeping(&build_dump(fx, &engine).await);
    let d = diff(&ours.schema, &tool).expect("the models must differ");
    assert!(
        d.contains("table posts missing from the SchemaHouse build"),
        "{d}"
    );
}

// ------------------------------------------------------------------ Docker

macro_rules! docker_parity {
    ($($test:ident => $name:literal),* $(,)?) => {$(
        #[tokio::test(flavor = "multi_thread")]
        #[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
        async fn $test() {
            if !docker_enabled() {
                eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
                return;
            }
            assert_parity($name, &docker_engine().await).await;
        }
    )*};
}

docker_parity! {
    docker_golang_migrate_postgres_matches_the_tool => "golang-migrate-postgres",
    docker_prisma_postgres_matches_the_tool => "prisma-postgres",
    docker_flyway_spring_postgres_matches_the_tool => "flyway-spring-postgres",
    docker_flyway_cli_mysql_matches_the_tool => "flyway-cli-mysql",
    docker_atlas_postgres_matches_the_tool => "atlas-postgres",
    docker_diesel_postgres_matches_the_tool => "diesel-postgres",
}

/// Drizzle on PostgreSQL compares equal only because the `drizzle` schema
/// (where drizzle-kit keeps `__drizzle_migrations`) is dropped.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_drizzle_journal_postgres_matches_the_tool_without_its_schema() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let fx = fixture("drizzle-journal-postgres");
    let engine = docker_engine().await;
    let raw = build_dump(fx, &engine).await;
    assert!(raw.schemas.contains("drizzle"), "{:?}", raw.schemas);
    let tool = assert_parity(fx.name, &engine).await;
    assert!(!tool.schemas.contains("drizzle"));
}

/// Flyway with `schemas` and `defaultSchema` matches, including the tables
/// in `app` and `audit`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; run with SCHEMAHOUSE_DOCKER_TESTS=1 and --ignored"]
async fn docker_flyway_schemas_postgres_matches_the_tool_in_both_schemas() {
    if !docker_enabled() {
        eprintln!("SKIPPED: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let tool = assert_parity("flyway-schemas-postgres", &docker_engine().await).await;
    let names = names(&tool);
    for (schema, name) in [("app", "users"), ("app", "user_names"), ("audit", "events")] {
        assert!(
            names.contains(&QualifiedName::new(schema, name)),
            "{schema}.{name} missing: {names:?}"
        );
    }
}
