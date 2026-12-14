//! Safety checks at the app edge:
//!
//! - #13 (KTD12, CWE-427): AI CLIs inside the opened project are never probed
//!   or run, and the app hands the project's repo bound to the AI service.
//! - #16 (R10): quitting cancels in-flight builds and AI calls and removes
//!   this session's containers before the tokio runtime shuts down.
//!
//! The CLI tests use tiny scripts named like the Claude CLI that write a
//! marker file when they run. The Docker test is `#[ignore]`d and needs
//! `SCHEMAHOUSE_DOCKER_TESTS=1`.

mod support;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use schemahouse::app::actions::UiAction;
use schemahouse::app::ai_consent;
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{
    AiJob, AiProbe, BoxFuture, RealAi, RealBuildRunner, Services, SessionBuildRunner,
    SessionSweeper, ShutdownReport, is_own_session, stop_session,
};
use schemahouse::app::state::AppState;
use sh_ai::{
    AiError, AiFeature, Arrangement, ArrangementGroup, ArrangementPayload, Availability,
    ConsentRecord, ProviderId, ProviderStatus,
};
use sh_engine::EngineStatus;
use sh_model::{Column, QualifiedName, SchemaModel, Table};
use sh_project::{CancelToken, OpenOptions};
use support::fixture;
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(60);

// ------------------------------------------------------------------ helpers

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap()
}

/// A fake `claude` CLI in `dir` that records each run in `marker` and then
/// (optionally) waits ~30 s.
fn fake_claude(dir: &Path, marker: &Path, slow: bool) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    #[cfg(windows)]
    {
        let path = dir.join("claude.cmd");
        let wait = if slow {
            "ping -n 31 127.0.0.1 >nul\r\n"
        } else {
            ""
        };
        std::fs::write(
            &path,
            format!(
                "@echo off\r\necho ran>>\"{}\"\r\n{wait}echo claude 1.0.0\r\n",
                marker.display()
            ),
        )
        .unwrap();
        path
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("claude");
        let wait = if slow { "sleep 30\n" } else { "" };
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\necho ran >> '{}'\n{wait}echo 'claude 1.0.0'\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

fn payload() -> ArrangementPayload {
    let mut s = SchemaModel::new();
    let mut t = Table::new(QualifiedName::new("public", "customers"));
    t.columns.push(Column::new("id", "integer"));
    s.insert_table(t);
    ArrangementPayload::from_schema(&s, |_| true)
}

fn arrange_consent(key: &str) -> Vec<ConsentRecord> {
    vec![ConsentRecord::grant(
        ProviderId::Claude,
        key,
        AiFeature::Arrange,
        None,
    )]
}

fn claude_status(list: &[ProviderStatus]) -> &ProviderStatus {
    list.iter()
        .find(|s| s.provider == ProviderId::Claude)
        .expect("claude is always listed")
}

// ------------------------------------------------- #13: AI CLI inside project

#[test]
fn probe_refuses_a_cli_found_only_inside_the_opened_project() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("repo");
    let marker = tmp.path().join("ran.txt");
    let bin = project.join("bin");
    fake_claude(&bin, &marker, false);

    // The PATH has an absolute entry inside the repo (direnv `PATH_add bin`).
    let ai = RealAi::with_path(bin.clone().into_os_string());
    ai.set_project_root(Some(&project));
    let list = ai.providers();

    let claude = claude_status(&list);
    assert_eq!(claude.binary, None, "a planted repo binary is not resolved");
    match &claude.availability {
        Availability::Unavailable { reason } => {
            assert!(reason.contains("inside the opened project"), "{reason}")
        }
        other => panic!("expected unavailable, got {other:?}"),
    }
    assert!(
        !marker.exists(),
        "the planted CLI was executed by the probe"
    );
}

#[test]
fn probe_still_finds_a_cli_outside_the_opened_project() {
    // Control for the test above: the fake CLI is a valid CLI candidate.
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let marker = tmp.path().join("ran.txt");
    let bin = tmp.path().join("tools");
    let cli = fake_claude(&bin, &marker, false);

    let ai = RealAi::with_path(bin.into_os_string());
    ai.set_project_root(Some(&project));
    let list = ai.providers();
    assert_eq!(claude_status(&list).binary.as_deref(), Some(cli.as_path()));
}

#[test]
fn ai_call_refuses_a_cli_inside_the_opened_project() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("repo");
    let marker = tmp.path().join("ran.txt");
    let bin = project.join("bin");
    // The binary was resolved earlier (cached provider status), e.g. before
    // this project was opened.
    let cli = fake_claude(&bin, &marker, false);

    let ai = RealAi::with_path(bin.into_os_string());
    let consents = arrange_consent("key");
    let cancel = sh_ai::CancelToken::new();
    let job = AiJob {
        provider: ProviderId::Claude,
        binary: &cli,
        consents: &consents,
        project_key: "key",
        project_root: Some(&project),
        cancel: &cancel,
    };
    let err = ai.arrange(&job, &payload()).unwrap_err();
    match &err {
        AiError::NotFound { provider, reason } => {
            assert_eq!(*provider, ProviderId::Claude);
            assert!(reason.contains("inside the opened project"), "{reason}");
        }
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert!(!marker.exists(), "the planted CLI was executed");
}

/// Records what the app tells the AI service.
#[derive(Default)]
struct RootRecordingAi {
    roots: Mutex<Vec<Option<PathBuf>>>,
    job_roots: Mutex<Vec<Option<PathBuf>>>,
}

impl AiProbe for RootRecordingAi {
    fn providers(&self) -> Vec<ProviderStatus> {
        vec![ProviderStatus {
            provider: ProviderId::Claude,
            binary: Some(PathBuf::from("C:/fake/bin/claude.exe")),
            probe: None,
            availability: Availability::Experimental {
                reason: "test".into(),
            },
        }]
    }

    fn set_project_root(&self, root: Option<&Path>) {
        self.roots.lock().unwrap().push(root.map(Path::to_path_buf));
    }

    fn arrange(&self, job: &AiJob<'_>, p: &ArrangementPayload) -> Result<Arrangement, AiError> {
        self.job_roots
            .lock()
            .unwrap()
            .push(job.project_root.map(Path::to_path_buf));
        Ok(Arrangement {
            groups: vec![ArrangementGroup {
                name: "All".into(),
                tables: p.tables.iter().map(QualifiedName::from).collect(),
                order: Some(0),
            }],
        })
    }
}

#[test]
fn the_app_passes_the_open_projects_repo_bound_to_the_ai_service() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = fixture("dbmate-sqlite");
    let fake = Arc::new(RootRecordingAi::default());
    let mut services = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "test".into(),
        },
        Arc::new(RealBuildRunner {
            session_id: Uuid::nil(),
        }),
    );
    services.open_options = OpenOptions {
        home: Some(tmp.path().to_path_buf()),
    };
    services.ai = fake.clone();
    let mut prefs = Prefs::default();
    prefs.ai.experimental_opt_in = vec![ProviderId::Claude];
    let mut s = AppState::new(services, prefs);

    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()), "open finished");
    s.dispatch(UiAction::TrustFolder);
    assert!(
        s.run_until(WAIT, |s| s
            .workspace
            .as_ref()
            .is_some_and(|w| w.doc.is_some() && !w.build.is_busy())),
        "first build finished"
    );

    // Providers probed for "no project" are dropped once a project is open.
    s.ai_providers = Some(fake.providers());
    s.sync_ai_project_root();
    assert!(s.ai_providers.is_none(), "stale provider list kept");
    let told = fake.roots.lock().unwrap().clone();
    let last = told.last().cloned().flatten().expect("root handed over");
    assert_eq!(
        canonical(&last),
        canonical(&root),
        "the repo bound, not the folder"
    );
    assert_eq!(
        s.ai_project_root().map(|p| canonical(&p)),
        Some(canonical(&root))
    );

    // The AI call carries the same root.
    let key = s.project_key_string().unwrap();
    ai_consent::grant(&mut s.prefs, ProviderId::Claude, &key, AiFeature::Arrange);
    s.dispatch(UiAction::AiArrange);
    assert!(
        s.run_until(WAIT, |s| s.arrange.is_some()),
        "arrangement shown"
    );
    let jobs = fake.job_roots.lock().unwrap().clone();
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        jobs[0].as_deref().map(canonical),
        Some(canonical(&root)),
        "the AI call knows the project"
    );

    // Closing the project clears it again.
    s.dispatch(UiAction::CloseProject);
    s.sync_ai_project_root();
    assert_eq!(fake.roots.lock().unwrap().last().cloned(), Some(None));
}

// ------------------------------------------------- #16: quitting mid-build

#[derive(Default)]
struct FakeSweeper {
    calls: Mutex<Vec<(Uuid, bool)>>,
}

impl SessionSweeper for FakeSweeper {
    fn sweep(&self, session_id: Uuid, allow_remote: bool) -> BoxFuture<Result<usize, String>> {
        self.calls.lock().unwrap().push((session_id, allow_remote));
        Box::pin(async { Ok(2) })
    }
}

#[test]
fn shutdown_cancels_builds_then_removes_this_sessions_containers() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let session = Uuid::new_v4();
    let sweeper = Arc::new(FakeSweeper::default());
    let runner = SessionBuildRunner::with_sweeper(session, sweeper.clone());

    // A build that cleans up when cancelled (the session's finish()).
    let cleaned = Arc::new(AtomicUsize::new(0));
    let polite = CancelToken::new();
    let task = {
        let (cancel, cleaned) = (polite.clone(), cleaned.clone());
        rt.spawn(async move {
            cancel.cancelled().await;
            cleaned.fetch_add(1, Ordering::SeqCst);
        })
    };
    runner.track(polite.clone(), task);
    // A build stuck in a long unit that ignores the token.
    let stuck = CancelToken::new();
    runner.track(
        stuck.clone(),
        rt.spawn(async { tokio::time::sleep(Duration::from_secs(600)).await }),
    );
    runner.note_docker_build(false);

    let ai = RealAi::default();
    let started = Instant::now();
    let report = rt.block_on(stop_session(&runner, &ai, Duration::from_millis(300)));
    assert!(started.elapsed() < Duration::from_secs(5), "bounded");

    assert!(polite.is_cancelled() && stuck.is_cancelled());
    assert_eq!(
        cleaned.load(Ordering::SeqCst),
        1,
        "graceful cleanup ran first"
    );
    assert_eq!(
        report,
        ShutdownReport {
            ai_cancelled: 0,
            builds_cancelled: 2,
            builds_aborted: 1,
            swept: Some(Ok(2)),
        }
    );
    assert_eq!(*sweeper.calls.lock().unwrap(), vec![(session, false)]);
}

#[test]
fn shutdown_without_a_docker_build_never_contacts_docker() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let sweeper = Arc::new(FakeSweeper::default());
    let runner = SessionBuildRunner::with_sweeper(Uuid::new_v4(), sweeper.clone());
    let report = rt.block_on(stop_session(
        &runner,
        &RealAi::default(),
        Duration::from_millis(100),
    ));
    assert_eq!(report, ShutdownReport::default());
    assert!(sweeper.calls.lock().unwrap().is_empty());
}

#[test]
fn shutdown_kills_an_ai_call_in_flight() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("repo");
    std::fs::create_dir_all(&project).unwrap();
    let marker = tmp.path().join("ran.txt");
    let bin = tmp.path().join("tools");
    let cli = fake_claude(&bin, &marker, true);
    let ai = Arc::new(RealAi::with_path(bin.into_os_string()));

    let call = {
        let ai = ai.clone();
        std::thread::spawn(move || {
            let consents = arrange_consent("key");
            let cancel = sh_ai::CancelToken::new();
            let job = AiJob {
                provider: ProviderId::Claude,
                binary: &cli,
                consents: &consents,
                project_key: "key",
                project_root: Some(&project),
                cancel: &cancel,
            };
            ai.arrange(&job, &payload())
        })
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "the fake CLI never started");
        std::thread::sleep(Duration::from_millis(20));
    }

    let rt = tokio::runtime::Runtime::new().unwrap();
    let runner = SessionBuildRunner::with_sweeper(Uuid::new_v4(), Arc::new(FakeSweeper::default()));
    let started = Instant::now();
    let report = rt.block_on(stop_session(&runner, &ai, Duration::from_millis(100)));
    assert_eq!(report.ai_cancelled, 1);
    let result = call.join().unwrap();
    assert!(
        matches!(result, Err(AiError::Cancelled)),
        "expected Cancelled, got {result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the CLI was killed, not waited for"
    );
}

#[test]
fn own_session_filter_matches_only_this_sessions_labels() {
    let me = Uuid::new_v4();
    let other = Uuid::new_v4();
    let labels = |pairs: &[(&str, String)]| -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    };
    let mine = labels(&[
        ("schemahouse", "1".into()),
        ("schemahouse.session", me.to_string()),
    ]);
    let foreign = labels(&[
        ("schemahouse", "1".into()),
        ("schemahouse.session", other.to_string()),
    ]);
    let not_ours = labels(&[("schemahouse.session", me.to_string())]);
    assert!(is_own_session(Some(&mine), me));
    assert!(!is_own_session(Some(&foreign), me));
    assert!(!is_own_session(Some(&not_ours), me));
    assert!(!is_own_session(None, me));
}

// ------------------------------------------------- #16 against real Docker

fn docker_tests_enabled() -> bool {
    std::env::var("SCHEMAHOUSE_DOCKER_TESTS").as_deref() == Ok("1")
}

/// This session's containers, as Docker lists them.
async fn session_containers(session: Uuid) -> Vec<String> {
    let rt = sh_engine::DockerRuntime::connect(
        &sh_engine::DiscoveryEnv::from_process(),
        &sh_engine::EngineConfig::default(),
        session,
    )
    .await
    .expect("Docker is running");
    sh_engine::reaper::list_schemahouse_containers(rt.docker())
        .await
        .unwrap()
        .into_iter()
        .filter(|c| is_own_session(c.labels.as_ref(), session))
        .filter_map(|c| c.id)
        .collect()
}

#[test]
#[ignore = "needs Docker: SCHEMAHOUSE_DOCKER_TESTS=1"]
fn quitting_mid_build_removes_the_sandbox_container() {
    if !docker_tests_enabled() {
        eprintln!("skipped: set SCHEMAHOUSE_DOCKER_TESTS=1");
        return;
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let (tmp, root) = fixture("dbmate-postgres");
    let session = Uuid::new_v4();
    let runner = Arc::new(SessionBuildRunner::new(session));
    let ai = RealAi::default();
    let mut services = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "test".into(),
        },
        runner.clone(),
    );
    services.open_options = OpenOptions {
        home: Some(tmp.path().to_path_buf()),
    };
    let mut s = AppState::new(services, Prefs::default());
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |s| s.dialog.is_some()), "open finished");
    s.dispatch(UiAction::TrustFolder);
    assert!(s.workspace.as_ref().unwrap().build.running.is_some());

    // Wait for the sandbox container of this session to exist.
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        if !rt.block_on(session_containers(session)).is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "no container was started");
        s.pump_events();
        std::thread::sleep(Duration::from_millis(250));
    }

    // Quit: the window is gone, then main() stops the session.
    drop(s);
    let report = rt.block_on(stop_session(&runner, &ai, Duration::from_secs(3)));
    eprintln!("{report:?}");
    rt.shutdown_timeout(Duration::from_secs(5));

    let check = tokio::runtime::Runtime::new().unwrap();
    let left = check.block_on(session_containers(session));
    assert!(left.is_empty(), "containers left running: {left:?}");
}
