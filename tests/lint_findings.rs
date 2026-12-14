//! Schema-lint U5: the app's findings cache and the suppress and rule-switch
//! commands. Raw findings are computed off the UI thread per schema
//! revision; the partition into open and suppressed findings follows every
//! document edit (KTD2). Suppressing and switching rules are undoable edits
//! saved to `schemahouse.toml` (R13, KTD11).

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use schemahouse::app::AppEvent;
use schemahouse::app::actions::UiAction;
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{RealBuildRunner, Services};
use schemahouse::app::state::{AppState, SaveError};
use schemahouse::canvas::DocCommand;
use sh_engine::EngineStatus;
use sh_lint::Rule;
use sh_model::{DiagramDoc, QualifiedName, Snapshot, Suppression, SuppressionKey};
use sh_project::{OpenOptions, ProjectState};

const WAIT: Duration = Duration::from_secs(60);

/// A table with no primary key and no foreign keys: `no-primary-key` and
/// `isolated-table` both report it.
const EVENTS_MIGRATION: &str =
    "-- migrate:up\nCREATE TABLE events (payload TEXT);\n-- migrate:down\nDROP TABLE events;\n";

/// `<tmp>/<name>` = `fixtures/dbmate-sqlite` plus an `events` table, with a
/// `.git` folder. Returns the migrations folder.
fn sqlite_project(tmp: &Path, name: &str) -> PathBuf {
    let root = tmp.join(name);
    support::copy_dir(&support::fixture_src("dbmate-sqlite"), &root);
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let migrations = root.join("db/migrations");
    std::fs::write(
        migrations.join("20250101000000_events.sql"),
        EVENTS_MIGRATION,
    )
    .unwrap();
    migrations
}

fn new_state(rt: &tokio::runtime::Runtime, home: &Path) -> AppState {
    let mut s = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "test".into(),
        },
        Arc::new(RealBuildRunner {
            session_id: uuid::Uuid::nil(),
        }),
    );
    s.open_options = OpenOptions {
        home: Some(home.to_path_buf()),
    };
    AppState::new(s, Prefs::default())
}

fn findings_ready(s: &AppState) -> bool {
    s.workspace
        .as_ref()
        .is_some_and(|w| w.raw_findings().is_some())
}

fn settled(s: &AppState) -> bool {
    matches!(support::project_state(s), Some(ProjectState::InSync))
        && s.workspace
            .as_ref()
            .is_some_and(|w| w.snapshot.is_some() && !w.build.is_busy() && !w.applying)
        && findings_ready(s)
}

/// Opens `dir`, trusts it when asked, and waits for the build and the
/// findings.
fn open_and_build(s: &mut AppState, dir: &Path) {
    s.dispatch(UiAction::OpenPath(dir.to_path_buf()));
    assert!(
        s.run_until(WAIT, |s| s.dialog.is_some() || settled(s)),
        "opened"
    );
    if s.dialog.as_ref().is_some_and(|d| d.kind() == "trust") {
        s.dispatch(UiAction::TrustFolder);
    }
    assert!(
        s.run_until(WAIT, settled),
        "built: dialog = {:?}",
        s.dialog.as_ref().map(|d| d.kind())
    );
}

fn q(name: &str) -> QualifiedName {
    QualifiedName::unqualified(name)
}

fn doc(s: &AppState) -> DiagramDoc {
    s.workspace.as_ref().unwrap().doc.clone().unwrap()
}

fn open_keys(s: &AppState) -> Vec<(QualifiedName, SuppressionKey)> {
    let p = s.workspace.as_ref().unwrap().findings().unwrap();
    p.open.iter().map(|f| (f.table.clone(), f.key())).collect()
}

fn diagram_path(dir: &Path) -> PathBuf {
    dir.join("schemahouse.toml")
}

fn suppress(table: &str, key: &SuppressionKey, reason: &str) -> UiAction {
    UiAction::Doc(DocCommand::SetSuppression {
        table: q(table),
        key: key.clone(),
        value: Some(Suppression {
            reason: reason.into(),
        }),
    })
}

fn no_pk() -> SuppressionKey {
    SuppressionKey::table(Rule::NoPrimaryKey.id())
}

#[test]
fn opening_a_postgres_fixture_shows_the_engine_findings() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = support::fixture("dbmate-postgres");
    support::first_build_parse_only(&rt, tmp.path(), &root);

    let mut s = new_state(&rt, tmp.path());
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, findings_ready), "findings computed");

    let ws = s.workspace.as_ref().unwrap();
    let snap = ws.snapshot.as_ref().unwrap();
    let expected = sh_lint::partition(
        &sh_lint::check(&snap.schema, snap.provenance.dialect),
        ws.doc.as_ref().unwrap(),
    );
    assert!(!expected.open.is_empty(), "the fixture has findings");
    assert_eq!(ws.findings().unwrap().open, expected.open);
}

#[test]
fn a_drag_keeps_the_raw_findings_and_a_suppression_repartitions() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = sqlite_project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path());
    open_and_build(&mut s, &dir);

    let ws = s.workspace.as_ref().unwrap();
    let (revision, raw) = (ws.schema_revision, ws.raw_findings().unwrap());
    let before = ws.findings().unwrap();
    assert!(open_keys(&s).contains(&(q("events"), no_pk())));

    // A drag changes the document, not the schema: no new check.
    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(q("events"), 4321, 1234)],
    }));
    s.run_until(Duration::from_millis(300), |_| false);
    let ws = s.workspace.as_ref().unwrap();
    assert_eq!(ws.schema_revision, revision);
    assert!(
        Arc::ptr_eq(&ws.raw_findings().unwrap(), &raw),
        "not rechecked"
    );
    assert_eq!(ws.findings().unwrap().open, before.open);

    // Suppressing repartitions: the finding moves to the suppressed list.
    s.dispatch(suppress("events", &no_pk(), "log table"));
    let ws = s.workspace.as_ref().unwrap();
    assert!(Arc::ptr_eq(&ws.raw_findings().unwrap(), &raw));
    let after = ws.findings().unwrap();
    assert_eq!(after.open.len(), before.open.len() - 1);
    assert!(!open_keys(&s).contains(&(q("events"), no_pk())));
    let hidden = &after.suppressed;
    assert!(
        hidden
            .iter()
            .any(|h| h.finding.table == q("events") && h.reason == "log table"),
        "{hidden:?}"
    );

    // Autosave writes it in the U2 shape.
    s.dispatch(UiAction::SaveNow);
    assert!(s.run_until(WAIT, |s| !s.workspace.as_ref().unwrap().autosave.is_dirty()));
    let text = std::fs::read_to_string(diagram_path(&dir)).unwrap();
    assert!(
        text.contains(
            "[[tables.\"\".\"events\".suppress]]\nrule = \"no-primary-key\"\nreason = \"log table\"\n"
        ),
        "{text}"
    );

    // Undo brings the open finding back; redo hides it again.
    s.dispatch(UiAction::Undo);
    assert!(open_keys(&s).contains(&(q("events"), no_pk())));
    assert!(doc(&s).tables[&q("events")].suppress.is_empty());
    s.dispatch(UiAction::Redo);
    assert!(!open_keys(&s).contains(&(q("events"), no_pk())));
}

#[test]
fn a_drag_keeps_the_same_partition_and_suppressing_replaces_it() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = sqlite_project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path());
    open_and_build(&mut s, &dir);
    let findings = |s: &AppState| s.workspace.as_ref().unwrap().findings().unwrap();
    let before = findings(&s);

    // Every drag step bumps the generation but leaves the lint inputs
    // alone: the same partition, so the caches built on it survive.
    for x in [100, 200, 300] {
        s.dispatch(UiAction::Doc(DocCommand::MoveTables {
            moves: vec![(q("events"), x, 50)],
        }));
        assert!(Arc::ptr_eq(&findings(&s), &before), "drag to {x}");
    }

    // Suppressing replaces it; undoing the suppression replaces it again,
    // with the original content.
    s.dispatch(suppress("events", &no_pk(), "log table"));
    let suppressed = findings(&s);
    assert!(!Arc::ptr_eq(&suppressed, &before));
    assert_eq!(suppressed.suppressed.len(), before.suppressed.len() + 1);
    s.dispatch(UiAction::Undo);
    let undone = findings(&s);
    assert!(!Arc::ptr_eq(&undone, &suppressed));
    assert_eq!(*undone, *before);

    // Hiding a table changes the Checks tab's labels: a new partition too.
    s.dispatch(UiAction::Doc(DocCommand::SetTableHidden {
        tables: vec![q("events")],
        hidden: true,
    }));
    assert!(!Arc::ptr_eq(&findings(&s), &undone));
}

#[test]
fn switching_a_rule_off_and_undoing_restores_its_findings() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = sqlite_project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path());
    open_and_build(&mut s, &dir);
    let isolated = |s: &AppState| {
        open_keys(s)
            .iter()
            .filter(|(_, k)| k.rule == Rule::IsolatedTable.id())
            .count()
    };
    assert!(isolated(&s) > 0);
    let before = open_keys(&s);

    s.dispatch(UiAction::Doc(DocCommand::SetRuleEnabled {
        rule: Rule::IsolatedTable.id().into(),
        enabled: false,
    }));
    assert_eq!(isolated(&s), 0);
    assert!(!doc(&s).rule_enabled(Rule::IsolatedTable.id()));
    s.dispatch(UiAction::Undo);
    assert_eq!(open_keys(&s), before);
    assert!(doc(&s).rule_enabled(Rule::IsolatedTable.id()));
}

#[test]
fn undoing_a_move_keeps_a_suppression_merged_from_a_teammate() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = sqlite_project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path());
    open_and_build(&mut s, &dir);
    let start = doc(&s).tables[&q("events")].clone();

    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(q("events"), 4321, 1234)],
    }));
    // A teammate's suppression on the same table arrives before the
    // autosave and merges cleanly.
    let path = diagram_path(&dir);
    let mut theirs = DiagramDoc::from_toml_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    theirs
        .tables
        .get_mut(&q("events"))
        .unwrap()
        .suppress
        .insert(
            no_pk(),
            Suppression {
                reason: "teammate".into(),
            },
        );
    std::fs::write(&path, theirs.to_toml_string()).unwrap();
    s.dispatch(UiAction::SaveNow);
    assert!(s.run_until(WAIT, |s| !s.workspace.as_ref().unwrap().autosave.is_dirty()));
    assert!(s.dialog.is_none(), "a clean merge");
    assert_eq!(
        doc(&s).tables[&q("events")].suppress[&no_pk()].reason,
        "teammate"
    );

    s.dispatch(UiAction::Undo);
    let events = &doc(&s).tables[&q("events")];
    assert_eq!(
        (events.x, events.y),
        (start.x, start.y),
        "the move is undone"
    );
    assert_eq!(
        events.suppress[&no_pk()].reason,
        "teammate",
        "the merge stays"
    );
    assert!(!open_keys(&s).contains(&(q("events"), no_pk())));

    s.dispatch(UiAction::SaveNow);
    assert!(s.run_until(WAIT, |s| !s.workspace.as_ref().unwrap().autosave.is_dirty()));
    let on_disk = DiagramDoc::from_toml_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(on_disk.tables[&q("events")], *events);
}

#[test]
fn suppressing_while_saving_is_blocked_changes_nothing() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = sqlite_project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path());
    open_and_build(&mut s, &dir);
    let before = doc(&s);
    let open = open_keys(&s);

    s.workspace.as_mut().unwrap().save_error = Some(SaveError {
        message: "schemahouse.toml can't be read".into(),
        blocked: true,
    });
    s.dispatch(suppress("events", &no_pk(), "log table"));
    s.dispatch(UiAction::Doc(DocCommand::SetRuleEnabled {
        rule: Rule::IsolatedTable.id().into(),
        enabled: false,
    }));
    assert_eq!(doc(&s), before);
    assert_eq!(open_keys(&s), open);
    assert!(!s.workspace.as_ref().unwrap().autosave.is_dirty());
}

#[test]
fn a_check_result_for_an_older_schema_is_dropped() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = sqlite_project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path());
    open_and_build(&mut s, &dir);
    let ws = s.workspace.as_ref().unwrap();
    let (workspace, revision) = (ws.id, ws.schema_revision);
    let raw = ws.raw_findings().unwrap();

    s.handle_event(AppEvent::LintChecked {
        workspace,
        revision: revision.wrapping_sub(1),
        dialect: sh_model::Dialect::Sqlite,
        findings: Arc::new(Vec::new()),
    });
    let ws = s.workspace.as_ref().unwrap();
    assert!(Arc::ptr_eq(&ws.raw_findings().unwrap(), &raw));
}

// ------------------------------------------------------------------- AE8

/// A PostgreSQL project with a foreign key onto a `serial` primary key, an
/// unindexed foreign key and a table nobody references.
const PG_MIGRATION: &str = "-- migrate:up
CREATE TABLE customers (id serial PRIMARY KEY, name text NOT NULL);
CREATE TABLE orders (
    id serial PRIMARY KEY,
    customer_id integer NOT NULL REFERENCES customers (id),
    placed_at timestamptz
);
CREATE INDEX orders_placed_idx ON orders (placed_at);
CREATE INDEX orders_placed_again ON orders (placed_at);
CREATE TABLE audit (payload text);
-- migrate:down
DROP TABLE audit;
DROP TABLE orders;
DROP TABLE customers;
";

/// The snapshot an executed PostgreSQL build records for the same schema:
/// the catalog's type names, generated constraint names and index methods.
fn as_executed(parsed: &Snapshot) -> Snapshot {
    let mut snap = parsed.clone();
    snap.provenance.executed = true;
    snap.provenance.source = sh_model::SourceKind::Database;
    for t in snap.schema.tables.values_mut() {
        for c in &mut t.columns {
            c.data_type = match c.data_type.to_lowercase().as_str() {
                "serial" => "integer".into(),
                "timestamptz" => "timestamp with time zone".into(),
                other => other.to_string(),
            };
        }
        let table = t.name.name.clone();
        for fk in &mut t.foreign_keys {
            fk.name = Some(format!("{table}_{}_fkey", fk.columns.join("_")));
        }
        for i in &mut t.indexes {
            i.method = Some("btree".into());
        }
    }
    snap
}

fn open_and_read(
    rt: &tokio::runtime::Runtime,
    home: &Path,
    root: &Path,
) -> (Vec<sh_lint::Finding>, bool) {
    let mut s = new_state(rt, home);
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, findings_ready), "findings computed");
    let ws = s.workspace.as_ref().unwrap();
    (ws.findings().unwrap().open.clone(), ws.not_executed)
}

#[test]
fn parse_only_and_executed_snapshots_give_the_same_findings() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    let migrations = root.join("db/migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(migrations.join("20240101000000_init.sql"), PG_MIGRATION).unwrap();
    support::first_build_parse_only(&rt, tmp.path(), &root);

    let (parsed, not_executed) = open_and_read(&rt, tmp.path(), &root);
    assert!(not_executed, "parse-only");
    let rules: Vec<&str> = parsed.iter().map(|f| f.rule.id()).collect();
    assert!(rules.contains(&Rule::FkWithoutIndex.id()), "{rules:?}");
    assert!(rules.contains(&Rule::RedundantIndex.id()), "{rules:?}");
    assert!(rules.contains(&Rule::NoPrimaryKey.id()), "{rules:?}");
    assert!(
        !rules.contains(&Rule::FkTypeMismatch.id()),
        "integer onto serial is no mismatch: {rules:?}"
    );

    let snapshot_path = root.join("db/migrations/schemahouse.snapshot.json");
    let snap = Snapshot::from_json_str(&std::fs::read_to_string(&snapshot_path).unwrap()).unwrap();
    std::fs::write(&snapshot_path, as_executed(&snap).to_json_string()).unwrap();

    let (executed, not_executed) = open_and_read(&rt, tmp.path(), &root);
    assert!(!not_executed, "executed");
    assert_eq!(executed, parsed);
}
