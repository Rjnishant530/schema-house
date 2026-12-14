//! Headless flow tests through the app state machine (no GUI): opening
//! `fixtures/dbmate-sqlite` reaches the first-build state, builds in-process
//! (no Docker) and writes both SchemaHouse files; queued builds; prefs.

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use schemahouse::app::actions::UiAction;
use schemahouse::app::prefs::{MemoryStorage, Prefs, ThemePref};
use schemahouse::app::services::{BuildRunner, RealBuildRunner, RecordingBuildRunner, Services};
use schemahouse::app::state::AppState;
use schemahouse::app::{APP_TITLE, SchemaHouseApp};
use schemahouse::canvas::{AppMetrics, DocCommand, EguiMetrics};
use sh_engine::EngineStatus;
use sh_layout::LayoutScope;
use sh_model::{Dialect, QualifiedName};
use sh_project::{BuildError, BuildMode, OpenOptions, ProjectState};
use support::{fixture, project_state};

const WAIT: Duration = Duration::from_secs(60);

fn services(rt: &tokio::runtime::Runtime, home: &Path, builds: Arc<dyn BuildRunner>) -> Services {
    let mut s = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "test".into(),
        },
        builds,
    );
    s.open_options = OpenOptions {
        home: Some(home.to_path_buf()),
    };
    s
}

fn list_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(list_files(&p));
        } else {
            out.push(p);
        }
    }
    out.sort();
    out
}

#[test]
fn dbmate_sqlite_first_build_writes_both_files_without_docker() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = fixture("dbmate-sqlite");
    let runner = Arc::new(RealBuildRunner {
        session_id: uuid::Uuid::nil(),
    });
    let mut s = AppState::new(services(&rt, tmp.path(), runner), Prefs::default());

    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()), "open finished");
    // A never-opened folder asks first (R10); the dialect came from .env.
    assert_eq!(s.dialog.as_ref().unwrap().kind(), "trust");
    assert!(matches!(
        project_state(&s),
        Some(ProjectState::NeedsTrust { .. })
    ));
    assert!(!root.join("db/migrations/schemahouse.toml").exists());

    s.dispatch(UiAction::TrustFolder);
    let running = s.workspace.as_ref().unwrap().build.running.is_some();
    assert!(running, "the first build starts once the folder is trusted");
    assert!(
        s.run_until(WAIT, |s| {
            s.workspace
                .as_ref()
                .is_some_and(|w| w.snapshot.is_some() && !w.build.is_busy())
        }),
        "first build saved: dialog = {:?}",
        s.dialog.as_ref().map(|d| d.kind())
    );
    let ws = s.workspace.as_ref().unwrap();
    assert!(!ws.not_executed, "SQLite builds execute in-process");
    let schema = ws.schema.as_ref().unwrap();
    assert!(schema.table(&QualifiedName::unqualified("books")).is_some());
    let doc = ws.doc.as_ref().unwrap();
    assert!(
        doc.tables
            .contains_key(&QualifiedName::unqualified("authors"))
    );

    let toml_path = root.join("db/migrations/schemahouse.toml");
    let snap_path = root.join("db/migrations/schemahouse.snapshot.json");
    let toml = std::fs::read_to_string(&toml_path).unwrap();
    assert!(toml.contains("dialect = \"sqlite\""), "{toml}");
    assert!(snap_path.is_file());
    let snap = std::fs::read_to_string(&snap_path).unwrap();
    assert!(
        !snap.contains("library.sqlite3"),
        "no connection details in the snapshot"
    );

    // The follow-up inspect settles on InSync.
    assert!(s.run_until(WAIT, |s| matches!(
        project_state(s),
        Some(ProjectState::InSync)
    )));

    // A layout edit is autosaved (flushed with the save shortcut).
    let authors = QualifiedName::unqualified("authors");
    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(authors.clone(), 4321, 1234)],
    }));
    s.dispatch(UiAction::SaveNow);
    assert!(s.run_until(WAIT, |s| !s.workspace.as_ref().unwrap().autosave.is_dirty()));
    let toml = std::fs::read_to_string(&toml_path).unwrap();
    assert!(toml.contains("x = 4321"), "{toml}");

    // Undo restores the previous position.
    s.dispatch(UiAction::Undo);
    let l = &s.workspace.as_ref().unwrap().doc.as_ref().unwrap().tables[&authors];
    assert_ne!((l.x, l.y), (4321, 1234));
}

#[test]
fn second_build_is_queued_not_run_in_parallel() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = fixture("dbmate-sqlite");
    let recorder = RecordingBuildRunner::default();
    let mut prefs = Prefs::default();
    // Trust the folder up front: open goes straight to the first build.
    let key_folder =
        sh_sources::SourceFolder::open_with_home(&root.join("db/migrations"), Some(tmp.path()))
            .unwrap();
    prefs
        .trust
        .trusted_folders
        .insert(key_folder.dir().to_string_lossy().into_owned());
    let mut s = AppState::new(services(&rt, tmp.path(), Arc::new(recorder.clone())), prefs);
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |_| !recorder.recorded().is_empty()));
    assert_eq!(recorder.recorded().len(), 1);

    s.dispatch(UiAction::Rebuild);
    s.dispatch(UiAction::Rebuild);
    assert_eq!(recorder.recorded().len(), 1, "only one build at a time");
    assert_eq!(
        s.workspace.as_ref().unwrap().build.queued,
        Some(BuildMode::Auto)
    );

    // The first one ends (cancelled): the queued one starts.
    let id = recorder.recorded()[0].id;
    s.handle_event(schemahouse::app::AppEvent::BuildFinished {
        id,
        outcome: Err(BuildError::Cancelled),
    });
    assert_eq!(recorder.recorded().len(), 2);
    assert!(s.workspace.as_ref().unwrap().build.queued.is_none());
}

#[test]
fn prefs_survive_restart_and_stay_out_of_the_project() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = fixture("dbmate-sqlite");
    let before = list_files(&root);
    let recorder = RecordingBuildRunner::default();
    let mut app = SchemaHouseApp::with_state(AppState::new(
        services(&rt, tmp.path(), Arc::new(recorder.clone())),
        Prefs::default(),
    ));
    app.state.dispatch(UiAction::SetTheme(ThemePref::Dark));
    app.state
        .dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(app.state.run_until(WAIT, |s| s.dialog.is_some()));
    app.state.dispatch(UiAction::TrustFolder);
    app.state.dispatch(UiAction::AlwaysRunNewMigrations);
    assert!(!recorder.recorded().is_empty());

    let mut storage = MemoryStorage::default();
    eframe::App::save(&mut app, &mut storage);
    drop(app);

    // "Restart": a fresh app from the same storage.
    let restored = Prefs::load(&storage);
    assert_eq!(restored.theme, ThemePref::Dark);
    assert_eq!(restored.trust.trusted_folders.len(), 1);
    assert_eq!(restored.trust.auto_run.len(), 1);
    assert_eq!(restored.recent_projects.len(), 1);
    let app2 = SchemaHouseApp::with_state(AppState::new(
        services(&rt, tmp.path(), Arc::new(RecordingBuildRunner::default())),
        restored.clone(),
    ));
    assert_eq!(app2.state.prefs, restored);

    // Nothing was written into the project folder (no build ran: recorder).
    assert_eq!(list_files(&root), before);
    for f in list_files(tmp.path()) {
        let text = std::fs::read_to_string(&f).unwrap_or_default();
        assert!(!text.contains("trusted_folders"), "{}", f.display());
    }
    assert_eq!(APP_TITLE, "SchemaHouse");
}

/// Opens the fixture with the real (in-process SQLite) runner, trusts it and
/// waits for the first build to be saved and the status to settle.
/// `metrics`: what the canvas measures with (the first frame's egui
/// metrics); `None` keeps the approximate pre-frame ones.
fn built_state(
    rt: &tokio::runtime::Runtime,
    tmp: &Path,
    root: &Path,
    metrics: Option<AppMetrics>,
) -> AppState {
    let runner = Arc::new(RealBuildRunner {
        session_id: uuid::Uuid::nil(),
    });
    let mut s = AppState::new(services(rt, tmp, runner), Prefs::default());
    if let Some(m) = metrics {
        s.metrics = m;
    }
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()));
    s.dispatch(UiAction::TrustFolder);
    assert!(s.run_until(WAIT, |s| {
        matches!(project_state(s), Some(ProjectState::InSync))
            && s.workspace
                .as_ref()
                .is_some_and(|w| w.snapshot.is_some() && !w.build.is_busy())
    }));
    s
}

#[test]
fn new_migration_run_preview_apply_reconciles_and_fences_undo() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = fixture("dbmate-sqlite");
    let mut s = built_state(&rt, tmp.path(), &root, None);
    let authors = QualifiedName::unqualified("authors");
    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(authors.clone(), 777, 888)],
    }));
    assert!(s.workspace.as_ref().unwrap().history.can_undo());

    std::fs::write(
        root.join("db/migrations/20240301090000_audit.sql"),
        "-- migrate:up\nCREATE TABLE audit_log (id INTEGER PRIMARY KEY, author_id INTEGER REFERENCES authors (id));\nCREATE INDEX audit_author_idx ON audit_log (author_id);\n-- migrate:down\nDROP TABLE audit_log;\n",
    )
    .unwrap();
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
        Some(schemahouse::app::dialogs::Dialog::DiffPreview(d)) => {
            let lines = d.preview.summary(&d.accepted).lines;
            assert!(
                lines
                    .iter()
                    .any(|l| l.contains("Add table") && l.contains("audit_log")),
                "{lines:?}"
            );
            d.accepted.clone()
        }
        _ => unreachable!(),
    };
    s.dispatch(UiAction::ApplyUpdate(accepted));
    assert!(s.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .is_some_and(|w| !w.applying && !w.build.is_busy())
            && matches!(project_state(s), Some(ProjectState::InSync))
    }));
    let ws = s.workspace.as_ref().unwrap();
    let doc = ws.doc.as_ref().unwrap();
    let audit = QualifiedName::unqualified("audit_log");
    assert!(doc.tables.contains_key(&audit), "new table placed");
    assert_eq!(
        (doc.tables[&authors].x, doc.tables[&authors].y),
        (777, 888),
        "existing tables keep their position"
    );
    assert!(!ws.history.can_undo(), "reconcile is an undo fence");
    let toml = std::fs::read_to_string(root.join("db/migrations/schemahouse.toml")).unwrap();
    assert!(toml.contains("audit_log"), "{toml}");
    let snap =
        std::fs::read_to_string(root.join("db/migrations/schemahouse.snapshot.json")).unwrap();
    assert!(snap.contains("20240301090000"));
}

#[test]
fn conflicted_toml_opens_resolver_and_use_mine_resolves() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = fixture("dbmate-sqlite");
    let s = built_state(&rt, tmp.path(), &root, None);
    let prefs = s.prefs.clone();
    drop(s);
    let toml_path = root.join("db/migrations/schemahouse.toml");
    let text = std::fs::read_to_string(&toml_path).unwrap();
    // Wrap the authors block in conflict markers with a different x on "theirs".
    let start = text
        .find("\"authors\"]")
        .and_then(|i| text[..i].rfind("[tables."))
        .expect("authors block");
    let end = text[start..]
        .find("\n\n")
        .map_or(text.len(), |i| start + i + 1);
    let ours = &text[start..end];
    let theirs = ours.replacen("x = ", "x = 9", 1);
    let conflicted = format!(
        "{}<<<<<<< HEAD\n{}=======\n{}>>>>>>> other-branch\n{}",
        &text[..start],
        ours,
        theirs,
        &text[end..]
    );
    std::fs::write(&toml_path, conflicted).unwrap();

    let mut s = AppState::new(
        services(&rt, tmp.path(), Arc::new(RecordingBuildRunner::default())),
        prefs,
    );
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()));
    assert_eq!(s.dialog.as_ref().unwrap().kind(), "conflict");
    let backups: Vec<_> = std::fs::read_dir(root.join("db/migrations"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".conflict-"))
        .collect();
    assert_eq!(backups.len(), 1, "a backup exists before any choice");

    s.dispatch(UiAction::ResolveDiagram(
        schemahouse::app::actions::DiagramChoice::UseMine,
    ));
    assert!(s.run_until(WAIT, |s| matches!(
        project_state(s),
        Some(ProjectState::InSync)
    )));
    let resolved = std::fs::read_to_string(&toml_path).unwrap();
    assert!(!resolved.contains("<<<<<<<"));
    assert_eq!(resolved, text, "mine = the original side");
}

#[test]
fn paste_sql_parses_into_a_standalone_document_without_docker() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut svc = services(
        &rt,
        tmp.path(),
        Arc::new(RealBuildRunner {
            session_id: uuid::Uuid::nil(),
        }),
    );
    let dialogs = schemahouse::app::services::ScriptedDialogs::default();
    dialogs
        .folders
        .lock()
        .unwrap()
        .push_back(tmp.path().to_path_buf());
    svc.dialogs = Box::new(dialogs);
    let mut s = AppState::new(svc, Prefs::default());
    s.dispatch(UiAction::ShowPasteSql);
    s.dispatch(UiAction::CreateFromPaste {
        name: "shop".into(),
        dialect: sh_model::Dialect::PostgreSql,
        ddl: "CREATE TABLE customers (id int PRIMARY KEY);\nCREATE TABLE orders (id int PRIMARY KEY, customer_id int REFERENCES customers (id));\n".into(),
        verify: false,
    });
    assert!(s.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .is_some_and(|w| w.schema.is_some() && !w.build.is_busy())
    }));
    let ws = s.workspace.as_ref().unwrap();
    assert!(ws.not_executed, "parsed, not executed");
    assert_eq!(ws.doc.as_ref().unwrap().tables.len(), 2);
    let file = tmp.path().join("shop.schemahouse.toml");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("CREATE TABLE orders"), "{text}");
    assert!(text.contains("[tables."), "layout saved: {text}");
}

/// A context with the app fonts installed and one pass run, so
/// `EguiMetrics` measures with the canvas' real fonts.
fn frame_metrics() -> AppMetrics {
    let ctx = eframe::egui::Context::default();
    schemahouse::app::fonts::install(&ctx);
    let mut out = ctx.run_ui(eframe::egui::RawInput::default(), |_| {});
    out.textures_delta.clear();
    AppMetrics::Egui(EguiMetrics::new(ctx))
}

/// Table positions of the open diagram.
fn positions(s: &AppState) -> BTreeMap<QualifiedName, (i32, i32)> {
    s.workspace
        .as_ref()
        .unwrap()
        .doc
        .as_ref()
        .unwrap()
        .tables
        .iter()
        .map(|(q, l)| (q.clone(), (l.x, l.y)))
        .collect()
}

/// KTD1: a build applied before the first frame (approximate metrics) and
/// one applied after it (egui metrics) persist the same coordinates: the
/// canonical placement's.
#[test]
fn first_build_coordinates_do_not_depend_on_the_frame_metrics() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp_a, root_a) = fixture("dbmate-sqlite");
    let before_frame = built_state(&rt, tmp_a.path(), &root_a, None);
    assert!(!before_frame.metrics.is_egui());
    let (tmp_b, root_b) = fixture("dbmate-sqlite");
    let after_frame = built_state(&rt, tmp_b.path(), &root_b, Some(frame_metrics()));
    assert!(after_frame.metrics.is_egui());

    assert_eq!(positions(&before_frame), positions(&after_frame));
    let toml = |root: &Path| std::fs::read(root.join("db/migrations/schemahouse.toml")).unwrap();
    assert_eq!(toml(&root_a), toml(&root_b), "the same bytes are written");

    let ws = before_frame.workspace.as_ref().unwrap();
    let doc = ws.doc.as_ref().unwrap();
    let canonical = sh_project::first_build_doc(
        &doc.source.adapter,
        Dialect::Sqlite,
        None,
        ws.schema.as_ref().unwrap(),
        &sh_pipeline::canonical_placer(),
    );
    let expected: BTreeMap<QualifiedName, (i32, i32)> = canonical
        .tables
        .iter()
        .map(|(q, l)| (q.clone(), (l.x, l.y)))
        .collect();
    assert_eq!(positions(&before_frame), expected);
}

/// KTD1: Arrange proposes the canonical layered layout, whatever metrics
/// the canvas draws with.
#[test]
fn arrange_proposes_the_canonical_layered_layout() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    for metrics in [None, Some(frame_metrics())] {
        let (tmp, root) = fixture("dbmate-sqlite");
        let mut s = built_state(&rt, tmp.path(), &root, metrics);
        s.dispatch(UiAction::Doc(DocCommand::MoveTables {
            moves: vec![(QualifiedName::unqualified("authors"), 2000, 900)],
        }));
        s.dispatch(UiAction::Arrange(LayoutScope::All));
        assert!(s.run_until(WAIT, |s| s.arrange.is_some()));

        let ws = s.workspace.as_ref().unwrap();
        let expected = sh_pipeline::canonical_layout(
            ws.schema.as_ref().unwrap(),
            ws.doc.as_ref().unwrap(),
            &LayoutScope::All,
        )
        .unwrap();
        let egui = s.metrics.is_egui();
        assert_eq!(
            s.arrange.as_ref().unwrap().positions,
            expected.positions,
            "egui metrics: {egui}"
        );
    }
}

/// The three SchemaHouse files of `root`'s migrations folder.
fn schemahouse_bytes(root: &Path) -> Vec<(String, Vec<u8>)> {
    support::SCHEMAHOUSE_FILES
        .iter()
        .map(|f| {
            let bytes = std::fs::read(root.join("db/migrations").join(f)).unwrap();
            (f.to_string(), bytes)
        })
        .collect()
}

/// Characterization of the app's Run then Apply (KTD4, R7, AE1): a committed
/// diagram lacking one table's layout, then a migration that drops one table
/// and adds another. The app's "Run" then "Apply" with the preview's default
/// selections and the pipeline's build-and-apply (the CLI's path) write the
/// same bytes.
#[test]
fn app_run_and_apply_bytes_equal_the_pipeline_build_and_apply() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = fixture("dbmate-sqlite");
    drop(built_state(&rt, tmp.path(), &root, None));

    // The committed toml lacks `authors`; a second clone gets the same files.
    let toml_path = root.join("db/migrations/schemahouse.toml");
    let mut doc =
        sh_model::DiagramDoc::from_toml_str(&std::fs::read_to_string(&toml_path).unwrap()).unwrap();
    doc.tables.remove(&QualifiedName::unqualified("authors"));
    std::fs::write(&toml_path, doc.to_toml_string()).unwrap();
    let (cli_tmp, cli_root) = fixture("dbmate-sqlite");
    for (name, bytes) in schemahouse_bytes(&root) {
        std::fs::write(cli_root.join("db/migrations").join(name), bytes).unwrap();
    }
    let migration = "-- migrate:up\nDROP TABLE book_tags;\nCREATE TABLE audit_log (id INTEGER PRIMARY KEY, author_id INTEGER REFERENCES authors (id));\n-- migrate:down\nSELECT 1;\n";
    for r in [&root, &cli_root] {
        std::fs::write(r.join("db/migrations/20240301090000_audit.sql"), migration).unwrap();
    }

    // The app: open, trust, Run, Apply with the default selections.
    let runner = Arc::new(RealBuildRunner {
        session_id: uuid::Uuid::nil(),
    });
    let mut s = AppState::new(services(&rt, tmp.path(), runner), Prefs::default());
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()));
    s.dispatch(UiAction::TrustFolder);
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
    assert!(s.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .is_some_and(|w| !w.applying && !w.build.is_busy())
            && matches!(project_state(s), Some(ProjectState::InSync))
    }));

    // The pipeline, as `schemahouse-cli build` runs it.
    let registry = sh_sources::default_registry();
    let options = OpenOptions {
        home: Some(cli_tmp.path().to_path_buf()),
    };
    let sh_pipeline::ReadStatus::Opened(committed) =
        sh_pipeline::read_status(&cli_root.join("db/migrations"), &registry, &options).unwrap()
    else {
        panic!("not opened")
    };
    let mut prefs = sh_project::TrustPrefs::new();
    prefs.trust_folder(committed.project.key());
    let out = rt.block_on(sh_pipeline::build_and_apply(
        &committed,
        committed.document().as_ref(),
        &registry,
        &prefs,
        &sh_pipeline::MaintainOptions::default(),
        &sh_pipeline::EngineSettings::app(uuid::Uuid::nil(), false),
        &sh_project::CancelToken::new(),
        |_| {},
    ));
    assert!(
        matches!(out, sh_pipeline::MaintainOutcome::Written { .. }),
        "{out:?}"
    );

    let app = schemahouse_bytes(&root);
    let cli = schemahouse_bytes(&cli_root);
    for ((name, a), (_, c)) in app.iter().zip(&cli) {
        assert!(
            a == c,
            "{name} differs:\n--- app\n{}\n--- pipeline\n{}",
            String::from_utf8_lossy(a),
            String::from_utf8_lossy(c)
        );
    }
    let toml = String::from_utf8_lossy(&app[0].1).into_owned();
    assert!(
        toml.contains("audit_log") && !toml.contains("book_tags"),
        "{toml}"
    );
}
