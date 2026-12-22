//! The read-only git chip (U9, R8): chip, popover, refresh triggers and the
//! async lifecycle (R25). Git answers come from `FakeGit` or are injected as
//! `AppEvent::Git`; one test runs the real `git` in a temp repository (it is
//! skipped when git is not installed).

mod support;

use support::fixture_no_git;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use schemahouse::app::actions::UiAction;
use schemahouse::app::git_chip::{
    BranchList, BranchPlace, COPY_COMMAND, Places, READ_ONLY_NOTE, SWITCH_NOTE,
};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{
    FakeGit, FakeReviewGit, RealGit, RecordingBuildRunner, ReviewOp, Services,
};
use schemahouse::app::state::AppState;
use schemahouse::app::{AppEvent, SchemaHouseApp};
use sh_engine::EngineStatus;
use sh_project::{
    Checkout, FileState, FileStatus, GitHead, GitReadError, GitStatus, LocalBranch, OpenOptions,
    RepoStatus, UnavailableReason, UnknownReason, Worktree, WorktreeHead,
};

const WAIT: Duration = Duration::from_secs(60);
const TOML: &str = "schemahouse.toml";
const SNAPSHOT: &str = "schemahouse.snapshot.json";
const MIRROR: &str = "schemahouse.dbml";

fn repo(head: GitHead, states: [FileState; 3]) -> GitStatus {
    repo_at("db/migrations/", head, states)
}

fn repo_at(prefix: &str, head: GitHead, states: [FileState; 3]) -> GitStatus {
    GitStatus::Repo(RepoStatus {
        head,
        head_commit: Some("1a2b3c4".into()),
        prefix: prefix.into(),
        files: states
            .iter()
            .zip([TOML, SNAPSHOT, MIRROR])
            .map(|(s, n)| FileStatus {
                path: PathBuf::from(n),
                repo_path: format!("{prefix}{n}"),
                state: *s,
            })
            .collect(),
    })
}

fn main_branch() -> GitHead {
    GitHead::Branch("main".into())
}

fn harness(app: SchemaHouseApp) -> Harness<'static, SchemaHouseApp> {
    support::app_harness(app, egui::vec2(1280.0, 800.0))
}

/// Opens `fixtures/dbmate-sqlite` (a fake `.git` marks the repository for
/// sh-project) with `git` as the git service, declines the trust prompt
/// and waits for the first git result.
fn open_with(
    rt: &tokio::runtime::Runtime,
    git: Arc<dyn schemahouse::app::services::GitProbe>,
    fake_repo: bool,
) -> (tempfile::TempDir, PathBuf, Harness<'static, SchemaHouseApp>) {
    let (tmp, root) = fixture_no_git("dbmate-sqlite");
    if fake_repo {
        std::fs::create_dir_all(root.join(".git")).unwrap();
    }
    let h = open_root(rt, git, tmp.path(), &root);
    (tmp, root, h)
}

fn open_root(
    rt: &tokio::runtime::Runtime,
    git: Arc<dyn schemahouse::app::services::GitProbe>,
    home: &Path,
    root: &Path,
) -> Harness<'static, SchemaHouseApp> {
    let mut services = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "no engine".into(),
        },
        Arc::new(RecordingBuildRunner::default()),
    );
    services.open_options = OpenOptions {
        home: Some(home.to_path_buf()),
    };
    services.git = git;
    let mut h = harness(SchemaHouseApp::with_state(AppState::new(
        services,
        Prefs::default(),
    )));
    h.run_steps(2);
    let s = &mut h.state_mut().state;
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |s| s.workspace.is_some() && s.busy.is_none()));
    // Not trusted: nothing runs, and no modal covers the top bar.
    if s.dialog.is_some() {
        s.dispatch(UiAction::DeclineTrust);
    }
    assert!(s.run_until(WAIT, |s| s.git_status().is_some() && !s.git.is_running()));
    h.run();
    h
}

fn workspace_id(h: &Harness<'_, SchemaHouseApp>) -> u64 {
    h.state().state.workspace.as_ref().unwrap().id
}

/// Delivers a git result for the open workspace, as the job would.
fn inject(h: &mut Harness<'_, SchemaHouseApp>, status: GitStatus) {
    let workspace = workspace_id(h);
    h.state_mut()
        .state
        .handle_event(AppEvent::Git { workspace, status });
    h.run();
}

/// Makes `git` answer `status` and waits for a refresh to deliver it.
fn answer(h: &mut Harness<'_, SchemaHouseApp>, git: &FakeGit, status: GitStatus) {
    git.set(status);
    let s = &mut h.state_mut().state;
    s.dispatch(UiAction::RefreshGit);
    assert!(s.run_until(WAIT, |s| !s.git.is_running()));
    h.run();
}

/// Clicks the chip and lets the refresh it starts finish.
fn click_chip(h: &mut Harness<'_, SchemaHouseApp>, label: &str) {
    h.get_by_label(label).click();
    h.run();
    let s = &mut h.state_mut().state;
    assert!(s.run_until(WAIT, |s| !s.git.is_running()));
    h.run();
}

fn chip_shown(h: &Harness<'_, SchemaHouseApp>) -> bool {
    h.query_by_label_contains("Git branch").is_some()
        || h.query_by_label_contains("Git detached").is_some()
}

#[test]
fn chip_shows_the_branch_and_a_dot_when_files_are_untracked() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let git = FakeGit::new(repo(main_branch(), [FileState::Untracked; 3]));
    let (_tmp, _root, h) = open_with(&rt, Arc::new(git.clone()), true);
    assert_eq!(git.calls(), 1, "one job on open");
    h.get_by_label("Git branch main, 3 SchemaHouse files not committed");
    let repo = h.state().state.git_repo().unwrap();
    assert!(!repo.all_committed(), "the warning dot shows");
}

#[test]
fn chip_is_hidden_when_git_is_unknown_or_not_a_repo() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (_tmp, _root, mut h) = open_with(&rt, Arc::new(FakeGit::missing()), true);
    assert!(!chip_shown(&h), "git missing: no chip");
    inject(&mut h, repo(main_branch(), [FileState::Committed; 3]));
    h.get_by_label("Git branch main, SchemaHouse files committed");
    inject(&mut h, GitStatus::NotARepo);
    assert!(!chip_shown(&h), "not a repository: no chip");
    inject(&mut h, GitStatus::Unknown(UnknownReason::LocalFilterDriver));
    assert!(!chip_shown(&h), "local filter driver: no chip");
}

#[test]
fn detached_head_shows_the_short_commit_id() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (_tmp, _root, mut h) = open_with(&rt, Arc::new(FakeGit::missing()), true);
    inject(
        &mut h,
        repo(
            GitHead::Detached("1a2b3c4".into()),
            [FileState::Committed; 3],
        ),
    );
    h.get_by_label("Git detached at 1a2b3c4, SchemaHouse files committed");
}

#[test]
fn popover_lists_the_three_files_with_their_states_and_refreshes() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    // The DBML mirror is new and not committed yet.
    let git = FakeGit::new(repo(
        main_branch(),
        [
            FileState::Modified,
            FileState::Committed,
            FileState::Untracked,
        ],
    ));
    let (_tmp, _root, mut h) = open_with(&rt, Arc::new(git.clone()), true);
    let jobs = h.state().state.git.jobs_started();
    click_chip(&mut h, "Git branch main, 2 SchemaHouse files not committed");
    assert!(
        h.state().state.action_log().contains(&UiAction::RefreshGit),
        "opening the popover reads git again"
    );
    assert_eq!(h.state().state.git.jobs_started(), jobs + 1);
    h.get_by_label(TOML);
    h.get_by_label(SNAPSHOT);
    h.get_by_label(MIRROR);
    h.get_by_label("Layout, colours, areas and notes");
    h.get_by_label("The schema from the last build");
    h.get_by_label("The same schema as DBML, for other tools");
    h.get_by_label("Changed since last commit");
    h.get_by_label("Committed");
    h.get_by_label("Not committed");
    h.get_by_label(READ_ONLY_NOTE);
    h.get_by_label("git add -- db/migrations/schemahouse.toml db/migrations/schemahouse.dbml");
    h.get_by_label(COPY_COMMAND);
    h.get_by_label_contains("Git repository at");
    h.get_by_label("Close git status").click();
    h.run();
    assert!(h.query_by_label(TOML).is_none(), "closed");
}

#[test]
fn copy_command_is_offered_only_when_there_is_a_safe_command() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let git = FakeGit::missing();
    let (_tmp, _root, mut h) = open_with(&rt, Arc::new(git.clone()), true);
    // Staged and committed: nothing to add.
    let staged = repo(
        main_branch(),
        [FileState::Staged, FileState::Committed, FileState::Ignored],
    );
    answer(&mut h, &git, staged);
    click_chip(&mut h, "Git branch main, 2 SchemaHouse files not committed");
    h.get_by_label("Staged, not committed");
    h.get_by_label("Committed");
    assert!(h.query_by_label(COPY_COMMAND).is_none());
    // Untracked, but the folder name is not copy-safe.
    answer(
        &mut h,
        &git,
        repo_at(
            "a&calc/",
            main_branch(),
            [
                FileState::Untracked,
                FileState::Missing,
                FileState::Committed,
            ],
        ),
    );
    h.get_by_label("Not committed");
    h.get_by_label("Missing");
    assert!(h.query_by_label(COPY_COMMAND).is_none());
    // Untracked with safe paths: the command is offered.
    answer(
        &mut h,
        &git,
        repo(
            main_branch(),
            [
                FileState::Untracked,
                FileState::Ignored,
                FileState::Committed,
            ],
        ),
    );
    h.get_by_label("Ignored by git");
    h.get_by_label(COPY_COMMAND).click();
    h.run();
    h.get_by_label("Copied");
}

#[test]
fn a_result_for_another_workspace_is_dropped() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (_tmp, _root, mut h) = open_with(&rt, Arc::new(FakeGit::missing()), true);
    let id = workspace_id(&h);
    h.state_mut().state.handle_event(AppEvent::Git {
        workspace: id + 1000,
        status: repo(main_branch(), [FileState::Committed; 3]),
    });
    h.run();
    assert_eq!(
        h.state().state.git_status(),
        Some(&GitStatus::Unknown(UnknownReason::GitNotFound))
    );
    assert!(!chip_shown(&h));
}

#[test]
fn closing_the_workspace_clears_the_git_status() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let git = FakeGit::new(repo(main_branch(), [FileState::Committed; 3]));
    let (_tmp, root, mut h) = open_with(&rt, Arc::new(git), true);
    let old = workspace_id(&h);
    let s = &mut h.state_mut().state;
    s.dispatch(UiAction::RefreshGit);
    assert!(s.git.is_running());
    s.close_workspace();
    assert!(s.git.status.is_none());
    assert!(!s.git.is_running());
    assert!(s.git_status().is_none());
    // A late result of the closed workspace is dropped after reopening.
    s.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(s.run_until(WAIT, |s| s.workspace.is_some() && s.busy.is_none()));
    assert!(s.run_until(WAIT, |s| !s.git.is_running()));
    s.handle_event(AppEvent::Git {
        workspace: old,
        status: GitStatus::NotARepo,
    });
    assert!(
        s.git_repo().is_some(),
        "the old workspace's result is ignored"
    );
}

#[test]
fn git_runs_on_events_never_per_frame_and_coalesces() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let git = FakeGit::new(repo(main_branch(), [FileState::Committed; 3]));
    let (_tmp, _root, mut h) = open_with(&rt, Arc::new(git.clone()), true);
    let jobs = h.state().state.git.jobs_started();
    assert_eq!(jobs, 1);
    for _ in 0..10 {
        h.step();
    }
    h.run();
    assert_eq!(h.state().state.git.jobs_started(), jobs, "no job per frame");
    assert_eq!(git.calls(), 1);

    // Three requests while one runs: one job now, one more afterwards.
    let s = &mut h.state_mut().state;
    s.dispatch(UiAction::RefreshGit);
    s.dispatch(UiAction::RefreshGit);
    s.dispatch(UiAction::RefreshGit);
    assert_eq!(s.git.jobs_started(), jobs + 1);
    assert!(s.run_until(WAIT, |s| !s.git.is_running()));
    assert_eq!(s.git.jobs_started(), jobs + 2);
    assert_eq!(git.calls(), 3);
}

#[test]
fn gaining_window_focus_refreshes_once() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (_tmp, _root, mut h) = open_with(&rt, Arc::new(FakeGit::missing()), true);
    let set_focus = |h: &mut Harness<'_, SchemaHouseApp>, focused: bool| {
        h.input_mut()
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .focused = Some(focused);
    };
    set_focus(&mut h, true);
    h.run_steps(2);
    let jobs = h.state().state.git.jobs_started();
    set_focus(&mut h, false);
    h.run_steps(3);
    assert_eq!(
        h.state().state.git.jobs_started(),
        jobs,
        "losing focus does nothing"
    );
    set_focus(&mut h, true);
    h.run_steps(3);
    assert_eq!(
        h.state().state.git.jobs_started(),
        jobs + 1,
        "gaining focus refreshes"
    );
    h.run_steps(3);
    assert_eq!(h.state().state.git.jobs_started(), jobs + 1, "only once");
}

fn branch(name: &str, checkout: Checkout) -> LocalBranch {
    LocalBranch {
        name: name.into(),
        checkout,
    }
}

fn worktree(path: &Path, head: WorktreeHead, prunable: bool) -> Worktree {
    Worktree {
        path: path.to_path_buf(),
        head,
        prunable,
    }
}

/// Waits for the popover's lists to be read.
fn wait_for_lists(h: &mut Harness<'_, SchemaHouseApp>) {
    let s = &mut h.state_mut().state;
    assert!(s.run_until(WAIT, |s| !matches!(
        s.git_branches(),
        None | Some(BranchList::Loading)
    )));
    h.run();
}

/// Opens the fixture with `git` for the status and switches and `review`
/// answering the lists (`setup` gets the repository root as the app sees
/// it), clicks the chip and waits for the lists.
fn open_branches(
    rt: &tokio::runtime::Runtime,
    git: &FakeGit,
    review: &FakeReviewGit,
    setup: impl FnOnce(&Path, &FakeReviewGit),
) -> (tempfile::TempDir, PathBuf, Harness<'static, SchemaHouseApp>) {
    let (tmp, root, mut h) = open_with(rt, Arc::new(git.clone()), true);
    setup(&root, review);
    h.state_mut().state.services.review_git = Arc::new(review.clone());
    click_chip(&mut h, "Git branch main, SchemaHouse files committed");
    wait_for_lists(&mut h);
    (tmp, root, h)
}

fn committed() -> FakeGit {
    FakeGit::new(repo(main_branch(), [FileState::Committed; 3]))
}

fn places(h: &Harness<'_, SchemaHouseApp>) -> Places {
    let Some(BranchList::Ready(p)) = h.state().state.git_branches() else {
        panic!("no lists");
    };
    p.clone()
}

fn place_of(h: &Harness<'_, SchemaHouseApp>, name: &str) -> BranchPlace {
    places(h)
        .branches
        .into_iter()
        .find(|r| r.name == name)
        .unwrap()
        .place
}

#[test]
fn clicking_a_free_branch_switches_this_worktree() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let git = committed();
    let review = FakeReviewGit::default();
    let (_tmp, _root, mut h) = open_branches(&rt, &git, &review, |root, r| {
        r.set_branches(Ok(vec![
            branch("feature/login", Checkout::Free),
            branch("main", Checkout::Local(root.to_path_buf())),
        ]));
    });
    assert!(
        h.state()
            .state
            .action_log()
            .contains(&UiAction::ListBranches),
        "opening the popover reads the lists"
    );
    assert_eq!(review.calls(ReviewOp::Branches), 1);
    assert_eq!(review.calls(ReviewOp::Worktrees), 1);
    assert_eq!(place_of(&h, "main"), BranchPlace::Here);
    h.get_by_label("main, current branch");
    h.get_by_label(SWITCH_NOTE);
    h.get_by_label("Switch to feature/login").click();
    h.run();
    let s = &mut h.state_mut().state;
    assert!(
        s.action_log()
            .contains(&UiAction::SwitchBranch("feature/login".into()))
    );
    assert!(s.run_until(WAIT, |s| {
        s.git_switching().is_none()
            && s.git_repo()
                .is_some_and(|r| r.head.name() == "feature/login")
    }));
    assert_eq!(git.switches(), ["feature/login"]);
    assert_eq!(s.git_switch_error(), None);
    assert_eq!(
        review.calls(ReviewOp::Branches),
        2,
        "the lists are read again after a switch"
    );
    h.run();
    h.get_by_label_contains("Git branch feature/login");
}

#[test]
fn a_refused_switch_says_why() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let git = committed();
    git.set_switch(Err(GitReadError::Failed(
        "switch failed: error: Your local changes would be overwritten by checkout".into(),
    )));
    let review = FakeReviewGit::default();
    let (_tmp, _root, mut h) = open_branches(&rt, &git, &review, |_, r| {
        r.set_branches(Ok(vec![branch("side", Checkout::Free)]));
    });
    h.get_by_label("Switch to side").click();
    h.run();
    let s = &mut h.state_mut().state;
    assert!(s.run_until(WAIT, |s| s.git_switch_error().is_some()));
    h.run();
    h.get_by_label_contains("Could not switch to side");
    h.get_by_label_contains("would be overwritten");
    h.get_by_label("Git branch main, SchemaHouse files committed");
}

#[test]
fn worktrees_are_listed_and_another_one_opens() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let git = committed();
    let review = FakeReviewGit::default();
    let other = tempfile::tempdir().unwrap();
    let wt = other.path().join("api");
    std::fs::create_dir_all(&wt).unwrap();
    let gone = other.path().join("gone");
    let (_tmp, _root, mut h) = open_branches(&rt, &git, &review, |root, r| {
        r.set_branches(Ok(vec![
            branch("feature/api", Checkout::Local(wt.clone())),
            branch("main", Checkout::Local(root.to_path_buf())),
            branch("old", Checkout::Local(gone.clone())),
            branch("far", Checkout::Network),
        ]));
        r.set_worktrees(Ok(vec![
            worktree(root, WorktreeHead::Branch("main".into()), false),
            worktree(&wt, WorktreeHead::Branch("feature/api".into()), false),
            worktree(&gone, WorktreeHead::Branch("old".into()), true),
        ]));
    });
    let rows = places(&h).worktrees.unwrap();
    assert_eq!(
        rows.iter().map(|w| (w.here, w.gone)).collect::<Vec<_>>(),
        [(true, false), (false, false), (false, true)]
    );
    assert_eq!(
        place_of(&h, "feature/api"),
        BranchPlace::Worktree(wt.clone())
    );
    assert_eq!(place_of(&h, "old"), BranchPlace::Gone(gone.clone()));
    assert_eq!(place_of(&h, "far"), BranchPlace::Network);
    h.get_by_label_contains(", current worktree, main");
    h.get_by_label("far, checked out in another worktree");
    assert!(h.query_by_label("Switch to feature/api").is_none());
    // A gone worktree copies the prune command.
    h.get_by_label("Copy git worktree prune for old").click();
    h.run();
    h.get_by_label("Copied git worktree prune for old");
    // Another worktree opens the same project folder there.
    h.get_by_label_contains("Open worktree").click();
    h.run();
    assert!(
        h.state()
            .state
            .action_log()
            .contains(&UiAction::OpenPath(wt.join("db/migrations/"))),
    );
    assert!(git.switches().is_empty(), "nothing was switched");
}

#[test]
fn a_failed_worktree_read_still_lists_the_branches() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let git = committed();
    let review = FakeReviewGit::default();
    let (_tmp, _root, h) = open_branches(&rt, &git, &review, |_, r| {
        r.set_branches(Ok(vec![branch("side", Checkout::Free)]));
        r.set_worktrees(Err(GitReadError::Failed(
            "a worktree is recorded on a network path".into(),
        )));
    });
    h.get_by_label_contains("The worktrees could not be read");
    h.get_by_label("Switch to side");
}

#[test]
fn a_failed_branch_read_says_why() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let git = committed();
    let review = FakeReviewGit::default();
    let (_tmp, _root, h) = open_branches(&rt, &git, &review, |_, r| {
        r.set_branches(Err(GitReadError::Unavailable(
            UnavailableReason::GitNotFound,
        )));
    });
    h.get_by_label_contains("The branches could not be read");
    assert!(h.query_by_label(SWITCH_NOTE).is_none());
}

#[test]
fn closing_the_workspace_clears_the_lists() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let git = committed();
    let review = FakeReviewGit::default();
    let (_tmp, _root, mut h) = open_branches(&rt, &git, &review, |_, r| {
        r.set_branches(Ok(vec![branch("main", Checkout::Free)]));
    });
    let id = workspace_id(&h);
    let s = &mut h.state_mut().state;
    s.git.clear();
    assert_eq!(s.git_branches(), None);
    // Late results for another workspace are dropped.
    s.handle_event(AppEvent::GitBranches {
        workspace: id + 1000,
        places: Err(GitReadError::NotFound),
    });
    s.handle_event(AppEvent::BranchSwitched {
        workspace: id + 1000,
        branch: "other".into(),
        result: Err(GitReadError::NotFound),
    });
    assert_eq!(s.git_branches(), None);
    assert_eq!(s.git_switch_error(), None);
}

fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

#[test]
fn a_real_repository_through_the_job() {
    if !git_available() {
        eprintln!("git is not installed; skipping");
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    // After its first (parse-only) build dbmate-postgres has all three
    // SchemaHouse files: untracked in a new repo.
    let (tmp, root) = fixture_no_git("dbmate-postgres");
    support::first_build_parse_only(&rt, tmp.path(), &root);
    git(&root, &["init", "-q"]);
    git(&root, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
    let mut h = open_root(&rt, Arc::new(RealGit::default()), tmp.path(), &root);
    let status = h.state().state.git_status().cloned().unwrap();
    let GitStatus::Repo(repo) = status else {
        panic!("expected a repository, got {status:?}");
    };
    assert_eq!(repo.head, GitHead::Branch("trunk".into()));
    assert_eq!(repo.head_commit, None, "no commits yet");
    let states: Vec<FileState> = repo.files.iter().map(|f| f.state).collect();
    assert_eq!(states, [FileState::Untracked; 3]);
    assert_eq!(
        repo.add_command().as_deref(),
        Some(
            "git add -- db/migrations/schemahouse.toml db/migrations/schemahouse.snapshot.json \
             db/migrations/schemahouse.dbml"
        )
    );
    click_chip(
        &mut h,
        "Git branch trunk, 3 SchemaHouse files not committed",
    );
    h.get_by_label(COPY_COMMAND);

    // Commit the files; refocusing the window picks it up.
    git(
        &root,
        &[
            "add",
            "--",
            "db/migrations/schemahouse.toml",
            "db/migrations/schemahouse.snapshot.json",
            "db/migrations/schemahouse.dbml",
        ],
    );
    git(
        &root,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "diagram",
        ],
    );
    let s = &mut h.state_mut().state;
    s.dispatch(UiAction::RefreshGit);
    assert!(s.run_until(WAIT, |s| s.git_repo().is_some_and(|r| r.all_committed())));
    h.run();
    h.get_by_label("Git branch trunk, SchemaHouse files committed");
}
