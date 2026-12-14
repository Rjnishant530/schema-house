//! Flow guards: background results never land in the wrong
//! workspace, committed files that can't be read or that changed on disk
//! are never overwritten, failed saves stay dirty, dialogs never wedge the
//! build slot and stale arrangement previews never apply.
//!
//! Races are reproduced by holding a background event back
//! ([`AppState::next_event`]) and delivering it later.

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use schemahouse::app::AppEvent;
use schemahouse::app::actions::UiAction;
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{RealBuildRunner, Services};
use schemahouse::app::state::{AppState, ArrangePreview};
use schemahouse::canvas::DocCommand;
use sh_engine::EngineStatus;
use sh_layout::LayoutScope;
use sh_model::{DiagramDoc, QualifiedName};
use sh_project::{OpenOptions, ProjectError, ProjectState};

const WAIT: Duration = Duration::from_secs(60);

/// `<tmp>/<name>` = a copy of `fixtures/dbmate-sqlite` with a `.git` folder.
/// Returns the migrations folder.
fn project(tmp: &Path, name: &str) -> PathBuf {
    let root = tmp.join(name);
    support::copy_dir(&support::fixture_src("dbmate-sqlite"), &root);
    std::fs::create_dir_all(root.join(".git")).unwrap();
    root.join("db/migrations")
}

const AUDIT_MIGRATION: &str = "-- migrate:up\nCREATE TABLE audit_log (id INTEGER PRIMARY KEY, author_id INTEGER REFERENCES authors (id));\n-- migrate:down\nDROP TABLE audit_log;\n";

fn add_audit_migration(migrations: &Path) {
    std::fs::write(migrations.join("20240301090000_audit.sql"), AUDIT_MIGRATION).unwrap();
}

fn new_state(rt: &tokio::runtime::Runtime, home: &Path, prefs: Prefs) -> AppState {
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
    AppState::new(s, prefs)
}

fn open_folder(s: &AppState) -> Option<PathBuf> {
    s.workspace
        .as_ref()
        .and_then(|w| w.project())
        .map(|p| p.project.folder().dir().to_path_buf())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok()
}

fn settled(s: &AppState, dir: &Path) -> bool {
    open_folder(s).is_some_and(|f| same_dir(&f, dir))
        && matches!(support::project_state(s), Some(ProjectState::InSync))
        && s.workspace
            .as_ref()
            .is_some_and(|w| w.snapshot.is_some() && !w.build.is_busy() && !w.applying)
}

/// Opens `dir`, trusts it when asked and waits for the first build to be
/// saved and the status to settle on InSync.
fn open_and_build(s: &mut AppState, dir: &Path) {
    s.dispatch(UiAction::OpenPath(dir.to_path_buf()));
    assert!(
        s.run_until(WAIT, |s| {
            open_folder(s).is_some_and(|f| same_dir(&f, dir))
                && (s.dialog.is_some() || settled(s, dir))
        }),
        "opened"
    );
    if s.dialog.as_ref().is_some_and(|d| d.kind() == "trust") {
        s.dispatch(UiAction::TrustFolder);
    }
    assert!(
        s.run_until(WAIT, |s| settled(s, dir)),
        "built: dialog = {:?}",
        s.dialog.as_ref().map(|d| d.kind())
    );
}

/// Opens an already built, trusted project and waits until it settles.
fn reopen(s: &mut AppState, dir: &Path) {
    s.dispatch(UiAction::OpenPath(dir.to_path_buf()));
    assert!(s.run_until(WAIT, |s| settled(s, dir)), "reopened");
}

/// Handles events until one matching `pred` arrives; returns it unhandled.
fn hold(s: &mut AppState, pred: impl Fn(&AppEvent) -> bool) -> AppEvent {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(Instant::now() < deadline, "the awaited event never came");
        match s.next_event(Duration::from_millis(50)) {
            Some(ev) if pred(&ev) => return ev,
            Some(ev) => s.handle_event(ev),
            None => {}
        }
    }
}

/// Lets background jobs run and handles their events for `d`.
fn pump_for(s: &mut AppState, d: Duration) {
    s.run_until(d, |_| false);
}

fn diagram_path(dir: &Path) -> PathBuf {
    dir.join("schemahouse.toml")
}

fn snapshot_path(dir: &Path) -> PathBuf {
    dir.join("schemahouse.snapshot.json")
}

fn q(name: &str) -> QualifiedName {
    QualifiedName::unqualified(name)
}

fn move_table(s: &mut AppState, name: &str, x: i32, y: i32) {
    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(q(name), x, y)],
    }));
}

fn doc(s: &AppState) -> DiagramDoc {
    s.workspace.as_ref().unwrap().doc.clone().unwrap()
}

// ------------------------------------------------------------ #1 workspace identity

#[test]
fn stale_update_preview_from_project_a_never_touches_project_b() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let a = project(tmp.path(), "a");
    add_audit_migration(&a);
    let b = project(tmp.path(), "b");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &b);
    open_and_build(&mut s, &a);

    // A's rebuild finishes; its comparison result is held back.
    s.dispatch(UiAction::Rebuild);
    let held = hold(&mut s, |e| matches!(e, AppEvent::UpdatePrepared { .. }));

    reopen(&mut s, &b);
    let b_snapshot = std::fs::read(snapshot_path(&b)).unwrap();
    let b_diagram = std::fs::read(diagram_path(&b)).unwrap();
    s.handle_event(held);
    pump_for(&mut s, Duration::from_millis(1500));

    assert!(
        s.dialog.is_none(),
        "{:?}",
        s.dialog.as_ref().map(|d| d.kind())
    );
    let ws = s.workspace.as_ref().unwrap();
    assert!(!ws.build.is_busy() && !ws.applying);
    assert_eq!(std::fs::read(snapshot_path(&b)).unwrap(), b_snapshot);
    assert_eq!(std::fs::read(diagram_path(&b)).unwrap(), b_diagram);
    assert!(
        !ws.schema
            .as_ref()
            .unwrap()
            .tables
            .contains_key(&q("audit_log"))
    );
}

#[test]
fn stale_first_build_save_from_project_a_never_touches_project_b() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let a = project(tmp.path(), "a");
    add_audit_migration(&a);
    let b = project(tmp.path(), "b");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &b);

    s.dispatch(UiAction::OpenPath(a.clone()));
    assert!(s.run_until(WAIT, |s| {
        s.dialog.as_ref().is_some_and(|d| d.kind() == "trust")
    }));
    s.dispatch(UiAction::TrustFolder);
    let held = hold(&mut s, |e| matches!(e, AppEvent::FirstBuildSaved { .. }));

    reopen(&mut s, &b);
    let before = s.workspace.as_ref().unwrap().schema.clone();
    let b_diagram = std::fs::read(diagram_path(&b)).unwrap();
    s.handle_event(held);
    pump_for(&mut s, Duration::from_millis(500));
    s.dispatch(UiAction::SaveNow);
    pump_for(&mut s, Duration::from_millis(500));

    let ws = s.workspace.as_ref().unwrap();
    assert_eq!(ws.schema, before, "B's schema is untouched");
    assert!(
        !ws.doc
            .as_ref()
            .unwrap()
            .tables
            .contains_key(&q("audit_log"))
    );
    assert_eq!(std::fs::read(diagram_path(&b)).unwrap(), b_diagram);
}

#[test]
fn stale_inspect_from_project_a_never_reclassifies_project_b() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let a = project(tmp.path(), "a");
    let b = project(tmp.path(), "b");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &b);

    // A is not trusted: its status asks for trust.
    s.dispatch(UiAction::OpenPath(a.clone()));
    assert!(s.run_until(WAIT, |s| {
        s.dialog.as_ref().is_some_and(|d| d.kind() == "trust")
    }));
    s.dispatch(UiAction::DeclineTrust);
    s.inspect(false);
    let held = hold(&mut s, |e| matches!(e, AppEvent::Inspected { .. }));

    reopen(&mut s, &b);
    s.handle_event(held);
    assert!(matches!(
        support::project_state(&s),
        Some(ProjectState::InSync)
    ));
    assert!(
        s.dialog.is_none(),
        "{:?}",
        s.dialog.as_ref().map(|d| d.kind())
    );
}

#[test]
fn stale_autosave_result_from_project_a_never_changes_project_b() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let a = project(tmp.path(), "a");
    let b = project(tmp.path(), "b");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &b);
    open_and_build(&mut s, &a);

    move_table(&mut s, "authors", 4321, 1234);
    s.dispatch(UiAction::SaveNow);
    let held = hold(&mut s, |e| matches!(e, AppEvent::DiagramSaved { .. }));

    reopen(&mut s, &b);
    let base = s.workspace.as_ref().unwrap().base.clone();
    s.handle_event(held);
    assert_eq!(s.workspace.as_ref().unwrap().base, base);
}

// ------------------------------------------------------------ #2 unusable files

fn newer_format(text: &str) -> String {
    assert!(text.contains("format_version = 1"), "{text}");
    text.replacen("format_version = 1", "format_version = 99", 1)
}

#[test]
fn unreadable_diagram_is_never_overwritten_by_autosave_or_rebuild() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);
    let prefs = s.prefs.clone();
    drop(s);

    let toml = diagram_path(&dir);
    let invalid = newer_format(&std::fs::read_to_string(&toml).unwrap());
    std::fs::write(&toml, &invalid).unwrap();
    let invalid = std::fs::read(&toml).unwrap();

    let mut s = new_state(&rt, tmp.path(), prefs);
    s.dispatch(UiAction::OpenPath(dir.clone()));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()));
    assert_eq!(s.dialog.as_ref().unwrap().kind(), "message");
    s.dispatch(UiAction::CloseDialog);
    let ws = s.workspace.as_ref().unwrap();
    assert!(ws.read_only(), "edits that can't be saved are not invited");
    let e = ws.save_error.as_ref().expect("a persistent notice");
    assert!(e.message.contains("schemahouse.toml"), "{e:?}");

    // A drag plus a save: nothing is written.
    move_table(&mut s, "authors", 4321, 1234);
    s.dispatch(UiAction::SaveNow);
    pump_for(&mut s, Duration::from_millis(1500));
    assert_eq!(std::fs::read(&toml).unwrap(), invalid, "autosave");

    // A rebuild reconciles but refuses to write over the file.
    s.dispatch(UiAction::Rebuild);
    assert!(s.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .is_some_and(|w| !w.build.is_busy() && !w.applying)
            && s.dialog.is_some()
    }));
    pump_for(&mut s, Duration::from_millis(500));
    assert_eq!(std::fs::read(&toml).unwrap(), invalid, "rebuild");
    match s.dialog.as_ref() {
        Some(schemahouse::app::dialogs::Dialog::Message { body, .. }) => {
            assert!(body.contains("schemahouse.toml"), "{body}");
        }
        d => panic!("{:?}", d.map(|d| d.kind())),
    }
}

#[test]
fn diagram_that_turns_unreadable_mid_session_keeps_edits_in_memory() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    let toml = diagram_path(&dir);
    move_table(&mut s, "authors", 4321, 1234);
    let invalid = newer_format(&std::fs::read_to_string(&toml).unwrap());
    std::fs::write(&toml, &invalid).unwrap();
    let invalid = std::fs::read(&toml).unwrap();
    s.dispatch(UiAction::SaveNow);
    pump_for(&mut s, Duration::from_millis(1500));

    assert_eq!(std::fs::read(&toml).unwrap(), invalid);
    let ws = s.workspace.as_ref().unwrap();
    let l = &ws.doc.as_ref().unwrap().tables[&q("authors")];
    assert_eq!((l.x, l.y), (4321, 1234), "the edit is kept in memory");
    assert!(ws.autosave.is_dirty(), "the edit is still unsaved");
    let e = ws.save_error.as_ref().expect("a persistent notice");
    assert!(e.blocked && e.message.contains("schemahouse.toml"), "{e:?}");
}

// ------------------------------------------------------------ format-version policy (KTD1)

const UNKNOWN_BLOCK: &str = "
[layers.\"x\"]
tables = [\"authors\"]
";

/// `text` with keys this build does not know.
fn with_unknown_keys(text: &str) -> String {
    format!("{text}{UNKNOWN_BLOCK}")
}

fn assert_read_only_notice(s: &AppState) {
    let ws = s.workspace.as_ref().unwrap();
    assert!(ws.read_only(), "edits are not invited");
    let e = ws.save_error.as_ref().expect("a persistent notice");
    assert!(e.blocked, "{e:?}");
    assert!(e.message.contains("layers"), "{e:?}");
    assert!(e.message.contains("newer SchemaHouse"), "{e:?}");
}

#[test]
fn a_diagram_with_unknown_keys_opens_read_only_and_is_never_written() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);
    move_table(&mut s, "authors", 777, 888);
    s.flush_blocking().unwrap();
    let saved = doc(&s);
    let prefs = s.prefs.clone();
    drop(s);

    let toml = diagram_path(&dir);
    let good = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(&toml, with_unknown_keys(&good)).unwrap();
    let before = std::fs::read(&toml).unwrap();

    // The saved layout is shown, read-only, with a notice naming the key.
    let mut s = new_state(&rt, tmp.path(), prefs);
    reopen(&mut s, &dir);
    assert!(
        s.dialog.is_none(),
        "{:?}",
        s.dialog.as_ref().map(|d| d.kind())
    );
    assert_eq!(doc(&s), saved);
    assert_read_only_notice(&s);

    // A drag and an autosave tick write nothing.
    move_table(&mut s, "authors", 4321, 1234);
    assert_eq!(doc(&s).tables[&q("authors")].x, 777, "the drag is refused");
    s.dispatch(UiAction::SaveNow);
    pump_for(&mut s, Duration::from_millis(1500));
    assert_eq!(std::fs::read(&toml).unwrap(), before, "autosave");

    // A watcher tick (project inspect) keeps saving blocked.
    s.inspect(false);
    pump_for(&mut s, Duration::from_millis(1000));
    assert_read_only_notice(&s);

    // Closing with a dirty document writes nothing.
    s.workspace.as_mut().unwrap().autosave.touch(Instant::now());
    assert!(s.flush_blocking().is_err());
    assert_eq!(std::fs::read(&toml).unwrap(), before, "flush");

    // An external change that still has unknown keys keeps the workspace
    // read-only and is never merged or flushed.
    let mut theirs = DiagramDoc::from_toml_str(&good).unwrap();
    theirs.tables.get_mut(&q("books")).unwrap().x = 5555;
    std::fs::write(&toml, with_unknown_keys(&theirs.to_toml_string())).unwrap();
    let before = std::fs::read(&toml).unwrap();
    s.dispatch(UiAction::ReloadDiagram);
    pump_for(&mut s, Duration::from_millis(1500));
    assert_read_only_notice(&s);
    assert!(s.dialog.is_none(), "no merge dialog");
    assert_eq!(std::fs::read(&toml).unwrap(), before, "external change");

    // Fixing the file and reloading clears the read-only state.
    std::fs::write(&toml, theirs.to_toml_string()).unwrap();
    s.dispatch(UiAction::ReloadDiagram);
    assert!(s.run_until(WAIT, |s| !s.workspace.as_ref().unwrap().read_only()));
}

#[test]
fn a_clean_diagram_shown_read_only_after_an_external_change_is_replaced() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);
    move_table(&mut s, "authors", 777, 888);
    s.flush_blocking().unwrap();
    assert!(s.workspace.as_ref().unwrap().history.can_undo());

    // A teammate's newer build moves books and adds a key: with no local
    // edits, their known layout is shown, read-only.
    let toml = diagram_path(&dir);
    let mut theirs = DiagramDoc::from_toml_str(&std::fs::read_to_string(&toml).unwrap()).unwrap();
    theirs.tables.get_mut(&q("books")).unwrap().x = 5555;
    std::fs::write(&toml, with_unknown_keys(&theirs.to_toml_string())).unwrap();
    let before = std::fs::read(&toml).unwrap();
    s.dispatch(UiAction::ReloadDiagram);
    pump_for(&mut s, Duration::from_millis(500));
    assert_eq!(doc(&s), theirs);
    assert_read_only_notice(&s);
    assert!(
        !s.workspace.as_ref().unwrap().history.can_undo(),
        "history is fenced"
    );
    assert_eq!(std::fs::read(&toml).unwrap(), before);
}

#[test]
fn a_snapshot_with_unknown_fields_is_shown_and_a_rebuild_replaces_it() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);
    // Let the open's background mirror check finish first: it outlives
    // `drop(s)` on the shared runtime and would otherwise recreate the
    // mirror deleted below.
    pump_for(&mut s, Duration::from_millis(1000));
    let prefs = s.prefs.clone();
    drop(s);

    let snap = snapshot_path(&dir);
    let mirror = dir.join("schemahouse.dbml");
    std::fs::remove_file(&mirror).unwrap();
    let text = std::fs::read_to_string(&snap).unwrap().replacen(
        "\"provenance\": {",
        "\"provenance\": {
    \"signed_by\": \"abc\",",
        1,
    );
    std::fs::write(&snap, &text).unwrap();
    let before = std::fs::read(&snap).unwrap();

    let mut s = new_state(&rt, tmp.path(), prefs);
    reopen(&mut s, &dir);
    pump_for(&mut s, Duration::from_millis(1000));
    let ws = s.workspace.as_ref().unwrap();
    assert!(ws.schema.as_ref().unwrap().table(&q("authors")).is_some());
    assert!(!ws.read_only(), "the layout stays editable");
    let notice = ws.notice.as_deref().unwrap_or_default();
    assert!(notice.contains("newer SchemaHouse"), "{notice}");
    assert!(notice.contains("signed_by"), "{notice}");
    assert_eq!(std::fs::read(&snap).unwrap(), before, "never re-serialized");
    assert!(!mirror.exists(), "no mirror from a read-only snapshot");

    s.dispatch(UiAction::Rebuild);
    assert!(s.run_until(WAIT, |s| {
        !std::fs::read_to_string(&snap)
            .unwrap()
            .contains("signed_by")
            && s.workspace
                .as_ref()
                .is_some_and(|w| !w.build.is_busy() && !w.applying)
    }));
    assert!(mirror.exists(), "the fresh build writes the mirror");
}

// ------------------------------------------------------------ #3 external change vs autosave

fn external_edit(dir: &Path, f: impl FnOnce(&mut DiagramDoc)) -> Vec<u8> {
    let path = diagram_path(dir);
    let mut d = DiagramDoc::from_toml_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    f(&mut d);
    std::fs::write(&path, d.to_toml_string()).unwrap();
    std::fs::read(&path).unwrap()
}

#[test]
fn autosave_merges_a_pulled_change_instead_of_reverting_it() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    // Local drag, then a teammate's layout arrives before the autosave.
    move_table(&mut s, "authors", 4321, 1234);
    external_edit(&dir, |d| {
        let l = d.tables.get_mut(&q("books")).unwrap();
        (l.x, l.y) = (5555, 6666);
    });
    s.dispatch(UiAction::SaveNow);
    assert!(s.run_until(WAIT, |s| !s.workspace.as_ref().unwrap().autosave.is_dirty()));

    let on_disk =
        DiagramDoc::from_toml_str(&std::fs::read_to_string(diagram_path(&dir)).unwrap()).unwrap();
    for d in [&on_disk, &doc(&s)] {
        let (a, b) = (&d.tables[&q("authors")], &d.tables[&q("books")]);
        assert_eq!((a.x, a.y), (4321, 1234), "local edit kept");
        assert_eq!((b.x, b.y), (5555, 6666), "teammate's edit kept");
    }
}

#[test]
fn autosave_never_overwrites_a_conflicting_pulled_change() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    move_table(&mut s, "authors", 4321, 1234);
    let theirs = external_edit(&dir, |d| {
        let l = d.tables.get_mut(&q("authors")).unwrap();
        (l.x, l.y) = (5555, 6666);
    });
    s.dispatch(UiAction::SaveNow);
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()));
    assert_eq!(s.dialog.as_ref().unwrap().kind(), "external_merge");
    pump_for(&mut s, Duration::from_millis(1500));
    assert_eq!(std::fs::read(diagram_path(&dir)).unwrap(), theirs);
    let l = &doc(&s).tables[&q("authors")];
    assert_eq!((l.x, l.y), (4321, 1234), "local edit kept until resolved");
}

// ------------------------------------------------------------ #11 failed saves

#[test]
fn failed_autosave_keeps_the_document_dirty() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    move_table(&mut s, "authors", 4321, 1234);
    s.dispatch(UiAction::SaveNow);
    let held = hold(&mut s, |e| matches!(e, AppEvent::DiagramSaved { .. }));
    let AppEvent::DiagramSaved { workspace, doc, .. } = held else {
        unreachable!()
    };
    s.handle_event(AppEvent::DiagramSaved {
        workspace,
        doc,
        result: Err(ProjectError::Io {
            path: diagram_path(&dir),
            source: std::io::Error::other("disk full"),
        }),
    });
    let ws = s.workspace.as_ref().unwrap();
    assert!(ws.autosave.is_dirty(), "a failed save is retried");
    assert!(!s.toasts.is_empty(), "and surfaced");
    let e = ws.save_error.as_ref().expect("a persistent notice");
    assert!(!e.blocked && e.message.contains("disk full"), "{e:?}");

    // The retry (after the backoff) saves the edit.
    assert!(s.run_until(WAIT, |s| {
        let ws = s.workspace.as_ref().unwrap();
        !ws.autosave.is_dirty() && ws.save_error.is_none()
    }));
    let on_disk =
        DiagramDoc::from_toml_str(&std::fs::read_to_string(diagram_path(&dir)).unwrap()).unwrap();
    assert_eq!(on_disk.tables[&q("authors")].x, 4321);
}

#[test]
fn quitting_with_edits_that_cannot_be_saved_asks_first() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    move_table(&mut s, "authors", 4321, 1234);
    let toml = diagram_path(&dir);
    let invalid = newer_format(&std::fs::read_to_string(&toml).unwrap());
    std::fs::write(&toml, &invalid).unwrap();

    assert!(!s.confirm_quit(), "the close is held back");
    assert_eq!(s.dialog.as_ref().unwrap().kind(), "unsaved_changes");
    assert_eq!(std::fs::read_to_string(&toml).unwrap(), invalid);

    // "Keep editing": nothing is lost.
    s.dispatch(UiAction::CloseDialog);
    assert!(s.dialog.is_none());
    assert!(s.workspace.as_ref().unwrap().autosave.is_dirty());

    // Closing the project asks as well; "Discard" closes it.
    s.dispatch(UiAction::CloseProject);
    assert_eq!(s.dialog.as_ref().unwrap().kind(), "unsaved_changes");
    assert!(s.workspace.is_some());
    s.dispatch(UiAction::DiscardUnsaved);
    assert!(s.workspace.is_none());
    assert_eq!(std::fs::read_to_string(&toml).unwrap(), invalid);
    assert!(s.confirm_quit(), "nothing unsaved is left");
}

#[test]
fn reload_after_fixing_the_file_merges_the_kept_edits() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    let toml = diagram_path(&dir);
    let good = std::fs::read_to_string(&toml).unwrap();
    move_table(&mut s, "authors", 4321, 1234);
    std::fs::write(&toml, newer_format(&good)).unwrap();
    s.dispatch(UiAction::SaveNow);
    assert!(s.run_until(WAIT, |s| s.workspace.as_ref().unwrap().save_blocked()));
    assert!(s.workspace.as_ref().unwrap().read_only(), "edits pause");

    // The developer fixes the file (a teammate's books move in it), then
    // reloads: both changes are kept and saved.
    let mut fixed = DiagramDoc::from_toml_str(&good).unwrap();
    let l = fixed.tables.get_mut(&q("books")).unwrap();
    (l.x, l.y) = (5555, 6666);
    std::fs::write(&toml, fixed.to_toml_string()).unwrap();
    s.dispatch(UiAction::ReloadDiagram);
    assert!(s.run_until(WAIT, |s| !s.workspace.as_ref().unwrap().autosave.is_dirty()));
    let on_disk = DiagramDoc::from_toml_str(&std::fs::read_to_string(&toml).unwrap()).unwrap();
    assert_eq!(on_disk.tables[&q("authors")].x, 4321);
    assert_eq!(on_disk.tables[&q("books")].x, 5555);
    assert!(!s.workspace.as_ref().unwrap().read_only());
}

// ------------------------------------------------------------ #12 dialog replacement

#[test]
fn replacing_the_diff_preview_releases_the_build_slot() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    add_audit_migration(&dir);
    s.inspect(false);
    // New migrations show in the message bar (R9), not in a dialog.
    assert!(s.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .is_some_and(|w| w.new_migrations_bar().is_some())
    }));
    s.dispatch(UiAction::RunNewMigrations);
    assert!(s.run_until(WAIT, |s| {
        s.dialog
            .as_ref()
            .is_some_and(|d| d.kind() == "diff_preview")
    }));

    // Ctrl+O works under the modal; the pick fails.
    s.dispatch(UiAction::OpenPath(tmp.path().join("does-not-exist")));
    assert!(s.run_until(WAIT, |s| {
        s.dialog.as_ref().is_some_and(|d| d.kind() == "message")
    }));
    let ws = s.workspace.as_ref().unwrap();
    assert!(!ws.build.is_busy(), "the build slot is free again");
    assert!(ws.pending_new.is_some(), "the new migrations stay pending");
}

// ------------------------------------------------------------ #14 arrange previews

#[test]
fn arrangement_computed_before_an_edit_is_dropped() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    s.dispatch(UiAction::Arrange(LayoutScope::All));
    let held = hold(&mut s, |e| matches!(e, AppEvent::ArrangeReady { .. }));
    move_table(&mut s, "authors", 4321, 1234);
    s.handle_event(held);
    assert!(s.arrange.is_none());
}

#[test]
fn arrangement_computed_for_another_project_is_dropped() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let a = project(tmp.path(), "a");
    let b = project(tmp.path(), "b");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &b);
    open_and_build(&mut s, &a);

    s.dispatch(UiAction::Arrange(LayoutScope::All));
    let held = hold(&mut s, |e| matches!(e, AppEvent::ArrangeReady { .. }));
    reopen(&mut s, &b);
    s.handle_event(held);
    assert!(s.arrange.is_none());
}

#[test]
fn applying_an_arrangement_never_creates_entries_for_unknown_tables() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    let generation = s.workspace.as_ref().unwrap().generation;
    s.arrange = Some(ArrangePreview {
        generation,
        label: "stale".into(),
        positions: [(q("ghost"), (10, 20)), (q("authors"), (30, 40))]
            .into_iter()
            .collect(),
        areas: Vec::new(),
    });
    s.dispatch(UiAction::ApplyArrangement);
    let d = doc(&s);
    assert!(!d.tables.contains_key(&q("ghost")));
    assert_eq!(
        (d.tables[&q("authors")].x, d.tables[&q("authors")].y),
        (30, 40)
    );
}

#[test]
fn reconcile_discards_a_shown_arrangement_preview() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    s.dispatch(UiAction::Arrange(LayoutScope::All));
    assert!(s.run_until(WAIT, |s| s.arrange.is_some()));
    add_audit_migration(&dir);
    s.inspect(false);
    // New migrations show in the message bar (R9), not in a dialog.
    assert!(s.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .is_some_and(|w| w.new_migrations_bar().is_some())
    }));
    s.dispatch(UiAction::RunNewMigrations);
    assert!(s.run_until(WAIT, |s| {
        s.dialog
            .as_ref()
            .is_some_and(|d| d.kind() == "diff_preview")
    }));
    let accepted = match s.dialog.as_ref() {
        Some(schemahouse::app::dialogs::Dialog::DiffPreview(d)) => d.accepted.clone(),
        _ => unreachable!(),
    };
    s.dispatch(UiAction::ApplyUpdate(accepted));
    assert!(s.run_until(WAIT, |s| settled(s, &dir)));
    assert!(s.arrange.is_none());
}

// ------------------------------------------------------------ #17 history rewritten

#[test]
fn rebuild_from_the_history_rewritten_dialog_closes_it() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    let tags = dir.join("20240301080200_create_tags.sql");
    let text = std::fs::read_to_string(&tags).unwrap();
    std::fs::write(
        &tags,
        text.replace("name TEXT NOT NULL", "name TEXT NOT NULL, note TEXT"),
    )
    .unwrap();
    s.inspect(false);
    assert!(s.run_until(WAIT, |s| {
        s.dialog
            .as_ref()
            .is_some_and(|d| d.kind() == "history_rewritten")
    }));
    s.dispatch(UiAction::Rebuild);
    assert!(s.dialog.is_none());
    assert!(s.workspace.as_ref().unwrap().build.running.is_some());
}

// ------------------------------------------------------------ U1 layouts

/// `<tmp>/<name>` = a repo (with `.git`) holding `fixtures/layouts/<layout>`.
fn layout_repo(tmp: &Path, layout: &str) -> PathBuf {
    let root = tmp.join("repo");
    support::copy_dir(&support::fixture_src("layouts").join(layout), &root);
    std::fs::create_dir_all(root.join(".git")).unwrap();
    root
}

fn message_body(s: &AppState) -> String {
    match s.dialog.as_ref() {
        Some(schemahouse::app::dialogs::Dialog::Message { body, .. }) => body.clone(),
        d => panic!("{:?}", d.map(|d| d.kind())),
    }
}

#[test]
fn opening_a_refused_layout_names_the_tool_and_opens_nothing() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = layout_repo(tmp.path(), "goose-go");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    s.dispatch(UiAction::OpenPath(root.clone()));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()));
    let body = message_body(&s);
    assert!(body.contains("00007_backfill.go"), "{body}");
    assert!(
        body.contains("dbmate"),
        "lists what SchemaHouse reads: {body}"
    );
    assert!(s.workspace.is_none(), "nothing opened");
    s.dispatch(UiAction::CloseDialog);
    assert!(s.dialog.is_none());
}

#[test]
fn a_migration_subfolder_offers_its_project_folder() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = layout_repo(tmp.path(), "prisma");
    let migrations = root.join("prisma/migrations");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    s.dispatch(UiAction::OpenPath(migrations.join("20240101000000_init")));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()));
    match s.dialog.as_ref() {
        Some(schemahouse::app::dialogs::Dialog::MemberOfProject { project, tool, .. }) => {
            assert!(same_dir(project, &migrations), "{project:?}");
            assert_eq!(*tool, sh_sources::Tool::Prisma);
        }
        d => panic!("{:?}", d.map(|d| d.kind())),
    }
    // Accepting opens the project folder as one Prisma project.
    s.dispatch(UiAction::OpenMemberProject);
    assert!(
        s.run_until(WAIT, |s| open_folder(s)
            .is_some_and(|f| same_dir(&f, &migrations))),
        "dialog = {:?}",
        s.dialog.as_ref().map(|d| d.kind())
    );
    assert_eq!(
        s.workspace
            .as_ref()
            .and_then(|w| w.project())
            .map(|p| p.project.adapter_id().to_owned())
            .as_deref(),
        Some("prisma")
    );
}

#[test]
fn refused_folders_in_the_pick_list_cannot_be_chosen() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = layout_repo(tmp.path(), "rails");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    s.dispatch(UiAction::OpenPath(root));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()));
    match s.dialog.as_ref() {
        Some(schemahouse::app::dialogs::Dialog::PickFolder {
            candidates,
            refused,
        }) => {
            assert!(candidates.is_empty());
            assert_eq!(refused.len(), 1);
            assert_eq!(refused[0].tool, sh_sources::Tool::Rails);
        }
        d => panic!("{:?}", d.map(|d| d.kind())),
    }
    // No index reaches a refused row.
    s.dispatch(UiAction::PickCandidate(0));
    pump_for(&mut s, Duration::from_millis(300));
    assert!(s.workspace.is_none());
    assert!(s.busy.is_none(), "nothing is being opened");
}

// ------------------------------------------------------------ U2 format changed (KTD9)

#[test]
fn a_changed_format_offers_a_rebuild_whose_save_records_the_detected_adapter() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);

    let toml = dir.join("schemahouse.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    assert!(text.contains("adapter = \"dbmate\""), "{text}");
    std::fs::write(
        &toml,
        text.replace("adapter = \"dbmate\"", "adapter = \"plain-sql\""),
    )
    .unwrap();
    s.inspect(true);
    assert!(s.run_until(WAIT, |s| {
        s.dialog
            .as_ref()
            .is_some_and(|d| d.kind() == "format_changed")
    }));
    assert!(matches!(
        support::project_state(&s),
        Some(ProjectState::FormatChanged { .. })
    ));
    // Keeping the diagram leaves both files alone and shows the stale state.
    s.dispatch(UiAction::CloseDialog);
    assert!(s.dialog.is_none());
    assert!(
        s.workspace
            .as_ref()
            .and_then(|w| w.notice.as_deref())
            .is_some_and(|n| n.contains("Rebuild")),
        "{:?}",
        s.workspace.as_ref().map(|w| &w.notice)
    );
    assert!(
        std::fs::read_to_string(&toml)
            .unwrap()
            .contains("adapter = \"plain-sql\"")
    );

    // Rebuild: the next save writes the detected adapter.
    s.inspect(true);
    assert!(s.run_until(WAIT, |s| {
        s.dialog
            .as_ref()
            .is_some_and(|d| d.kind() == "format_changed")
    }));
    s.dispatch(UiAction::Rebuild);
    assert!(s.dialog.is_none());
    assert!(s.workspace.as_ref().unwrap().build.running.is_some());
    assert!(s.run_until(WAIT, |s| {
        settled(s, &dir)
            || s.dialog
                .as_ref()
                .is_some_and(|d| d.kind() == "diff_preview")
    }));
    if let Some(schemahouse::app::dialogs::Dialog::DiffPreview(d)) = s.dialog.as_ref() {
        let accepted = d.accepted.clone();
        s.dispatch(UiAction::ApplyUpdate(accepted));
        assert!(s.run_until(WAIT, |s| settled(s, &dir)));
    }
    assert!(
        std::fs::read_to_string(&toml)
            .unwrap()
            .contains("adapter = \"dbmate\"")
    );
}

// ------------------------------------------------------------ U4 placeholder values

fn placeholder_fields(s: &AppState) -> Vec<(String, String)> {
    match s.dialog.as_ref() {
        Some(schemahouse::app::dialogs::Dialog::PlaceholderValues(v)) => v.fields.clone(),
        d => panic!("{:?}", d.map(|d| d.kind())),
    }
}

/// Starts a rebuild and answers it with `NeedsValues(names)` instead of
/// its real outcome (no adapter with placeholders has shipped yet).
fn rebuild_needing(s: &mut AppState, names: &[&str]) {
    s.dispatch(UiAction::Rebuild);
    answer_needing(s, names);
}

/// Replaces the running build's outcome with `NeedsValues(names)`.
fn answer_needing(s: &mut AppState, names: &[&str]) {
    let AppEvent::BuildFinished { id, .. } =
        hold(s, |e| matches!(e, AppEvent::BuildFinished { .. }))
    else {
        unreachable!()
    };
    s.handle_event(AppEvent::BuildFinished {
        id,
        outcome: Err(sh_project::BuildError::NeedsValues {
            names: names.iter().map(|n| n.to_string()).collect(),
        }),
    });
}

fn stored_values(s: &AppState) -> std::collections::BTreeMap<String, String> {
    use sh_project::LocalPrefs;
    let key = s
        .workspace
        .as_ref()
        .unwrap()
        .project()
        .unwrap()
        .project
        .key();
    s.prefs.trust.env_values(key)
}

/// R10, AE7: `NeedsValues` asks for the names; cancelling changes nothing;
/// saving stores the values locally (empty ones too) and retries once; a
/// retry that still misses a name asks again for only that name.
#[test]
fn needed_placeholder_values_are_asked_stored_locally_and_retried() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);
    let diagram = std::fs::read(diagram_path(&dir)).unwrap();
    let snapshot = std::fs::read(snapshot_path(&dir)).unwrap();
    let before = doc(&s);

    rebuild_needing(&mut s, &["a", "b"]);
    assert_eq!(
        placeholder_fields(&s),
        [("a".into(), String::new()), ("b".into(), String::new())]
    );
    assert!(!s.workspace.as_ref().unwrap().build.is_busy());
    s.dispatch(UiAction::CloseDialog);
    assert!(s.dialog.is_none());
    assert!(stored_values(&s).is_empty());
    assert_eq!(doc(&s), before);
    assert_eq!(std::fs::read(diagram_path(&dir)).unwrap(), diagram);
    assert_eq!(std::fs::read(snapshot_path(&dir)).unwrap(), snapshot);

    rebuild_needing(&mut s, &["a", "b"]);
    s.dispatch(UiAction::SavePlaceholderValues(vec![
        ("a".into(), String::new()),
        ("b".into(), "x".into()),
    ]));
    assert!(s.dialog.is_none());
    assert!(s.prefs_dirty);
    assert_eq!(
        stored_values(&s),
        std::collections::BTreeMap::from([("a".into(), String::new()), ("b".into(), "x".into())])
    );
    assert!(
        s.workspace.as_ref().unwrap().build.running.is_some(),
        "saving retried the build"
    );
    answer_needing(&mut s, &["b"]);
    assert_eq!(placeholder_fields(&s), [("b".into(), String::new())]);
    s.dispatch(UiAction::CloseDialog);

    // Nothing about the values was written into the project.
    for name in ["schemahouse.toml", "schemahouse.snapshot.json"] {
        let text = std::fs::read_to_string(dir.join(name)).unwrap();
        assert!(!text.contains("\"b\"") && !text.contains("b = "), "{name}");
    }
}

/// "Placeholder values…" is enabled only when the units carry
/// placeholders, opens with the stored values, and saving rebuilds.
#[test]
fn placeholder_values_command_opens_prefilled_and_saving_rebuilds() {
    use schemahouse::app::command_registry::{CommandId, NO_PLACEHOLDERS, command};
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = project(tmp.path(), "p");
    let mut s = new_state(&rt, tmp.path(), Prefs::default());
    open_and_build(&mut s, &dir);
    let cmd = command(CommandId::PlaceholderValues);
    assert_eq!(cmd.disabled_reason(&s).as_deref(), Some(NO_PLACEHOLDERS));

    // Stand in for a Flyway project: one unit uses `${app_schema}`.
    {
        let p = s.workspace.as_mut().unwrap().project_mut().unwrap();
        let u = &mut p.status.units[0];
        *u = sh_sources::MigrationUnit::new(
            u.id.clone(),
            u.order_key.clone(),
            u.source_path.clone(),
            "CREATE TABLE ${app_schema}_t (id int);",
            true,
        )
        .with_substitution(sh_sources::Substitution::flyway(
            sh_sources::FlywayPlaceholders::default(),
        ));
        let key = p.project.key().clone();
        s.prefs.trust.set_env_value(&key, "app_schema", "old");
    }
    assert!(cmd.is_enabled(&s));
    s.dispatch(cmd.action(&s).unwrap());
    assert_eq!(
        placeholder_fields(&s),
        [("app_schema".into(), "old".into())]
    );
    s.dispatch(UiAction::SavePlaceholderValues(vec![(
        "app_schema".into(),
        "new".into(),
    )]));
    assert_eq!(
        stored_values(&s).get("app_schema").map(String::as_str),
        Some("new")
    );
    assert!(
        s.workspace.as_ref().unwrap().build.running.is_some(),
        "saving rebuilds"
    );
}
