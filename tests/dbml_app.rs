//! U6 of the DBML plan: opening `.dbml` files as live DBML documents
//! (welcome button, palette command, the database picker), re-parsing when
//! the file changes (with the generation guard), missing files, parse
//! warnings, reopening from the recent list, and the `schemahouse.dbml`
//! mirror written when a migrations project opens.
//!
//! Fixtures are copied to a temp dir first; the repository's files are
//! never opened in place. The `.dbml` file is never written by the app.

mod support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use schemahouse::app::actions::UiAction;
use schemahouse::app::dialogs::Dialog;
use schemahouse::app::dialogs::import_dbml::OPEN_LABEL;
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{RecordingBuildRunner, ScriptedDialogs};
use schemahouse::app::state::{AppState, Source, Workspace};
use schemahouse::app::top_bar::{BuildChip, build_chip};
use schemahouse::app::{AppEvent, SchemaHouseApp};
use schemahouse::canvas::DocCommand;
use sh_model::{Dialect, QualifiedName};
use sh_project::{FileWatchEvent, WatchConfig};

const WAIT: Duration = Duration::from_secs(60);

const V1: &str = "Project p {\n  database_type: 'PostgreSQL'\n}\n\nTable alpha {\n  id int [pk]\n}\n\nTable beta {\n  id int [pk]\n  alpha_id int [ref: > alpha.id]\n}\n";

fn v2() -> String {
    format!("{V1}\nTable gamma {{\n  id int [pk]\n}}\n")
}

fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

struct Env {
    rt: tokio::runtime::Runtime,
    tmp: tempfile::TempDir,
    recorder: RecordingBuildRunner,
}

fn env() -> Env {
    Env {
        rt: tokio::runtime::Runtime::new().unwrap(),
        tmp: tempfile::tempdir().unwrap(),
        recorder: RecordingBuildRunner::default(),
    }
}

impl Env {
    fn state(&self) -> AppState {
        let services =
            support::fake_services(&self.rt, self.tmp.path(), Arc::new(self.recorder.clone()));
        AppState::new(services, Prefs::default())
    }

    /// Copies `fixtures/dbml/<name>` into the temp dir.
    fn fixture(&self, name: &str) -> PathBuf {
        let to = self.tmp.path().join(name);
        std::fs::copy(support::fixture_src("dbml").join(name), &to).unwrap();
        to
    }

    /// Writes `<tmp>/<name>` with `text`.
    fn file(&self, name: &str, text: &str) -> PathBuf {
        let to = self.tmp.path().join(name);
        std::fs::write(&to, text).unwrap();
        to
    }
}

fn harness(state: AppState) -> Harness<'static, SchemaHouseApp> {
    support::app_harness(SchemaHouseApp::with_state(state), egui::vec2(1200.0, 800.0))
}

/// The file "Open DBML…" picks next.
fn script_pick(s: &mut AppState, path: &Path) {
    s.services.dialogs = Box::new(ScriptedDialogs {
        files: std::sync::Mutex::new(vec![path.to_path_buf()].into()),
        ..Default::default()
    });
}

fn ws(s: &AppState) -> &Workspace {
    s.workspace.as_ref().expect("a workspace is open")
}

/// Waits until no parse runs and a schema is shown.
fn wait_parsed(s: &mut AppState) {
    assert!(
        s.run_until(WAIT, |s| s.workspace.as_ref().is_some_and(|w| w
            .dbml
            .job
            .is_none()
            && w.schema.is_some())),
        "the DBML document was parsed"
    );
}

/// Waits until no parse runs.
fn wait_idle(s: &mut AppState) {
    assert!(s.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .is_some_and(|w| w.dbml.job.is_none() && !w.dbml.again)
    }));
}

fn tables(s: &AppState) -> BTreeSet<QualifiedName> {
    ws(s)
        .schema
        .as_ref()
        .unwrap()
        .tables
        .keys()
        .cloned()
        .collect()
}

fn pos(s: &AppState, q: &QualifiedName) -> (i32, i32) {
    let l = ws(s).doc.as_ref().unwrap().tables[q].clone();
    (l.x, l.y)
}

/// What the file watcher sends when the `.dbml` changed.
fn file_changed(s: &mut AppState, path: &Path) {
    let workspace = ws(s).id;
    s.handle_event(AppEvent::DbmlFile {
        workspace,
        event: FileWatchEvent::Changed {
            path: path.to_path_buf(),
        },
    });
}

/// Opens the DBML document for `path` with `dialect` (headless).
fn open_doc(s: &mut AppState, path: &Path, dialect: Dialect) {
    s.dispatch(UiAction::CreateDbml {
        path: path.to_path_buf(),
        dialect,
    });
    wait_parsed(s);
}

#[test]
fn welcome_open_dbml_with_database_type_opens_directly() {
    let e = env();
    let dbml = e.fixture("basic.dbml");
    let original = std::fs::read(&dbml).unwrap();
    let mut state = e.state();
    script_pick(&mut state, &dbml);
    let mut h = harness(state);
    h.run_steps(2);
    h.get_by_label("Open DBML…").click();
    h.run_steps(2);
    let s = &mut h.state_mut().state;
    assert!(s.dialog.is_none(), "no database picker: the file names one");
    wait_parsed(s);
    let w = ws(s);
    assert!(w.source.is_dbml());
    assert_eq!(w.dialect(), Some(Dialect::PostgreSql));
    let schema = w.schema.as_ref().unwrap();
    assert!(schema.tables.contains_key(&qn("users")));
    assert!(schema.tables.contains_key(&qn("orders")));
    let doc = w.doc.as_ref().unwrap();
    for t in schema.tables.keys() {
        assert!(doc.tables.contains_key(t), "{t} is on the canvas");
    }
    assert_eq!(doc.tables[&qn("users")].color.as_deref(), Some("#3498db"));
    assert!(w.warnings.is_empty(), "{:?}", w.warnings);
    assert!(
        matches!(build_chip(w), BuildChip::Idle(ref l) if l == "PostgreSQL · DBML"),
        "{:?}",
        build_chip(w)
    );
    // Nothing was built; the document sits next to the file.
    assert!(e.recorder.recorded().is_empty());
    let toml = e.tmp.path().join("basic.schemahouse.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    assert!(text.contains("dbml = \"basic.dbml\""), "{text}");
    assert!(text.contains("[tables."), "layout saved: {text}");
    assert_eq!(s.prefs.recent_projects.first(), Some(&toml));

    // The canvas shows the tables; there is no Verify in database.
    h.run_steps(3);
    h.get_by_label("More actions").click();
    h.run_steps(2);
    assert!(h.query_by_label("Verify in database").is_none());
    assert_eq!(std::fs::read(&dbml).unwrap(), original, "never written");
}

#[test]
fn palette_command_and_picker_default_to_postgresql() {
    let e = env();
    let dbml = e.fixture("no_database_type.dbml");
    let mut state = e.state();
    script_pick(&mut state, &dbml);
    let entry = schemahouse::app::command_registry::entries(&state)
        .into_iter()
        .find(|c| c.title == "Open DBML…")
        .expect("the palette lists Open DBML…");
    assert_eq!(entry.disabled, None);
    state.dispatch(entry.action);
    match &state.dialog {
        Some(Dialog::ImportDbml(d)) => {
            assert_eq!(d.dialect, Dialect::PostgreSql);
            assert_eq!(d.path, dbml);
        }
        other => panic!(
            "expected the database picker, got {:?}",
            other.as_ref().map(Dialog::kind)
        ),
    }
    assert!(state.workspace.is_none(), "nothing is created before Open");

    // The developer picks MySQL and confirms in the dialog.
    let mut h = harness(state);
    h.run_steps(2);
    if let Some(Dialog::ImportDbml(d)) = h.state_mut().state.dialog.as_mut() {
        d.dialect = Dialect::MySql;
    }
    h.run_steps(1);
    h.get_by_value("MySQL");
    h.get_by_label(OPEN_LABEL).click();
    h.run_steps(2);
    let s = &mut h.state_mut().state;
    wait_parsed(s);
    assert!(s.dialog.is_none());
    assert_eq!(ws(s).dialect(), Some(Dialect::MySql));
    assert_eq!(ws(s).schema.as_ref().unwrap().tables.len(), 1);
}

#[test]
fn table_groups_become_separate_areas_with_their_members() {
    let e = env();
    let dbml = e.fixture("groups.dbml");
    let mut s = e.state();
    script_pick(&mut s, &dbml);
    s.dispatch(UiAction::OpenDbmlDialog);
    wait_parsed(&mut s);
    let w = ws(&s);
    // `database_type: 'mysql'` became the dialect.
    assert_eq!(w.dialect(), Some(Dialect::MySql));
    let doc = w.doc.as_ref().unwrap();
    assert_eq!(doc.areas.len(), 2, "{:?}", doc.areas);
    let by_label = |label: &str| {
        doc.areas
            .iter()
            .find(|(_, a)| a.label == label)
            .unwrap_or_else(|| panic!("area {label}"))
    };
    let (sales_id, sales) = by_label("sales");
    let (support_id, support) = by_label("Support Desk");
    assert_eq!(sales.color.as_deref(), Some("#ff0000"));
    let overlap = sales.x < support.x + support.w
        && support.x < sales.x + sales.w
        && sales.y < support.y + support.h
        && support.y < sales.y + sales.h;
    assert!(!overlap, "areas don't intersect: {sales:?} {support:?}");
    let members = |id: &str| -> BTreeSet<String> {
        doc.tables
            .iter()
            .filter(|(_, l)| l.area.as_deref() == Some(id))
            .map(|(q, _)| q.name.clone())
            .collect()
    };
    assert_eq!(
        members(sales_id),
        BTreeSet::from(["accounts".to_string(), "deals".to_string()])
    );
    assert_eq!(
        members(support_id),
        BTreeSet::from(["contacts".to_string(), "notes_log".to_string()])
    );
    // Each member lies inside its area.
    for (id, area) in [(sales_id, sales), (support_id, support)] {
        for (q, l) in doc
            .tables
            .iter()
            .filter(|(_, l)| l.area.as_deref() == Some(id))
        {
            assert!(
                l.x >= area.x && l.y >= area.y && l.x < area.x + area.w && l.y < area.y + area.h,
                "{q} inside {id}"
            );
        }
    }
    // headercolor seeded the colour of new tables.
    let accounts = doc
        .tables
        .iter()
        .find(|(q, _)| q.name == "accounts")
        .unwrap()
        .1;
    assert_eq!(accounts.color.as_deref(), Some("#abc"));
}

#[test]
fn a_changed_file_adds_tables_without_moving_others_or_the_view() {
    let e = env();
    let dbml = e.file("live.dbml", V1);
    let mut state = e.state();
    open_doc(&mut state, &dbml, Dialect::PostgreSql);
    let mut h = harness(state);
    h.run_steps(4);
    let view = h.state().canvas.view_rect();
    let (a, b) = (
        pos(&h.state().state, &qn("alpha")),
        pos(&h.state().state, &qn("beta")),
    );

    std::fs::write(&dbml, v2()).unwrap();
    let s = &mut h.state_mut().state;
    file_changed(s, &dbml);
    assert!(s.run_until(WAIT, |s| tables(s).contains(&qn("gamma"))));
    wait_idle(s);
    assert!(
        ws(s)
            .doc
            .as_ref()
            .unwrap()
            .tables
            .contains_key(&qn("gamma"))
    );
    assert_eq!(pos(s, &qn("alpha")), a);
    assert_eq!(pos(s, &qn("beta")), b);
    assert!(
        !s.canvas_requests
            .contains(&schemahouse::app::CanvasRequest::Fit),
        "a re-parse keeps the viewport"
    );
    h.run_steps(3);
    assert_eq!(
        h.state().canvas.view_rect(),
        view,
        "the viewport is unchanged"
    );
    assert_eq!(
        std::fs::read_to_string(&dbml).unwrap(),
        v2(),
        "never written"
    );
}

#[test]
fn the_file_watcher_triggers_the_re_parse() {
    let e = env();
    let dbml = e.file("watched.dbml", V1);
    let mut s = e.state();
    s.services.watch = true;
    s.services.watch_config = WatchConfig {
        quiet: Duration::from_millis(200),
    };
    open_doc(&mut s, &dbml, Dialect::PostgreSql);
    assert!(ws(&s).dbml.watcher.is_some(), "the .dbml is watched");
    // Let the watcher settle before changing the file.
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(&dbml, v2()).unwrap();
    assert!(
        s.run_until(Duration::from_secs(30), |s| tables(s)
            .contains(&qn("gamma"))),
        "the change on disk was picked up"
    );
    // Closing the document stops watching.
    s.dispatch(UiAction::CloseProject);
    assert!(s.workspace.is_none());
}

#[test]
fn a_canvas_move_just_before_an_external_change_is_kept() {
    let e = env();
    let dbml = e.file("race.dbml", V1);
    let mut s = e.state();
    open_doc(&mut s, &dbml, Dialect::PostgreSql);
    std::fs::write(&dbml, v2()).unwrap();
    // The parse job starts from the current layout...
    file_changed(&mut s, &dbml);
    assert!(ws(&s).dbml.job.is_some());
    // ...and the developer moves a table before its result arrives.
    s.apply_command(DocCommand::MoveTables {
        moves: vec![(qn("alpha"), 4321, 1234)],
    });
    assert!(s.run_until(WAIT, |s| tables(s).contains(&qn("gamma"))));
    wait_idle(&mut s);
    assert_eq!(pos(&s, &qn("alpha")), (4321, 1234), "the move survived");
    assert!(
        ws(&s)
            .doc
            .as_ref()
            .unwrap()
            .tables
            .contains_key(&qn("gamma"))
    );
    let Source::Scratch(session) = &ws(&s).source else {
        panic!("a DBML document");
    };
    assert_eq!(session.doc.tables[&qn("alpha")].x, 4321);
    let saved = sh_model::load_diagram(&session.path).unwrap();
    assert_eq!(saved.tables[&qn("alpha")].x, 4321, "saved with the move");
}

#[test]
fn a_deleted_file_keeps_the_diagram_and_says_it_is_missing() {
    let e = env();
    let dbml = e.file("gone.dbml", V1);
    let mut s = e.state();
    open_doc(&mut s, &dbml, Dialect::PostgreSql);
    let before = tables(&s);
    std::fs::remove_file(&dbml).unwrap();
    file_changed(&mut s, &dbml);
    wait_idle(&mut s);
    assert_eq!(tables(&s), before, "the last diagram stays");
    let notice = ws(&s).notice.clone().unwrap_or_default();
    assert!(notice.contains("gone.dbml was not found"), "{notice}");
    let messages = schemahouse::app::message_bar::messages(&s);
    assert!(
        messages
            .iter()
            .any(|m| matches!(m, schemahouse::app::message_bar::Message::Notice(n) if n.contains("not found"))),
        "{messages:?}"
    );
    // Restoring it clears the message.
    std::fs::write(&dbml, V1).unwrap();
    file_changed(&mut s, &dbml);
    wait_idle(&mut s);
    assert_eq!(ws(&s).notice, None);
}

#[test]
fn unsupported_blocks_warn_and_still_render() {
    let e = env();
    let dbml = e.fixture("unsupported_blocks.dbml");
    let mut s = e.state();
    open_doc(&mut s, &dbml, Dialect::PostgreSql);
    let w = ws(&s);
    assert!(
        w.warnings
            .iter()
            .any(|m| m.starts_with("line 16:") && m.contains("Records")),
        "{:?}",
        w.warnings
    );
    assert!(
        w.schema
            .as_ref()
            .unwrap()
            .tables
            .contains_key(&qn("categories"))
    );
    assert!(
        w.doc
            .as_ref()
            .unwrap()
            .tables
            .contains_key(&qn("categories"))
    );
    let messages = schemahouse::app::message_bar::messages(&s);
    assert!(
        messages
            .iter()
            .any(|m| matches!(m, schemahouse::app::message_bar::Message::Warnings(_))),
        "{messages:?}"
    );
}

#[test]
fn reopening_from_the_recent_list_loads_the_dbml_document() {
    let e = env();
    let dbml = e.file("again.dbml", V1);
    let mut s = e.state();
    open_doc(&mut s, &dbml, Dialect::PostgreSql);
    s.apply_command(DocCommand::MoveTables {
        moves: vec![(qn("beta"), 777, 333)],
    });
    s.dispatch(UiAction::CloseProject);
    assert!(s.workspace.is_none());
    let toml = e.tmp.path().join("again.schemahouse.toml");
    assert_eq!(s.prefs.recent_projects.first(), Some(&toml));

    // The welcome screen labels it DBML.
    let info =
        schemahouse::app::flow::probe_recent(&toml, &s.services.open_options).expect("probed");
    assert_eq!(info.adapter, "DBML");
    assert_eq!(info.dialect, Some(Dialect::PostgreSql));

    // The file changed while the document was closed.
    std::fs::write(&dbml, v2()).unwrap();
    s.dispatch(UiAction::OpenPath(toml));
    wait_parsed(&mut s);
    assert!(ws(&s).source.is_dbml());
    assert!(tables(&s).contains(&qn("gamma")), "the .dbml is read again");
    assert_eq!(pos(&s, &qn("beta")), (777, 333), "the layout was kept");
    assert!(
        s.canvas_requests
            .contains(&schemahouse::app::CanvasRequest::Fit)
    );
}

#[test]
fn a_taken_document_name_is_refused() {
    let e = env();
    let dbml = e.file("shop.dbml", V1);
    // A pasted-SQL document already has the name.
    sh_project::ScratchSession::create(
        e.tmp.path(),
        "shop",
        "CREATE TABLE x (id int);",
        Dialect::PostgreSql,
    )
    .unwrap();
    let mut s = e.state();
    script_pick(&mut s, &dbml);
    s.dispatch(UiAction::OpenDbmlDialog);
    assert!(s.workspace.is_none());
    match &s.dialog {
        Some(Dialog::Message { body, .. }) => {
            assert!(body.contains("does not belong to this DBML file"), "{body}")
        }
        other => panic!(
            "expected a message, got {:?}",
            other.as_ref().map(Dialog::kind)
        ),
    }
}

#[test]
fn opening_a_project_without_a_mirror_writes_schemahouse_dbml() {
    let e = env();
    let root = e.tmp.path().join("proj");
    support::copy_dir(&support::fixture_src("dbmate-postgres"), &root);
    std::fs::create_dir_all(root.join(".git")).unwrap();
    support::first_build_parse_only(&e.rt, e.tmp.path(), &root);
    let mirror = root.join("db/migrations/schemahouse.dbml");
    let expected = std::fs::read_to_string(&mirror).unwrap();
    std::fs::remove_file(&mirror).unwrap();

    let mut s = e.state();
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(
        s.run_until(WAIT, |_| mirror.is_file()),
        "the mirror was written on open"
    );
    assert_eq!(std::fs::read_to_string(&mirror).unwrap(), expected);
    assert!(e.recorder.recorded().is_empty(), "nothing was built");
}
