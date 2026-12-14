//! Shared helpers for the git chip and git reader tests: a temp repository
//! with deterministic settings, `require_git!`, recording runners, marker
//! programs and the hostile network-path fixtures.
#![allow(dead_code)]

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;

use sh_project::git::{
    GitInvocation, GitOutput, GitRunError, GitRunner, HARDENING_ARGS, ProcessGitRunner,
};

/// The chip and the reader need `--no-lazy-fetch`, added in git 2.44.
pub const MIN_GIT: (u32, u32) = (2, 44);

/// `(major, minor)` of the `git` on PATH, `None` when there is none.
pub fn git_version() -> Option<(u32, u32)> {
    let out = Command::new("git").arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    // "git version 2.53.0.windows.1", "git version 2.39.2 (Apple Git-143)".
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace().nth(2)?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Return early (the test passes with a `SKIPPED:` note) when git is missing
/// or older than 2.44.
macro_rules! require_git {
    () => {
        match $crate::git_repo::git_version() {
            None => {
                eprintln!("SKIPPED: git not found on PATH");
                return;
            }
            Some((major, minor)) if (major, minor) < $crate::git_repo::MIN_GIT => {
                eprintln!(
                    "SKIPPED: git {major}.{minor} is older than 2.44 \
                     (no --no-lazy-fetch; git features are unavailable)"
                );
                return;
            }
            Some(_) => {}
        }
    };
}

/// Run `git` in `dir` with deterministic settings; panics on failure.
pub fn git_at(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.safecrlf=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "init.defaultBranch=trunk",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

/// Like [`git_at`] with bytes on stdin.
pub fn git_stdin(dir: &Path, args: &[&str], stdin: &[u8]) -> String {
    use std::io::Write;
    let mut child = Command::new("git")
        .args(args)
        .current_dir(dir)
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

/// A temp repository with deterministic settings (no autocrlf, no signing,
/// branch `trunk`).
pub struct Repo {
    pub tmp: tempfile::TempDir,
}

impl Repo {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = Repo { tmp };
        repo.git(&["init", "-q"]);
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/trunk"]);
        repo
    }

    pub fn root(&self) -> &Path {
        self.tmp.path()
    }

    pub fn git(&self, args: &[&str]) -> String {
        git_at(self.root(), args)
    }

    pub fn write(&self, rel: &str, bytes: &[u8]) {
        let path = self.root().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    pub fn commit_all(&self, msg: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// The repository's git directory (`.git`).
    pub fn git_dir(&self) -> PathBuf {
        self.root().join(".git")
    }
}

/// One recorded invocation.
#[derive(Debug, Clone)]
pub struct Call {
    pub args: Vec<String>,
    pub stdin: Option<Vec<u8>>,
    /// Stderr of the real run (empty when the run failed to start).
    pub stderr: String,
}

/// Every invocation, recorded while forwarding to the real git.
pub struct Recorder {
    pub real: ProcessGitRunner,
    pub log: RefCell<Vec<Call>>,
}

impl Recorder {
    pub fn new() -> Self {
        Recorder {
            real: ProcessGitRunner::new(PathBuf::from("git")),
            log: RefCell::new(Vec::new()),
        }
    }

    /// Every invocation's argv.
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.log.borrow().iter().map(|c| c.args.clone()).collect()
    }

    pub fn full_calls(&self) -> Vec<Call> {
        self.log.borrow().clone()
    }

    pub fn count(&self) -> usize {
        self.log.borrow().len()
    }
}

impl GitRunner for Recorder {
    fn run(&self, inv: &GitInvocation<'_>) -> Result<GitOutput, GitRunError> {
        let result = self.real.run(inv);
        self.log.borrow_mut().push(Call {
            args: inv.args.to_vec(),
            stdin: inv.stdin.map(<[u8]>::to_vec),
            stderr: result
                .as_ref()
                .map(|o| o.stderr.clone())
                .unwrap_or_default(),
        });
        result
    }
}

/// Every invocation starts with [`HARDENING_ARGS`] and never uses the
/// forbidden subcommands, options or format placeholders.
pub fn assert_hardened(log: &[Vec<String>]) {
    assert!(!log.is_empty(), "no git invocation recorded");
    let n = HARDENING_ARGS.len();
    for args in log {
        assert!(
            args.len() > n && args[..n] == HARDENING_ARGS,
            "hardening flags missing or not first in {args:?}"
        );
        let rest = &args[n..];
        for banned in ["status", "-p", "--follow", "--textconv", "--filters", "-M"] {
            assert!(
                !rest.iter().any(|a| a == banned),
                "`{banned}` used: {args:?}"
            );
        }
        assert!(
            !rest
                .iter()
                .any(|a| a.contains("%G") || a.contains("%(signature")),
            "signature placeholder used: {args:?}"
        );
        if rest.iter().any(|a| a == "log") {
            for flag in [
                "--no-show-signature",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--no-mailmap",
                "--no-color",
            ] {
                assert!(
                    rest.iter().any(|a| a == flag),
                    "log without {flag}: {args:?}"
                );
            }
            assert!(
                !rest
                    .iter()
                    .any(|a| a == "-n" || a.starts_with("--max-count") || a.starts_with("-n")),
                "log with a count limit: {args:?}"
            );
        }
    }
}

/// Is this invocation one of the network pre-flight's config reads
/// (`config --file <f> --no-includes ...`)?
pub fn is_preflight_read(args: &[String]) -> bool {
    let rest = &args[HARDENING_ARGS.len().min(args.len())..];
    rest.first().map(String::as_str) == Some("config")
        && rest.iter().any(|a| a == "--file")
        && rest.iter().any(|a| a == "--no-includes")
}

/// A path as `sh` sees it (Git for Windows runs configured commands through
/// its own `sh`, which accepts `C:/...`).
pub fn sh_path(path: &Path) -> String {
    let s = path.to_str().unwrap().replace('\\', "/");
    assert!(!s.contains('\''), "temp path with a quote: {s}");
    s
}

pub fn file_url(path: &Path) -> String {
    let s = sh_path(path);
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

/// A shell command for `remote.origin.uploadpack` that leaves `marker`
/// behind, then serves the fetch so the attack would otherwise succeed.
pub fn marker_command(marker: &Path) -> String {
    format!("echo pwned > '{}'; git-upload-pack", sh_path(marker))
}

/// A `#!/bin/sh` script at `dir/name` that writes `marker` and fails. Git
/// for Windows runs such scripts through its own `sh`.
pub fn marker_script(dir: &Path, name: &str, marker: &Path) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!("#!/bin/sh\necho ran >> '{}'\nexit 1\n", sh_path(marker)),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

/// `\\localhost\C$\<rest of path>` for a `C:\...` path on Windows (the
/// admin share of the local machine); elsewhere a `//localhost/...` path.
pub fn unc(path: &Path) -> String {
    let s = path.to_str().unwrap();
    if cfg!(windows) && s.len() > 2 && s.as_bytes()[1] == b':' {
        format!(r"\\localhost\{}${}", &s[..1], &s[2..])
    } else {
        format!("//localhost{s}")
    }
}

// ---------------------------------------------------------------------------
// Network-path fixtures: each makes repository metadata name a network path.
// The project is the returned folder; the repository bound is the second
// path.

pub struct NetworkCase {
    pub name: &'static str,
    /// Set up the case in a fresh repository; returns `(bound, project)`, or
    /// `None` when the platform cannot build it (symlinks not permitted).
    pub setup: fn(&Repo) -> Option<(PathBuf, PathBuf)>,
}

fn committed(repo: &Repo) {
    repo.write("db/schemahouse.toml", b"a = 1\n");
    repo.commit_all("init");
}

fn root_case(repo: &Repo) -> Option<(PathBuf, PathBuf)> {
    Some((repo.root().to_path_buf(), repo.root().to_path_buf()))
}

fn write_alternates(repo: &Repo, line: &str) {
    let path = repo.git_dir().join("objects/info/alternates");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("{line}\n")).unwrap();
}

/// A share path that names this repository's own objects, so git would
/// really read it over SMB on Windows.
fn share_objects(repo: &Repo) -> String {
    unc(&repo.git_dir().join("objects"))
}

pub fn network_cases() -> Vec<NetworkCase> {
    vec![
        NetworkCase {
            name: "alternates holding a UNC path",
            setup: |repo| {
                committed(repo);
                write_alternates(repo, &share_objects(repo));
                root_case(repo)
            },
        },
        NetworkCase {
            name: "nested alternates holding a UNC path",
            setup: |repo| {
                committed(repo);
                let local = repo.tmp.path().join("other-objects");
                std::fs::create_dir_all(local.join("info")).unwrap();
                std::fs::write(
                    local.join("info/alternates"),
                    format!("# comment\n{}\n", share_objects(repo)),
                )
                .unwrap();
                write_alternates(repo, local.to_str().unwrap());
                root_case(repo)
            },
        },
        NetworkCase {
            name: "C-quoted alternates line",
            setup: |repo| {
                committed(repo);
                write_alternates(repo, r#""\\\\localhost\\C$\\objects""#);
                root_case(repo)
            },
        },
        NetworkCase {
            name: r"alternates spelled \/localhost/C$",
            setup: |repo| {
                committed(repo);
                write_alternates(repo, r"\/localhost/C$/objects");
                root_case(repo)
            },
        },
        NetworkCase {
            name: r"alternates spelled /\localhost\C$",
            setup: |repo| {
                committed(repo);
                write_alternates(repo, r"/\localhost\C$\objects");
                root_case(repo)
            },
        },
        NetworkCase {
            name: r"alternates spelled \??\UNC\localhost\C$",
            setup: |repo| {
                committed(repo);
                write_alternates(repo, r"\??\UNC\localhost\C$\objects");
                root_case(repo)
            },
        },
        NetworkCase {
            name: "local include.path naming a share",
            setup: |repo| {
                committed(repo);
                repo.git(&["config", "include.path", "//localhost/C$/x.cfg"]);
                root_case(repo)
            },
        },
        NetworkCase {
            name: "includeIf path naming a share",
            setup: |repo| {
                committed(repo);
                repo.git(&[
                    "config",
                    "includeIf.gitdir:/never/.path",
                    "//localhost/C$/x.cfg",
                ]);
                root_case(repo)
            },
        },
        NetworkCase {
            name: "two-level include chain",
            setup: |repo| {
                committed(repo);
                let inner = repo.git_dir().join("inner.cfg");
                std::fs::write(&inner, "[include]\n\tpath = //localhost/C$/x.cfg\n").unwrap();
                // Relative to the including file.
                repo.git(&["config", "include.path", "inner.cfg"]);
                root_case(repo)
            },
        },
        NetworkCase {
            name: "core.worktree naming a share",
            setup: |repo| {
                committed(repo);
                repo.git(&["config", "core.worktree", "//localhost/C$/wt"]);
                root_case(repo)
            },
        },
        NetworkCase {
            name: "linked worktree whose common config includes a share",
            setup: |repo| {
                committed(repo);
                let wt = repo.tmp.path().join("wt");
                repo.git(&["worktree", "add", "-q", wt.to_str().unwrap()]);
                repo.git(&["config", "include.path", "//localhost/C$/x.cfg"]);
                Some((wt.clone(), wt))
            },
        },
        NetworkCase {
            name: "a .git file whose gitdir is a UNC path",
            setup: |repo| {
                let project = repo.tmp.path().join("gitfile");
                std::fs::create_dir_all(&project).unwrap();
                std::fs::write(
                    project.join(".git"),
                    format!("gitdir: {}\n", unc(&repo.git_dir())),
                )
                .unwrap();
                Some((project.clone(), project))
            },
        },
        NetworkCase {
            name: "commondir holding a UNC path",
            setup: |repo| {
                committed(repo);
                let wt = repo.tmp.path().join("wt2");
                repo.git(&["worktree", "add", "-q", wt.to_str().unwrap()]);
                let gitdir = repo.git_dir().join("worktrees/wt2");
                std::fs::write(
                    gitdir.join("commondir"),
                    format!("{}\n", unc(&repo.git_dir())),
                )
                .unwrap();
                Some((wt.clone(), wt))
            },
        },
        NetworkCase {
            name: "alternates file that is a symlink to a share",
            setup: |repo| {
                committed(repo);
                let link = repo.git_dir().join("objects/info/alternates");
                std::fs::create_dir_all(link.parent().unwrap()).unwrap();
                let target = PathBuf::from(r"\\localhost\C$\x");
                #[cfg(windows)]
                let made = std::os::windows::fs::symlink_file(&target, &link);
                #[cfg(unix)]
                let made = std::os::unix::fs::symlink(&target, &link);
                match made {
                    Ok(()) => root_case(repo),
                    Err(e) => {
                        eprintln!("SKIPPED (symlink case): cannot create a symlink: {e}");
                        None
                    }
                }
            },
        },
    ]
}

/// A program that runs far longer than any test timeout.
pub fn slow_program() -> Option<(PathBuf, Vec<String>)> {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let ping = Path::new(&root).join("System32").join("PING.EXE");
        ping.is_file()
            .then(|| (ping, vec!["-n".into(), "60".into(), "127.0.0.1".into()]))
    } else {
        ["/bin/sleep", "/usr/bin/sleep"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
            .map(|p| (p, vec!["60".into()]))
    }
}
