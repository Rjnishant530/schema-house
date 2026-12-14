//! Schema history U5 (R1-R5, R7, R10, R19; AE3, AE4, AE6, AE9; KTD5-KTD8,
//! KTD10, KTD12-KTD15): the workspace enters, steps through and leaves a
//! read-only history session without touching any file, undo history or
//! live state, and stays consistent when provenance, the layout file or the
//! build state changes underneath. U8 (R15-R17, AE8, AE9, F1): commit
//! context from the shared git reader.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::accesskit::Toggled;
use eframe::egui::{Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use schemahouse::app::actions::UiAction;
use schemahouse::app::ai_panel::{AiEnv, AiTask};
use schemahouse::app::command_registry::{CommandId, command};
use schemahouse::app::dialogs::Dialog;
use schemahouse::app::history::{self, HistorySession};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{
    BuildRunner, FakeGit, GitProbe, RealBuildRunner, RealGit, RecordingBuildRunner, Services,
};
use schemahouse::app::state::{
    AppState, CanvasRequest, ProvenanceData, ProvenanceStatus, SidebarTab, Source, Workspace,
};
use schemahouse::app::{AppEvent, SchemaHouseApp};
use schemahouse::app::{inspector, sidebar};
use schemahouse::canvas::{
    ColumnChangeMark, DocCommand, TableChangeMark, column_mark_label, table_mark_label,
};
use sh_engine::EngineStatus;
use sh_model::{Area, Column, DiagramDoc, Dialect, QualifiedName, SchemaModel, Table};
use sh_project::{
    AddedCommit, AddedLog, GitHead, GitReadError, GitStatus, Oid, OpenOptions, RepoStatus,
    ScratchSession,
};

const WAIT: Duration = Duration::from_secs(60);

fn q(name: &str) -> QualifiedName {
    QualifiedName::unqualified(name)
}

fn ws(s: &AppState) -> &Workspace {
    s.workspace.as_ref().expect("a workspace is open")
}

fn session(s: &AppState) -> &HistorySession {
    ws(s).schema_history.as_deref().expect("history is open")
}

fn in_history(s: &AppState) -> bool {
    s.workspace.as_ref().is_some_and(Workspace::in_history)
}

fn ready(s: &AppState) -> Option<Arc<ProvenanceData>> {
    match &s.workspace.as_ref()?.provenance {
        ProvenanceStatus::Ready(d) => Some(d.clone()),
        _ => None,
    }
}

fn wait_ready(s: &mut AppState) -> Arc<ProvenanceData> {
    assert!(
        s.run_until(WAIT, |s| s.workspace.as_ref().is_some_and(|w| !matches!(
            w.provenance,
            ProvenanceStatus::Loading | ProvenanceStatus::Idle
        ))),
        "provenance settled"
    );
    ready(s).unwrap_or_else(|| panic!("provenance: {:?}", ws(s).provenance))
}

fn services_with(
    rt: &tokio::runtime::Runtime,
    home: &Path,
    builds: Arc<dyn BuildRunner>,
) -> Services {
    let mut s = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "no Docker in this test".into(),
        },
        builds,
    );
    s.open_options = OpenOptions {
        home: Some(home.to_path_buf()),
    };
    s
}

fn file_bytes(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    support::SCHEMAHOUSE_FILES
        .iter()
        .map(|f| (f.to_string(), std::fs::read(dir.join(f)).ok()))
        .collect()
}

// ------------------------------------------------------------ projects

/// `fixtures/dbmate-postgres` built parse-only (no Docker), then opened in
/// a fresh state whose builds are only recorded. Returns the state, the
/// recorder and the folder holding SchemaHouse's files.
struct Postgres {
    _rt: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
    s: AppState,
    builds: Arc<RecordingBuildRunner>,
    dir: PathBuf,
}

fn open_postgres() -> Postgres {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = support::fixture("dbmate-postgres");
    support::first_build_parse_only(&rt, tmp.path(), &root);
    let builds = Arc::new(RecordingBuildRunner::default());
    let mut s = AppState::new(
        services_with(&rt, tmp.path(), builds.clone()),
        Prefs::default(),
    );
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |s| {
        s.busy.is_none() && s.workspace.as_ref().is_some_and(|w| w.schema.is_some())
    }));
    s.dialog = None;
    wait_ready(&mut s);
    let dir = root.join("db/migrations");
    Postgres {
        _rt: rt,
        _tmp: tmp,
        s,
        builds,
        dir,
    }
}

/// A dbmate SQLite project (built in-process, executed) whose migrations
/// are `units` (`(file stem, up SQL)`), opened and built.
struct Sqlite {
    _rt: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
    s: AppState,
}

fn write_unit(migrations: &Path, stem: &str, sql: &str) {
    std::fs::write(
        migrations.join(format!("{stem}.sql")),
        format!("-- migrate:up\n{sql}\n-- migrate:down\n"),
    )
    .unwrap();
}

fn sqlite_project(units: &[(String, String)], git: bool) -> Sqlite {
    sqlite_project_with(
        units,
        |root| {
            if git {
                std::fs::create_dir_all(root.join(".git")).unwrap();
            }
        },
        Arc::new(FakeGit::missing()),
    )
}

/// [`sqlite_project`] with `setup(root)` run after the migrations are
/// written (a fake or real repository) and `git` as the git service.
fn sqlite_project_with(
    units: &[(String, String)],
    setup: impl FnOnce(&Path),
    git: Arc<dyn GitProbe>,
) -> Sqlite {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(root.join("db/migrations")).unwrap();
    std::fs::write(root.join(".env"), "DATABASE_URL=sqlite:db/app.sqlite3\n").unwrap();
    let migrations = root.join("db/migrations");
    for (stem, sql) in units {
        write_unit(&migrations, stem, sql);
    }
    setup(&root);
    let mut services = services_with(
        &rt,
        tmp.path(),
        Arc::new(RealBuildRunner {
            session_id: uuid::Uuid::nil(),
        }),
    );
    services.git = git;
    let mut s = AppState::new(services, Prefs::default());
    s.dispatch(UiAction::OpenPath(migrations.clone()));
    assert!(s.run_until(WAIT, |s| s.busy.is_none()
        && (s.dialog.is_some()
            || s.workspace.as_ref().is_some_and(|w| w.snapshot.is_some()))));
    if let Some(Dialog::Dialect { .. }) = &s.dialog {
        s.dispatch(UiAction::SetDialect(Dialect::Sqlite));
        assert!(s.run_until(WAIT, |s| s.busy.is_none()
            && (s.dialog.is_some()
                || s.workspace.as_ref().is_some_and(|w| w.snapshot.is_some()))));
    }
    if s.dialog.as_ref().is_some_and(|d| d.kind() == "trust") {
        s.dispatch(UiAction::TrustFolder);
    }
    assert!(
        s.run_until(WAIT, |s| s.workspace.as_ref().is_some_and(|w| {
            w.snapshot.is_some() && !w.build.is_busy() && !w.applying
        })),
        "built: dialog = {:?}",
        s.dialog.as_ref().map(|d| d.kind())
    );
    s.dialog = None;
    wait_ready(&mut s);
    Sqlite {
        _rt: rt,
        _tmp: tmp,
        s,
    }
}

fn stem(i: usize, name: &str) -> String {
    format!("2024010109{i:04}_{name}")
}

/// AE3's timeline: `legacy_sessions` created in unit 2 (index 1) and
/// dropped in unit 20 (index 19); `orders_v1` created in unit 3 (index 2)
/// and renamed to `orders` in unit 9 (index 8). Fillers in between.
fn ae3_units() -> Vec<(String, String)> {
    (1..=20)
        .map(|i| {
            let sql = match i {
                1 => "CREATE TABLE accounts (id INTEGER PRIMARY KEY);".to_string(),
                2 => "CREATE TABLE legacy_sessions (id INTEGER PRIMARY KEY);".to_string(),
                3 => "CREATE TABLE orders_v1 (id INTEGER PRIMARY KEY, account_id INTEGER REFERENCES accounts (id));".to_string(),
                9 => "ALTER TABLE orders_v1 RENAME TO orders;".to_string(),
                20 => "DROP TABLE legacy_sessions;".to_string(),
                n => format!("CREATE TABLE filler_{n} (id INTEGER PRIMARY KEY);"),
            };
            (stem(i, &format!("unit_{i}")), sql)
        })
        .collect()
}

fn enter(s: &mut AppState, unit: usize) {
    s.dispatch(UiAction::OpenHistory(unit));
    assert!(in_history(s), "history opened at {unit}");
    assert_eq!(session(s).step(), unit);
}

// ------------------------------------------------------------ AE4, R4, R5

/// AE4 (R4, R5, KTD14): a whole history session writes nothing and adds no
/// undo step; a build request whose trust gate is declined leaves history
/// open; the build that starts closes history first.
#[test]
fn ae4_history_writes_nothing_and_a_started_build_closes_it_first() {
    let mut p = open_postgres();
    let s = &mut p.s;
    let before = file_bytes(&p.dir);
    assert!(before.values().all(Option::is_some));
    let (schema, doc, generation, undo) = {
        let w = ws(s);
        (
            w.schema.clone(),
            w.doc.clone(),
            w.generation,
            w.history.undo_len(),
        )
    };
    enter(s, 4);
    s.dispatch(UiAction::PreviousMigration);
    assert_eq!(session(s).step(), 3);
    s.dispatch(UiAction::NextMigration);
    s.dispatch(UiAction::NextMigration);
    assert_eq!(session(s).step(), 5);
    s.tick(Instant::now() + Duration::from_secs(5));
    {
        let w = ws(s);
        assert_eq!(w.schema, schema, "live schema untouched");
        assert_eq!(w.doc, doc, "live layout untouched");
        assert_eq!(w.generation, generation, "no live generation bump");
        assert_eq!(w.history.undo_len(), undo, "no undo step");
    }

    // A new migration file appears and the bar offers it (the folder is
    // trusted for the run).
    let key = ws(s).project().unwrap().project.key().clone();
    s.prefs.trust.trust_folder(&key);
    write_unit_pg(&p.dir);
    s.inspect(false);
    assert!(s.run_until(WAIT, |s| ws(s).new_migrations_bar().is_some()));
    assert!(in_history(s), "a new file does not close history");
    assert_eq!(file_bytes(&p.dir), before);

    // Run: when the trust gate asks first, declining it leaves history open.
    s.prefs.trust.revoke_folder(&key);
    s.dispatch(UiAction::RunNewMigrations);
    assert!(matches!(s.dialog, Some(Dialog::Trust { .. })), "trust gate");
    s.dispatch(UiAction::DeclineTrust);
    assert!(in_history(s), "a declined gate leaves history open");
    assert!(p.builds.recorded().is_empty());
    assert_eq!(file_bytes(&p.dir), before);

    // Trusting starts the build, which closes history first.
    s.dispatch(UiAction::RunNewMigrations);
    assert_eq!(file_bytes(&p.dir), before, "byte-identical until the build");
    s.dispatch(UiAction::TrustFolder);
    assert_eq!(p.builds.recorded().len(), 1, "the build started");
    assert!(!in_history(s), "history closed before the build started");
    assert_eq!(ws(s).history.undo_len(), undo);
}

fn write_unit_pg(dir: &Path) {
    std::fs::write(
        dir.join("20240105090700_add_coupons.sql"),
        "-- migrate:up\nCREATE TABLE coupons (id bigint PRIMARY KEY);\n-- migrate:down\nDROP TABLE coupons;\n",
    )
    .unwrap();
}

/// R4 (KTD5): in history the workspace is read-only and every layout,
/// annotation, save, export and AI command is unavailable with a reason.
#[test]
fn history_is_read_only_and_edit_commands_say_why() {
    let mut p = open_postgres();
    let s = &mut p.s;
    let users = QualifiedName::new("public", "users");
    // An earlier live edit makes Undo meaningful.
    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(users.clone(), 4000, 4000)],
    }));
    let doc = ws(s).doc.clone();
    enter(s, 6);
    assert!(ws(s).read_only());
    for id in [
        CommandId::Undo,
        CommandId::Redo,
        CommandId::Save,
        CommandId::ArrangeAll,
        CommandId::ArrangeSchema,
        CommandId::AddNote,
        CommandId::Export,
        CommandId::AiArrange,
        CommandId::AiConvert,
    ] {
        assert_eq!(
            command(id).disabled_reason(s).as_deref(),
            Some(history::READ_ONLY),
            "{id:?}"
        );
    }
    // The actions themselves do nothing.
    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(users, 0, 0)],
    }));
    s.dispatch(UiAction::Undo);
    s.dispatch(UiAction::OpenExport);
    assert!(!s.export.open, "export stays closed (A7)");
    s.dispatch(UiAction::Arrange(sh_layout::LayoutScope::All));
    assert!(s.arrange.is_none());
    assert_eq!(ws(s).doc, doc);
    s.dispatch(UiAction::ExitHistory);
    assert!(!ws(s).read_only());
    assert!(command(CommandId::Undo).disabled_reason(s).is_none());
}

/// KTD15: a pending autosave of an earlier live edit waits for the end of
/// history and lands after it; history can't open while a save is in
/// flight.
#[test]
fn autosave_waits_for_the_end_of_history() {
    let mut p = open_postgres();
    let s = &mut p.s;
    let before = file_bytes(&p.dir);
    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(QualifiedName::new("public", "users"), 4321, 1234)],
    }));
    enter(s, 3);
    s.tick(Instant::now() + Duration::from_secs(10));
    s.run_until(Duration::from_millis(300), |_| false);
    assert_eq!(file_bytes(&p.dir), before, "nothing written in history");
    assert!(ws(s).autosave.is_dirty(), "the edit is still pending");
    s.dispatch(UiAction::ExitHistory);
    s.tick(Instant::now() + Duration::from_secs(10));
    // The save is in flight: history can't open now.
    assert!(ws(s).autosave.in_flight());
    assert_eq!(s.history_entry_reason(), Some(history::SAVING_LAYOUT));
    s.dispatch(UiAction::OpenHistory(2));
    assert!(!in_history(s));
    assert!(s.run_until(WAIT, |s| !ws(s).autosave.is_dirty()));
    let after = file_bytes(&p.dir);
    assert_ne!(after["schemahouse.toml"], before["schemahouse.toml"]);
}

/// KTD14: no entry point opens history while a build runs.
#[test]
fn history_does_not_open_while_a_build_runs() {
    let mut p = open_postgres();
    let s = &mut p.s;
    let key = ws(s).project().unwrap().project.key().clone();
    s.prefs.trust.trust_folder(&key);
    s.dispatch(UiAction::Rebuild);
    assert!(ws(s).build.is_busy());
    assert_eq!(s.history_entry_reason(), Some(history::BUILD_RUNNING));
    for a in [UiAction::OpenHistory(2), UiAction::OpenHistoryAtEnd] {
        s.dispatch(a);
        assert!(!in_history(s));
    }
}

/// A5: a watcher-triggered "Always run" build is held while history is
/// open (the bar offers it) and runs when history ends.
#[test]
fn an_always_run_build_waits_for_the_end_of_history() {
    let mut p = open_postgres();
    let s = &mut p.s;
    let key = ws(s).project().unwrap().project.key().clone();
    s.prefs.trust.trust_folder(&key);
    s.prefs.trust.set_auto_run(&key, true).unwrap();
    enter(s, 2);
    write_unit_pg(&p.dir);
    s.inspect(false);
    assert!(s.run_until(WAIT, |s| ws(s).new_migrations_bar().is_some()));
    assert!(in_history(s));
    assert!(p.builds.recorded().is_empty(), "held");
    s.dispatch(UiAction::ExitHistory);
    assert!(s.run_until(WAIT, |_| !p.builds.recorded().is_empty()));
}

// ------------------------------------------------------------ AE9, R2

/// AE9 (R2): pasted SQL offers no history.
#[test]
fn pasted_sql_has_no_history() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut s = AppState::new(
        services_with(&rt, tmp.path(), Arc::new(RecordingBuildRunner::default())),
        Prefs::default(),
    );
    let mut schema = SchemaModel::default();
    let mut t = Table::new(q("t"));
    t.columns.push(Column::new("id", "int"));
    schema.tables.insert(q("t"), t);
    let session = ScratchSession {
        path: tmp.path().join("p.schemahouse.toml"),
        doc: DiagramDoc::new("pasted-sql", Some(Dialect::Sqlite)),
    };
    let mut w = Workspace::new(Source::Scratch(Box::new(session)));
    w.set_schema(schema);
    w.doc = Some(DiagramDoc::new("pasted-sql", Some(Dialect::Sqlite)));
    s.workspace = Some(w);
    assert!(matches!(ws(&s).provenance, ProvenanceStatus::NotApplicable));
    assert_eq!(s.history_entry_reason(), Some(history::NO_HISTORY_PASTED));
    s.dispatch(UiAction::OpenHistoryAtEnd);
    s.dispatch(UiAction::OpenHistory(0));
    assert!(!in_history(&s));
    let reason = |s: &AppState, id| command(id).disabled_reason(s);
    assert_eq!(
        reason(&s, CommandId::OpenHistory).as_deref(),
        Some(history::NO_HISTORY_PASTED)
    );
    assert_eq!(
        reason(&s, CommandId::PreviousMigration).as_deref(),
        Some(history::HISTORY_FIRST)
    );
    // The Migrations tab says why (the refusals' toasts say it too).
    s.toasts.clear();
    let mut h = app(s);
    h.get_by_label("Migrations").click();
    h.run();
    h.get_by_label(history::NO_HISTORY_PASTED);
}

/// AE9: a migrations folder outside any git repository still has history.
#[test]
fn a_folder_without_git_has_history() {
    let mut p = sqlite_project(&ae3_units()[..3], false);
    let s = &mut p.s;
    s.dispatch(UiAction::OpenHistoryAtEnd);
    assert!(in_history(s));
    assert_eq!(session(s).step(), 2);
}

// ------------------------------------------------------------ AE3, R10, KTD8

/// AE3 (R10, KTD6, KTD8): a renamed table is drawn at its live position,
/// colour and area under its step name; a dropped table gets a stable
/// position that is never saved; the selection follows identity in and is
/// restored on exit.
#[test]
fn ae3_step_layout_follows_identity_and_selection_maps_both_ways() {
    let mut p = sqlite_project(&ae3_units(), true);
    let s = &mut p.s;
    let orders = q("orders");
    let orders_v1 = q("orders_v1");
    let legacy = q("legacy_sessions");
    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(orders.clone(), 3000, 2000)],
    }));
    s.dispatch(UiAction::Doc(DocCommand::SetColor {
        tables: vec![orders.clone()],
        color: Some("#aa3300".into()),
    }));
    s.dispatch(UiAction::Doc(DocCommand::CreateArea {
        id: "sales".into(),
        area: Area {
            x: 2900,
            y: 1900,
            w: 800,
            h: 600,
            label: "Sales".into(),
            color: None,
        },
        members: vec![orders.clone()],
    }));
    s.dispatch(UiAction::SelectTable(orders.clone()));
    s.canvas_selection = BTreeSet::from([orders.clone()]);
    s.canvas_requests.clear();
    let live = ws(s).doc.clone().unwrap();
    assert!(!live.tables.contains_key(&legacy));

    enter(s, 4);
    let view = session(s).view();
    let layout = &view.doc.tables[&orders_v1];
    let live_orders = &live.tables[&orders];
    assert_eq!((layout.x, layout.y), (live_orders.x, live_orders.y));
    assert_eq!(layout.color, live_orders.color);
    assert_eq!(layout.area.as_deref(), Some("sales"));
    assert!(view.doc.areas.contains_key("sales"));
    assert!(!view.doc.tables.contains_key(&orders));
    let placed = view.doc.tables[&legacy].clone();
    assert!(view.schema.tables.contains_key(&legacy));
    assert_ne!(view.generation, ws(s).generation);
    // Selection followed identity into the step.
    assert_eq!(s.sidebar.selected.as_ref(), Some(&orders_v1));
    assert!(
        s.canvas_requests
            .contains(&CanvasRequest::SelectMany(vec![orders_v1.clone()]))
    );
    // The same step built again places the dropped table the same way.
    s.dispatch(UiAction::NextMigration);
    s.dispatch(UiAction::PreviousMigration);
    assert_eq!(session(s).view().doc.tables[&legacy], placed);
    // Stepping keeps following identity: at step 9 `orders_v1` is `orders`.
    s.dispatch(UiAction::OpenHistory(8));
    assert_eq!(s.sidebar.selected.as_ref(), Some(&orders));
    s.dispatch(UiAction::OpenHistory(4));
    assert_eq!(s.sidebar.selected.as_ref(), Some(&orders_v1));
    // A selection made inside history is not kept: exit restores the one
    // saved on entry.
    s.dispatch(UiAction::SelectTable(legacy.clone()));
    s.canvas_requests.clear();
    s.dispatch(UiAction::ExitHistory);
    assert_eq!(s.sidebar.selected.as_ref(), Some(&orders));
    assert!(
        s.canvas_requests
            .contains(&CanvasRequest::SelectMany(vec![orders.clone()]))
    );
    assert_eq!(
        ws(s).doc.as_ref(),
        Some(&live),
        "the live layout never changed"
    );
    assert!(!ws(s).doc.as_ref().unwrap().tables.contains_key(&legacy));
}

/// KTD13: an external change to `schemahouse.toml` while in history
/// rebuilds the step view from the new live layout.
#[test]
fn an_external_layout_change_rebuilds_the_step_view() {
    let mut p = sqlite_project(&ae3_units()[..9], true);
    let s = &mut p.s;
    enter(s, 4);
    let generation = session(s).view().generation;
    let mut external = ws(s).doc.clone().unwrap();
    external
        .tables
        .get_mut(&q("orders"))
        .expect("orders laid out")
        .x = 7777;
    let project = ws(s).project().unwrap().project.clone();
    project.save_diagram(&external).unwrap();
    s.dispatch(UiAction::ReloadDiagram);
    s.tick(Instant::now());
    assert!(in_history(s));
    let view = session(s).view();
    assert_ne!(view.generation, generation, "a fresh step generation");
    assert_eq!(view.doc.tables[&q("orders_v1")].x, 7777);
}

/// KTD7: exit restores the canvas view saved on entry, and drops a saved
/// selection whose table no longer exists live.
#[test]
fn exit_restores_the_view_and_drops_a_selection_gone_live() {
    let Sqlite { _rt, _tmp, s } = sqlite_project(&ae3_units()[..9], true);
    let mut h = support::app_harness(
        SchemaHouseApp::with_state(s),
        eframe::egui::vec2(1280.0, 800.0),
    );
    h.run();
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(q("orders")));
    h.run();
    h.state_mut().canvas.zoom_to(0.5);
    h.run();
    let view = h.state().canvas.view_rect();
    h.state_mut().state.dispatch(UiAction::OpenHistory(4));
    h.run();
    assert!(in_history(&h.state().state));
    assert_eq!(session(&h.state().state).saved_view(), Some(view));
    h.state_mut().canvas.zoom_to(2.0);
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(q("accounts")));
    h.run();
    // An external reload took `orders` away from the live schema.
    {
        let w = h.state_mut().state.workspace.as_mut().unwrap();
        let mut schema = w.schema.clone().unwrap();
        schema.tables.remove(&q("orders"));
        w.set_schema(schema);
        w.bump();
    }
    h.state_mut().state.dispatch(UiAction::ExitHistory);
    h.run();
    assert!(!in_history(&h.state().state));
    assert_eq!(h.state().canvas.view_rect(), view, "view restored");
    assert_eq!(h.state().state.sidebar.selected, None, "gone live: dropped");
    assert!(h.state().canvas.selection().is_empty());
}

/// Closing the workspace in history drops the session, and the canvas
/// reset wins over any view restore.
#[test]
fn closing_in_history_drops_the_session() {
    let mut p = sqlite_project(&ae3_units()[..5], true);
    let s = &mut p.s;
    enter(s, 2);
    s.canvas_requests.clear();
    s.dispatch(UiAction::CloseProject);
    assert!(s.workspace.is_none());
    let reset = s
        .canvas_requests
        .iter()
        .rposition(|r| *r == CanvasRequest::Reset)
        .expect("reset requested");
    assert!(
        s.canvas_requests[reset..]
            .iter()
            .all(|r| !matches!(r, CanvasRequest::RestoreView(_))),
        "{:?}",
        s.canvas_requests
    );
}

// ------------------------------------------------------------ KTD12, KTD13

/// KTD13: a new Ready result that still replays the current unit keeps
/// history there; one without it closes history naming the file; Failed
/// closes it too.
#[test]
fn a_new_provenance_result_re_anchors_or_closes_history() {
    let mut p = sqlite_project(&ae3_units()[..6], true);
    let s = &mut p.s;
    enter(s, 3);
    let unit = session(s).unit_id().to_string();
    let file = session(s).data().files[3].file_name.clone();
    s.refresh_provenance();
    assert!(in_history(s), "loading keeps history");
    let fresh = wait_ready(s);
    assert!(
        Arc::ptr_eq(session(s).data(), &fresh),
        "moved to the new result"
    );
    assert_eq!(session(s).unit_id(), unit);
    assert_eq!(session(s).step(), 3);

    // A result without that unit closes history with a toast.
    let other = ProvenanceData::compute([("x.sql", "CREATE TABLE x (id int);")], Dialect::Sqlite);
    let w = ws(s);
    let (workspace, job) = (w.id, w.provenance_job);
    s.handle_event(AppEvent::Provenance {
        workspace,
        job,
        result: Ok(Some(Arc::new(other))),
    });
    assert!(!in_history(s));
    assert!(
        s.toasts.iter().any(|t| t.text == history::unit_gone(&file)),
        "{:?}",
        s.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );

    // Failed closes it as well.
    s.refresh_provenance();
    wait_ready(s);
    enter(s, 1);
    let w = ws(s);
    let (workspace, job) = (w.id, w.provenance_job);
    s.handle_event(AppEvent::Provenance {
        workspace,
        job,
        result: Err("unreadable".into()),
    });
    assert!(!in_history(s));
    assert!(s.toasts.iter().any(|t| t.text == history::HISTORY_FAILED));
}

/// KTD12: steps are keyed by `MigrationUnit::id`, not file name: in a
/// Prisma project every unit is `migration.sql`, and a new result where
/// the current unit moved keeps history on that unit.
#[test]
fn re_anchoring_uses_the_unit_id_not_the_file_name() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = support::fixture("prisma-postgres");
    let migrations = root.join("prisma/migrations");
    support::first_build_parse_only_at(&rt, tmp.path(), &migrations);
    let mut s = AppState::new(
        services_with(&rt, tmp.path(), Arc::new(RecordingBuildRunner::default())),
        Prefs::default(),
    );
    s.dispatch(UiAction::OpenPath(migrations.clone()));
    assert!(s.run_until(WAIT, |s| {
        s.busy.is_none() && s.workspace.as_ref().is_some_and(|w| w.schema.is_some())
    }));
    s.dialog = None;
    let data = wait_ready(&mut s);
    assert!(data.provenance.units.len() >= 3);
    assert!(data.files.iter().all(|f| f.file_name == "migration.sql"));
    enter(&mut s, 2);
    let unit = session(&s).unit_id().to_string();
    assert!(unit.contains("20261209065430_tags"), "{unit}");
    assert!(session(&s).source_path().ends_with("migration.sql"));
    // The first unit goes away: the current one is now at index 1.
    std::fs::remove_dir_all(migrations.join("20261209065300_init")).unwrap();
    s.refresh_provenance();
    wait_ready(&mut s);
    assert!(in_history(&s));
    assert_eq!(session(&s).unit_id(), unit);
    assert_eq!(session(&s).step(), 1);
}

// ------------------------------------------------------------ AE6, R19

/// AE6 (R19, KTD10): against an executed build, the last step is compared
/// by table and column names; a parse-only diagram has nothing to compare
/// (A10).
#[test]
fn ae6_divergence_lists_tables_the_replay_misses() {
    let mut p = sqlite_project(&ae3_units()[..4], true);
    let s = &mut p.s;
    assert!(!ws(s).not_executed, "SQLite builds execute");
    {
        let w = s.workspace.as_mut().unwrap();
        let mut schema = w.schema.clone().unwrap();
        let mut t = Table::new(q("job_queue"));
        t.columns.push(Column::new("id", "INTEGER"));
        schema.tables.insert(q("job_queue"), t);
        w.set_schema(schema);
        w.bump();
    }
    s.dispatch(UiAction::OpenHistoryAtEnd);
    let d = session(s).divergence().expect("compared");
    assert_eq!(d.tables, vec![q("job_queue")]);
    s.dispatch(UiAction::ExitHistory);

    let mut pg = open_postgres();
    assert!(ws(&pg.s).not_executed);
    pg.s.dispatch(UiAction::OpenHistoryAtEnd);
    assert!(session(&pg.s).divergence().is_none());
}

/// With no difference the divergence is empty.
#[test]
fn an_executed_build_that_matches_the_replay_has_no_differences() {
    let mut p = sqlite_project(&ae3_units()[..9], true);
    let s = &mut p.s;
    s.dispatch(UiAction::OpenHistoryAtEnd);
    assert_eq!(session(s).divergence().map(|d| d.tables.len()), Some(0));
}

// ------------------------------------------------------------ build text

/// Provenance replays exactly what the build applies: Flyway's preamble
/// (schemas and `search_path`) and rendered placeholders. History at the
/// last step equals the built schema, table for table and column for
/// column.
#[test]
fn history_at_the_last_step_equals_the_flyway_build() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = support::fixture("flyway-schemas-postgres");
    let sql = root.join("sql");
    support::first_build_parse_only_at(&rt, tmp.path(), &sql);
    let mut s = AppState::new(
        services_with(&rt, tmp.path(), Arc::new(RecordingBuildRunner::default())),
        Prefs::default(),
    );
    s.dispatch(UiAction::OpenPath(sql));
    assert!(s.run_until(WAIT, |s| {
        s.busy.is_none() && s.workspace.as_ref().is_some_and(|w| w.schema.is_some())
    }));
    s.dialog = None;
    wait_ready(&mut s);
    s.dispatch(UiAction::OpenHistoryAtEnd);
    let columns = |schema: &SchemaModel| -> BTreeMap<QualifiedName, Vec<String>> {
        schema
            .tables
            .iter()
            .map(|(name, t)| {
                (
                    name.clone(),
                    t.columns.iter().map(|c| c.name.clone()).collect(),
                )
            })
            .collect()
    };
    let built = columns(ws(&s).schema.as_ref().unwrap());
    assert!(
        built.contains_key(&QualifiedName::new("app", "users")),
        "{built:?}"
    );
    assert_eq!(columns(&session(&s).view().schema), built);
    assert_eq!(
        session(&s).divergence(),
        None,
        "parse-only: nothing compared"
    );
}

/// While history is shown, the canvas, sidebar, search and inspector read
/// the step; write paths keep reading the live diagram.
#[test]
fn displayed_diagram_is_the_step_and_live_fields_stay() {
    let mut p = sqlite_project(&ae3_units()[..9], true);
    let s = &mut p.s;
    let live_generation = ws(s).generation;
    enter(s, 4);
    let w = ws(s);
    let (schema, doc) = w.shown().expect("a diagram is shown");
    assert!(schema.tables.contains_key(&q("orders_v1")));
    assert!(!schema.tables.contains_key(&q("orders")));
    assert!(doc.tables.contains_key(&q("orders_v1")));
    assert_eq!(w.shown_generation(), session(s).view().generation);
    assert!(w.schema.as_ref().unwrap().tables.contains_key(&q("orders")));
    s.sidebar.search = "orders".into();
    let matches = s.search_matches().unwrap();
    assert_eq!(matches, BTreeSet::from([q("orders_v1")]));
    s.dispatch(UiAction::ExitHistory);
    assert_eq!(ws(s).shown_generation(), live_generation);
    assert_eq!(s.search_matches().unwrap(), BTreeSet::from([q("orders")]));
}

/// From a viewpoint, history shows the whole diagram and exit returns to
/// the viewpoint; history refuses to open over a focus or path session.
#[test]
fn history_shows_the_whole_diagram_and_returns_to_the_viewpoint() {
    let mut p = sqlite_project(&ae3_units()[..5], true);
    let s = &mut p.s;
    s.dispatch(UiAction::NewViewpointFromSelection(vec![q("accounts")]));
    s.dispatch(UiAction::SubmitViewpointName("Billing".into()));
    let id = s.shown_viewpoint().expect("viewpoint shown").to_string();
    enter(s, 2);
    assert!(s.surface_is_whole());
    s.dispatch(UiAction::OpenViewpoint(id.clone()));
    assert!(s.surface_is_whole(), "no surface change in history");
    s.dispatch(UiAction::FocusOn(q("accounts")));
    assert!(s.surface_is_whole());
    s.dispatch(UiAction::ExitHistory);
    assert_eq!(s.shown_viewpoint(), Some(id.as_str()));

    s.dispatch(UiAction::FocusOn(q("accounts")));
    assert!(!s.surface_is_whole());
    assert_eq!(s.history_entry_reason(), Some(history::CLOSE_SESSION_FIRST));
    s.dispatch(UiAction::OpenHistory(1));
    assert!(!in_history(s));
}

// ------------------------------------------------------------ U6: history UI

type App = egui_kittest::Harness<'static, SchemaHouseApp>;

fn app(s: AppState) -> App {
    let mut h = support::app_harness(
        SchemaHouseApp::with_state(s),
        eframe::egui::vec2(1280.0, 800.0),
    );
    h.run();
    h
}

fn ctrl() -> Modifiers {
    Modifiers::CTRL.plus(Modifiers::COMMAND)
}

fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

/// The tables the whole canvas draws.
fn canvas_tables(h: &App) -> BTreeSet<QualifiedName> {
    h.state()
        .canvas
        .geometry()
        .expect("the canvas drew a diagram")
        .tables
        .iter()
        .map(|t| t.name.clone())
        .collect()
}

fn reason(h: &App, id: CommandId) -> Option<String> {
    command(id).disabled_reason(&h.state().state)
}

/// AE1 (R1, R3, R7, R8): "Open at this step" on a Migrations row opens
/// history there: the bar names the step and says it was parsed, the
/// canvas draws the tables that existed then, and marks the created ones.
#[test]
fn ae1_open_at_a_step_from_the_migrations_tab() {
    let Postgres { _rt, _tmp, s, .. } = open_postgres();
    let mut h = app(s);
    h.get_by_label("Migrations").click();
    h.run();
    h.get_by_label(&sidebar::open_at_step_label("create_sales_orders"))
        .click();
    h.run();
    assert!(in_history(&h.state().state));
    assert_eq!(session(&h.state().state).step(), 3);
    h.get_by_label(&history::step_title(
        "20240105090300_create_sales_orders.sql",
        3,
        7,
    ));
    assert_eq!(
        history::step_title("20240105090300_create_sales_orders.sql", 3, 7),
        "After 20240105090300_create_sales_orders.sql · 4 of 7"
    );
    h.get_by_label(history::PARSED_NOT_EXECUTED);
    assert_eq!(
        canvas_tables(&h),
        BTreeSet::from([
            qn("public", "users"),
            qn("public", "AuditLog"),
            qn("sales", "orders"),
            qn("sales", "order_items"),
        ])
    );
    for t in [qn("sales", "orders"), qn("sales", "order_items")] {
        h.get_by_label(&table_mark_label(&t, TableChangeMark::Created));
    }
    assert!(
        h.query_by_label(&table_mark_label(
            &qn("public", "users"),
            TableChangeMark::Created
        ))
        .is_none()
    );
    // The step's row is the highlighted one.
    let row = h.get_by_label("create_sales_orders");
    assert_eq!(row.accesskit_node().toggled(), Some(Toggled::True));
}

/// F2 (R6, KTD11): Ctrl+] steps forward one migration at a time to the
/// last step and Ctrl+[ steps back; next is off at the last step and
/// previous at the first.
#[test]
fn f2_shortcuts_step_one_migration_at_a_time() {
    let Postgres { _rt, _tmp, s, .. } = open_postgres();
    let mut h = app(s);
    h.state_mut().state.dispatch(UiAction::OpenHistory(0));
    h.run();
    assert_eq!(
        reason(&h, CommandId::PreviousMigration).as_deref(),
        Some(history::FIRST_STEP)
    );
    assert!(
        h.get_by_label("Previous migration")
            .accesskit_node()
            .is_disabled()
    );
    for _ in 0..6 {
        h.key_press_modifiers(ctrl(), Key::CloseBracket);
        h.run();
    }
    assert_eq!(session(&h.state().state).step(), 6);
    h.get_by_label(&history::step_title(
        "20240105090600_index_orders_concurrently.sql",
        6,
        7,
    ));
    assert_eq!(
        reason(&h, CommandId::NextMigration).as_deref(),
        Some(history::LAST_STEP)
    );
    assert!(
        h.get_by_label("Next migration")
            .accesskit_node()
            .is_disabled()
    );
    h.key_press_modifiers(ctrl(), Key::CloseBracket);
    h.run();
    assert_eq!(session(&h.state().state).step(), 6, "nothing past the end");
    h.key_press_modifiers(ctrl(), Key::OpenBracket);
    h.run();
    assert_eq!(session(&h.state().state).step(), 5);
}

/// AE7 (R18): the step whose migration has unparsed statements is flagged;
/// every later step, and every later row of the Migrations tab, may be
/// incomplete.
#[test]
fn ae7_a_partly_unparsed_step_is_flagged_and_later_ones_may_be_incomplete() {
    let Postgres {
        _rt, _tmp, mut s, ..
    } = open_postgres();
    let mut data = (*ready(&s).unwrap()).clone();
    data.provenance.units[2].parse_failed = true;
    s.workspace.as_mut().unwrap().provenance = ProvenanceStatus::Ready(Arc::new(data));
    let mut h = app(s);
    h.state_mut().state.dispatch(UiAction::OpenHistory(1));
    h.run();
    assert!(h.query_by_label(history::PARTLY_UNPARSED).is_none());
    assert!(h.query_by_label(history::MAY_BE_INCOMPLETE).is_none());
    h.state_mut().state.dispatch(UiAction::OpenHistory(2));
    h.run();
    h.get_by_label(history::PARTLY_UNPARSED);
    assert!(h.query_by_label(history::MAY_BE_INCOMPLETE).is_none());
    h.state_mut().state.dispatch(UiAction::OpenHistory(3));
    h.run();
    assert!(h.query_by_label(history::PARTLY_UNPARSED).is_none());
    h.get_by_label(history::MAY_BE_INCOMPLETE).click();
    h.run();
    h.get_by_label(&history::unparsed_text(&[
        "20240105090200_create_audit_log.sql",
    ]));
    // The Migrations tab marks the rows after the failed one.
    for name in ["create_sales_orders", "index_orders_concurrently"] {
        h.get_by_label(&sidebar::incomplete_label(name));
    }
    for name in ["create_users", "create_audit_log"] {
        assert!(h.query_by_label(&sidebar::incomplete_label(name)).is_none());
    }
}

/// R8: a step dropping 40 tables keeps previous, next and Exit on the
/// fixed row; the names are in the scrollable detail area.
#[test]
fn a_step_dropping_40_tables_keeps_its_controls_on_the_fixed_row() {
    let names: Vec<String> = (0..40).map(|i| format!("gone_{i:02}")).collect();
    let create = std::iter::once("CREATE TABLE keep (id INTEGER PRIMARY KEY);".to_string())
        .chain(
            names
                .iter()
                .map(|n| format!("CREATE TABLE {n} (id INTEGER PRIMARY KEY);")),
        )
        .collect::<Vec<_>>()
        .join("\n");
    let drop = names
        .iter()
        .map(|n| format!("DROP TABLE {n};"))
        .collect::<Vec<_>>()
        .join("\n");
    let p = sqlite_project(
        &[(stem(1, "create"), create), (stem(2, "drop"), drop)],
        true,
    );
    let Sqlite { _rt, _tmp, s } = p;
    let mut h = app(s);
    h.state_mut().state.dispatch(UiAction::OpenHistory(1));
    h.run();
    let exit = h.get_by_label("Exit history").rect();
    let next = h.get_by_label("Next migration").rect();
    assert!((exit.center().y - next.center().y).abs() < 1.0);
    assert!(h.query_by_label("gone_39").is_none(), "collapsed at first");
    h.get_by_label(&history::dropped_label(40)).click();
    h.run();
    h.get_by_label("gone_00");
    h.get_by_label("gone_39");
    assert_eq!(h.get_by_label("Exit history").rect(), exit, "the row stays");
    h.get_by_label("Exit history").click();
    h.run();
    assert!(!in_history(&h.state().state));
    assert!(h.query_by_label(history::PARSED_NOT_EXECUTED).is_none());
    assert_eq!(canvas_tables(&h), BTreeSet::from([q("keep")]));
}

/// R8, KTD6: a table the step altered whose live layout is hidden is drawn
/// with its badge, and a collapsed altered table with an added column is
/// drawn expanded with the "+" row.
#[test]
fn hidden_and_collapsed_altered_tables_are_drawn_with_their_marks() {
    let p = sqlite_project(
        &[
            (
                stem(1, "create"),
                "CREATE TABLE a (id INTEGER PRIMARY KEY);\nCREATE TABLE b (id INTEGER PRIMARY KEY);"
                    .to_string(),
            ),
            (
                stem(2, "add"),
                "ALTER TABLE a ADD COLUMN x TEXT;\nALTER TABLE b ADD COLUMN y TEXT;".to_string(),
            ),
        ],
        true,
    );
    let Sqlite { _rt, _tmp, mut s } = p;
    s.dispatch(UiAction::Doc(DocCommand::SetTableHidden {
        tables: vec![q("a")],
        hidden: true,
    }));
    s.dispatch(UiAction::Doc(DocCommand::SetCollapsed {
        tables: vec![q("b")],
        collapsed: true,
    }));
    let mut h = app(s);
    assert_eq!(canvas_tables(&h), BTreeSet::from([q("b")]));
    h.state_mut().state.dispatch(UiAction::OpenHistory(1));
    h.run();
    assert_eq!(canvas_tables(&h), BTreeSet::from([q("a"), q("b")]));
    let geometry = h.state().canvas.geometry().unwrap();
    let b = geometry.tables.iter().find(|t| t.name == q("b")).unwrap();
    assert!(!b.collapsed && !b.rows.is_empty());
    h.get_by_label(&table_mark_label(&q("a"), TableChangeMark::Altered));
    h.get_by_label(&table_mark_label(&q("b"), TableChangeMark::Altered));
    h.get_by_label(&column_mark_label("x", ColumnChangeMark::Added));
    h.get_by_label(&column_mark_label("y", ColumnChangeMark::Added));
    assert_eq!(
        column_mark_label("y", ColumnChangeMark::Added),
        "y: added in this step"
    );
    assert!(
        h.query_by_label(&column_mark_label("id", ColumnChangeMark::Added))
            .is_none()
    );
}

/// AE2's timeline: `accounts` created in 0001, `mail` added in 0007 and
/// renamed to `email` in 0012.
fn ae2_units() -> Vec<(String, String)> {
    vec![
        (
            stem(1, "create_accounts"),
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY);".to_string(),
        ),
        (
            stem(7, "add_mail"),
            "ALTER TABLE accounts ADD COLUMN mail TEXT;".to_string(),
        ),
        (
            stem(12, "rename_mail"),
            "ALTER TABLE accounts RENAME COLUMN mail TO email;".to_string(),
        ),
    ]
}

fn file(stem: &str) -> String {
    format!("{stem}.sql")
}

/// R9: in history the inspector shows the table as it was at the step and
/// what the step changed in it, in the rebuild preview's wording.
#[test]
fn the_history_inspector_lists_what_the_step_changed() {
    let Sqlite { _rt, _tmp, s } = sqlite_project(&ae2_units(), true);
    let mut h = app(s);
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(q("accounts")));
    h.run();
    h.state_mut().state.dispatch(UiAction::OpenHistory(2));
    h.run();
    let rename = "accounts: rename column mail → email";
    assert_eq!(
        session(&h.state().state).step_change(&q("accounts")),
        history::StepChange::Altered(vec![rename.to_string()])
    );
    h.get_by_label(inspector::CHANGED_IN_STEP);
    h.get_by_label(rename);
    // One step back the change is the added column, and only that.
    h.state_mut().state.dispatch(UiAction::PreviousMigration);
    h.run();
    let add = "accounts: add column mail TEXT";
    assert_eq!(
        session(&h.state().state).step_change(&q("accounts")),
        history::StepChange::Altered(vec![add.to_string()])
    );
    h.get_by_label(add);
    assert!(h.query_by_label(rename).is_none());
    h.state_mut().state.dispatch(UiAction::PreviousMigration);
    h.run();
    assert_eq!(
        session(&h.state().state).step_change(&q("accounts")),
        history::StepChange::Created
    );
    h.get_by_label(inspector::CREATED_IN_STEP);
}

/// KTD11: the palette commands and why they are off.
#[test]
fn history_commands_say_why_they_are_off() {
    let mut p = sqlite_project(&ae3_units()[..3], true);
    let s = &mut p.s;
    let reason = |s: &AppState, id| command(id).disabled_reason(s);
    assert_eq!(reason(s, CommandId::OpenHistory), None);
    for id in [CommandId::PreviousMigration, CommandId::NextMigration] {
        assert_eq!(reason(s, id).as_deref(), Some(history::HISTORY_FIRST));
    }
    assert_eq!(
        reason(s, CommandId::ExitHistory).as_deref(),
        Some(history::NOT_IN_HISTORY)
    );
    assert_eq!(command(CommandId::OpenHistory).label, "Open schema history");
    assert_eq!(
        command(CommandId::PreviousMigration).label,
        "Previous migration"
    );
    assert_eq!(command(CommandId::NextMigration).label, "Next migration");
    assert_eq!(command(CommandId::ExitHistory).label, "Exit history");
    assert!(command(CommandId::ExitHistory).shortcut().is_none());
    s.dispatch(command(CommandId::OpenHistory).action(s).unwrap());
    assert_eq!(session(s).step(), 2, "opens at the last step");
    assert_eq!(reason(s, CommandId::PreviousMigration), None);
    assert_eq!(reason(s, CommandId::ExitHistory), None);
    s.dispatch(command(CommandId::ExitHistory).action(s).unwrap());
    assert!(!in_history(s));
}

// ------------------------------------------------------------ U7: column origins

/// AE2 (R11, R13): a renamed column names the migration that added it
/// under its old name and the one that renamed it; the added-in link opens
/// history there with the column marked added.
#[test]
fn ae2_a_renamed_column_shows_where_it_was_added_and_renamed() {
    let units = ae2_units();
    let (f1, f7, f12) = (file(&units[0].0), file(&units[1].0), file(&units[2].0));
    let Sqlite { _rt, _tmp, s } = sqlite_project(&units, true);
    let accounts = q("accounts");
    assert_eq!(
        inspector::column_origin_text(ws(&s), &accounts, "email"),
        Some(format!("Added in {f7} (as mail) · renamed in {f12}"))
    );
    assert_eq!(
        inspector::column_origin_text(ws(&s), &accounts, "id"),
        Some(format!("Added in {f1}"))
    );
    let mut h = app(s);
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(accounts.clone()));
    h.run();
    h.get_by_label(&inspector::column_link_label(
        "email",
        &format!("renamed in {f12}"),
    ));
    h.get_by_label(&inspector::column_link_label(
        "email",
        &format!("added in {f7}"),
    ))
    .click();
    h.run();
    let s = &h.state().state;
    assert!(in_history(s));
    assert_eq!(session(s).step(), 1);
    assert!(session(s).view().marks.columns_added[&accounts].contains("mail"));
    assert_eq!(s.sidebar.selected.as_ref(), Some(&accounts));
    assert_eq!(s.sidebar.tab, SidebarTab::Migrations);
    assert_eq!(s.sidebar.migration, Some(1));
    h.get_by_label(&column_mark_label("mail", ColumnChangeMark::Added));
}

/// AE5 (R12, R13): after a SQLite rebuild (create, copy, drop, rename) a
/// surviving column keeps its origin, the table keeps the migration that
/// first created it and lists the rebuild as altering it, as a link.
#[test]
fn ae5_a_rebuilt_table_keeps_its_origins() {
    let units = vec![
        (
            stem(1, "create_users"),
            "CREATE TABLE users (id INTEGER PRIMARY KEY);".to_string(),
        ),
        (
            stem(4, "add_created_at"),
            "ALTER TABLE users ADD COLUMN created_at TEXT;".to_string(),
        ),
        (
            stem(15, "rebuild_users"),
            "CREATE TABLE users_new (id INTEGER PRIMARY KEY, created_at TEXT, email TEXT);\n\
             INSERT INTO users_new (id, created_at) SELECT id, created_at FROM users;\n\
             DROP TABLE users;\n\
             ALTER TABLE users_new RENAME TO users;"
                .to_string(),
        ),
    ];
    let (f1, f4, f15) = (file(&units[0].0), file(&units[1].0), file(&units[2].0));
    let Sqlite { _rt, _tmp, s } = sqlite_project(&units, true);
    let users = q("users");
    assert_eq!(
        inspector::column_origin_text(ws(&s), &users, "created_at"),
        Some(format!("Added in {f4}"))
    );
    assert_eq!(
        inspector::column_origin_text(ws(&s), &users, "email"),
        Some(format!("Added in {f15}"))
    );
    assert_eq!(
        inspector::origin(ws(&s), &users),
        inspector::Origin::DefinedIn {
            unit: 0,
            file: f1.clone(),
            altered: vec![(1, f4.clone()), (2, f15.clone())],
        }
    );
    let mut h = app(s);
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(users.clone()));
    h.run();
    h.get_by_label(&inspector::defined_in(&f1));
    h.get_by_label(&f15).click();
    h.run();
    assert_eq!(session(&h.state().state).step(), 2);
}

/// AE6 (R14): a live executed table the replay does not know says so on
/// the table and on each of its columns.
#[test]
fn ae6_an_unattributed_table_and_its_columns_have_no_source() {
    let Sqlite { _rt, _tmp, mut s } = sqlite_project(&ae3_units()[..4], true);
    let job_queue = q("job_queue");
    {
        let w = s.workspace.as_mut().unwrap();
        let mut schema = w.schema.clone().unwrap();
        let mut t = Table::new(job_queue.clone());
        t.columns.push(Column::new("id", "INTEGER"));
        schema.tables.insert(job_queue.clone(), t);
        w.set_schema(schema);
        w.bump();
    }
    assert!(matches!(
        inspector::origin(ws(&s), &job_queue),
        inspector::Origin::Unknown { .. }
    ));
    assert_eq!(
        inspector::column_origin_text(ws(&s), &job_queue, "id").as_deref(),
        Some(inspector::SOURCE_UNKNOWN)
    );
    let mut h = app(s);
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(job_queue));
    h.run();
    h.get_by_label(inspector::SOURCE_UNKNOWN);
    h.get_by_label(&inspector::column_link_label(
        "id",
        inspector::SOURCE_UNKNOWN,
    ));
}

/// KTD8: "Defined in" opens history at the creating unit with the table
/// selected under its name at that step, and shows the step's row.
#[test]
fn defined_in_opens_history_with_the_table_under_its_step_name() {
    let units = ae3_units();
    let Sqlite { _rt, _tmp, s } = sqlite_project(&units[..9], true);
    let mut h = app(s);
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(q("orders")));
    h.run();
    h.get_by_label(&inspector::defined_in(&file(&units[2].0)))
        .click();
    h.run();
    let s = &h.state().state;
    assert_eq!(session(s).step(), 2);
    assert_eq!(s.sidebar.selected, Some(q("orders_v1")));
    assert!(h.state().canvas.selection().contains(&q("orders_v1")));
    assert_eq!(s.sidebar.tab, SidebarTab::Migrations);
    assert_eq!(s.sidebar.migration, Some(2));
}

/// While provenance loads, column rows show no origin line and the table
/// no link.
#[test]
fn no_column_origins_while_provenance_loads() {
    let Sqlite { _rt, _tmp, mut s } = sqlite_project(&ae2_units(), true);
    s.workspace.as_mut().unwrap().provenance = ProvenanceStatus::Loading;
    assert_eq!(
        inspector::column_origin_text(ws(&s), &q("accounts"), "email"),
        None
    );
    let mut h = app(s);
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(q("accounts")));
    h.run_steps(3);
    h.get_by_label(inspector::SOURCE_PENDING);
    assert!(h.query_by_label_contains(": added in").is_none());
    assert!(h.query_by_label_contains("Defined in").is_none());
}

// ------------------------------------------------------------ U8: commit context

const JANE_SUBJECT: &str = "Add tax region";

fn repo_status() -> GitStatus {
    GitStatus::Repo(RepoStatus {
        head: GitHead::Branch("main".into()),
        head_commit: Some("1a2b3c4".into()),
        prefix: "db/migrations/".into(),
        files: Vec::new(),
    })
}

fn added(short_id: &str, author: &str, date: &str, subject: &str) -> AddedCommit {
    AddedCommit {
        oid: Oid::parse(&format!("{short_id:0<40}")).unwrap(),
        short_id: short_id.into(),
        author_name: author.into(),
        author_date: date.into(),
        subject: subject.into(),
        shallow_boundary: false,
    }
}

fn repo_path(stem: &str) -> String {
    format!("db/migrations/{}", file(stem))
}

/// Waits until neither the git chip's job nor the commit context job runs.
fn wait_commits(s: &mut AppState) {
    assert!(
        s.run_until(WAIT, |s| !s.git.is_running()
            && s.git_status().is_some()
            && s.workspace
                .as_ref()
                .is_some_and(|w| !w.commits.is_running())),
        "commit context settled"
    );
}

/// The commit text shown for replayed unit `unit` of the live provenance.
fn commit_text(s: &AppState, unit: usize) -> Option<String> {
    let data = ready(s)?;
    ws(s).unit_commit(&data, unit).map(|c| c.text())
}

/// AE2's project in a (fake) repository whose reader answers `log`.
fn ae2_with_commits(log: Result<AddedLog, GitReadError>, status: GitStatus) -> (Sqlite, FakeGit) {
    let git = FakeGit::new(status);
    git.set_added(log);
    let mut p = sqlite_project_with(
        &ae2_units(),
        |root| std::fs::create_dir_all(root.join(".git")).unwrap(),
        Arc::new(git.clone()),
    );
    wait_commits(&mut p.s);
    (p, git)
}

/// F1 (R15, KTD9): the commit that added each migration file shows in the
/// inspector's origin lines, the Migrations tab and the history bar; an
/// uncommitted file reads "Not committed yet"; a shallow-boundary commit
/// is not shown. The reader gets the migration folder as its only pathspec
/// and repository-relative files.
#[test]
fn f1_commit_context_shows_in_origins_the_migrations_tab_and_the_bar() {
    let units = ae2_units();
    let mut by_path = BTreeMap::new();
    let mut boundary = added("0f0f0f0", "Old Root", "2023-12-01T10:00:00+00:00", "Init");
    boundary.shallow_boundary = true;
    by_path.insert(repo_path(&units[0].0), boundary);
    by_path.insert(
        repo_path(&units[1].0),
        added(
            "a1b2c3d",
            "Jane Doe",
            "2024-01-05T09:00:00+01:00",
            JANE_SUBJECT,
        ),
    );
    let log = AddedLog {
        repo_shallow: true,
        truncated: false,
        by_path,
    };
    let (Sqlite { _rt, _tmp, s }, git) = ae2_with_commits(Ok(log), repo_status());
    let requests = git.added_requests();
    assert_eq!(requests.len(), 1, "one batched read");
    assert_eq!(requests[0].0, vec!["db/migrations".to_string()]);
    let mut files = requests[0].1.clone();
    files.sort();
    assert_eq!(
        files,
        units.iter().map(|(s, _)| repo_path(s)).collect::<Vec<_>>()
    );
    let jane = "a1b2c3d · Jane Doe · 5 Jan 2024 · Add tax region";
    assert_eq!(commit_text(&s, 0), None, "a shallow boundary is unknown");
    assert_eq!(commit_text(&s, 1).as_deref(), Some(jane));
    assert_eq!(commit_text(&s, 2).as_deref(), Some(history::NOT_COMMITTED));

    // R16: an AI payload built now carries no commit text.
    for task in [
        AiTask::Arrange,
        AiTask::Ddl {
            target: Dialect::PostgreSql,
        },
    ] {
        let prompt = s.payload(task, None).unwrap().prompt();
        assert!(!prompt.contains(JANE_SUBJECT) && !prompt.contains("Jane Doe"));
    }

    let mut h = app(s);
    // Inspector: the column added in 0007 names its commit.
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(q("accounts")));
    h.run();
    h.get_by_label(&inspector::column_link_label("email", jane));
    assert!(h.query_by_label_contains("0f0f0f0").is_none());
    // Migrations tab rows.
    h.get_by_label("Migrations").click();
    h.run();
    h.get_by_label(&sidebar::commit_label("add_mail", jane));
    h.get_by_label(&sidebar::commit_label(
        "rename_mail",
        history::NOT_COMMITTED,
    ));
    assert!(h.query_by_label_contains("create_accounts: ").is_none());
    // The history bar at 0007.
    h.state_mut().state.sidebar.selected = None;
    h.state_mut().state.dispatch(UiAction::OpenHistory(1));
    h.run();
    assert!(in_history(&h.state().state));
    h.get_by_label(jane);
}

/// AE9 (R15): outside a git repository the commit job never runs, and
/// history works without commit lines.
#[test]
fn outside_a_repository_commit_context_never_loads() {
    let mut by_path = BTreeMap::new();
    by_path.insert(
        repo_path(&ae2_units()[1].0),
        added(
            "a1b2c3d",
            "Jane Doe",
            "2024-01-05T09:00:00+01:00",
            JANE_SUBJECT,
        ),
    );
    let log = AddedLog {
        by_path,
        ..AddedLog::default()
    };
    let (Sqlite { _rt, _tmp, mut s }, git) = ae2_with_commits(Ok(log), GitStatus::NotARepo);
    assert!(git.added_requests().is_empty(), "the reader never ran");
    assert_eq!(commit_text(&s, 1), None);
    s.dispatch(UiAction::OpenHistory(1));
    assert!(in_history(&s));
    let mut h = app(s);
    h.run();
    assert!(h.query_by_label_contains(JANE_SUBJECT).is_none());
    assert!(h.query_by_label_contains(history::NOT_COMMITTED).is_none());
}

/// R17: any reader error hides commit context everywhere; history still
/// opens and steps.
#[test]
fn a_reader_error_hides_commit_context() {
    let (Sqlite { _rt, _tmp, mut s }, git) =
        ae2_with_commits(Err(GitReadError::TimedOut), repo_status());
    assert_eq!(git.added_requests().len(), 1);
    for unit in 0..3 {
        assert_eq!(commit_text(&s, unit), None);
    }
    s.dispatch(UiAction::OpenHistory(0));
    s.dispatch(UiAction::NextMigration);
    assert_eq!(session(&s).step(), 1);
    let mut h = app(s);
    h.get_by_label("Migrations").click();
    h.run();
    assert!(h.query_by_label_contains(history::NOT_COMMITTED).is_none());
}

/// KTD9: a result for another workspace or an older job is dropped, and
/// the commit context reruns only when the HEAD commit changes.
#[test]
fn stale_commit_results_are_dropped_and_head_changes_rerun() {
    let (Sqlite { _rt, _tmp, mut s }, git) =
        ae2_with_commits(Ok(AddedLog::default()), repo_status());
    assert_eq!(commit_text(&s, 1).as_deref(), Some(history::NOT_COMMITTED));
    let workspace = ws(&s).id;
    let job = ws(&s).commits.job();
    let mut map = history::CommitMap::new();
    let data = ready(&s).unwrap();
    map.insert(
        data.sources[1].path.clone(),
        history::UnitCommit::Commit {
            short_id: "bad".into(),
            author: "Mallory".into(),
            date: String::new(),
            subject: "stale".into(),
        },
    );
    let map = Arc::new(map);
    s.handle_event(AppEvent::Commits {
        workspace: workspace + 1000,
        job,
        result: Ok(map.clone()),
    });
    s.handle_event(AppEvent::Commits {
        workspace,
        job: job.wrapping_sub(1),
        result: Ok(map),
    });
    assert_eq!(commit_text(&s, 1).as_deref(), Some(history::NOT_COMMITTED));
    // The same HEAD does not read git history again; a new HEAD does.
    s.dispatch(UiAction::RefreshGit);
    wait_commits(&mut s);
    assert_eq!(git.added_requests().len(), 1);
    let GitStatus::Repo(mut repo) = repo_status() else {
        unreachable!()
    };
    repo.head_commit = Some("5e6f7a8".into());
    git.set(GitStatus::Repo(repo));
    s.dispatch(UiAction::RefreshGit);
    wait_commits(&mut s);
    assert_eq!(git.added_requests().len(), 2);
}

/// KTD9: strings from git are shown on one line, without control or bidi
/// override characters, the subject cut to 120 and the author to 80
/// characters.
#[test]
fn commit_strings_are_cleaned_and_capped() {
    let subject = format!("line one\nline two \u{202E}{}", "x".repeat(300));
    let author = format!("Eve\u{0007}\u{2066}{}", "y".repeat(200));
    let c = added("a1b2c3d", &author, "2024-01-05T09:00:00Z", &subject);
    let history::UnitCommit::Commit {
        author, subject, ..
    } = history::UnitCommit::of(&c).expect("not a boundary")
    else {
        panic!("a commit");
    };
    for s in [&author, &subject] {
        assert!(!s.chars().any(|c| c.is_control()), "{s:?}");
        assert!(!s.contains('\u{202E}') && !s.contains('\u{2066}'), "{s:?}");
    }
    assert!(subject.starts_with("line one line two x"), "{subject:?}");
    assert_eq!(subject.chars().count(), 120);
    assert!(author.starts_with("Eveyyy"), "{author:?}");
    assert_eq!(author.chars().count(), 80);
    let mut boundary = c.clone();
    boundary.shallow_boundary = true;
    assert_eq!(history::UnitCommit::of(&boundary), None);
}

/// AE8 (R17): a real repository whose local config turns on signature
/// display and points `gpg.program` at a script: commit context loads
/// through the app's git service and the script never runs. Skipped when
/// git is missing or older than 2.44.
#[test]
fn ae8_commit_context_never_runs_the_repositorys_signature_program() {
    let Some(version) = git_version() else {
        eprintln!("SKIPPED: git not found on PATH");
        return;
    };
    if version < (2, 44) {
        eprintln!("SKIPPED: git {version:?} is older than 2.44");
        return;
    }
    let units = ae2_units();
    let marker = std::cell::RefCell::new(PathBuf::new());
    let Sqlite { _rt, _tmp, mut s } = sqlite_project_with(
        &units,
        |root| {
            real_git(root, &["init", "-q"]);
            real_git(root, &["add", "-A"]);
            // A signed commit adds the migrations, so `git log` with
            // `log.showSignature` would verify it.
            let tree = real_git(root, &["write-tree"]);
            let body = format!(
                "tree {tree}\nauthor Jane Doe <j@e> 1704441600 +0100\n\
                 committer Jane Doe <j@e> 1704441600 +0100\n\
                 gpgsig -----BEGIN SSH SIGNATURE-----\n U1NIU0lH\n -----END SSH SIGNATURE-----\n\n\
                 {JANE_SUBJECT}\n"
            );
            let commit = real_git_stdin(
                root,
                &["hash-object", "-t", "commit", "-w", "--stdin"],
                body.as_bytes(),
            );
            real_git(root, &["update-ref", "HEAD", &commit]);
            let m = root.parent().unwrap().join("marker");
            let script = root.parent().unwrap().join("marker.sh");
            let sh = |p: &Path| p.to_str().unwrap().replace('\\', "/");
            std::fs::write(
                &script,
                format!("#!/bin/sh\necho ran >> '{}'\nexit 1\n", sh(&m)),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let allowed = root.parent().unwrap().join("allowed_signers");
            std::fs::write(&allowed, "x\n").unwrap();
            for (k, v) in [
                ("log.showSignature", "true".to_string()),
                ("gpg.format", "ssh".to_string()),
                ("gpg.program", sh(&script)),
                ("gpg.ssh.program", sh(&script)),
                ("gpg.ssh.allowedSignersFile", sh(&allowed)),
            ] {
                real_git(root, &["config", k, &v]);
            }
            // The fixture really would run the script without hardening.
            let plain = std::process::Command::new("git")
                .args(["log", "-1", "--format=%H"])
                .current_dir(root)
                .output()
                .unwrap();
            assert!(plain.status.success());
            assert!(m.exists(), "fixture: plain `git log` did not verify");
            std::fs::remove_file(&m).unwrap();
            *marker.borrow_mut() = m;
        },
        Arc::new(RealGit::default()),
    );
    wait_commits(&mut s);
    assert!(s.git_repo().is_some(), "git status: {:?}", s.git_status());
    for unit in 0..units.len() {
        let text = commit_text(&s, unit).expect("commit context shows");
        assert!(text.ends_with(JANE_SUBJECT), "{text}");
        assert!(text.contains("Jane Doe · 5 Jan 2024"), "{text}");
    }
    assert!(
        !marker.borrow().exists(),
        "a repository-configured program ran"
    );
}

fn git_version() -> Option<(u32, u32)> {
    let out = std::process::Command::new("git")
        .arg("--version")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace().nth(2)?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn real_git(dir: &Path, args: &[&str]) -> String {
    real_git_stdin(dir, args, &[])
}

fn real_git_stdin(dir: &Path, args: &[&str], stdin: &[u8]) -> String {
    use std::io::Write;
    let mut child = std::process::Command::new("git")
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}
