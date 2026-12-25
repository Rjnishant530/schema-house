//! Injected dependencies, so the app runs headless in tests: the Docker
//! status probe, the build launcher, file dialogs, the AI CLI probe and the
//! read-only git status probe and the schema review's git reads.
//! [`Services::production`] wires the real ones; the `Fake*`/`Recording*`
//! types are small test doubles.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::Duration;

use sh_ai::{
    AiError, Arrangement, ArrangementPayload, ConsentRecord, DdlExportPayload, DdlExportResult,
    ProviderId, ProviderStatus,
};
use sh_engine::{DiscoveryEnv, DockerRuntime, EngineConfig, EngineStatus, SessionOptions};
use sh_model::Dialect;
use sh_pipeline::{EngineFactory, EngineSettings};
use sh_project::{
    AddedLog, BaseChoice, BaseError, BaseFacts, BuildInput, BuildMode, CancelToken, GitReadError,
    GitReader, GitStatus, HeadFacts, HeadSide, LocalBranch, OpenOptions, ProcessGitRunner, RefInfo,
    ReviewBase, ReviewPaths, Staleness, UnavailableReason, UnknownReason, WatchConfig, Worktree,
    build,
};
use sh_sources::Registry;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::events::{AppEvent, EventSender};

/// The migration-format registry shared by every job (adapters are
/// stateless; a `'static` registry lets build inputs move into tasks).
pub static REGISTRY: LazyLock<Registry> = LazyLock::new(sh_sources::default_registry);

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Reports the Docker engine status for the welcome badge.
pub trait DockerProbe: Send + Sync {
    fn status(&self, allow_remote: bool) -> BoxFuture<EngineStatus>;
}

/// One build to run.
pub struct BuildRequest {
    pub id: u64,
    pub input: BuildInput<'static>,
    pub mode: BuildMode,
    pub options: SessionOptions,
    pub allow_remote: bool,
    pub cancel: CancelToken,
}

/// Starts builds in the background. Implementations send
/// `AppEvent::BuildProgress` and exactly one `AppEvent::BuildFinished`.
pub trait BuildRunner: Send + Sync {
    fn start(&self, request: BuildRequest, events: EventSender, runtime: &tokio::runtime::Handle);
}

/// Native file dialogs (called on the UI thread, KTD: `rfd` from the main thread).
pub trait FileDialogs {
    fn pick_folder(&self, title: &str) -> Option<PathBuf>;
    /// An existing file with the given extension (no dot, e.g. `"dbml"`).
    fn pick_file(&self, title: &str, extension: &str) -> Option<PathBuf>;
    fn save_file(&self, title: &str, default_name: &str, extension: &str) -> Option<PathBuf>;
}

/// One AI call: who answers, with which consents, cancelled how.
pub struct AiJob<'a> {
    pub provider: ProviderId,
    /// The resolved CLI path from [`ProviderStatus::binary`].
    pub binary: &'a Path,
    pub consents: &'a [ConsentRecord],
    /// The consent key (canonical project folder).
    pub project_key: &'a str,
    /// The opened project's repo bound ([`sh_project::ProjectKey::repo`]):
    /// a CLI inside it is refused and PATH entries inside it are removed
    /// from the child's PATH (KTD12). `None` for pasted SQL.
    pub project_root: Option<&'a Path>,
    pub cancel: &'a sh_ai::CancelToken,
}

/// The installed AI CLIs and the calls made through them. Every method is
/// blocking: run it off the UI thread (`spawn_blocking`).
pub trait AiProbe: Send + Sync {
    fn providers(&self) -> Vec<ProviderStatus>;

    /// The opened project's repo bound for later [`AiProbe::providers`]
    /// calls: CLIs inside it are neither probed nor offered (KTD12). The app
    /// calls it whenever the open project changes.
    fn set_project_root(&self, _root: Option<&Path>) {}

    /// AI arrange (`sh_ai::arrange`): consent is checked before anything is
    /// sent.
    fn arrange(
        &self,
        job: &AiJob<'_>,
        _payload: &ArrangementPayload,
    ) -> Result<Arrangement, AiError> {
        Err(no_cli(job.provider))
    }

    /// AI cross-dialect DDL (`sh_ai::export_ddl`).
    fn export_ddl(
        &self,
        job: &AiJob<'_>,
        _payload: &DdlExportPayload,
    ) -> Result<DdlExportResult, AiError> {
        Err(no_cli(job.provider))
    }
}

fn no_cli(provider: ProviderId) -> AiError {
    AiError::NotFound {
        provider,
        reason: "no AI CLI is available in this build".into(),
    }
}

/// Reads the git state of the SchemaHouse files for the git chip (R8,
/// KTD8) and the commits that added migration files (schema history U8),
/// and switches branch when the developer picks one in the chip. Blocking:
/// run it off the UI thread. Never commits, fetches, pulls or pushes.
pub trait GitProbe: Send + Sync {
    /// The status of `files` (relative to `project_root`). `repo_bound` is
    /// the opened project's repository root (or folder): a `git` binary
    /// inside it is refused, like the AI CLIs (KTD12).
    fn status(&self, repo_bound: &Path, project_root: &Path, files: &[&str]) -> GitStatus;

    /// For each of `files` (repository-relative, `/`-separated) under the
    /// repository folders `folders`, the oldest commit reachable from HEAD
    /// that added it (history KTD9, through the shared hardened reader,
    /// EXT-1). The default has no reader: commit context stays hidden.
    fn added_in(
        &self,
        _repo_bound: &Path,
        _project_root: &Path,
        _folders: &[String],
        _files: &[String],
    ) -> Result<AddedLog, GitReadError> {
        Err(GitReadError::Unavailable(UnavailableReason::GitNotFound))
    }

    /// `git switch <branch>` in the worktree at `repo_bound`, through the
    /// hardened reader (`sh_project::GitReader::switch_branch`). The default
    /// has no git.
    fn switch_branch(
        &self,
        _repo_bound: &Path,
        _project_root: &Path,
        _branch: &str,
    ) -> Result<(), GitReadError> {
        Err(GitReadError::Unavailable(UnavailableReason::GitNotFound))
    }
}

/// Where a schema review reads git: the opened project's repository bound
/// and the folder holding SchemaHouse's files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewTarget {
    pub repo_bound: PathBuf,
    pub project_root: PathBuf,
}

/// The schema review's git reads (migration review KTD15), at the level of
/// `sh_project`'s review API: list refs, resolve a base with the head
/// facts, load a base, check its staleness. Separate from [`GitProbe`] so
/// the chip and its tests are untouched. Every call takes a cancel token
/// (leaving the review or closing the project cancels it) and is blocking:
/// run it off the UI thread. Never writes to git.
pub trait ReviewGit: Send + Sync {
    /// The base picker's refs (KTD4: branches, remote branches, tags).
    fn refs(&self, at: &ReviewTarget, cancel: &CancelToken) -> Result<Vec<RefInfo>, GitReadError>;

    /// The git chip's branch list: local branches and the worktree each is
    /// checked out in. On this trait because it shares the hardened reader.
    fn branches(
        &self,
        at: &ReviewTarget,
        cancel: &CancelToken,
    ) -> Result<Vec<LocalBranch>, GitReadError>;

    /// The git chip's worktree list, the main worktree first.
    fn worktrees(
        &self,
        at: &ReviewTarget,
        cancel: &CancelToken,
    ) -> Result<Vec<Worktree>, GitReadError>;

    /// `choice` resolved to one commit, with the head facts (KTD5). The
    /// "base moved" check compares these with the pinned ones.
    fn resolve(
        &self,
        at: &ReviewTarget,
        choice: &BaseChoice,
        cancel: &CancelToken,
    ) -> Result<(BaseFacts, HeadFacts), BaseError>;

    /// `sh_project::load_base`: resolve, read and validate the base files.
    fn load(
        &self,
        at: &ReviewTarget,
        choice: &BaseChoice,
        paths: &ReviewPaths,
        head: &HeadSide<'_>,
        cancel: &CancelToken,
    ) -> Result<ReviewBase, BaseError>;

    /// `sh_project::check_staleness` (R8, KTD8). Failures are
    /// `Staleness::NotChecked`.
    fn staleness(
        &self,
        at: &ReviewTarget,
        base: &ReviewBase,
        paths: &ReviewPaths,
        head_adapter: &str,
        cancel: &CancelToken,
    ) -> Staleness;
}

/// The developer's own `git`, resolved on PATH with the entries inside the
/// project removed (`sh_ai::discover::resolve_binary`), then
/// `sh_project::git_status` (plumbing only, 3 s timeout per call).
#[derive(Default)]
pub struct RealGit {
    /// PATH override (tests); `None` = the process PATH.
    pub path_var: Option<OsString>,
}

impl RealGit {
    /// The `git` binary, resolved with the entries inside `repo_bound`
    /// removed from PATH.
    fn resolve_git(&self, repo_bound: &Path) -> Result<PathBuf, sh_ai::DiscoveryError> {
        let ctx = discovery_context(self.path_var.as_ref(), Some(repo_bound));
        sh_ai::resolve_binary("git", &ctx)
    }

    /// [`RealGit::resolve_git`] for the hardened reader: a missing binary is
    /// "git not found", any other discovery failure a plain failure.
    fn reader_git(&self, repo_bound: &Path) -> Result<PathBuf, GitReadError> {
        self.resolve_git(repo_bound).map_err(|e| match e {
            sh_ai::DiscoveryError::NotFound { .. } => {
                GitReadError::Unavailable(UnavailableReason::GitNotFound)
            }
            e => GitReadError::Failed(e.to_string()),
        })
    }
}

impl GitProbe for RealGit {
    fn status(&self, repo_bound: &Path, project_root: &Path, files: &[&str]) -> GitStatus {
        match self.resolve_git(repo_bound) {
            Ok(git) => sh_project::git_status(&git, repo_bound, project_root, files),
            Err(sh_ai::DiscoveryError::NotFound { .. }) => {
                GitStatus::Unknown(UnknownReason::GitNotFound)
            }
            Err(e) => GitStatus::Unknown(UnknownReason::Failed(e.to_string())),
        }
    }

    /// `sh_project::GitReader` (same binary resolution, repository bound,
    /// network-path pre-flight and hardening as the chip), one `log`.
    fn added_in(
        &self,
        repo_bound: &Path,
        project_root: &Path,
        folders: &[String],
        files: &[String],
    ) -> Result<AddedLog, GitReadError> {
        let runner = ProcessGitRunner::new(self.reader_git(repo_bound)?);
        GitReader::open(&runner, repo_bound, project_root)?.added_in(
            folders,
            files,
            sh_project::git_read::MAX_LOG_COMMITS,
        )
    }

    fn switch_branch(
        &self,
        repo_bound: &Path,
        project_root: &Path,
        branch: &str,
    ) -> Result<(), GitReadError> {
        let runner = ProcessGitRunner::new(self.reader_git(repo_bound)?);
        GitReader::open(&runner, repo_bound, project_root)?.switch_branch(branch)
    }
}

/// A reader error from [`RealGit::with_reader`] for calls that only read
/// refs: opening the reader is the only other way they fail.
fn read_error(e: BaseError) -> GitReadError {
    match e {
        BaseError::Git(e) => e,
        BaseError::NotLocal { .. } => GitReadError::NotLocal,
        e => GitReadError::Failed(e.to_string()),
    }
}

impl RealGit {
    /// A hardened reader for `at`, cancelled by `cancel`, handed to `f`.
    fn with_reader<T>(
        &self,
        at: &ReviewTarget,
        cancel: &CancelToken,
        f: impl FnOnce(&GitReader<'_>) -> Result<T, BaseError>,
    ) -> Result<T, BaseError> {
        let runner = ProcessGitRunner::new(self.reader_git(&at.repo_bound)?);
        let reader =
            GitReader::open(&runner, &at.repo_bound, &at.project_root)?.with_cancel(cancel.clone());
        f(&reader)
    }
}

impl ReviewGit for RealGit {
    fn refs(&self, at: &ReviewTarget, cancel: &CancelToken) -> Result<Vec<RefInfo>, GitReadError> {
        self.with_reader(at, cancel, |r| Ok(r.refs(sh_project::git_read::MAX_REFS)?))
            .map_err(read_error)
    }

    fn branches(
        &self,
        at: &ReviewTarget,
        cancel: &CancelToken,
    ) -> Result<Vec<LocalBranch>, GitReadError> {
        self.with_reader(at, cancel, |r| {
            Ok(r.local_branches(sh_project::git_read::MAX_REFS)?)
        })
        .map_err(read_error)
    }

    fn worktrees(
        &self,
        at: &ReviewTarget,
        cancel: &CancelToken,
    ) -> Result<Vec<Worktree>, GitReadError> {
        self.with_reader(at, cancel, |r| Ok(r.worktrees()?))
            .map_err(read_error)
    }

    fn resolve(
        &self,
        at: &ReviewTarget,
        choice: &BaseChoice,
        cancel: &CancelToken,
    ) -> Result<(BaseFacts, HeadFacts), BaseError> {
        self.with_reader(at, cancel, |r| sh_project::resolve_base(r, choice))
    }

    fn load(
        &self,
        at: &ReviewTarget,
        choice: &BaseChoice,
        paths: &ReviewPaths,
        head: &HeadSide<'_>,
        cancel: &CancelToken,
    ) -> Result<ReviewBase, BaseError> {
        self.with_reader(at, cancel, |r| {
            sh_project::load_base(r, choice, paths, head)
        })
    }

    fn staleness(
        &self,
        at: &ReviewTarget,
        base: &ReviewBase,
        paths: &ReviewPaths,
        head_adapter: &str,
        cancel: &CancelToken,
    ) -> Staleness {
        let checked = self.with_reader(at, cancel, |r| {
            Ok(sh_project::check_staleness(
                r,
                base,
                paths,
                head_adapter,
                &REGISTRY,
                None,
            ))
        });
        checked.unwrap_or_else(|e| Staleness::NotChecked {
            reason: e.to_string(),
        })
    }
}

/// Everything the app gets from outside.
pub struct Services {
    pub runtime: tokio::runtime::Handle,
    pub docker: Arc<dyn DockerProbe>,
    pub builds: Arc<dyn BuildRunner>,
    pub dialogs: Box<dyn FileDialogs>,
    pub ai: Arc<dyn AiProbe>,
    /// The git chip's status probe.
    pub git: Arc<dyn GitProbe>,
    /// The schema review's git reads (migration review U8).
    pub review_git: Arc<dyn ReviewGit>,
    /// `$HOME` ceiling override for project discovery (tests).
    pub open_options: OpenOptions,
    /// Start a file watcher per project (tests may turn it off).
    pub watch: bool,
    pub watch_config: WatchConfig,
    /// Measure with egui fonts once the first frame ran (headless tests use
    /// `ApproxMetrics` throughout).
    pub egui_metrics: bool,
    /// Per-user data directory for `launch.cfg` (`None` in tests).
    pub data_dir: Option<PathBuf>,
}

impl Services {
    /// The real services. `session_id` labels this run's containers (the
    /// reaper skips them).
    pub fn production(runtime: tokio::runtime::Handle, session_id: Uuid) -> Self {
        Self::production_with(
            runtime,
            Arc::new(SessionBuildRunner::new(session_id)),
            Arc::new(RealAi::default()),
        )
    }

    /// The real services around a build runner and AI service the caller
    /// keeps, so `main` can stop them after the window closed
    /// ([`stop_session`]).
    pub fn production_with(
        runtime: tokio::runtime::Handle,
        builds: Arc<SessionBuildRunner>,
        ai: Arc<RealAi>,
    ) -> Self {
        Services {
            runtime,
            docker: Arc::new(RealDocker),
            builds,
            dialogs: Box::new(RfdDialogs),
            ai,
            git: Arc::new(RealGit::default()),
            review_git: Arc::new(RealGit::default()),
            open_options: OpenOptions::default(),
            watch: true,
            watch_config: WatchConfig::default(),
            egui_metrics: true,
            data_dir: super::instance::data_dir(),
        }
    }
}

/// `DockerRuntime::status` with the process environment.
pub struct RealDocker;

impl DockerProbe for RealDocker {
    fn status(&self, allow_remote: bool) -> BoxFuture<EngineStatus> {
        Box::pin(async move {
            let env = DiscoveryEnv::from_process();
            let cfg = EngineConfig {
                allow_remote,
                ..EngineConfig::default()
            };
            DockerRuntime::status(&env, &cfg).await
        })
    }
}

/// Runs `sh_project::build` over the real engine
/// ([`sh_pipeline::EngineSettings`]): in-process for SQLite and parse-only
/// builds, Docker otherwise.
///
/// It does not remember its builds; the app uses [`SessionBuildRunner`],
/// which also stops them on quit.
pub struct RealBuildRunner {
    pub session_id: Uuid,
}

pub use sh_pipeline::{is_own_session, needs_docker};

impl BuildRunner for RealBuildRunner {
    fn start(&self, request: BuildRequest, events: EventSender, runtime: &tokio::runtime::Handle) {
        spawn_build(self.session_id, request, events, runtime);
    }
}

/// Spawns one build on `runtime` (see [`RealBuildRunner`]).
fn spawn_build(
    session_id: Uuid,
    request: BuildRequest,
    events: EventSender,
    runtime: &tokio::runtime::Handle,
) -> JoinHandle<()> {
    runtime.spawn(async move {
        let BuildRequest {
            id,
            input,
            mode,
            options,
            allow_remote,
            cancel,
        } = request;
        let engine = EngineSettings::app(session_id, allow_remote)
            .engine(input.dialect, mode, options)
            .await;
        let tx = events.clone();
        let progress = move |p| tx.send(AppEvent::BuildProgress { id, progress: p });
        let outcome = build(&input, mode, &engine, &cancel, progress).await;
        tracing::info!(id, ok = outcome.is_ok(), "build finished");
        events.send(AppEvent::BuildFinished { id, outcome });
    })
}

/// How long quitting waits for cancelled builds to release their database
/// themselves before aborting them.
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(3);

/// Upper bound for the whole quit-time cleanup ([`stop_session`]).
pub const SHUTDOWN_BUDGET: Duration = Duration::from_secs(10);

/// Removes the containers a session left behind.
pub trait SessionSweeper: Send + Sync {
    /// Force-removes every container labelled with `session_id`; returns
    /// how many were removed.
    fn sweep(&self, session_id: Uuid, allow_remote: bool) -> BoxFuture<Result<usize, String>>;
}

/// [`SessionSweeper`] over the real Docker engine
/// ([`sh_pipeline::sweep_session`]).
pub struct DockerSweeper;

impl SessionSweeper for DockerSweeper {
    fn sweep(&self, session_id: Uuid, allow_remote: bool) -> BoxFuture<Result<usize, String>> {
        Box::pin(sh_pipeline::sweep_session(session_id, allow_remote))
    }
}

struct TrackedBuild {
    cancel: CancelToken,
    task: JoinHandle<()>,
}

/// The production [`BuildRunner`]: a [`RealBuildRunner`] that remembers its
/// builds, so quitting can stop them and remove this session's containers
/// ([`stop_session`], R10).
pub struct SessionBuildRunner {
    session_id: Uuid,
    builds: Mutex<Vec<TrackedBuild>>,
    /// `allow_remote` of the last Docker build; `None` = no Docker build ran.
    docker: Mutex<Option<bool>>,
    sweeper: Arc<dyn SessionSweeper>,
}

impl SessionBuildRunner {
    pub fn new(session_id: Uuid) -> Self {
        Self::with_sweeper(session_id, Arc::new(DockerSweeper))
    }

    pub fn with_sweeper(session_id: Uuid, sweeper: Arc<dyn SessionSweeper>) -> Self {
        SessionBuildRunner {
            session_id,
            builds: Mutex::new(Vec::new()),
            docker: Mutex::new(None),
            sweeper,
        }
    }

    /// Remembers a running build (done by `start`; public for tests).
    pub fn track(&self, cancel: CancelToken, task: JoinHandle<()>) {
        let mut builds = self.builds.lock().expect("lock");
        builds.retain(|b| !b.task.is_finished());
        builds.push(TrackedBuild { cancel, task });
    }

    /// Records that a build used Docker, so quitting sweeps this session's
    /// containers (done by `start`; public for tests).
    pub fn note_docker_build(&self, allow_remote: bool) {
        *self.docker.lock().expect("lock") = Some(allow_remote);
    }

    /// Cancels every running build, waits up to `drain` for them to finish,
    /// aborts the rest, then removes this session's containers if a Docker
    /// build ran.
    pub async fn shutdown(&self, drain: Duration) -> ShutdownReport {
        let builds = std::mem::take(&mut *self.builds.lock().expect("lock"));
        let running: Vec<TrackedBuild> = builds
            .into_iter()
            .filter(|b| !b.task.is_finished())
            .collect();
        for b in &running {
            b.cancel.cancel();
        }
        let mut report = ShutdownReport {
            builds_cancelled: running.len(),
            ..ShutdownReport::default()
        };
        // A cancelled build finishes its session (removing the container)
        // unless it is stuck in a long statement; give it `drain`.
        let deadline = tokio::time::Instant::now() + drain;
        for b in running {
            let mut task = b.task;
            if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
                // Dropping the build future fires the container drop guard
                // and stops it from starting anything new.
                task.abort();
                let _ = task.await;
                report.builds_aborted += 1;
            }
        }
        let docker = *self.docker.lock().expect("lock");
        if let Some(allow_remote) = docker {
            report.swept = Some(self.sweeper.sweep(self.session_id, allow_remote).await);
        }
        report
    }
}

impl BuildRunner for SessionBuildRunner {
    fn start(&self, request: BuildRequest, events: EventSender, runtime: &tokio::runtime::Handle) {
        if needs_docker(request.input.dialect, request.mode) {
            self.note_docker_build(request.allow_remote);
        }
        let cancel = request.cancel.clone();
        let task = spawn_build(self.session_id, request, events, runtime);
        self.track(cancel, task);
    }
}

/// What quitting stopped ([`stop_session`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    /// AI CLI calls cancelled (their process trees are killed).
    pub ai_cancelled: usize,
    /// Builds still running when the app quit (all cancelled).
    pub builds_cancelled: usize,
    /// Of those, builds that did not stop within the drain window and were
    /// aborted (their drop guards remove their containers).
    pub builds_aborted: usize,
    /// Containers removed by the session sweep; `None` when no Docker build
    /// ran (Docker is not contacted).
    pub swept: Option<Result<usize, String>>,
}

/// Stops what this session still runs, before `main` shuts the tokio
/// runtime down (R10): in-flight AI calls are cancelled, running builds are
/// cancelled (then aborted after `drain`), and every container labelled
/// with this session is removed. Without this, the drop guards' removals
/// would be spawned onto a runtime that is shutting down and never run.
pub async fn stop_session(
    builds: &SessionBuildRunner,
    ai: &RealAi,
    drain: Duration,
) -> ShutdownReport {
    let ai_cancelled = ai.cancel_all();
    ShutdownReport {
        ai_cancelled,
        ..builds.shutdown(drain).await
    }
}

/// `rfd` dialogs.
pub struct RfdDialogs;

impl FileDialogs for RfdDialogs {
    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        rfd::FileDialog::new().set_title(title).pick_folder()
    }

    fn pick_file(&self, title: &str, extension: &str) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title(title)
            .add_filter(extension.to_uppercase(), &[extension])
            .pick_file()
    }

    fn save_file(&self, title: &str, default_name: &str, extension: &str) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title(title)
            .set_file_name(default_name)
            .add_filter(extension.to_uppercase(), &[extension])
            .save_file()
    }
}

/// The installed AI CLIs (`sh_ai::available_providers`) and calls through
/// them, with the process PATH.
#[derive(Default)]
pub struct RealAi {
    /// PATH override (tests); `None` = the process PATH.
    path_var: Option<OsString>,
    /// The open project's repo bound ([`AiProbe::set_project_root`]).
    project_root: Mutex<Option<PathBuf>>,
    /// Cancel tokens of the calls in flight, by call number.
    in_flight: Mutex<Vec<(u64, sh_ai::CancelToken)>>,
    next_call: AtomicU64,
}

impl RealAi {
    /// Searches `path_var` instead of the process PATH (tests).
    pub fn with_path(path_var: impl Into<OsString>) -> Self {
        RealAi {
            path_var: Some(path_var.into()),
            ..RealAi::default()
        }
    }

    fn context(&self, project_root: Option<&Path>) -> sh_ai::DiscoveryContext {
        discovery_context(self.path_var.as_ref(), project_root)
    }

    /// Cancels every call in flight (quitting); returns how many. Each
    /// call's CLI process tree is killed within one poll interval.
    pub fn cancel_all(&self) -> usize {
        let calls = self.in_flight.lock().expect("lock");
        for (_, cancel) in calls.iter() {
            cancel.cancel();
        }
        calls.len()
    }

    /// Runs `f` with the job's CLI, unless the CLI lies inside the opened
    /// project: the binary may have been resolved (and cached) before that
    /// project was opened, so it is checked again here (KTD12). The child's
    /// PATH never includes directories inside the project.
    fn with_call<T>(
        &self,
        job: &AiJob<'_>,
        f: impl FnOnce(&sh_ai::AiCall<'_>) -> Result<T, AiError>,
    ) -> Result<T, AiError> {
        if let Some(root) = job.project_root
            && is_inside(job.binary, root)
        {
            return Err(AiError::NotFound {
                provider: job.provider,
                reason: format!(
                    "{} is inside the opened project; refusing to run it",
                    job.binary.display()
                ),
            });
        }
        let cli = sh_ai::adapter_for(job.provider);
        let options = sh_ai::RunOptions {
            path_env: self.context(job.project_root).child_path(),
            ..sh_ai::RunOptions::default()
        };
        let id = self.next_call.fetch_add(1, Ordering::Relaxed);
        self.in_flight
            .lock()
            .expect("lock")
            .push((id, job.cancel.clone()));
        let result = f(&sh_ai::AiCall {
            cli: cli.as_ref(),
            binary: job.binary,
            options: &options,
            cancel: job.cancel,
        });
        self.in_flight
            .lock()
            .expect("lock")
            .retain(|(call, _)| *call != id);
        result
    }
}

/// Where binaries are searched: `path_var` when set (tests), else the process
/// PATH. Directories inside `project_root` are never used.
fn discovery_context(
    path_var: Option<&OsString>,
    project_root: Option<&Path>,
) -> sh_ai::DiscoveryContext {
    match path_var {
        Some(p) => sh_ai::DiscoveryContext::new(p.clone(), project_root),
        None => sh_ai::DiscoveryContext::from_env(project_root),
    }
}

/// `path` (symlinks resolved) lies inside `root`.
fn is_inside(path: &Path, root: &Path) -> bool {
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canonical(path).starts_with(canonical(root))
}

impl AiProbe for RealAi {
    fn providers(&self) -> Vec<ProviderStatus> {
        let root = self.project_root.lock().expect("lock").clone();
        let ctx = self.context(root.as_deref());
        let options = sh_ai::RunOptions {
            path_env: ctx.child_path(),
            ..sh_ai::RunOptions::default()
        };
        sh_ai::available_providers(&ctx, &options)
    }

    fn set_project_root(&self, root: Option<&Path>) {
        *self.project_root.lock().expect("lock") = root.map(Path::to_path_buf);
    }

    fn arrange(
        &self,
        job: &AiJob<'_>,
        payload: &ArrangementPayload,
    ) -> Result<Arrangement, AiError> {
        self.with_call(job, |call| {
            sh_ai::arrange(call, job.consents, job.project_key, payload)
        })
    }

    fn export_ddl(
        &self,
        job: &AiJob<'_>,
        payload: &DdlExportPayload,
    ) -> Result<DdlExportResult, AiError> {
        self.with_call(job, |call| {
            sh_ai::export_ddl(call, job.consents, job.project_key, payload)
        })
    }
}

// ------------------------------------------------------------------ doubles

/// A fixed Docker status.
pub struct FakeDocker(pub EngineStatus);

impl DockerProbe for FakeDocker {
    fn status(&self, _allow_remote: bool) -> BoxFuture<EngineStatus> {
        let s = self.0.clone();
        Box::pin(async move { s })
    }
}

/// A build the [`RecordingBuildRunner`] was asked to start.
#[derive(Debug, Clone)]
pub struct RecordedBuild {
    pub id: u64,
    pub mode: BuildMode,
    pub dialect: Dialect,
    pub options: SessionOptions,
    pub cancel: CancelToken,
}

/// Records build requests and runs nothing; tests finish builds by
/// sending `AppEvent::BuildFinished` themselves.
#[derive(Clone, Default)]
pub struct RecordingBuildRunner {
    pub requests: Arc<Mutex<Vec<RecordedBuild>>>,
}

impl RecordingBuildRunner {
    pub fn recorded(&self) -> Vec<RecordedBuild> {
        self.requests.lock().expect("lock").clone()
    }
}

impl BuildRunner for RecordingBuildRunner {
    fn start(&self, request: BuildRequest, _events: EventSender, _rt: &tokio::runtime::Handle) {
        self.requests.lock().expect("lock").push(RecordedBuild {
            id: request.id,
            mode: request.mode,
            dialect: request.input.dialect,
            options: request.options,
            cancel: request.cancel,
        });
    }
}

/// Dialogs that return queued answers (`None` when the queue is empty).
#[derive(Default)]
pub struct ScriptedDialogs {
    pub folders: Mutex<VecDeque<PathBuf>>,
    pub files: Mutex<VecDeque<PathBuf>>,
    pub saves: Mutex<VecDeque<PathBuf>>,
}

impl FileDialogs for ScriptedDialogs {
    fn pick_folder(&self, _title: &str) -> Option<PathBuf> {
        self.folders.lock().expect("lock").pop_front()
    }

    fn pick_file(&self, _title: &str, _extension: &str) -> Option<PathBuf> {
        self.files.lock().expect("lock").pop_front()
    }

    fn save_file(&self, _title: &str, _name: &str, _ext: &str) -> Option<PathBuf> {
        self.saves.lock().expect("lock").pop_front()
    }
}

/// The `(folders, files)` of one [`GitProbe::added_in`] call.
pub type AddedRequest = (Vec<String>, Vec<String>);

/// A git probe with a fixed answer that counts its calls (tests). The
/// answers can be changed while the app runs.
#[derive(Clone)]
pub struct FakeGit {
    pub status: Arc<Mutex<GitStatus>>,
    pub calls: Arc<AtomicU64>,
    /// The answer of [`GitProbe::added_in`] (git missing by default).
    pub added: Arc<Mutex<Result<AddedLog, GitReadError>>>,
    /// Every `added_in` request, in order.
    pub requests: Arc<Mutex<Vec<AddedRequest>>>,
    /// Every branch `switch_branch` was asked for, in order.
    pub switches: Arc<Mutex<Vec<String>>>,
    /// The answer of `switch_branch`; on success the status turns to that
    /// branch, as a real switch would.
    pub switch: Arc<Mutex<Result<(), GitReadError>>>,
}

impl FakeGit {
    pub fn new(status: GitStatus) -> Self {
        FakeGit {
            status: Arc::new(Mutex::new(status)),
            calls: Arc::new(AtomicU64::new(0)),
            added: Arc::new(Mutex::new(Err(GitReadError::Unavailable(
                UnavailableReason::GitNotFound,
            )))),
            requests: Arc::default(),
            switches: Arc::default(),
            switch: Arc::new(Mutex::new(Ok(()))),
        }
    }

    pub fn set_switch(&self, result: Result<(), GitReadError>) {
        *self.switch.lock().expect("lock") = result;
    }

    pub fn switches(&self) -> Vec<String> {
        self.switches.lock().expect("lock").clone()
    }

    pub fn set_added(&self, result: Result<AddedLog, GitReadError>) {
        *self.added.lock().expect("lock") = result;
    }

    pub fn added_requests(&self) -> Vec<AddedRequest> {
        self.requests.lock().expect("lock").clone()
    }

    /// Git is not installed (the chip stays hidden).
    pub fn missing() -> Self {
        Self::new(GitStatus::Unknown(UnknownReason::GitNotFound))
    }

    pub fn set(&self, status: GitStatus) {
        *self.status.lock().expect("lock") = status;
    }

    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }
}

impl GitProbe for FakeGit {
    fn status(&self, _bound: &Path, _root: &Path, _files: &[&str]) -> GitStatus {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.status.lock().expect("lock").clone()
    }

    fn added_in(
        &self,
        _bound: &Path,
        _root: &Path,
        folders: &[String],
        files: &[String],
    ) -> Result<AddedLog, GitReadError> {
        self.requests
            .lock()
            .expect("lock")
            .push((folders.to_vec(), files.to_vec()));
        self.added.lock().expect("lock").clone()
    }

    fn switch_branch(&self, _bound: &Path, _root: &Path, branch: &str) -> Result<(), GitReadError> {
        self.switches.lock().expect("lock").push(branch.to_owned());
        let result = self.switch.lock().expect("lock").clone();
        if result.is_ok()
            && let GitStatus::Repo(repo) = &mut *self.status.lock().expect("lock")
        {
            repo.head = sh_project::GitHead::Branch(branch.to_owned());
        }
        result
    }
}

/// One [`ReviewGit`] operation of the [`FakeReviewGit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReviewOp {
    Refs,
    Branches,
    Worktrees,
    Resolve,
    Load,
    Staleness,
}

/// What the [`FakeReviewGit`] answers.
#[derive(Debug, Clone)]
pub struct FakeReviewAnswers {
    pub refs: Result<Vec<RefInfo>, GitReadError>,
    pub branches: Result<Vec<LocalBranch>, GitReadError>,
    pub worktrees: Result<Vec<Worktree>, GitReadError>,
    pub load: Result<ReviewBase, BaseError>,
    /// `None`: the facts of `load`'s answer (the base has not moved).
    pub resolve: Option<Result<(BaseFacts, HeadFacts), BaseError>>,
    pub staleness: Staleness,
}

impl Default for FakeReviewAnswers {
    fn default() -> Self {
        let missing = GitReadError::Unavailable(UnavailableReason::GitNotFound);
        FakeReviewAnswers {
            refs: Err(missing.clone()),
            branches: Err(missing.clone()),
            worktrees: Err(missing.clone()),
            load: Err(BaseError::Git(missing)),
            resolve: None,
            staleness: Staleness::NotChecked {
                reason: "git was not found".into(),
            },
        }
    }
}

#[derive(Default)]
struct FakeReviewInner {
    answers: Mutex<FakeReviewAnswers>,
    /// Every call, with the base choice it was given.
    calls: Mutex<Vec<(ReviewOp, Option<BaseChoice>)>>,
    /// The cancel token of every call, in call order.
    tokens: Mutex<Vec<CancelToken>>,
    /// Operations that wait until released or cancelled.
    blocked: Mutex<std::collections::BTreeSet<ReviewOp>>,
    gate: Condvar,
}

/// A [`ReviewGit`] with set answers (tests). It counts and records its
/// calls, and an operation can be blocked until it is released or its
/// call is cancelled (stale-event and cancel tests). The default answers
/// "git not found" everywhere.
#[derive(Clone, Default)]
pub struct FakeReviewGit {
    inner: Arc<FakeReviewInner>,
}

impl FakeReviewGit {
    pub fn answers(&self) -> std::sync::MutexGuard<'_, FakeReviewAnswers> {
        self.inner.answers.lock().expect("lock")
    }

    pub fn set_refs(&self, refs: Result<Vec<RefInfo>, GitReadError>) {
        self.answers().refs = refs;
    }

    pub fn set_branches(&self, branches: Result<Vec<LocalBranch>, GitReadError>) {
        self.answers().branches = branches;
    }

    pub fn set_worktrees(&self, worktrees: Result<Vec<Worktree>, GitReadError>) {
        self.answers().worktrees = worktrees;
    }

    pub fn set_load(&self, load: Result<ReviewBase, BaseError>) {
        self.answers().load = load;
    }

    pub fn set_resolve(&self, resolve: Option<Result<(BaseFacts, HeadFacts), BaseError>>) {
        self.answers().resolve = resolve;
    }

    pub fn set_staleness(&self, staleness: Staleness) {
        self.answers().staleness = staleness;
    }

    /// How many `op` calls were made.
    pub fn calls(&self, op: ReviewOp) -> usize {
        let calls = self.inner.calls.lock().expect("lock");
        calls.iter().filter(|(o, _)| *o == op).count()
    }

    /// The base choices of the `Resolve` and `Load` calls, in order.
    pub fn choices(&self, op: ReviewOp) -> Vec<BaseChoice> {
        let calls = self.inner.calls.lock().expect("lock");
        calls
            .iter()
            .filter(|(o, _)| *o == op)
            .filter_map(|(_, c)| c.clone())
            .collect()
    }

    /// The cancel tokens of every call so far, in call order.
    pub fn tokens(&self) -> Vec<CancelToken> {
        self.inner.tokens.lock().expect("lock").clone()
    }

    /// `op` calls wait until [`FakeReviewGit::release`] or their cancel.
    pub fn block(&self, op: ReviewOp) {
        self.inner.blocked.lock().expect("lock").insert(op);
    }

    pub fn release(&self, op: ReviewOp) {
        self.inner.blocked.lock().expect("lock").remove(&op);
        self.inner.gate.notify_all();
    }

    /// Records the call, then waits while `op` is blocked. False when the
    /// call was cancelled while it waited.
    fn enter(&self, op: ReviewOp, choice: Option<&BaseChoice>, cancel: &CancelToken) -> bool {
        self.inner
            .calls
            .lock()
            .expect("lock")
            .push((op, choice.cloned()));
        self.inner.tokens.lock().expect("lock").push(cancel.clone());
        let mut blocked = self.inner.blocked.lock().expect("lock");
        while blocked.contains(&op) {
            if cancel.is_cancelled() {
                return false;
            }
            blocked = self
                .inner
                .gate
                .wait_timeout(blocked, Duration::from_millis(10))
                .expect("lock")
                .0;
        }
        !cancel.is_cancelled()
    }
}

impl ReviewGit for FakeReviewGit {
    fn refs(&self, _at: &ReviewTarget, cancel: &CancelToken) -> Result<Vec<RefInfo>, GitReadError> {
        if !self.enter(ReviewOp::Refs, None, cancel) {
            return Err(GitReadError::Cancelled);
        }
        self.answers().refs.clone()
    }

    fn branches(
        &self,
        _at: &ReviewTarget,
        cancel: &CancelToken,
    ) -> Result<Vec<LocalBranch>, GitReadError> {
        if !self.enter(ReviewOp::Branches, None, cancel) {
            return Err(GitReadError::Cancelled);
        }
        self.answers().branches.clone()
    }

    fn worktrees(
        &self,
        _at: &ReviewTarget,
        cancel: &CancelToken,
    ) -> Result<Vec<Worktree>, GitReadError> {
        if !self.enter(ReviewOp::Worktrees, None, cancel) {
            return Err(GitReadError::Cancelled);
        }
        self.answers().worktrees.clone()
    }

    fn resolve(
        &self,
        _at: &ReviewTarget,
        choice: &BaseChoice,
        cancel: &CancelToken,
    ) -> Result<(BaseFacts, HeadFacts), BaseError> {
        if !self.enter(ReviewOp::Resolve, Some(choice), cancel) {
            return Err(BaseError::Git(GitReadError::Cancelled));
        }
        let answers = self.answers();
        match &answers.resolve {
            Some(r) => r.clone(),
            None => answers
                .load
                .as_ref()
                .map(|b| (b.base.clone(), b.head.clone()))
                .map_err(Clone::clone),
        }
    }

    fn load(
        &self,
        _at: &ReviewTarget,
        choice: &BaseChoice,
        _paths: &ReviewPaths,
        _head: &HeadSide<'_>,
        cancel: &CancelToken,
    ) -> Result<ReviewBase, BaseError> {
        if !self.enter(ReviewOp::Load, Some(choice), cancel) {
            return Err(BaseError::Git(GitReadError::Cancelled));
        }
        self.answers().load.clone()
    }

    fn staleness(
        &self,
        _at: &ReviewTarget,
        _base: &ReviewBase,
        _paths: &ReviewPaths,
        _head_adapter: &str,
        cancel: &CancelToken,
    ) -> Staleness {
        if !self.enter(ReviewOp::Staleness, None, cancel) {
            return Staleness::NotChecked {
                reason: "cancelled".into(),
            };
        }
        self.answers().staleness.clone()
    }
}

/// No AI CLIs installed.
pub struct NoAi;

impl AiProbe for NoAi {
    fn providers(&self) -> Vec<ProviderStatus> {
        Vec::new()
    }
}

impl Services {
    /// Headless services for tests: fixed Docker status, recording build
    /// runner, scripted dialogs, no AI, no git (the review's git reads
    /// answer "git not found"), no watcher, approximate metrics.
    pub fn fake(
        runtime: tokio::runtime::Handle,
        docker: EngineStatus,
        builds: Arc<dyn BuildRunner>,
    ) -> Self {
        Services {
            runtime,
            docker: Arc::new(FakeDocker(docker)),
            builds,
            dialogs: Box::new(ScriptedDialogs::default()),
            ai: Arc::new(NoAi),
            git: Arc::new(FakeGit::missing()),
            review_git: Arc::new(FakeReviewGit::default()),
            open_options: OpenOptions::default(),
            watch: false,
            watch_config: WatchConfig::default(),
            egui_metrics: false,
            data_dir: None,
        }
    }
}
