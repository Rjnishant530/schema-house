//! Shared fixture helpers for the app integration tests.
//!
//! Fixtures are copied without SchemaHouse's own files: a developer may
//! have opened a fixture folder in the app, which leaves an untracked
//! `schemahouse.toml` / `schemahouse.snapshot.json` behind. Tests that need
//! those files create them with [`first_build_parse_only`], the way a fresh
//! user without Docker gets them.

#![allow(dead_code)]

use eframe::egui;
use egui_kittest::Harness;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use schemahouse::app::actions::UiAction;
use schemahouse::app::dialogs::Dialog;
use schemahouse::app::events::EventSender;
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{
    BuildRequest, BuildRunner, RealBuildRunner, Services, needs_docker,
};
use schemahouse::app::state::AppState;
use schemahouse::app::{AppEvent, SchemaHouseApp};
use sh_engine::EngineStatus;
use sh_model::Dialect;
use sh_project::{BuildError, EngineUnavailableReason, OpenOptions, ProjectState};

const WAIT: Duration = Duration::from_secs(60);

/// The files SchemaHouse writes next to the migrations; never copied from
/// the repository's fixtures.
pub const SCHEMAHOUSE_FILES: [&str; 3] = [
    "schemahouse.toml",
    "schemahouse.snapshot.json",
    "schemahouse.dbml",
];

/// The open project's state (`None` without a project).
pub fn project_state(s: &AppState) -> Option<ProjectState> {
    s.workspace
        .as_ref()
        .and_then(|w| w.project())
        .map(|p| p.status.state.clone())
}

/// The repository's `fixtures/<name>`.
pub fn fixture_src(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
}

/// Copies `src` to `dst` recursively, leaving out [`SCHEMAHOUSE_FILES`].
pub fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for e in std::fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        let to = dst.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to);
        } else if !SCHEMAHOUSE_FILES.iter().any(|n| e.file_name() == *n) {
            std::fs::copy(e.path(), &to).unwrap();
        }
    }
}

/// `<tmp>/proj` = a copy of `fixtures/<name>` without SchemaHouse files
/// and without `.git`.
pub fn fixture_no_git(name: &str) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    copy_dir(&fixture_src(name), &root);
    (tmp, root)
}

/// `<tmp>/proj` = a copy of `fixtures/<name>` without SchemaHouse files,
/// with a `.git` folder.
pub fn fixture(name: &str) -> (tempfile::TempDir, PathBuf) {
    let (tmp, root) = fixture_no_git(name);
    std::fs::create_dir_all(root.join(".git")).unwrap();
    (tmp, root)
}

/// An app harness at `size`: fonts and theme are installed before the first
/// frame, as `SchemaHouseApp::new` does in the real app, so the first `run()`
/// does not spend steps settling them. Background build events and window
/// fade-ins can still need a few frames.
pub fn app_harness(app: SchemaHouseApp, size: egui::Vec2) -> Harness<'static, SchemaHouseApp> {
    let theme = app.state.prefs.color_theme;
    Harness::builder()
        .with_size(size)
        .with_max_steps(12)
        .with_context_setup(move |ctx| {
            schemahouse::app::fonts::install(ctx);
            schemahouse::app::theme::install(ctx, theme);
        })
        .build_ui_state(|ui, app: &mut SchemaHouseApp| app.show(ui), app)
}

/// Fake services whose Docker engine is `docker`, with project discovery
/// capped at `home`.
pub fn fake_services_with(
    rt: &tokio::runtime::Runtime,
    home: &Path,
    docker: EngineStatus,
    builds: Arc<dyn BuildRunner>,
) -> Services {
    let mut s = Services::fake(rt.handle().clone(), docker, builds);
    s.open_options = OpenOptions {
        home: Some(home.to_path_buf()),
    };
    s
}

/// [`fake_services_with`] and a Docker engine that is not running.
pub fn fake_services(
    rt: &tokio::runtime::Runtime,
    home: &Path,
    builds: Arc<dyn BuildRunner>,
) -> Services {
    fake_services_with(
        rt,
        home,
        EngineStatus::NotRunning {
            detail: "the Docker engine does not answer".into(),
        },
        builds,
    )
}

/// A build runner for a machine without Docker: server-dialect `Auto`
/// builds fail with "Docker is not running" (whether or not Docker runs
/// here); everything else (parse-only, SQLite) runs for real, in-process.
pub struct NoDockerBuildRunner(RealBuildRunner);

impl Default for NoDockerBuildRunner {
    fn default() -> Self {
        NoDockerBuildRunner(RealBuildRunner {
            session_id: uuid::Uuid::nil(),
        })
    }
}

impl BuildRunner for NoDockerBuildRunner {
    fn start(&self, request: BuildRequest, events: EventSender, runtime: &tokio::runtime::Handle) {
        if needs_docker(request.input.dialect, request.mode) {
            events.send(AppEvent::BuildFinished {
                id: request.id,
                outcome: Err(BuildError::EngineUnavailable {
                    reason: EngineUnavailableReason::NotRunning,
                    detail: "no Docker in this test".into(),
                }),
            });
        } else {
            self.0.start(request, events, runtime);
        }
    }
}

/// Runs the app's first-build path for the project in `root/db/migrations`
/// as a fresh user without Docker would: open, pick the dialect if asked,
/// trust the folder, the database build fails, "Show parse-only diagram"
/// (and "Save parse-only diagram" if the result was kept back). Afterwards
/// both SchemaHouse files exist and the project is in sync. `home` is the
/// project-discovery ceiling (the temp dir).
pub fn first_build_parse_only(rt: &tokio::runtime::Runtime, home: &Path, root: &Path) {
    first_build_parse_only_at(rt, home, &root.join("db/migrations"));
}

/// [`first_build_parse_only`] for the project opened at `open` (any
/// layout). Returns the folder SchemaHouse's files were written to.
pub fn first_build_parse_only_at(
    rt: &tokio::runtime::Runtime,
    home: &Path,
    open: &Path,
) -> PathBuf {
    let mut services = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "no Docker in this test".into(),
        },
        Arc::new(NoDockerBuildRunner::default()),
    );
    services.open_options = OpenOptions {
        home: Some(home.to_path_buf()),
    };
    let mut s = AppState::new(services, Prefs::default());
    s.dispatch(UiAction::OpenPath(open.to_path_buf()));
    assert!(s.run_until(WAIT, |s| s.busy.is_none() && s.dialog.is_some()));
    if let Some(Dialog::Dialect { candidates }) = &s.dialog {
        let d = if candidates.contains(&Dialect::PostgreSql) {
            Dialect::PostgreSql
        } else {
            candidates[0]
        };
        s.dispatch(UiAction::SetDialect(d));
        assert!(s.run_until(WAIT, |s| s.busy.is_none() && s.dialog.is_some()));
    }
    if matches!(s.dialog, Some(Dialog::Trust { .. })) {
        s.dispatch(UiAction::TrustFolder);
    }
    // Without Docker the database build fails and offers parse-only.
    assert!(
        s.run_until(WAIT, |s| matches!(
            &s.dialog,
            Some(Dialog::BuildError(v)) if v.offers_parse_only
        )),
        "expected the build error offering parse-only, got {:?}",
        s.dialog.as_ref().map(Dialog::kind)
    );
    s.dispatch(UiAction::BuildParseOnly);
    assert!(s.run_until(WAIT, |s| s.workspace.as_ref().is_some_and(|w| {
        w.schema.is_some() && !w.build.is_busy() && !w.build.post
    })));
    if s.workspace
        .as_ref()
        .is_some_and(|w| w.unsaved_parse_only.is_some())
    {
        s.dispatch(UiAction::SaveParseOnly);
        assert!(s.run_until(WAIT, |s| {
            s.workspace
                .as_ref()
                .is_some_and(|w| w.unsaved_parse_only.is_none() && w.snapshot.is_some())
        }));
    }
    let ws = s.workspace.as_ref().unwrap();
    assert!(ws.snapshot.is_some(), "the snapshot was saved");
    let folder = ws.project().unwrap().project.files().dir().to_path_buf();
    for f in SCHEMAHOUSE_FILES {
        assert!(folder.join(f).is_file(), "{f} was written");
    }
    let status = ws
        .project()
        .unwrap()
        .project
        .inspect(&sh_sources::default_registry(), &s.prefs.trust);
    assert!(
        matches!(
            status.as_ref().map(|st| &st.state),
            Ok(ProjectState::InSync)
        ),
        "the project is in sync after its first build"
    );
    folder
}
