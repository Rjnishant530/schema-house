//! egui_kittest smoke tests for the app shell (U12 test scenarios). Builds
//! are faked with `RecordingBuildRunner` unless a scenario needs a real
//! saved diagram, which is produced with the in-process SQLite build.

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use schemahouse::app::actions::UiAction;
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{BuildRunner, RealBuildRunner, RecordingBuildRunner, Services};
use schemahouse::app::state::{AppState, DockerBadge};
use schemahouse::app::{AppEvent, SchemaHouseApp};
use sh_engine::EngineStatus;
use sh_model::{Dialect, QualifiedName};
use sh_project::{BuildError, ProjectState};

use support::fixture;

const WAIT: Duration = Duration::from_secs(60);

fn services(
    rt: &tokio::runtime::Runtime,
    home: &Path,
    docker: EngineStatus,
    builds: Arc<dyn BuildRunner>,
) -> Services {
    support::fake_services_with(rt, home, docker, builds)
}

fn not_running() -> EngineStatus {
    EngineStatus::NotRunning {
        detail: "the Docker engine does not answer".into(),
    }
}

fn harness(app: SchemaHouseApp) -> Harness<'static, SchemaHouseApp> {
    support::app_harness(app, egui::vec2(1200.0, 800.0))
}

fn state_of(h: &Harness<'_, SchemaHouseApp>) -> Option<ProjectState> {
    support::project_state(&h.state().state)
}

/// A copy of `fixtures/dbmate-sqlite` whose first build already ran and
/// saved both files (real in-process build), plus the prefs that trust it.
fn prebuilt(rt: &tokio::runtime::Runtime) -> (tempfile::TempDir, PathBuf, Prefs) {
    let (tmp, root) = fixture("dbmate-sqlite");
    let runner = Arc::new(RealBuildRunner {
        session_id: uuid::Uuid::nil(),
    });
    let mut s = AppState::new(
        services(rt, tmp.path(), not_running(), runner),
        Prefs::default(),
    );
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()));
    s.dispatch(UiAction::TrustFolder);
    assert!(s.run_until(WAIT, |s| {
        s.workspace.as_ref().is_some_and(|w| {
            w.snapshot.is_some()
                && !w.build.is_busy()
                && w.project()
                    .is_some_and(|p| matches!(p.status.state, ProjectState::InSync))
        })
    }));
    let prefs = s.prefs.clone();
    (tmp, root, prefs)
}

/// Opens `root/db/migrations` in a GUI app with a recording build runner and
/// waits until the open finished.
fn open_in_gui(
    rt: &tokio::runtime::Runtime,
    tmp: &Path,
    root: &Path,
    prefs: Prefs,
) -> (Harness<'static, SchemaHouseApp>, RecordingBuildRunner) {
    let recorder = RecordingBuildRunner::default();
    let state = AppState::new(
        services(rt, tmp, not_running(), Arc::new(recorder.clone())),
        prefs,
    );
    let mut h = harness(SchemaHouseApp::with_state(state));
    h.run_steps(2);
    h.state_mut()
        .state
        .dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(
        h.state_mut()
            .state
            .run_until(WAIT, |s| s.workspace.is_some() && s.busy.is_none())
    );
    (h, recorder)
}

#[test]
fn welcome_shows_docker_not_running() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let app = SchemaHouseApp::with_state(AppState::new(
        services(
            &rt,
            Path::new("."),
            not_running(),
            Arc::new(RecordingBuildRunner::default()),
        ),
        Prefs::default(),
    ));
    let mut h = harness(app);
    assert!(
        h.state_mut()
            .state
            .run_until(WAIT, |s| matches!(s.docker, DockerBadge::Known(_)))
    );
    h.run();
    h.get_by_label("Open a project folder");
    h.get_by_label("Paste SQL");
    h.get_by_label("Docker is not running");
    h.get_by_label("Retry");
    h.get_by_label("Install Docker");
    h.get_by_label("Settings");
    h.get_by_label("SQLite projects and pasted SQL work without Docker.");
    // No recent projects: nothing to probe.
    assert!(
        !h.state()
            .state
            .action_log()
            .contains(&UiAction::ProbeRecentProjects)
    );

    // Retry checks Docker again.
    h.get_by_label("Retry").click();
    h.run();
    assert!(
        h.state()
            .state
            .action_log()
            .contains(&UiAction::RetryDocker)
    );
}

#[test]
fn welcome_docker_running_hides_install() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let ready = EngineStatus::Ready {
        server_version: Some("27.0".into()),
        endpoint: sh_engine::Endpoint {
            host: "npipe:////./pipe/docker_engine".into(),
            kind: sh_engine::TransportKind::NamedPipe,
            source: sh_engine::discovery::EndpointSource::PlatformDefault,
        },
    };
    let app = SchemaHouseApp::with_state(AppState::new(
        services(
            &rt,
            Path::new("."),
            ready,
            Arc::new(RecordingBuildRunner::default()),
        ),
        Prefs::default(),
    ));
    let mut h = harness(app);
    assert!(
        h.state_mut()
            .state
            .run_until(WAIT, |s| matches!(s.docker, DockerBadge::Known(_)))
    );
    h.run();
    h.get_by_label("Docker is running");
    assert!(h.query_by_label("Install Docker").is_none());
}

#[test]
fn welcome_buttons_dispatch_the_same_actions() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let app = SchemaHouseApp::with_state(AppState::new(
        services(
            &rt,
            Path::new("."),
            not_running(),
            Arc::new(RecordingBuildRunner::default()),
        ),
        Prefs::default(),
    ));
    let mut h = harness(app);
    h.run();
    // The scripted folder dialog is cancelled: nothing opens.
    h.get_by_label("Open a project folder").click();
    h.run();
    assert!(
        h.state()
            .state
            .action_log()
            .contains(&UiAction::OpenFolderDialog)
    );
    assert!(h.state().state.workspace.is_none());

    h.get_by_label("Paste SQL").click();
    // `run_steps`: `run` also checks accessibility, and the paste dialog's
    // dialect combo box has no accessible name (not part of this screen).
    h.run_steps(2);
    let s = &h.state().state;
    assert!(s.action_log().contains(&UiAction::ShowPasteSql));
    assert!(s.dialog.is_some(), "the paste dialog opens");
    h.state_mut().state.dialog = None;
    h.run();

    h.get_by_label("Settings").click();
    h.run();
    assert!(
        h.state()
            .state
            .action_log()
            .contains(&UiAction::OpenSettings)
    );
    assert!(h.state().state.settings_open);
}

#[test]
fn welcome_recent_projects_show_probe_results_and_can_be_removed() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = fixture("dbmate-sqlite");
    let mig = root.join("db/migrations");
    let missing = tmp.path().join("gone");
    let mut prefs = Prefs::default();
    prefs.add_recent(&missing);
    prefs.add_recent(&mig);
    let state = AppState::new(
        services(
            &rt,
            tmp.path(),
            not_running(),
            Arc::new(RecordingBuildRunner::default()),
        ),
        prefs,
    );
    let mut h = harness(SchemaHouseApp::with_state(state));
    h.run();
    h.get_by_label("Recent projects");
    h.get_by_label("2 projects");
    assert!(
        h.state()
            .state
            .action_log()
            .contains(&UiAction::ProbeRecentProjects),
        "showing the welcome screen starts the probe"
    );
    assert!(
        h.state_mut()
            .state
            .run_until(WAIT, |s| s.recent_probe.is_done())
    );
    h.run();
    let probe = &h.state().state.recent_probe;
    let info = probe.info(&mig).expect("the fixture was probed");
    assert_eq!(info.files, Some(5));
    assert_eq!(info.adapter, "dbmate");
    assert!(
        probe.info(&missing).is_none(),
        "a missing folder has no info"
    );
    h.get_by_label(&info.summary());
    // The missing folder shows its path only.
    h.get_by_label(&missing.display().to_string());
    // The probe runs once per appearance.
    let probes = |h: &Harness<'_, SchemaHouseApp>| {
        h.state()
            .state
            .action_log()
            .iter()
            .filter(|a| **a == UiAction::ProbeRecentProjects)
            .count()
    };
    h.run();
    assert_eq!(probes(&h), 1);

    h.get_by_label("Remove gone from recent projects").click();
    h.run();
    let s = &h.state().state;
    assert_eq!(s.prefs.recent_projects, vec![mig.clone()]);
    assert!(s.prefs_dirty);
    assert!(h.query_by_label(&missing.display().to_string()).is_none());
    h.get_by_label("1 project");

    // Clicking the row opens the project, as the old link did.
    h.get_by_label("Open proj").click();
    // `run_steps`: the "Opening…" spinner keeps repainting.
    h.run_steps(2);
    assert!(
        h.state()
            .state
            .action_log()
            .contains(&UiAction::OpenPath(mig.clone()))
    );
}

#[test]
fn needs_trust_shows_prompt_and_declining_starts_no_build() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = fixture("dbmate-sqlite");
    let (mut h, recorder) = open_in_gui(&rt, tmp.path(), &root, Prefs::default());
    assert!(matches!(
        state_of(&h),
        Some(ProjectState::NeedsTrust { .. })
    ));
    h.run();
    h.get_by_label("Run migrations from this folder?");
    h.get_by_label("Don't run").click();
    h.run();
    assert!(
        h.query_by_label("Run migrations from this folder?")
            .is_none()
    );
    assert!(recorder.recorded().is_empty(), "declining starts no build");
    assert!(h.state().state.prefs.trust.trusted_folders.is_empty());
    h.get_by_label("Migrations were not run. Use Rebuild to be asked again.");

    // Rebuild asks again; accepting starts exactly one build.
    h.get_by_label("Rebuild").click();
    h.run();
    h.get_by_label("Run migrations").click();
    h.run_steps(3);
    assert_eq!(recorder.recorded().len(), 1);
}

#[test]
fn needs_dialect_picker_sets_postgresql() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    let mig = root.join("db/migrations");
    std::fs::create_dir_all(&mig).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(mig.join("001_init.sql"), "CREATE TABLE t (id int);\n").unwrap();

    let (mut h, recorder) = open_in_gui(&rt, tmp.path(), &root, Prefs::default());
    assert!(matches!(
        state_of(&h),
        Some(ProjectState::NeedsDialect { .. })
    ));
    h.run();
    h.get_by_label("Which database does this project use?");
    h.get_by_label("PostgreSQL").click();
    h.run();
    assert!(
        h.state()
            .state
            .action_log()
            .contains(&UiAction::SetDialect(Dialect::PostgreSql)),
        "the set-dialect action was emitted"
    );
    let toml = std::fs::read_to_string(mig.join("schemahouse.toml")).unwrap();
    assert!(toml.contains("dialect = \"postgresql\""), "{toml}");
    // The re-read status moves on to the trust gate; nothing ran yet.
    assert!(h.state_mut().state.run_until(WAIT, |s| {
        s.dialog.as_ref().is_some_and(|d| d.kind() == "trust")
    }));
    assert!(recorder.recorded().is_empty());
}

#[test]
fn unit_failed_shows_file_and_db_message_and_keeps_diagram() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let toml_before = std::fs::read(root.join("db/migrations/schemahouse.toml")).unwrap();
    let (mut h, recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    assert!(matches!(state_of(&h), Some(ProjectState::InSync)));
    h.run();
    let schema_before = h.state().state.workspace.as_ref().unwrap().schema.clone();
    let doc_before = h.state().state.workspace.as_ref().unwrap().doc.clone();
    assert!(schema_before.is_some());
    h.get_by_label("authors");

    h.get_by_label("Rebuild").click();
    h.run_steps(2);
    let id = recorder.recorded()[0].id;
    let file = root.join("db/migrations/20240301080100_create_books.sql");
    h.state_mut().state.handle_event(AppEvent::BuildFinished {
        id,
        outcome: Err(BuildError::UnitFailed {
            unit_id: "20240301080100".into(),
            file: Some(file),
            db_message: "near \"CREAT\": syntax error".into(),
        }),
    });
    h.run();
    h.get_by_label("A migration failed");
    h.get_by_label("Migration file: 20240301080100_create_books.sql");
    h.get_by_label_contains("near \"CREAT\": syntax error");

    let ws = h.state().state.workspace.as_ref().unwrap();
    assert_eq!(
        ws.schema, schema_before,
        "the canvas keeps the previous diagram"
    );
    assert_eq!(ws.doc, doc_before);
    h.get_by_label("authors");
    assert_eq!(
        std::fs::read(root.join("db/migrations/schemahouse.toml")).unwrap(),
        toml_before,
        "R11: a failure never touches the files"
    );
    h.get_by_label("Close").click();
    h.run();
    assert!(h.query_by_label("A migration failed").is_none());
}

/// Writes one more dbmate migration file into the fixture.
fn add_migration(root: &Path, file: &str, table: &str) {
    std::fs::write(
        root.join("db/migrations").join(file),
        format!(
            "-- migrate:up\nCREATE TABLE {table} (id INTEGER PRIMARY KEY);\n-- migrate:down\nDROP TABLE {table};\n"
        ),
    )
    .unwrap();
}

/// Waits until the message bar offers `n` new migrations.
fn wait_for_new_bar(h: &mut Harness<'static, SchemaHouseApp>, n: usize) {
    assert!(h.state_mut().state.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .and_then(|w| w.new_migrations_bar())
            .is_some_and(|m| m.added.len() == n)
    }));
}

#[test]
fn new_migrations_bar_offers_run_and_later_comes_back_for_a_new_file() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    assert!(matches!(state_of(&h), Some(ProjectState::InSync)));

    add_migration(&root, "20240301090000_add_audit.sql", "audit_log");
    // The watcher is off in tests; this is what its event triggers.
    h.state_mut().state.inspect(false);
    wait_for_new_bar(&mut h, 1);
    h.run();
    assert!(h.state().state.dialog.is_none(), "a bar, not a dialog (R9)");
    h.get_by_label("1 new migration");
    h.get_by_label("Run");
    h.get_by_label("Later");
    h.get_by_label("Always run for this project");

    // Later hides the bar for this set of files.
    h.get_by_label("Later").click();
    h.run();
    assert!(h.query_by_label("1 new migration").is_none());
    assert!(h.query_by_label("Always run for this project").is_none());
    assert!(recorder.recorded().is_empty(), "Later runs nothing");

    // A second new file changes the set: the bar comes back.
    add_migration(&root, "20240301090100_more.sql", "more_things");
    h.state_mut().state.inspect(false);
    wait_for_new_bar(&mut h, 2);
    h.run();
    h.get_by_label("2 new migrations");

    h.get_by_label("Run").click();
    h.run_steps(2);
    assert_eq!(recorder.recorded().len(), 1, "Run starts the rebuild");
    assert!(h.query_by_label("2 new migrations").is_none());
}

#[test]
fn run_is_disabled_while_a_build_runs() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    add_migration(&root, "20240301090000_add_audit.sql", "audit_log");
    h.state_mut().state.inspect(false);
    wait_for_new_bar(&mut h, 1);
    h.run();
    assert!(!h.get_by_label("Run").accesskit_node().is_disabled());

    // A rebuild is running (the recording runner never finishes).
    h.get_by_label("Rebuild").click();
    h.run_steps(2);
    assert_eq!(recorder.recorded().len(), 1);
    h.get_by_label("1 new migration");
    assert!(h.get_by_label("Run").accesskit_node().is_disabled());
    assert!(h.get_by_label("Rebuild").accesskit_node().is_disabled());
    h.get_by_label("Building…");
}

#[test]
fn failed_build_sets_the_chip_and_the_bar_until_a_build_succeeds() {
    use schemahouse::app::top_bar::{BuildChip, build_chip};
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    h.run();
    let chip = |h: &Harness<'static, SchemaHouseApp>| {
        build_chip(h.state().state.workspace.as_ref().unwrap())
    };
    assert!(matches!(chip(&h), BuildChip::Idle(ref s) if s == "SQLite · built from 5 migrations"));

    h.get_by_label("Rebuild").click();
    h.run_steps(2);
    assert_eq!(chip(&h), BuildChip::Building);
    let id = recorder.recorded()[0].id;
    h.state_mut().state.handle_event(AppEvent::BuildFinished {
        id,
        outcome: Err(BuildError::UnitFailed {
            unit_id: "20240301080100".into(),
            file: Some(root.join("db/migrations/20240301080100_create_books.sql")),
            db_message: "near \"CREAT\": syntax error".into(),
        }),
    });
    h.run();
    assert_eq!(chip(&h), BuildChip::Failed);
    h.get_by_label("A migration failed");
    h.get_by_label("Close").click();
    h.run();
    // The dialog is gone; the chip and the bar stay.
    assert!(h.query_by_label("A migration failed").is_none());
    h.get_by_label("Build failed");
    h.get_by_label("The last build failed:");
    // Details shows the failure again.
    h.get_by_label("Details").click();
    h.run();
    h.get_by_label("A migration failed");
    h.get_by_label("Close").click();
    h.run();

    // The next successful build clears both.
    h.state_mut().state.services.builds = Arc::new(RealBuildRunner {
        session_id: uuid::Uuid::nil(),
    });
    h.get_by_label("Rebuild").click();
    h.run_steps(2);
    assert!(h.state_mut().state.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .is_some_and(|w| w.build_failure.is_none() && !w.build.is_busy())
    }));
    h.state_mut().state.dialog = None;
    h.run();
    assert_ne!(chip(&h), BuildChip::Failed);
    assert!(h.query_by_label("Build failed").is_none());
    assert!(h.query_by_label("The last build failed:").is_none());
}

#[test]
fn zoom_buttons_change_the_zoom_and_its_labels() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, _recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    h.run();
    h.state_mut().state.dispatch(UiAction::ResetZoom);
    h.run();
    let zoom = |h: &Harness<'static, SchemaHouseApp>| h.state().canvas.zoom();
    assert!((zoom(&h) - 1.0).abs() < 1e-3, "{}", zoom(&h));
    h.get_by_label("100%");
    h.get_by_label("Zoom 100%");

    h.get_by_label("Zoom in").click();
    h.run();
    assert!(zoom(&h) > 1.0);
    assert!((zoom(&h) - 1.25).abs() < 1e-3, "{}", zoom(&h));
    h.get_by_label("125%");
    h.get_by_label("Zoom 125%");
    assert!(h.query_by_label("100%").is_none());

    h.get_by_label("Zoom out").click();
    h.run();
    assert!((zoom(&h) - 1.0).abs() < 1e-3, "{}", zoom(&h));
    h.get_by_label("100%");

    // The zoom level button goes back to 100 %.
    h.get_by_label("Zoom out").click();
    h.run();
    h.get_by_label("80%");
    h.get_by_label("80%").click();
    h.run();
    assert!((zoom(&h) - 1.0).abs() < 1e-3, "{}", zoom(&h));
}

#[test]
fn undo_is_disabled_while_an_arrangement_preview_is_open() {
    use schemahouse::canvas::DocCommand;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, _recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    h.run();
    let authors = QualifiedName::unqualified("authors");
    h.state_mut()
        .state
        .dispatch(UiAction::Doc(DocCommand::MoveTables {
            moves: vec![(authors.clone(), 4321, 1234)],
        }));
    h.run();
    assert!(!h.get_by_label("Undo").accesskit_node().is_disabled());

    h.state_mut()
        .state
        .dispatch(UiAction::Arrange(sh_layout::LayoutScope::All));
    assert!(h.state_mut().state.run_until(WAIT, |s| s.arrange.is_some()));
    h.run();
    h.get_by_label("Apply");
    assert!(h.get_by_label("Undo").accesskit_node().is_disabled());
    // The shortcut does nothing either.
    h.state_mut().state.dispatch(UiAction::Undo);
    let doc = h
        .state()
        .state
        .workspace
        .as_ref()
        .unwrap()
        .doc
        .clone()
        .unwrap();
    assert_eq!(
        (doc.tables[&authors].x, doc.tables[&authors].y),
        (4321, 1234)
    );

    h.get_by_label("Discard").click();
    h.run();
    assert!(!h.get_by_label("Undo").accesskit_node().is_disabled());
}

#[test]
fn status_bar_counts_tables_views_and_relationships() {
    use schemahouse::app::status_bar::counts;
    let rt = tokio::runtime::Runtime::new().unwrap();
    // Parse-free: the saved snapshot renders without Docker (R15). The
    // first (parse-only) build saved it.
    let (tmp, root) = fixture("dbmate-postgres");
    support::first_build_parse_only(&rt, tmp.path(), &root);
    let (mut h, _recorder) = open_in_gui(&rt, tmp.path(), &root, Prefs::default());
    assert!(h.state_mut().state.run_until(WAIT, |s| {
        s.workspace.as_ref().is_some_and(|w| w.schema.is_some())
    }));
    h.state_mut().state.dialog = None;
    h.run();
    let ws = h.state().state.workspace.as_ref().unwrap();
    let c = counts(ws.schema.as_ref().unwrap(), ws.doc.as_ref().unwrap());
    assert_eq!((c.tables, c.views, c.relationships), (5, 2, 4));
    let annotations = c.annotation_summary();
    h.get_by_label("5 tables · 2 views · 4 relationships");
    h.get_by_label(&annotations);
    h.get_by_label("Layout saved to schemahouse.toml");
    // R1: the detected migration format is named.
    h.get_by_label("Format: dbmate");
}

fn sized_harness(app: SchemaHouseApp, size: egui::Vec2) -> Harness<'static, SchemaHouseApp> {
    support::app_harness(app, size)
}

#[test]
fn at_the_minimum_window_size_the_frame_parts_do_not_overlap() {
    use schemahouse::app::MIN_WINDOW_SIZE;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let mut state = AppState::new(
        services(
            &rt,
            tmp.path(),
            not_running(),
            Arc::new(RecordingBuildRunner::default()),
        ),
        prefs,
    );
    state.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(state.run_until(WAIT, |s| {
        s.busy.is_none() && s.workspace.as_ref().is_some_and(|w| w.doc.is_some())
    }));
    let mut h = sized_harness(
        SchemaHouseApp::with_state(state),
        egui::vec2(MIN_WINDOW_SIZE[0], MIN_WINDOW_SIZE[1]),
    );
    h.run();
    let check = |h: &Harness<'static, SchemaHouseApp>, what: &str| {
        let r = h.state().frame_rects;
        let toolbar = r.canvas_toolbar.expect("toolbar drawn");
        let minimap = r.minimap.expect("minimap drawn");
        let status = r.status_bar.expect("status bar drawn");
        let canvas = r.canvas.expect("canvas drawn");
        assert!(
            !toolbar.intersects(minimap),
            "{what}: {toolbar:?} vs {minimap:?}"
        );
        assert!(
            !toolbar.intersects(status),
            "{what}: {toolbar:?} vs {status:?}"
        );
        assert!(
            canvas.contains_rect(toolbar),
            "{what}: {toolbar:?} in {canvas:?}"
        );
        assert!(!minimap.intersects(status), "{what}");
        assert!(toolbar.top() > canvas.top(), "{what}");
    };
    check(&h, "sidebar open");
    // The inspector narrows the canvas further.
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(QualifiedName::unqualified("books")));
    h.run();
    check(&h, "inspector open");
    // The Ask AI panel takes the same place.
    h.state_mut().state.dispatch(UiAction::ToggleAiPanel);
    h.run();
    check(&h, "Ask AI open");
}

#[test]
fn ask_ai_switches_the_right_panel_and_back() {
    use schemahouse::app::RightPanel;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, _recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    h.run();
    h.get_by_label("Ask AI").click();
    h.run();
    assert_eq!(h.state().state.right_panel, RightPanel::Ai);
    h.get_by_label("Close Ask AI").click();
    h.run();
    assert_eq!(h.state().state.right_panel, RightPanel::Inspector);
}

#[test]
fn search_button_opens_the_palette() {
    use schemahouse::app::top_bar::SEARCH_TEXT;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, _recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    h.run();
    h.get_by_label(SEARCH_TEXT).click();
    h.run();
    assert!(h.state().state.palette.open);
}

#[test]
fn search_filters_and_reports_no_match() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, _recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    h.run();
    h.state_mut().state.sidebar.search = "isbn".into();
    h.run();
    // Column-name match: only `books` stays in the list.
    h.get_by_label("books");
    assert!(h.query_by_label("authors").is_none());
    let matches = h.state().state.search_matches().unwrap();
    assert_eq!(
        matches.into_iter().collect::<Vec<_>>(),
        vec![QualifiedName::unqualified("books")]
    );
    h.state_mut().state.sidebar.search = "zzz-nothing".into();
    h.run();
    h.get_by_label("No tables match");
}

#[test]
fn search_for_a_table_name_hides_the_other_tables() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, _recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    h.run();
    h.get_by_label("authors");
    h.state_mut().state.sidebar.search = "books".into();
    h.run();
    h.get_by_label("books");
    assert!(h.query_by_label("authors").is_none());
}

#[test]
fn eula_not_accepted_offers_settings_and_build_options_carry_the_pref() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    assert!(!prefs.accept_mssql_eula);
    let (mut h, recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    h.run();

    h.get_by_label("Rebuild").click();
    h.run_steps(2);
    let first = recorder.recorded()[0].clone();
    assert!(
        !first.options.accept_mssql_eula,
        "the session options carry the EULA preference"
    );
    h.state_mut().state.handle_event(AppEvent::BuildFinished {
        id: first.id,
        outcome: Err(BuildError::EulaNotAccepted {
            product: "Microsoft SQL Server".into(),
        }),
    });
    h.run();
    h.get_by_label("The database license is not accepted");
    h.get_by_label("SQL Server requires accepting Microsoft's EULA in Settings before it can run");
    assert!(h.query_by_label("Show parse-only diagram").is_none());
    h.get_by_label("Open Settings").click();
    h.run();
    let s = &h.state().state;
    assert!(s.dialog.is_none(), "the error dialog closes");
    assert!(s.settings_open);
    h.get_by_label("I accept the SQL Server container license terms");

    // Accepting it in Settings reaches the next build's session options.
    h.state_mut().state.prefs.accept_mssql_eula = true;
    h.state_mut().state.settings_open = false;
    h.run();
    h.get_by_label("Rebuild").click();
    h.run_steps(2);
    let second = recorder.recorded()[1].clone();
    assert!(second.options.accept_mssql_eula);
}

#[test]
fn database_that_cannot_start_offers_parse_only() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    h.run();
    h.get_by_label("Rebuild").click();
    h.run_steps(2);
    let id = recorder.recorded()[0].id;
    h.state_mut().state.handle_event(AppEvent::BuildFinished {
        id,
        outcome: Err(BuildError::DatabaseCannotStart(
            "Oracle Database cannot start inside the network-less sandbox".into(),
        )),
    });
    h.run();
    h.get_by_label("The database could not start");
    h.get_by_label("Show parse-only diagram");
}

#[test]
fn progress_window_flags_an_emulated_database() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    let (mut h, _recorder) = open_in_gui(&rt, tmp.path(), &root, prefs);
    h.run();
    h.get_by_label("Rebuild").click();
    h.run_steps(2);
    let note = schemahouse::app::dialogs::EMULATED_NOTE;
    assert!(h.query_by_label(note).is_none(), "SQLite is never emulated");
    let running = h
        .state_mut()
        .state
        .workspace
        .as_mut()
        .and_then(|w| w.build.running.as_mut())
        .expect("a build runs");
    assert!(!running.emulated);
    // What a SQL Server / Oracle build on Apple silicon sets.
    running.emulated = true;
    h.run_steps(2);
    h.get_by_label(note);
}

/// An app on the welcome screen with Settings open.
fn settings_app(rt: &tokio::runtime::Runtime, prefs: Prefs) -> Harness<'static, SchemaHouseApp> {
    let mut state = AppState::new(
        services(
            rt,
            Path::new("."),
            not_running(),
            Arc::new(RecordingBuildRunner::default()),
        ),
        prefs,
    );
    state.settings_open = true;
    let mut h = harness(SchemaHouseApp::with_state(state));
    h.run();
    h
}

#[test]
fn settings_theme_card_sets_the_color_theme_and_restyles() {
    use schemahouse::app::theme::{ColorTheme, tokens};
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut h = settings_app(&rt, Prefs::default());
    // No OS theme in the harness: System mode falls back to light (R2).
    assert_eq!(h.ctx.theme(), egui::Theme::Light);
    let light = h.ctx.style_of(egui::Theme::Light);
    assert_eq!(
        light.visuals.panel_fill,
        tokens(ColorTheme::Blueprint, false).panels
    );
    h.state_mut().state.prefs_dirty = false;

    h.get_by_role_and_label(egui::accesskit::Role::RadioButton, "Graphite")
        .click();
    h.run();
    let s = &h.state().state;
    assert_eq!(s.prefs.color_theme, ColorTheme::Graphite);
    assert!(s.prefs_dirty, "the choice is saved");
    for (slot, dark) in [(egui::Theme::Light, false), (egui::Theme::Dark, true)] {
        let style = h.ctx.style_of(slot);
        let t = tokens(ColorTheme::Graphite, dark);
        assert_eq!(style.visuals.panel_fill, t.panels);
        assert_eq!(style.visuals.hyperlink_color, t.accent);
    }
}

#[test]
fn settings_mode_switch_and_sections_keep_every_control() {
    use egui::accesskit::Role;
    use schemahouse::app::prefs::ThemePref;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut h = settings_app(&rt, Prefs::default());
    h.get_by_label("Renderer");
    h.get_by_label("The renderer change applies at the next launch.");

    h.get_by_role_and_label(Role::RadioButton, "Dark").click();
    h.run();
    assert_eq!(h.state().state.prefs.theme, ThemePref::Dark);
    assert_eq!(h.ctx.theme(), egui::Theme::Dark);

    h.get_by_role_and_label(Role::Button, "Canvas").click();
    h.run();
    h.get_by_label("Mouse wheel");
    h.get_by_label("Show the minimap");
    h.get_by_label("Snap tables to a grid while dragging");

    h.get_by_role_and_label(Role::Button, "Docker").click();
    h.run();
    h.get_by_label("Allow remote Docker engines (tcp:// and ssh:// endpoints)");
    h.get_by_label("I accept the SQL Server container license terms");

    h.get_by_role_and_label(Role::Button, "Trusted folders")
        .click();
    h.run();
    h.get_by_label("None yet.");

    h.get_by_role_and_label(Role::Button, "Done").click();
    h.run();
    assert!(!h.state().state.settings_open);
}

#[test]
fn os_theme_changes_apply_only_in_system_mode() {
    use schemahouse::app::prefs::ThemePref;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let prefs = Prefs {
        theme: ThemePref::Dark,
        ..Prefs::default()
    };
    let mut h = settings_app(&rt, prefs);
    assert_eq!(h.ctx.theme(), egui::Theme::Dark);
    h.input_mut().system_theme = Some(egui::Theme::Light);
    h.run();
    assert_eq!(h.ctx.theme(), egui::Theme::Dark, "Dark ignores the OS");

    h.state_mut().state.prefs.theme = ThemePref::System;
    h.run();
    assert_eq!(h.ctx.theme(), egui::Theme::Light, "System follows the OS");
    h.input_mut().system_theme = Some(egui::Theme::Dark);
    h.run();
    assert_eq!(h.ctx.theme(), egui::Theme::Dark, "and keeps following it");
}

#[test]
fn top_bar_items_do_not_overlap_at_the_minimum_width() {
    use schemahouse::app::MIN_WINDOW_SIZE;
    use schemahouse::app::top_bar::{MORE_ACTIONS, SEARCH_TEXT};
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root, prefs) = prebuilt(&rt);
    for width in [MIN_WINDOW_SIZE[0], 1200.0, 1440.0] {
        let mut state = AppState::new(
            services(
                &rt,
                tmp.path(),
                not_running(),
                Arc::new(RecordingBuildRunner::default()),
            ),
            prefs.clone(),
        );
        state.dispatch(UiAction::OpenPath(root.join("db/migrations")));
        assert!(state.run_until(WAIT, |s| {
            s.busy.is_none() && s.workspace.as_ref().is_some_and(|w| w.doc.is_some())
        }));
        let mut h = sized_harness(
            SchemaHouseApp::with_state(state),
            egui::vec2(width, MIN_WINDOW_SIZE[1]),
        );
        h.run();
        let chip =
            schemahouse::app::top_bar::build_chip(h.state().state.workspace.as_ref().unwrap())
                .label();
        let labels = [
            SEARCH_TEXT,
            chip.as_str(),
            "Rebuild",
            "Ask AI",
            "Export…",
            MORE_ACTIONS,
        ];
        let rects: Vec<(&str, egui::Rect)> = labels
            .iter()
            .map(|l| (*l, h.get_by_label(l).rect()))
            .collect();
        for (i, (a, ra)) in rects.iter().enumerate() {
            assert!(ra.width() > 0.0, "{width}: {a} has no size");
            assert!(ra.right() <= width + 0.5, "{width}: {a} {ra:?} off screen");
            for (b, rb) in &rects[i + 1..] {
                assert!(
                    !ra.intersects(*rb),
                    "{width}: {a} {ra:?} overlaps {b} {rb:?}"
                );
            }
        }
    }
}

#[test]
fn pick_list_shows_refused_folders_as_disabled_rows() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    support::copy_dir(
        &support::fixture_src("layouts").join("sqldelight"),
        &root.join("app"),
    );
    std::fs::create_dir_all(root.join(".git")).unwrap();
    for dir in ["db/migrations", "sql"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(
            root.join(dir).join("001_a.sql"),
            "CREATE TABLE a (id INT);\n",
        )
        .unwrap();
    }
    let mut state = AppState::new(
        services(
            &rt,
            tmp.path(),
            not_running(),
            Arc::new(RecordingBuildRunner::default()),
        ),
        Prefs::default(),
    );
    state.dispatch(UiAction::OpenPath(root));
    assert!(state.run_until(WAIT, |s| s.dialog.is_some()));
    let mut h = harness(SchemaHouseApp::with_state(state));
    h.run();
    h.get_by_label("Which folder holds the migrations?");
    h.get_by_label("Not supported");
    let refused = h.get_by_label("app  (SQLDelight)");
    assert!(refused.accesskit_node().is_disabled());
    let readable = format!(
        "{}  (Plain SQL files)",
        Path::new("db").join("migrations").display()
    );
    assert!(!h.get_by_label(&readable).accesskit_node().is_disabled());
}
