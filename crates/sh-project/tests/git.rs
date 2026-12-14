//! U9 / KTD8: read-only git status of the SchemaHouse files, and the
//! migration-review plan's KTD2 hardening of the chip (network-path
//! pre-flight, discovery ceiling).
//!
//! Temp-repo tests are skipped (they pass trivially with a "SKIPPED" note
//! on stderr) when no `git` is on PATH or it is older than 2.44 (no
//! `--no-lazy-fetch`, so the chip is always hidden). Every real run goes
//! through a recording runner that asserts the hardening flags and the
//! absence of the `status` subcommand.

#[macro_use]
#[path = "common/git_repo.rs"]
mod git_repo;

use std::cell::RefCell;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use git_repo::{
    MIN_GIT, Recorder, Repo, assert_hardened, file_url, git_at, git_version, is_preflight_read,
    marker_command, network_cases, slow_program,
};
use sh_project::CancelToken;
use sh_project::git::{
    FileState, GitHead, GitInvocation, GitLimits, GitOutput, GitRunError, GitRunner, GitStatus,
    HARDENING_ARGS, ProcessGitRunner, RepoStatus, UnknownReason, git_add_command, git_status,
    git_status_with,
};

const TOML: &str = "db/migrations/schemahouse.toml";
const SNAP: &str = "db/migrations/schemahouse.snapshot.json";

/// The chip over `runner` for the project at `project` inside the
/// repository bound `bound`.
fn chip(runner: &dyn GitRunner, bound: &Path, project: &Path, files: &[&str]) -> GitStatus {
    git_status_with(runner, bound, project, files)
}

/// Status of `files` for the project at `<repo>/<sub>` (bound: the
/// repository root), recording every git invocation.
fn status_in(repo: &Repo, sub: &str, files: &[&str]) -> (GitStatus, Vec<Vec<String>>) {
    let project = if sub.is_empty() {
        repo.root().to_path_buf()
    } else {
        repo.root().join(sub)
    };
    run_recorded(repo.root(), &project, files)
}

fn status(repo: &Repo) -> (GitStatus, Vec<Vec<String>>) {
    status_in(repo, "", &[TOML, SNAP])
}

fn run_recorded(bound: &Path, project: &Path, files: &[&str]) -> (GitStatus, Vec<Vec<String>>) {
    let recorder = Recorder::new();
    let status = chip(&recorder, bound, project, files);
    let log = recorder.calls();
    assert_hardened(&log);
    (status, log)
}

fn repo_status(status: &GitStatus) -> &RepoStatus {
    match status {
        GitStatus::Repo(r) => r,
        other => panic!("expected a repo status, got {other:?}"),
    }
}

fn states(status: &GitStatus) -> Vec<FileState> {
    repo_status(status).files.iter().map(|f| f.state).collect()
}

#[test]
fn committed_files_are_committed() {
    require_git!();
    let repo = Repo::new();
    repo.write(TOML, b"[source]\nadapter = \"dbmate\"\n");
    repo.write(SNAP, b"{}\n");
    repo.commit_all("init");

    let (status, _) = status(&repo);
    let r = repo_status(&status);
    assert_eq!(r.head, GitHead::Branch("trunk".into()));
    assert!(r.head_commit.is_some());
    assert_eq!(
        states(&status),
        [FileState::Committed, FileState::Committed]
    );
    assert!(r.all_committed());
    assert_eq!(r.files[0].repo_path, TOML);
    assert_eq!(r.files[0].path, Path::new(TOML));
    assert_eq!(r.add_command(), None, "nothing to add");
}

#[test]
fn changed_working_file_is_modified() {
    require_git!();
    let repo = Repo::new();
    repo.write(TOML, b"a = 1\n");
    repo.write(SNAP, b"{}\n");
    repo.commit_all("init");
    repo.write(TOML, b"a = 2\n");

    let (status, _) = status(&repo);
    assert_eq!(states(&status), [FileState::Modified, FileState::Committed]);
    let r = repo_status(&status);
    assert!(!r.all_committed());
    assert_eq!(
        r.add_command().as_deref(),
        Some("git add -- db/migrations/schemahouse.toml")
    );
}

#[test]
fn index_only_changes_are_staged() {
    require_git!();
    let repo = Repo::new();
    repo.write(SNAP, b"{}\n");
    repo.commit_all("init");
    // New file in the index, absent from HEAD.
    repo.write(TOML, b"a = 1\n");
    repo.git(&["add", TOML]);
    // Changed file staged.
    repo.write(SNAP, b"{\"x\": 1}\n");
    repo.git(&["add", SNAP]);

    let (status, _) = status(&repo);
    assert_eq!(states(&status), [FileState::Staged, FileState::Staged]);
}

#[test]
fn untracked_and_ignored_files() {
    require_git!();
    let repo = Repo::new();
    repo.write(".gitignore", b"*.snapshot.json\n");
    repo.commit_all("ignore");
    repo.write(TOML, b"a = 1\n");
    repo.write(SNAP, b"{}\n");

    let (status, _) = status(&repo);
    assert_eq!(states(&status), [FileState::Untracked, FileState::Ignored]);
    // Ignored files are not offered for `git add`.
    assert_eq!(
        repo_status(&status).add_command().as_deref(),
        Some("git add -- db/migrations/schemahouse.toml")
    );
}

#[test]
fn absent_files_are_missing() {
    require_git!();
    let repo = Repo::new();
    repo.write(TOML, b"a = 1\n");
    repo.commit_all("init");
    std::fs::remove_file(repo.root().join(TOML)).unwrap();

    let (status, _) = status(&repo);
    assert_eq!(states(&status), [FileState::Missing, FileState::Missing]);
}

#[test]
fn crlf_only_difference_counts_as_committed() {
    require_git!();
    let repo = Repo::new();
    repo.write(TOML, b"[source]\nadapter = \"dbmate\"\n");
    repo.write(SNAP, b"{\n  \"a\": 1\n}\n");
    repo.commit_all("init");
    repo.write(TOML, b"[source]\r\nadapter = \"dbmate\"\r\n");
    // CRLF plus a real change is still a change.
    repo.write(SNAP, b"{\r\n  \"a\": 2\r\n}\r\n");

    let (status, _) = status(&repo);
    assert_eq!(states(&status), [FileState::Committed, FileState::Modified]);
}

#[test]
fn project_in_a_repo_subfolder_uses_repo_relative_paths() {
    require_git!();
    let repo = Repo::new();
    repo.write(&format!("app/{TOML}"), b"a = 1\n");
    repo.write(&format!("app/{SNAP}"), b"{}\n");
    // Same names at the repo root must not be confused with the project's.
    repo.write(TOML, b"other\n");
    repo.commit_all("init");
    repo.write(&format!("app/{SNAP}"), b"{\"changed\": true}\n");

    let (status, _) = status_in(&repo, "app", &[TOML, SNAP]);
    let r = repo_status(&status);
    assert_eq!(r.prefix, "app/");
    assert_eq!(r.files[0].repo_path, format!("app/{TOML}"));
    assert_eq!(r.files[1].repo_path, format!("app/{SNAP}"));
    assert_eq!(states(&status), [FileState::Committed, FileState::Modified]);
    assert_eq!(
        r.add_command().as_deref(),
        Some("git add -- app/db/migrations/schemahouse.snapshot.json")
    );
}

#[test]
fn fresh_repo_without_commits_shows_branch() {
    require_git!();
    let repo = Repo::new();
    repo.write(TOML, b"a = 1\n");
    repo.write(SNAP, b"{}\n");
    repo.git(&["add", SNAP]);

    let (status, _) = status(&repo);
    let r = repo_status(&status);
    assert_eq!(r.head, GitHead::Branch("trunk".into()));
    assert_eq!(r.head.name(), "trunk");
    assert_eq!(r.head_commit, None);
    assert_eq!(states(&status), [FileState::Untracked, FileState::Staged]);
}

#[test]
fn detached_head_shows_short_commit_id() {
    require_git!();
    let repo = Repo::new();
    repo.write(TOML, b"a = 1\n");
    repo.write(SNAP, b"{}\n");
    repo.commit_all("init");
    repo.git(&["checkout", "-q", "--detach"]);
    let short = repo.git(&["rev-parse", "--short", "HEAD"]);

    let (status, _) = status(&repo);
    let r = repo_status(&status);
    assert_eq!(r.head, GitHead::Detached(short.clone()));
    assert_eq!(r.head_commit.as_deref(), Some(short.as_str()));
    assert_eq!(
        states(&status),
        [FileState::Committed, FileState::Committed]
    );
}

#[test]
fn local_filter_driver_yields_unknown_after_only_the_config_read() {
    require_git!();
    let repo = Repo::new();
    repo.write(TOML, b"a = 1\n");
    repo.write(SNAP, b"{}\n");
    repo.commit_all("init");
    repo.git(&["config", "filter.x.clean", "cat"]);
    repo.write(".gitattributes", b"schemahouse.toml filter=x\n");

    let (status, log) = status(&repo);
    assert_eq!(status, GitStatus::Unknown(UnknownReason::LocalFilterDriver));
    // The network pre-flight's own config reads come first.
    let log: Vec<_> = log.into_iter().filter(|a| !is_preflight_read(a)).collect();
    assert_eq!(log.len(), 1, "commands after the config read: {log:?}");
    assert!(log[0].iter().any(|a| a == "config"), "{log:?}");
    assert!(log[0].iter().any(|a| a == "--show-scope"), "{log:?}");
}

#[test]
fn unsafe_path_characters_offer_no_copy_command() {
    require_git!();
    let repo = Repo::new();
    repo.write("a&calc/schemahouse.toml", b"a = 1\n");
    repo.write("a&calc/schemahouse.snapshot.json", b"{}\n");

    let (status, _) = status_in(
        &repo,
        "",
        &[
            "a&calc/schemahouse.toml",
            "a&calc/schemahouse.snapshot.json",
        ],
    );
    let r = repo_status(&status);
    assert_eq!(
        states(&status),
        [FileState::Untracked, FileState::Untracked]
    );
    assert_eq!(r.files[0].repo_path, "a&calc/schemahouse.toml");
    assert_eq!(r.add_command(), None);
    assert_eq!(git_add_command(&["a&calc/schemahouse.toml"]), None);
}

#[test]
fn folder_outside_a_repository_is_not_a_repo() {
    require_git!();
    let tmp = tempfile::tempdir().unwrap();
    // A temp dir that happens to sit inside a repository cannot test this.
    let inside = Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .current_dir(tmp.path())
        .output()
        .unwrap()
        .status
        .success();
    if inside {
        eprintln!("temp dir is inside a git repository; skipping");
        return;
    }
    let (status, _) = run_recorded(tmp.path(), tmp.path(), &[TOML, SNAP]);
    assert_eq!(status, GitStatus::NotARepo);
}

#[test]
fn missing_git_binary_yields_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    let git = tmp.path().join("no-such-git.exe");
    let status = git_status(&git, tmp.path(), tmp.path(), &[TOML, SNAP]);
    assert_eq!(status, GitStatus::Unknown(UnknownReason::GitNotFound));
}

fn invocation<'a>(cwd: &'a Path, args: &'a [String], limits: GitLimits) -> GitInvocation<'a> {
    GitInvocation {
        cwd,
        args,
        stdin: None,
        limits,
        cancel: None,
        ceiling: None,
    }
}

const SHORT: GitLimits = GitLimits {
    timeout: Duration::from_millis(500),
    max_output: 1 << 20,
};

#[test]
fn process_exceeding_the_timeout_is_killed() {
    let Some((program, args)) = slow_program() else {
        eprintln!("no slow program available; skipping");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let runner = ProcessGitRunner::new(program);
    let started = Instant::now();
    let result = runner.run(&invocation(tmp.path(), &args, SHORT));
    assert!(matches!(result, Err(GitRunError::TimedOut)), "{result:?}");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "waited {:?}",
        started.elapsed()
    );
}

#[test]
fn cancelled_process_is_killed() {
    let Some((program, args)) = slow_program() else {
        eprintln!("no slow program available; skipping");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let runner = ProcessGitRunner::new(program);
    let token = CancelToken::new();
    let canceller = {
        let token = token.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            token.cancel();
        })
    };
    let started = Instant::now();
    let limits = GitLimits {
        timeout: Duration::from_secs(60),
        max_output: 1 << 20,
    };
    let result = runner.run(&GitInvocation {
        cancel: Some(&token),
        ..invocation(tmp.path(), &args, limits)
    });
    canceller.join().unwrap();
    assert!(matches!(result, Err(GitRunError::Cancelled)), "{result:?}");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "waited {:?}",
        started.elapsed()
    );
}

#[test]
fn output_beyond_the_cap_is_flagged_truncated() {
    require_git!();
    let repo = Repo::new();
    repo.write("big.txt", &vec![b'x'; 64 * 1024]);
    let oid = repo.git(&["hash-object", "-w", "big.txt"]);
    let runner = ProcessGitRunner::new("git");
    let args: Vec<String> = ["cat-file", "blob", &oid].map(String::from).to_vec();
    let limits = GitLimits {
        timeout: Duration::from_secs(10),
        max_output: 1000,
    };
    let out = runner.run(&invocation(repo.root(), &args, limits)).unwrap();
    assert_eq!(out.code, Some(0));
    assert!(out.truncated);
    assert_eq!(out.stdout.len(), 1000);
    let out = runner
        .run(&invocation(repo.root(), &args, GitLimits::CHIP))
        .unwrap();
    assert!(!out.truncated);
    assert_eq!(out.stdout.len(), 64 * 1024);
}

/// `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_0` / `GIT_CONFIG_VALUE_0` in the
/// parent environment never reach git.
#[test]
fn command_line_config_from_the_environment_does_not_reach_git() {
    require_git!();
    let repo = Repo::new();
    // SAFETY: the key is unique to this test and harmless to every other
    // git invocation in this process.
    unsafe {
        std::env::set_var("GIT_CONFIG_COUNT", "1");
        std::env::set_var("GIT_CONFIG_KEY_0", "shtest.leaked");
        std::env::set_var("GIT_CONFIG_VALUE_0", "yes");
    }
    let args: Vec<String> = ["config", "--get", "shtest.leaked"]
        .map(String::from)
        .to_vec();
    let out = ProcessGitRunner::new("git").run(&invocation(repo.root(), &args, GitLimits::CHIP));
    // Visible to a plain child, so the test does exercise the scrubbing.
    let plain = Command::new("git")
        .args(["config", "--get", "shtest.leaked"])
        .current_dir(repo.root())
        .output()
        .unwrap();
    unsafe {
        std::env::remove_var("GIT_CONFIG_COUNT");
        std::env::remove_var("GIT_CONFIG_KEY_0");
        std::env::remove_var("GIT_CONFIG_VALUE_0");
    }
    assert_eq!(String::from_utf8_lossy(&plain.stdout).trim(), "yes");
    let out = out.unwrap();
    assert_eq!(out.code, Some(1), "leaked: {:?}", out.stdout);
}

#[test]
fn timeout_yields_unknown() {
    let Some((program, args)) = slow_program() else {
        eprintln!("no slow program available; skipping");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let slow = ProcessGitRunner::new(program);
    // Whatever git command is asked for, run the slow program instead.
    let runner = |inv: &GitInvocation<'_>| slow.run(&invocation(inv.cwd, &args, SHORT));
    let status = chip(&runner, tmp.path(), tmp.path(), &[TOML, SNAP]);
    assert_eq!(status, GitStatus::Unknown(UnknownReason::TimedOut));
}

fn reply(code: i32, stdout: &str, stderr: &str) -> Result<GitOutput, GitRunError> {
    Ok(GitOutput {
        code: Some(code),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.to_owned(),
        truncated: false,
    })
}

fn subcommand<'a>(inv: &'a GitInvocation<'_>) -> &'a str {
    inv.args
        .get(HARDENING_ARGS.len()..)
        .unwrap_or_default()
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str)
        .unwrap_or("")
}

#[test]
fn dubious_ownership_yields_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    let runner = |inv: &GitInvocation<'_>| match subcommand(inv) {
        "config" => reply(1, "", ""),
        _ => reply(
            128,
            "",
            "fatal: detected dubious ownership in repository at '/x'\n",
        ),
    };
    let status = chip(&runner, tmp.path(), tmp.path(), &[TOML]);
    assert_eq!(status, GitStatus::Unknown(UnknownReason::DubiousOwnership));
}

#[test]
fn any_unexpected_exit_yields_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("db/migrations")).unwrap();
    std::fs::write(tmp.path().join(TOML), "a = 1\n").unwrap();
    let runner = |inv: &GitInvocation<'_>| match subcommand(inv) {
        "config" => reply(1, "", ""),
        "rev-parse" if inv.args.iter().any(|a| a == "--show-prefix") => reply(0, "\n", ""),
        "symbolic-ref" => reply(0, "main\n", ""),
        "rev-parse" => reply(0, "abc1234\n", ""),
        "ls-tree" => reply(128, "", "fatal: something odd\n"),
        _ => reply(0, "", ""),
    };
    let status = chip(&runner, tmp.path(), tmp.path(), &[TOML]);
    assert!(
        matches!(status, GitStatus::Unknown(UnknownReason::Failed(_))),
        "{status:?}"
    );
}

#[test]
fn paths_escaping_the_project_are_refused_without_running_git() {
    let tmp = tempfile::tempdir().unwrap();
    let calls = RefCell::new(0);
    let runner = |_: &GitInvocation<'_>| {
        *calls.borrow_mut() += 1;
        reply(0, "", "")
    };
    let status = chip(&runner, tmp.path(), tmp.path(), &["../outside.toml"]);
    assert!(
        matches!(status, GitStatus::Unknown(UnknownReason::InvalidPath(_))),
        "{status:?}"
    );
    assert_eq!(*calls.borrow(), 0);
}

#[test]
fn glob_characters_in_paths_are_literal() {
    require_git!();
    let repo = Repo::new();
    // `db[1]` as a glob would match `db1`.
    repo.write("db1/schemahouse.toml", b"a = 1\n");
    repo.commit_all("init");
    repo.write("db[1]/schemahouse.toml", b"a = 1\n");

    let (status, _) = status_in(
        &repo,
        "",
        &["db[1]/schemahouse.toml", "db1/schemahouse.toml"],
    );
    assert_eq!(
        states(&status),
        [FileState::Untracked, FileState::Committed]
    );
}

// ---------------------------------------------------------------------------
// Repository-configured programs (KTD8): the chip must never run them.

fn write_project_files(project: &Path) {
    for (rel, bytes) in [(TOML, "a = 1\n"), (SNAP, "{}\n")] {
        let path = project.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}

/// A bare "remote" in `dir/remote.git` holding one commit with both files,
/// serving partial clones. Returns its `file://` URL.
fn promisor_remote(dir: &Path) -> String {
    let src = dir.join("src");
    std::fs::create_dir(&src).unwrap();
    git_at(&src, &["init", "-q"]);
    write_project_files(&src);
    git_at(&src, &["add", "-A"]);
    git_at(&src, &["commit", "-q", "-m", "init"]);
    git_at(dir, &["clone", "-q", "--bare", "src", "remote.git"]);
    let remote = dir.join("remote.git");
    git_at(&remote, &["config", "uploadpack.allowFilter", "true"]);
    git_at(
        &remote,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    file_url(&remote)
}

/// HEAD's tree is not in the local object store (checked without fetching).
fn head_tree_missing(repo: &Path) -> bool {
    !Command::new("git")
        .args(["--no-lazy-fetch", "cat-file", "-e", "HEAD^{tree}"])
        .current_dir(repo)
        .output()
        .unwrap()
        .status
        .success()
}

#[test]
fn partial_clone_never_lazy_fetches_through_the_configured_upload_pack() {
    require_git!();
    let tmp = tempfile::tempdir().unwrap();
    let url = promisor_remote(tmp.path());
    git_at(
        tmp.path(),
        &[
            "clone",
            "-q",
            "--filter=tree:0",
            "--no-checkout",
            &url,
            "clone",
        ],
    );
    let clone = tmp.path().join("clone");
    let marker = tmp.path().join("marker");
    git_at(
        &clone,
        &[
            "config",
            "remote.origin.uploadpack",
            &marker_command(&marker),
        ],
    );
    write_project_files(&clone);
    assert!(head_tree_missing(&clone), "fixture: HEAD's tree is local");

    let (status, log) = run_recorded(&clone, &clone, &[TOML, SNAP]);
    assert!(
        !marker.exists(),
        "a lazy fetch ran remote.origin.uploadpack; invocations: {log:?}"
    );
    assert!(
        matches!(status, GitStatus::Unknown(UnknownReason::Failed(_))),
        "a missing HEAD tree must hide the chip, got {status:?}"
    );
}

#[test]
fn embedded_bare_repository_is_never_used() {
    require_git!();
    let tmp = tempfile::tempdir().unwrap();
    let url = promisor_remote(tmp.path());
    // A work tree that contains a bare repository layout (it can arrive as
    // ordinary files through a clone); the project folder is that layout.
    let outer = tmp.path().join("outer");
    std::fs::create_dir(&outer).unwrap();
    git_at(&outer, &["init", "-q"]);
    git_at(
        &outer,
        &[
            "clone",
            "-q",
            "--bare",
            "--filter=tree:0",
            &url,
            "vendor/evil",
        ],
    );
    let evil = outer.join("vendor/evil");
    let marker = tmp.path().join("marker");
    git_at(
        &evil,
        &[
            "config",
            "remote.origin.uploadpack",
            &marker_command(&marker),
        ],
    );
    write_project_files(&evil);

    let (status, log) = run_recorded(&outer, &evil, &[TOML, SNAP]);
    assert!(
        !marker.exists(),
        "the embedded bare repository's config ran a program; invocations: {log:?}"
    );
    assert!(
        matches!(status, GitStatus::Unknown(_) | GitStatus::NotARepo),
        "{status:?}"
    );
    // Refused at discovery: nothing read the bare repository's objects.
    assert!(
        !log.iter().any(|args| args.iter().any(|a| a == "ls-tree")),
        "git used the embedded bare repository: {log:?}"
    );
}

#[test]
fn git_older_than_2_44_fails_closed() {
    let Some(version) = git_version() else {
        eprintln!("SKIPPED: git not found on PATH");
        return;
    };
    if version >= MIN_GIT {
        eprintln!(
            "SKIPPED: git {}.{} supports --no-lazy-fetch; nothing to check for old git",
            version.0, version.1
        );
        return;
    }
    let repo = Repo::new();
    repo.write(TOML, b"a = 1\n");
    repo.write(SNAP, b"{}\n");
    repo.commit_all("init");
    let (status, _) = status(&repo);
    assert!(
        matches!(status, GitStatus::Unknown(UnknownReason::Failed(_))),
        "{status:?}"
    );
}

// ---------------------------------------------------------------------------
// Network paths and discovery (migration-review plan KTD2 items 4 and 5).

/// Every network-path case hides the chip with `NetworkPath`, and git is
/// never asked to discover or open the repository: the only invocations
/// are the pre-flight's own `config --file <f> --no-includes` reads.
#[test]
fn network_path_metadata_hides_the_chip_before_git_opens_the_repository() {
    require_git!();
    let mut failures = Vec::new();
    for case in network_cases() {
        let repo = Repo::new();
        let Some((bound, project)) = (case.setup)(&repo) else {
            continue;
        };
        let recorder = Recorder::new();
        let status = chip(&recorder, &bound, &project, &[TOML]);
        let calls = recorder.calls();
        let opened: Vec<_> = calls.iter().filter(|a| !is_preflight_read(a)).collect();
        if status != GitStatus::Unknown(UnknownReason::NetworkPath) || !opened.is_empty() {
            failures.push(format!(
                "{}: status {status:?}, repository invocations {opened:?}",
                case.name
            ));
        }
        if !calls.is_empty() {
            assert_hardened(&calls);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A project under the user's home with no `.git` between it and home, and
/// a planted `.git` above home (CVE-2022-24765 class): the bound is the
/// project folder itself, and the ceiling keeps git from using the planted
/// repository.
#[test]
fn planted_repository_above_home_is_never_used() {
    require_git!();
    let tmp = tempfile::tempdir().unwrap();
    git_at(tmp.path(), &["init", "-q"]);
    let project = tmp.path().join("home/me/proj");
    std::fs::create_dir_all(project.join("db/migrations")).unwrap();
    std::fs::write(project.join(TOML), "a = 1\n").unwrap();
    let (status, log) = run_recorded(&project, &project, &[TOML]);
    assert_eq!(status, GitStatus::NotARepo, "{log:?}");
}

/// The chip refuses a repository that git finds somewhere other than the
/// bound the app chose (a nested repository between project and bound).
#[test]
fn repository_other_than_the_bound_hides_the_chip() {
    require_git!();
    let outer = Repo::new();
    outer.commit_all("init");
    let inner = outer.root().join("sub");
    std::fs::create_dir_all(&inner).unwrap();
    git_at(&inner, &["init", "-q"]);
    std::fs::create_dir_all(inner.join("db/migrations")).unwrap();
    std::fs::write(inner.join(TOML), "a = 1\n").unwrap();
    let (status, _) = run_recorded(outer.root(), &inner, &[TOML]);
    assert!(
        matches!(status, GitStatus::Unknown(UnknownReason::Failed(_))),
        "{status:?}"
    );
}
