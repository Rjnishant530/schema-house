//! Shared build-and-apply (KTD4): the app's Run then Apply with the preview's
//! default selections, as one function the CLI calls. Gates run before any
//! engine is made; a failed, cancelled or timed-out build writes nothing
//! (R7-R12, AE1, AE2, AE5).

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::*;
use sh_engine::{DriverError, SessionOptions};
use sh_model::{Column, DiagramDoc, Dialect, PrimaryKey, QualifiedName, SchemaModel, Table};
use sh_pipeline::{
    CommittedStatus, EngineFactory, EngineSettings, MaintainOptions, MaintainOutcome, Purpose,
    ReadStatus, Refusal, StatusClass, build_and_apply, read_status,
};
use sh_project::testing::FakeEngine;
use sh_project::{BuildError, BuildMode, CancelToken, ProjectError, TrustPrefs};
use sh_sources::default_registry;

/// Hands out clones of one fake engine and counts the calls.
#[derive(Clone)]
struct Fakes {
    engine: FakeEngine,
    calls: Arc<AtomicUsize>,
}

impl Fakes {
    fn new(engine: FakeEngine) -> Self {
        Fakes {
            engine,
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn of(schema: SchemaModel) -> Self {
        Self::new(FakeEngine::new(schema))
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl EngineFactory for Fakes {
    type Engine = FakeEngine;

    async fn engine(&self, _: Dialect, _: BuildMode, _: SessionOptions) -> FakeEngine {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.engine.clone()
    }
}

/// The real engines with no Docker allowed off this machine (SQLite runs
/// in-process).
fn real() -> EngineSettings {
    EngineSettings::app(uuid::Uuid::nil(), false)
}

fn committed(p: &TempProject) -> CommittedStatus {
    match read_status(&p.migrations(), &default_registry(), &p.options()).unwrap() {
        ReadStatus::Opened(s) => *s,
        other => panic!("{other:?}"),
    }
}

/// Prefs with this folder trusted, as `build` on the command line is.
fn trusted(c: &CommittedStatus) -> TrustPrefs {
    let mut prefs = TrustPrefs::new();
    prefs.trust_folder(c.project.key());
    prefs
}

fn maintain_with<F: EngineFactory>(
    p: &TempProject,
    engines: &F,
    options: &MaintainOptions,
    cancel: &CancelToken,
) -> MaintainOutcome {
    let c = committed(p);
    let prefs = trusted(&c);
    let doc = c.document();
    run(build_and_apply(
        &c,
        doc.as_ref(),
        &default_registry(),
        &prefs,
        options,
        engines,
        cancel,
        |_| {},
    ))
}

fn maintain<F: EngineFactory>(p: &TempProject, engines: &F) -> MaintainOutcome {
    maintain_with(p, engines, &MaintainOptions::default(), &CancelToken::new())
}

fn table(name: &str) -> Table {
    let mut t = Table::new(QualifiedName::new("public", name));
    t.columns.push(Column::new("id", "integer"));
    t.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    t
}

fn schema(names: &[&str]) -> SchemaModel {
    let mut s = SchemaModel::new();
    for n in names {
        s.insert_table(table(n));
    }
    s
}

/// A project whose diagram was created in the app but never built: a
/// `schemahouse.toml` and no snapshot.
fn created(fixture: &str, dialect: Option<Dialect>) -> TempProject {
    let p = TempProject::fixture(fixture);
    p.write_diagram(&DiagramDoc::new("dbmate", dialect));
    p
}

/// `dbmate-postgres` built once with the fake engine returning `names`.
fn pg_built(names: &[&str]) -> TempProject {
    let p = created("dbmate-postgres", None);
    let out = maintain(&p, &Fakes::of(schema(names)));
    assert!(matches!(out, MaintainOutcome::Written { .. }), "{out:?}");
    p
}

/// `dbmate-sqlite` built once for real (in-process SQLite).
fn sqlite_built() -> TempProject {
    let p = created("dbmate-sqlite", None);
    let out = maintain(&p, &real());
    assert!(matches!(out, MaintainOutcome::Written { .. }), "{out:?}");
    p
}

fn written(out: MaintainOutcome) -> (Purpose, Vec<std::path::PathBuf>) {
    match out {
        MaintainOutcome::Written { purpose, files, .. } => (purpose, files),
        other => panic!("expected written, got {other:?}"),
    }
}

fn names(files: &[std::path::PathBuf]) -> Vec<String> {
    let mut n: Vec<_> = files
        .iter()
        .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    n.sort();
    n
}

#[test]
fn a_first_build_writes_snapshot_mirror_and_toml_with_the_inferred_dialect() {
    let p = created("dbmate-sqlite", None);
    let (purpose, files) = written(maintain(&p, &real()));
    assert_eq!(purpose, Purpose::First);
    assert_eq!(
        names(&files),
        [
            "schemahouse.dbml",
            "schemahouse.snapshot.json",
            "schemahouse.toml"
        ]
    );
    let doc = p.diagram();
    assert_eq!(doc.source.dialect, Some(Dialect::Sqlite));
    assert!(
        doc.tables
            .contains_key(&QualifiedName::unqualified("authors"))
    );
    assert_eq!(committed(&p).class, StatusClass::InSync);
}

#[test]
fn ae1_a_migration_dropping_one_table_and_adding_another_changes_only_those_entries() {
    let p = sqlite_built();
    let before = p.diagram();
    p.add_migration(
        "20240301090000_audit.sql",
        "DROP TABLE book_tags;\nCREATE TABLE audit_log (id INTEGER PRIMARY KEY, author_id INTEGER REFERENCES authors (id));",
    );
    let (purpose, files) = written(maintain(&p, &real()));
    assert_eq!(purpose, Purpose::Update);
    assert_eq!(files.len(), 3, "{files:?}");

    let after = p.diagram();
    let book_tags = QualifiedName::unqualified("book_tags");
    let audit = QualifiedName::unqualified("audit_log");
    assert!(!after.tables.contains_key(&book_tags));
    assert!(after.tables.contains_key(&audit));
    for (name, layout) in &before.tables {
        if *name != book_tags {
            assert_eq!(after.tables.get(name), Some(layout), "{name} moved");
        }
    }
    assert_eq!(committed(&p).class, StatusClass::InSync);
}

#[test]
fn a_rename_candidate_is_applied_because_suggested_selections_pre_check_it() {
    let p = pg_built(&["users", "tags"]);
    let tags = QualifiedName::new("public", "tags");
    let before = p.diagram().tables[&tags].clone();
    p.add_migration(
        "20240201000000_rename_tags.sql",
        "ALTER TABLE tags RENAME TO labels;",
    );
    written(maintain(&p, &Fakes::of(schema(&["users", "labels"]))));
    let after = p.diagram();
    assert!(!after.tables.contains_key(&tags));
    assert_eq!(
        after.tables.get(&QualifiedName::new("public", "labels")),
        Some(&before),
        "the renamed table keeps its place"
    );
}

#[test]
fn a_table_missing_from_the_layout_is_placed_before_the_new_ones() {
    let p = sqlite_built();
    let authors = QualifiedName::unqualified("authors");
    let mut doc = p.diagram();
    doc.tables.remove(&authors);
    p.write_diagram(&doc);
    p.add_migration(
        "20240301090000_audit.sql",
        "CREATE TABLE audit_log (id INTEGER PRIMARY KEY);",
    );
    // The committed view places `authors` exactly as the app shows it on
    // open; reconcile then places only the added table.
    let view = committed(&p).render().unwrap();
    written(maintain(&p, &real()));
    let after = p.diagram();
    assert_eq!(after.tables.get(&authors), view.tables.get(&authors));
    assert!(
        after
            .tables
            .contains_key(&QualifiedName::unqualified("audit_log"))
    );
}

#[test]
fn an_in_sync_project_is_nothing_to_do_and_no_engine_is_made() {
    let p = pg_built(&["users"]);
    let before = p.files();
    let fakes = Fakes::of(schema(&["users"]));
    assert!(matches!(maintain(&p, &fakes), MaintainOutcome::NothingToDo));
    assert_eq!(fakes.calls(), 0);
    assert_eq!(p.files(), before);
}

/// `dbmate-postgres` built, then one more migration (the 8th unit).
fn pg_with_new_migration() -> TempProject {
    let p = pg_built(&["users"]);
    p.add_migration("20240201000000_more.sql", "CREATE TABLE more (id int);");
    p
}

#[test]
fn ae2_a_failing_unit_names_the_file_and_the_database_message_and_writes_nothing() {
    let p = pg_with_new_migration();
    let before = p.files();
    let engine = FakeEngine::new(schema(&["users", "more"])).fail_unit(
        8,
        DriverError::UnitFailed {
            unit_id: "20240201000000".into(),
            db_message: "ERROR: syntax error at or near \"TABLEE\"".into(),
        },
    );
    let out = maintain(&p, &Fakes::new(engine));
    let MaintainOutcome::Failed(BuildError::UnitFailed {
        file, db_message, ..
    }) = out
    else {
        panic!("{out:?}")
    };
    assert!(
        file.unwrap().ends_with("20240201000000_more.sql"),
        "the failing file is named"
    );
    assert!(db_message.contains("syntax error"), "{db_message}");
    assert_eq!(p.files(), before);
}

#[test]
fn a_cancelled_build_writes_nothing() {
    let p = pg_with_new_migration();
    let before = p.files();
    let cancel = CancelToken::new();
    let engine = FakeEngine::new(schema(&["users", "more"])).after_apply({
        let cancel = cancel.clone();
        move |_, _| cancel.cancel()
    });
    let out = maintain_with(
        &p,
        &Fakes::new(engine),
        &MaintainOptions::default(),
        &cancel,
    );
    assert!(
        matches!(out, MaintainOutcome::Failed(BuildError::Cancelled)),
        "{out:?}"
    );
    assert_eq!(p.files(), before);
}

#[test]
fn a_timed_out_build_writes_nothing() {
    let p = pg_with_new_migration();
    let before = p.files();
    let engine =
        FakeEngine::new(schema(&["users", "more"])).apply_delay(Duration::from_millis(500));
    let options = MaintainOptions {
        timeout: Duration::from_millis(100),
        ..MaintainOptions::default()
    };
    let out = maintain_with(&p, &Fakes::new(engine), &options, &CancelToken::new());
    assert!(
        matches!(out, MaintainOutcome::Failed(BuildError::Timeout { .. })),
        "{out:?}"
    );
    assert_eq!(p.files(), before);
}

#[test]
fn r12_parse_only_over_an_executed_snapshot_keeps_it_and_writes_nothing() {
    let p = pg_with_new_migration();
    let before = p.files();
    let options = MaintainOptions {
        mode: BuildMode::ParseOnly,
        ..MaintainOptions::default()
    };
    let out = maintain_with(
        &p,
        &Fakes::of(SchemaModel::new()),
        &options,
        &CancelToken::new(),
    );
    assert!(matches!(out, MaintainOutcome::KeptExecuted), "{out:?}");
    assert_eq!(p.files(), before);
}

/// A dbmate project with one portable migration, no `.env` and no schema
/// dump, so nothing hints at the dialect.
fn no_hints() -> TempProject {
    let p = created("dbmate-postgres", None);
    std::fs::remove_file(p.root().join(".env")).unwrap();
    std::fs::remove_file(p.root().join("db/schema.sql")).unwrap();
    for e in std::fs::read_dir(p.migrations()).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_some_and(|x| x == "sql") {
            std::fs::remove_file(path).unwrap();
        }
    }
    p.add_migration(
        "20240101000000_users.sql",
        "CREATE TABLE users (id integer);",
    );
    p
}

#[test]
fn r11_an_ambiguous_dialect_is_refused_with_candidates_and_a_flag_records_it() {
    let p = no_hints();
    let before = p.files();
    let fakes = Fakes::of(schema(&["users"]));
    let out = maintain(&p, &fakes);
    let MaintainOutcome::Refused(Refusal::AmbiguousDialect { candidates }) = &out else {
        panic!("{out:?}")
    };
    assert!(!candidates.is_empty());
    assert_eq!(fakes.calls(), 0);
    assert_eq!(p.files(), before);

    let options = MaintainOptions {
        dialect: Some(Dialect::PostgreSql),
        ..MaintainOptions::default()
    };
    written(maintain_with(&p, &fakes, &options, &CancelToken::new()));
    assert_eq!(p.diagram().source.dialect, Some(Dialect::PostgreSql));
}

#[test]
fn r11_a_dialect_flag_disagreeing_with_the_recorded_one_is_refused_before_any_engine() {
    let p = created("dbmate-postgres", Some(Dialect::MySql));
    let before = p.files();
    let fakes = Fakes::of(schema(&["users"]));
    let options = MaintainOptions {
        dialect: Some(Dialect::PostgreSql),
        ..MaintainOptions::default()
    };
    let out = maintain_with(&p, &fakes, &options, &CancelToken::new());
    assert!(
        matches!(
            out,
            MaintainOutcome::Refused(Refusal::DialectMismatch {
                recorded: Dialect::MySql,
                requested: Dialect::PostgreSql
            })
        ),
        "{out:?}"
    );
    assert_eq!(fakes.calls(), 0);
    assert_eq!(p.files(), before);
}

#[test]
fn ae5_an_untrusted_image_override_is_refused_by_name_before_any_engine() {
    let p = TempProject::fixture("dbmate-postgres");
    let mut doc = DiagramDoc::new("dbmate", None);
    doc.source.image = Some("someone/custom-postgres".into());
    p.write_diagram(&doc);
    let before = p.files();
    let fakes = Fakes::of(schema(&["users"]));
    let out = maintain(&p, &fakes);
    let MaintainOutcome::Refused(r @ Refusal::Gate(ProjectError::NeedsImageTrust { .. })) = &out
    else {
        panic!("{out:?}")
    };
    assert!(r.to_string().contains("someone/custom-postgres"), "{r}");
    assert_eq!(fakes.calls(), 0);
    assert_eq!(p.files(), before);
}

#[test]
fn sql_server_without_eula_acceptance_is_refused_before_any_engine() {
    let p = created("dbmate-postgres", Some(Dialect::SqlServer));
    let before = p.files();
    let fakes = Fakes::of(schema(&["users"]));
    let out = maintain(&p, &fakes);
    assert!(
        matches!(out, MaintainOutcome::Refused(Refusal::EulaNotAccepted)),
        "{out:?}"
    );
    assert_eq!(fakes.calls(), 0);
    assert_eq!(p.files(), before);

    let options = MaintainOptions {
        accept_mssql_eula: true,
        ..MaintainOptions::default()
    };
    written(maintain_with(&p, &fakes, &options, &CancelToken::new()));
}

#[test]
fn r6_a_missing_conflicted_or_newer_toml_is_refused_and_left_alone() {
    let fakes = Fakes::of(schema(&["users"]));

    let p = TempProject::fixture("dbmate-postgres");
    let out = maintain(&p, &fakes);
    assert!(
        matches!(
            out,
            MaintainOutcome::Refused(Refusal::Status(StatusClass::NoDiagram))
        ),
        "{out:?}"
    );
    assert!(!p.diagram_path().exists());

    let p = pg_with_new_migration();
    let toml = std::fs::read_to_string(p.diagram_path()).unwrap();
    std::fs::write(
        p.diagram_path(),
        format!("<<<<<<< HEAD\n{toml}=======\n{toml}>>>>>>> other\n"),
    )
    .unwrap();
    let before = p.files();
    let out = maintain(&p, &fakes);
    assert!(
        matches!(
            out,
            MaintainOutcome::Refused(Refusal::Status(StatusClass::Conflicted { .. }))
        ),
        "{out:?}"
    );
    assert_eq!(p.files(), before);

    let p = pg_with_new_migration();
    let mut toml = std::fs::read_to_string(p.diagram_path()).unwrap();
    toml.push_str("\n[layers.\"x\"]\ntables = [\"users\"]\n");
    std::fs::write(p.diagram_path(), toml).unwrap();
    let before = p.files();
    let out = maintain(&p, &fakes);
    assert!(
        matches!(out, MaintainOutcome::Refused(Refusal::ReadOnly(_))),
        "{out:?}"
    );
    assert_eq!(p.files(), before);
    assert_eq!(fakes.calls(), 0);
}
