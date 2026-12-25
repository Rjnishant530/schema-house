//! Read-only git status of the three SchemaHouse files (R8, KTD8; the DBML
//! plan added the `schemahouse.dbml` mirror).
//!
//! SchemaHouse never writes to git. This module shells out to the developer's
//! own `git` binary and uses plumbing commands only, because `git status`
//! runs `filter.<driver>.clean` programs from the repository's config when
//! stat data is stale. So:
//!
//! - the `status` subcommand is never invoked;
//! - every invocation starts with [`HARDENING_ARGS`]; `ls-tree`, `ls-files`
//!   and `log` also get `--literal-pathspecs` so `*`, `?` or `[` in a path
//!   never glob (`check-ignore` rejects that option; it does not glob its
//!   arguments);
//! - every invocation has its own [`GitLimits`] (the chip: [`GIT_TIMEOUT`],
//!   3 s, and 1 MiB of output) after which the process tree is killed,
//!   opens no console window on Windows, and gets a null stdin (except
//!   `hash-object --stdin`, which receives file bytes);
//! - the network-path pre-flight runs before git touches the repository, and
//!   git's discovery is confined to the repository bound;
//! - a repository that defines a filter driver in its local or worktree
//!   config yields [`GitStatus::Unknown`] before any other command reads it.
//!
//! Steps: the pre-flight (`config --file <f> --no-includes -z
//! --get-regexp` per config file), `config --show-scope --get-regexp
//! ^filter\.`, `rev-parse --path-format=absolute --show-toplevel
//! --absolute-git-dir --git-common-dir --show-prefix`, `symbolic-ref --short
//! -q HEAD`, `rev-parse --short -q --verify HEAD`, then per file `ls-tree
//! HEAD`, `ls-files -s`, `check-ignore -q` (only for files in neither HEAD
//! nor the index) and `hash-object --no-filters` (plus a CRLF-normalised
//! `hash-object --stdin` when the raw hash differs from the index).
//!
//! # Threat model
//!
//! The project folder is untrusted (a fresh clone), and the chip runs when a
//! project opens and when the window regains focus, so no invocation may run
//! a program named by the repository, open a file over the network, or read
//! a repository other than the one the app chose. The same rules cover the
//! read-only reader in [`crate::git_read`] (migration review, schema
//! history). Each vector, and what closes it (checked against git 2.53 on
//! Windows):
//!
//! - `core.fsmonitor` (a hook run whenever the index is read): overridden to
//!   empty by `-c core.fsmonitor=`.
//! - `filter.<driver>.clean` / `.process`: `hash-object --no-filters`, no
//!   `status`, and the local / worktree `filter.*` check before anything
//!   else reads the repository. `cat-file` never gets `--filters` or
//!   `--textconv`.
//! - Lazy fetch in a partial clone (promisor remote): reading a missing
//!   object (`ls-tree HEAD` on a `--filter=tree:0` clone, a sparse
//!   `.gitignore` blob for `check-ignore`) starts `git fetch`, which runs
//!   `remote.<name>.uploadpack`, `core.sshCommand` or credential helpers from
//!   the repository config. `--no-lazy-fetch` (git 2.44+) plus
//!   `GIT_NO_LAZY_FETCH=1` make the read fail instead.
//! - An embedded bare repository (a directory with `HEAD`, `objects/`,
//!   `refs/` and a `config` that can arrive through an ordinary clone) found
//!   by discovery: `-c safe.bareRepository=explicit` makes git refuse it
//!   (command-line config counts as protected config, where this key is
//!   honoured).
//! - Signature verification: `log.showSignature=true` in the repository
//!   config makes a plain `git log` run `gpg.program` / `gpg.ssh.program`
//!   (`gpg.format=ssh` with an allowed-signers file). Closed by
//!   `-c log.showSignature=false` plus `--no-show-signature` on every `log`;
//!   formats never use `%G*` placeholders (they verify even with
//!   `--no-show-signature`) and `for-each-ref` never uses `%(signature)`.
//! - Replacement objects: `refs/replace/*` silently changes what `cat-file`,
//!   `ls-tree` and `log` return. Closed by `--no-replace-objects` and
//!   `GIT_NO_REPLACE_OBJECTS=1`; `GIT_GRAFT_FILE` points at a path that
//!   cannot exist and `GIT_REPLACE_REF_BASE` is removed.
//! - Pagers, external diffs and textconv: `--no-pager` and `GIT_PAGER=cat`
//!   (`core.pager`, `pager.<cmd>`, `PAGER` removed); `log` always carries
//!   `--no-ext-diff --no-textconv` and never `-p` (`diff.external`,
//!   `diff.<driver>.textconv`).
//! - Path-valued config the commands open: `-c diff.orderFile=/dev/null` (an
//!   empty value or a missing file makes `log` exit 128), and
//!   `core.attributesFile` / `core.excludesFile` pinned to empty, so a
//!   repository cannot make git open a file of its choosing. Also pinned:
//!   `log.follow=false` and `core.multiPackIndex=false` (the second only to
//!   shrink the parsed surface).
//! - Network paths in repository metadata: `-c` overrides do not stop git
//!   from *opening* files that metadata names. Git 2.53 reads over SMB from a
//!   UNC path in `objects/info/alternates`, a local `include.path`, or a
//!   `.git` file's `gitdir:` line, which leaks the user's NTLM hash and lets
//!   the share serve objects. A Rust pre-flight ([`RepoScope::preflight`])
//!   runs before any git call that discovers or opens the repository. It
//!   checks every `.git` entry between the project and its bound, the
//!   `gitdir:` target, `commondir`, the include keys (`include.path`,
//!   `includeIf.*.path`, followed recursively up to depth 10, read with
//!   `config --file <f> --no-includes` from a neutral directory) and
//!   `core.worktree` of `<commondir>/config`, `<gitdir>/config` and
//!   `<gitdir>/config.worktree`, and `objects/info/alternates` (nested,
//!   `#` comments skipped, C-quoted lines unquoted). Each file or directory
//!   is checked with `symlink_metadata` first; a symlink to a network path is
//!   never read through. A value is a network path when its first two
//!   characters are both `\` or `/`, or it starts with `\??\`; the only
//!   allowed prefixed form is `\\?\X:\`. After open, `--show-toplevel`
//!   must equal the bound and `--absolute-git-dir` / `--git-common-dir` must
//!   be local.
//! - Discovery: `GIT_CEILING_DIRECTORIES` is the parent of the repository
//!   bound the app chose (`sh_sources::paths::find_repo_root`, which never
//!   walks above home), so a `.git` planted above home (CVE-2022-24765 class)
//!   is never used. Outside home, git's dubious-ownership check applies and
//!   stays an unavailable reason; `safe.directory` is never added.
//! - Environment: removed are the variables that point git at another
//!   repository, index, config, program or trace file ([`SCRUBBED_ENV`], and
//!   every `GIT_CONFIG_KEY_*`, `GIT_CONFIG_VALUE_*` and `GIT_TRACE*`); pinned
//!   are `LC_ALL=C`, `GIT_TERMINAL_PROMPT=0`, `GIT_OPTIONAL_LOCKS=0`,
//!   `GIT_NO_LAZY_FETCH=1`, `GIT_PAGER=cat`, `GIT_NO_REPLACE_OBJECTS=1`,
//!   `GIT_ADVICE=0`, `GIT_PROTOCOL_FROM_USER=0` and an empty
//!   `GIT_ALLOW_PROTOCOL`. User-owned config (`GIT_CONFIG_GLOBAL`,
//!   `GIT_CONFIG_SYSTEM`, `GIT_CONFIG_NOSYSTEM`) is left alone.
//!
//! - Worktree paths: the reader's `for-each-ref --format=%(worktreepath)`
//!   (the git chip's branch list) reads `<commondir>/worktrees/*/gitdir`
//!   as text, so a repository can name any path there. A network path is
//!   never returned ([`crate::Checkout::Network`]); a local one is only
//!   shown, or opened as a project when the developer clicks it.
//!   `worktree list` goes further and checks that each recorded folder
//!   exists, so [`crate::GitReader::worktrees`] reads every record in Rust
//!   first and refuses the list if one names a network path.
//! - The one write, [`crate::GitReader::switch_branch`] (the developer
//!   clicks a branch): a checkout runs `post-checkout`, smudge filters and
//!   submodule updates. `core.hooksPath` points at a folder that cannot
//!   exist, `submodule.recurse=false` and `--no-recurse-submodules` keep
//!   submodules out, and the local filter-driver refusal at open means only
//!   filters from the developer's own config (git-lfs, say) can run. Lazy
//!   fetch stays off, so a missing object fails the switch instead of
//!   fetching. It never commits, fetches, pulls or pushes.
//!
//! Not needed for these commands: hooks (`core.hooksPath`; none of the
//! commands ran one in testing, `status`, which did, is never run, and
//! `--no-optional-locks` stops opportunistic index writes) and editors.
//!
//! This is a deny-list: it covers what git (as of 2.53) reaches from these
//! commands. A new git feature that runs a configured program or opens a
//! configured path from read-only plumbing would need a new entry here.
//! Git older than 2.44 rejects `--no-lazy-fetch` ("unknown option"), so
//! every status is [`GitStatus::Unknown`] there and the chip stays hidden.
//!
//! The caller resolves the git binary (the app uses
//! `sh_ai::discover::resolve_binary`, which refuses binaries inside the
//! project) and runs this off the UI thread. Command execution sits behind
//! [`GitRunner`] so tests can record or script invocations.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use sh_model::process::{configure_platform, kill_tree};

use crate::progress::CancelToken;

/// Timeout for each git invocation of the chip.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(3);

/// Global options placed before the subcommand of every invocation (see the
/// module threat model). The single source for the hardening flags of the
/// chip and the reader. `--no-lazy-fetch` needs git 2.44 or later; older git
/// fails every invocation, which hides the chip.
pub const HARDENING_ARGS: [&str; 20] = [
    "-c",
    "core.fsmonitor=",
    "-c",
    "safe.bareRepository=explicit",
    "-c",
    "log.showSignature=false",
    "-c",
    "log.follow=false",
    "-c",
    "diff.orderFile=/dev/null",
    "-c",
    "core.attributesFile=",
    "-c",
    "core.excludesFile=",
    "-c",
    "core.multiPackIndex=false",
    "--no-lazy-fetch",
    "--no-optional-locks",
    "--no-pager",
    "--no-replace-objects",
];

/// Added after [`HARDENING_ARGS`] for the subcommands that take pathspecs.
const LITERAL_PATHSPECS: &str = "--literal-pathspecs";

/// Subcommands that get [`LITERAL_PATHSPECS`].
const PATHSPEC_COMMANDS: [&str; 3] = ["ls-tree", "ls-files", "log"];

/// Inherited variables that would point git at another repository, index,
/// config, program or output. Removed from every child environment.
const SCRUBBED_ENV: [&str; 29] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    "PAGER",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "GIT_REPLACE_REF_BASE",
    "GIT_SHALLOW_FILE",
    "GIT_ATTR_SOURCE",
    "GIT_EXEC_PATH",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "GIT_REDIRECT_STDIN",
    "GIT_REDIRECT_STDOUT",
    "GIT_REDIRECT_STDERR",
];

/// Inherited variables with these prefixes are removed too (compared
/// case-insensitively: Windows variable names are).
const SCRUBBED_ENV_PREFIXES: [&str; 3] = ["GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_", "GIT_TRACE"];

/// A graft file path that cannot exist (`/dev/null` and Windows' `nul` are
/// not directories).
const NO_GRAFT_FILE: &str = if cfg!(windows) {
    "nul/no-graft"
} else {
    "/dev/null/no-graft"
};

/// Variables set on every child.
const PINNED_ENV: [(&str, &str); 11] = [
    ("LC_ALL", "C"),
    ("LANGUAGE", "C"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_NO_LAZY_FETCH", "1"),
    ("GIT_PAGER", "cat"),
    ("GIT_NO_REPLACE_OBJECTS", "1"),
    ("GIT_ADVICE", "0"),
    ("GIT_PROTOCOL_FROM_USER", "0"),
    ("GIT_ALLOW_PROTOCOL", ""),
    ("GIT_GRAFT_FILE", NO_GRAFT_FILE),
];

/// Cap on captured stderr per invocation.
const MAX_STDERR: u64 = 1 << 20;
const POLL_INTERVAL: Duration = Duration::from_millis(10);
/// After exit, how long to wait for the pipes to close before killing the tree.
const PIPE_GRACE: Duration = Duration::from_millis(500);

// ---------------------------------------------------------------------------
// Result types

/// What the git chip shows. Only [`GitStatus::Repo`] makes the chip visible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitStatus {
    /// Git is missing, failed, timed out, distrusts the repository or the
    /// repository defines its own filter drivers. The chip is hidden.
    Unknown(UnknownReason),
    /// The project folder is not inside a git work tree. The chip is hidden.
    NotARepo,
    Repo(RepoStatus),
}

impl GitStatus {
    pub fn repo(&self) -> Option<&RepoStatus> {
        match self {
            GitStatus::Repo(r) => Some(r),
            _ => None,
        }
    }
}

/// Why the status is unknown (diagnostics only; the chip is hidden for all).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnknownReason {
    /// The git binary could not be started because it does not exist.
    GitNotFound,
    /// A git invocation exceeded its timeout and was killed.
    TimedOut,
    /// The repository's local or worktree config defines a `filter.*` entry.
    LocalFilterDriver,
    /// Git refused the repository ("detected dubious ownership").
    DubiousOwnership,
    /// Repository metadata (or the repository itself) names a network path,
    /// which git would open over SMB. Refused before git opens it.
    NetworkPath,
    /// A file path was absolute, escaped the project or was not UTF-8.
    InvalidPath(PathBuf),
    /// Any other failure: unexpected exit code, unreadable output, I/O.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoStatus {
    pub head: GitHead,
    /// Short id of the HEAD commit; `None` in a repository with no commits.
    pub head_commit: Option<String>,
    /// The project folder relative to the repository root, `/`-separated with
    /// a trailing `/`, or empty at the root (`rev-parse --show-prefix`).
    pub prefix: String,
    /// One entry per requested file, in request order.
    pub files: Vec<FileStatus>,
}

impl RepoStatus {
    /// Every file is [`FileState::Committed`] (no warning dot).
    pub fn all_committed(&self) -> bool {
        self.files.iter().all(|f| f.state == FileState::Committed)
    }

    /// A copyable `git add -- <paths>` for the modified and untracked files,
    /// to be run from the repository root. `None` when there is nothing to
    /// add or when any file's repo-relative path is not copy-safe
    /// ([`is_copy_safe_path`]).
    pub fn add_command(&self) -> Option<String> {
        if !self.files.iter().all(|f| is_copy_safe_path(&f.repo_path)) {
            return None;
        }
        let paths: Vec<&str> = self
            .files
            .iter()
            .filter(|f| matches!(f.state, FileState::Modified | FileState::Untracked))
            .map(|f| f.repo_path.as_str())
            .collect();
        git_add_command(&paths)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitHead {
    /// The current branch (also in a repository with no commits).
    Branch(String),
    /// Detached HEAD: the short commit id.
    Detached(String),
}

impl GitHead {
    /// Branch name or short commit id, for the chip label.
    pub fn name(&self) -> &str {
        match self {
            GitHead::Branch(s) | GitHead::Detached(s) => s,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStatus {
    /// The project-relative path as requested.
    pub path: PathBuf,
    /// The path relative to the repository root, `/`-separated.
    pub repo_path: String,
    pub state: FileState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileState {
    /// HEAD, index and working file hold the same content (CRLF-only
    /// differences ignored).
    Committed,
    /// The working file differs from the index (takes precedence over staged).
    Modified,
    /// The index differs from HEAD and the working file matches the index.
    Staged,
    /// In neither HEAD nor the index, and not ignored.
    Untracked,
    /// In neither HEAD nor the index, and matched by an ignore rule.
    Ignored,
    /// The file does not exist in the working tree.
    Missing,
}

// ---------------------------------------------------------------------------
// Pure helpers

/// A repo-relative path may appear in a copyable command only when it is
/// non-empty and every character is an ASCII letter, ASCII digit, `.`, `_`,
/// `-` or `/`.
pub fn is_copy_safe_path(path: &str) -> bool {
    !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
}

/// `git add -- <paths>` when there is at least one path and every path is
/// copy-safe; otherwise `None`.
pub fn git_add_command<S: AsRef<str>>(repo_paths: &[S]) -> Option<String> {
    if repo_paths.is_empty() || !repo_paths.iter().all(|p| is_copy_safe_path(p.as_ref())) {
        return None;
    }
    let joined: Vec<&str> = repo_paths.iter().map(AsRef::as_ref).collect();
    Some(format!("git add -- {}", joined.join(" ")))
}

/// Does `config --show-scope --get-regexp` output contain a local or
/// worktree scope entry?
pub(crate) fn has_local_filter(stdout: &[u8]) -> bool {
    String::from_utf8_lossy(stdout).lines().any(|line| {
        let scope = line.split('\t').next().unwrap_or("");
        matches!(scope, "local" | "worktree")
    })
}

/// First line of the output without the line ending.
fn first_line(stdout: &[u8]) -> String {
    let text = String::from_utf8_lossy(stdout);
    text.lines().next().unwrap_or("").to_owned()
}

/// Blob id of `path` in `ls-tree -z --full-name` output.
fn parse_ls_tree(stdout: &[u8], path: &str) -> Option<String> {
    stdout.split(|b| *b == 0).find_map(|entry| {
        let entry = std::str::from_utf8(entry).ok()?;
        let (meta, entry_path) = entry.split_once('\t')?;
        let mut parts = meta.split(' ');
        let (_mode, kind, oid) = (parts.next()?, parts.next()?, parts.next()?);
        (entry_path == path && kind == "blob").then(|| oid.to_owned())
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum IndexEntry {
    Absent,
    Stage0(String),
    /// Unmerged entries (stages 1-3).
    Conflicted,
}

/// Entry for `path` in `ls-files -s -z --full-name` output.
fn parse_ls_files(stdout: &[u8], path: &str) -> IndexEntry {
    let mut result = IndexEntry::Absent;
    for entry in stdout.split(|b| *b == 0) {
        let Some((meta, entry_path)) = std::str::from_utf8(entry)
            .ok()
            .and_then(|e| e.split_once('\t'))
        else {
            continue;
        };
        if entry_path != path {
            continue;
        }
        let mut parts = meta.split(' ');
        let (_mode, oid, stage) = (parts.next(), parts.next(), parts.next());
        match (oid, stage) {
            (Some(oid), Some("0")) => result = IndexEntry::Stage0(oid.to_owned()),
            (Some(_), Some(_)) => return IndexEntry::Conflicted,
            _ => {}
        }
    }
    result
}

/// Classify an existing, non-ignored working file.
///
/// `work_matches_index` is whether the working file's blob id (raw or
/// CRLF-normalised) equals the index blob; it is only meaningful for
/// [`IndexEntry::Stage0`].
fn classify(head: Option<&str>, index: &IndexEntry, work_matches_index: bool) -> FileState {
    match index {
        // In HEAD but removed from the index: a staged deletion.
        IndexEntry::Absent if head.is_some() => FileState::Staged,
        IndexEntry::Absent => FileState::Untracked,
        IndexEntry::Conflicted => FileState::Modified,
        IndexEntry::Stage0(_) if !work_matches_index => FileState::Modified,
        IndexEntry::Stage0(oid) if head == Some(oid.as_str()) => FileState::Committed,
        IndexEntry::Stage0(_) => FileState::Staged,
    }
}

/// `\r\n` → `\n`; lone `\r` is kept.
fn crlf_to_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// A project-relative path as a `/`-separated git argument. Absolute paths,
/// `..` and non-UTF-8 names are refused.
fn project_rel_arg(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(s) => parts.push(s.to_str()?),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Map a failed git invocation to a status from its stderr. Git is run with
/// `LC_ALL=C`, so messages are untranslated.
fn classify_failure(what: &str, stderr: &str) -> GitStatus {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("dubious ownership") {
        GitStatus::Unknown(UnknownReason::DubiousOwnership)
    } else if lower.contains("not a git repository") {
        GitStatus::NotARepo
    } else {
        let detail = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        failed(&format!("git {what} failed: {}", detail.trim()))
    }
}

fn failed(message: &str) -> GitStatus {
    GitStatus::Unknown(UnknownReason::Failed(message.to_owned()))
}

/// Strip the Windows verbatim prefix (`\\?\C:\…`, `\\?\UNC\…`) so git sees a
/// conventional working directory. Other paths are returned unchanged.
pub(crate) fn plain_path(path: &Path) -> PathBuf {
    let Some(s) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

// ---------------------------------------------------------------------------
// Runner

/// Per-invocation limits. Output beyond `max_output` is drained and dropped,
/// and the output says so ([`GitOutput::truncated`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitLimits {
    pub timeout: Duration,
    pub max_output: u64,
}

impl GitLimits {
    /// The chip's limits: [`GIT_TIMEOUT`] and 1 MiB of stdout.
    pub const CHIP: GitLimits = GitLimits {
        timeout: GIT_TIMEOUT,
        max_output: 1 << 20,
    };
}

/// One git invocation: full argv after the program (hardening flags first).
#[derive(Debug, Clone, Copy)]
pub struct GitInvocation<'a> {
    pub cwd: &'a Path,
    pub args: &'a [String],
    /// `None` → stdin is the null device.
    pub stdin: Option<&'a [u8]>,
    pub limits: GitLimits,
    /// Cancelling kills the process tree, like a timeout.
    pub cancel: Option<&'a CancelToken>,
    /// `GIT_CEILING_DIRECTORIES` for the child; `None` leaves it inherited.
    pub ceiling: Option<&'a Path>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitOutput {
    /// Exit code; `None` when terminated by a signal.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
    /// Stdout exceeded [`GitLimits::max_output`] and was cut there.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitRunError {
    /// The binary does not exist.
    NotFound,
    /// The process exceeded the timeout and was killed.
    TimedOut,
    /// The cancel token fired and the process was killed.
    Cancelled,
    Io(String),
}

/// Runs git invocations. [`ProcessGitRunner`] is the real one; any
/// `Fn(&GitInvocation) -> Result<GitOutput, GitRunError>` is a runner too.
pub trait GitRunner {
    fn run(&self, invocation: &GitInvocation<'_>) -> Result<GitOutput, GitRunError>;
}

impl<F> GitRunner for F
where
    F: Fn(&GitInvocation<'_>) -> Result<GitOutput, GitRunError>,
{
    fn run(&self, invocation: &GitInvocation<'_>) -> Result<GitOutput, GitRunError> {
        self(invocation)
    }
}

/// Spawns the given binary with the invocation's limits, no console window,
/// the module's environment rules ([`SCRUBBED_ENV`], [`PINNED_ENV`]) and the
/// invocation's discovery ceiling. The process tree is killed on timeout or
/// cancel.
#[derive(Debug, Clone)]
pub struct ProcessGitRunner {
    git: PathBuf,
}

impl ProcessGitRunner {
    pub fn new(git: impl Into<PathBuf>) -> Self {
        ProcessGitRunner { git: git.into() }
    }
}

/// Inherited variable names that match [`SCRUBBED_ENV_PREFIXES`].
fn prefixed_env_names(names: impl Iterator<Item = OsString>) -> Vec<OsString> {
    names
        .filter(|name| {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            SCRUBBED_ENV_PREFIXES.iter().any(|p| upper.starts_with(p))
        })
        .collect()
}

impl GitRunner for ProcessGitRunner {
    fn run(&self, inv: &GitInvocation<'_>) -> Result<GitOutput, GitRunError> {
        let mut cmd = Command::new(&self.git);
        cmd.args(inv.args)
            .current_dir(inv.cwd)
            .stdin(if inv.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in SCRUBBED_ENV {
            cmd.env_remove(name);
        }
        for name in prefixed_env_names(std::env::vars_os().map(|(k, _)| k)) {
            cmd.env_remove(name);
        }
        cmd.envs(PINNED_ENV);
        if let Some(ceiling) = inv.ceiling {
            cmd.env("GIT_CEILING_DIRECTORIES", ceiling);
        }
        configure_platform(&mut cmd);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == io::ErrorKind::NotFound && inv.cwd.is_dir() => {
                return Err(GitRunError::NotFound);
            }
            Err(e) => {
                return Err(GitRunError::Io(format!(
                    "failed to start {}: {e}",
                    self.git.display()
                )));
            }
        };

        if let (Some(mut pipe), Some(data)) = (child.stdin.take(), inv.stdin) {
            let data = data.to_vec();
            // A thread, so a child that never reads cannot block us.
            thread::spawn(move || {
                let _ = pipe.write_all(&data);
            });
        }
        let stdout = child
            .stdout
            .take()
            .map(|p| capture(p, inv.limits.max_output));
        let stderr = child.stderr.take().map(|p| capture(p, MAX_STDERR));

        let deadline = Instant::now() + inv.limits.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(e) => {
                    kill(&mut child);
                    return Err(GitRunError::Io(format!("waiting for git failed: {e}")));
                }
            }
            if inv.cancel.is_some_and(CancelToken::is_cancelled) {
                kill(&mut child);
                return Err(GitRunError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                kill(&mut child);
                return Err(GitRunError::TimedOut);
            }
            thread::sleep(POLL_INTERVAL.min(deadline - now));
        };

        // Something the child left behind may still hold the pipes open.
        let grace = Instant::now() + PIPE_GRACE;
        let take = |rx: Option<mpsc::Receiver<Captured>>| -> Captured {
            let Some(rx) = rx else {
                return Captured::default();
            };
            let left = grace.saturating_duration_since(Instant::now());
            rx.recv_timeout(left).unwrap_or_else(|_| {
                kill_tree(child.id());
                Captured::default()
            })
        };
        let stdout = take(stdout);
        let stderr = take(stderr);
        Ok(GitOutput {
            code: status.code(),
            stdout: stdout.bytes,
            stderr: String::from_utf8_lossy(&stderr.bytes).into_owned(),
            truncated: stdout.truncated,
        })
    }
}

#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    truncated: bool,
}

/// Read a pipe on a thread, keeping at most `cap` bytes and draining the
/// rest so the child never blocks on a full pipe.
fn capture(mut reader: impl Read + Send + 'static, cap: u64) -> mpsc::Receiver<Captured> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut reader).take(cap).read_to_end(&mut bytes);
        let rest = io::copy(&mut reader, &mut io::sink()).unwrap_or(0);
        let _ = tx.send(Captured {
            bytes,
            truncated: rest > 0,
        });
    });
    rx
}

fn kill(child: &mut Child) {
    kill_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// `HARDENING_ARGS + sub`, plus `--literal-pathspecs` before the
/// subcommands that take pathspecs.
pub(crate) fn hardened_args(sub: &[&str]) -> Vec<String> {
    let literal = sub.first().is_some_and(|s| PATHSPEC_COMMANDS.contains(s));
    HARDENING_ARGS
        .iter()
        .chain(literal.then_some(&LITERAL_PATHSPECS))
        .chain(sub)
        .map(|s| (*s).to_owned())
        .collect()
}

// ---------------------------------------------------------------------------
// Network-path pre-flight and discovery confinement (shared with `git_read`)

/// Largest `.git` file, `commondir` or alternates file the pre-flight reads.
const MAX_METADATA_FILE: u64 = 1 << 20;
/// Git's own include depth limit.
const MAX_INCLUDE_DEPTH: usize = 10;
/// Git's own alternates nesting limit.
const MAX_ALTERNATES_DEPTH: usize = 5;
/// The config keys the pre-flight reads from each local config file.
const PREFLIGHT_KEYS: &str = r"^(include|includeif\..*)\.path$|^core\.worktree$";

/// Is `value` a network path as Windows would open it? Its first two
/// characters are both path separators (`\` or `/`, in any mix), or it
/// starts with `\??\`. The only allowed prefixed form is `\\?\X:\`.
pub(crate) fn is_network_path(value: &str) -> bool {
    let b = value.as_bytes();
    let sep = |c: u8| c == b'\\' || c == b'/';
    if value.starts_with(r"\??\") {
        return true;
    }
    if b.len() >= 2 && sep(b[0]) && sep(b[1]) {
        let local_verbatim = b.len() >= 7
            && b.starts_with(br"\\?\")
            && b[4].is_ascii_alphabetic()
            && b[5] == b':'
            && b[6] == b'\\';
        return !local_verbatim;
    }
    false
}

fn is_network_os(path: &Path) -> bool {
    is_network_path(&path.to_string_lossy())
}

/// Why the pre-flight or the post-open check refused a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Metadata names a network path.
    NetworkPath,
    /// A metadata file could not be read or parsed, includes nest too deep,
    /// or the project is outside its bound.
    Unreadable(String),
    /// Git opened a repository other than the bound.
    RootMismatch,
    Run(GitRunError),
}

/// The repository bound the app chose and the project inside it, both
/// canonical and in their plain (non-verbatim) form.
#[derive(Debug, Clone)]
pub(crate) struct RepoScope {
    pub bound: PathBuf,
    pub project: PathBuf,
}

/// Where git found the repository (`rev-parse` with [`LOCATE_ARGS`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Located {
    pub toplevel: String,
    pub git_dir: String,
    pub common_dir: String,
    /// `--show-prefix`: the project relative to the top level.
    pub prefix: String,
}

/// The `rev-parse` arguments whose output [`parse_located`] reads.
pub(crate) const LOCATE_ARGS: [&str; 6] = [
    "rev-parse",
    "--path-format=absolute",
    "--show-toplevel",
    "--absolute-git-dir",
    "--git-common-dir",
    "--show-prefix",
];

/// Exactly four `\n`-terminated lines; a path holding a newline fails.
pub(crate) fn parse_located(stdout: &[u8]) -> Option<Located> {
    let text = std::str::from_utf8(stdout).ok()?.strip_suffix('\n')?;
    let lines: Vec<&str> = text.split('\n').collect();
    let [toplevel, git_dir, common_dir, prefix] = lines[..] else {
        return None;
    };
    Some(Located {
        toplevel: toplevel.to_owned(),
        git_dir: git_dir.to_owned(),
        common_dir: common_dir.to_owned(),
        prefix: prefix.to_owned(),
    })
}

fn canonical(path: &Path) -> Result<PathBuf, Refusal> {
    fs::canonicalize(path)
        .map(|p| plain_path(&p))
        .map_err(|e| Refusal::Unreadable(format!("{}: {e}", path.display())))
}

impl RepoScope {
    pub(crate) fn new(repo_bound: &Path, project_root: &Path) -> Result<RepoScope, Refusal> {
        if is_network_os(repo_bound) || is_network_os(project_root) {
            return Err(Refusal::NetworkPath);
        }
        let bound = canonical(repo_bound)?;
        let project = canonical(project_root)?;
        if is_network_os(&bound) || is_network_os(&project) {
            return Err(Refusal::NetworkPath);
        }
        if !project.starts_with(&bound) {
            return Err(Refusal::Unreadable(format!(
                "{} is outside its repository bound {}",
                project.display(),
                bound.display()
            )));
        }
        Ok(RepoScope { bound, project })
    }

    /// `GIT_CEILING_DIRECTORIES`: the bound's parent, so discovery from the
    /// project never looks above the bound.
    pub(crate) fn ceiling(&self) -> Option<&Path> {
        self.bound.parent()
    }

    /// The network-path pre-flight (module threat model). Its only git
    /// calls are `config --file <f> --no-includes` reads from a neutral
    /// working directory.
    pub(crate) fn preflight(&self, runner: &dyn GitRunner) -> Result<(), Refusal> {
        let neutral = plain_path(&std::env::temp_dir());
        let scan = Preflight {
            runner,
            ceiling: neutral.parent().map(Path::to_path_buf),
            neutral,
        };
        for dir in self.project.ancestors() {
            if !dir.starts_with(&self.bound) {
                break;
            }
            scan.dot_git(dir)?;
        }
        Ok(())
    }

    /// After open: the top level is the bound, and the git directories are
    /// local.
    pub(crate) fn check_located(&self, located: &Located) -> Result<(), Refusal> {
        for path in [&located.toplevel, &located.git_dir, &located.common_dir] {
            if is_network_path(path) {
                return Err(Refusal::NetworkPath);
            }
        }
        match canonical(Path::new(&located.toplevel)) {
            Ok(top) if top == self.bound => Ok(()),
            _ => Err(Refusal::RootMismatch),
        }
    }
}

struct Preflight<'a> {
    runner: &'a dyn GitRunner,
    neutral: PathBuf,
    ceiling: Option<PathBuf>,
}

fn reject_network(value: &str) -> Result<(), Refusal> {
    if is_network_path(value) || is_network_path(value.trim()) {
        Err(Refusal::NetworkPath)
    } else {
        Ok(())
    }
}

fn unreadable(path: &Path, what: impl std::fmt::Display) -> Refusal {
    Refusal::Unreadable(format!("{}: {what}", path.display()))
}

/// A small metadata file, lossily decoded.
pub(crate) fn read_metadata_file(path: &Path) -> Result<String, Refusal> {
    let file = fs::File::open(path).map_err(|e| unreadable(path, e))?;
    let mut bytes = Vec::new();
    file.take(MAX_METADATA_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| unreadable(path, e))?;
    if bytes.len() as u64 > MAX_METADATA_FILE {
        return Err(unreadable(path, "too large"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Git's C-style unquoting of a `"`-quoted alternates line; `None` when the
/// line is not a valid quoted string (git then uses it as is).
fn c_unquote(line: &str) -> Option<String> {
    let inner = line.strip_prefix('"')?;
    let mut out = Vec::new();
    let mut bytes = inner.bytes();
    loop {
        match bytes.next()? {
            b'"' => break,
            b'\\' => {
                let c = bytes.next()?;
                out.push(match c {
                    b'a' => 7,
                    b'b' => 8,
                    b'f' => 12,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'v' => 11,
                    b'\\' | b'"' => c,
                    b'0'..=b'3' => {
                        let (d2, d3) = (bytes.next()?, bytes.next()?);
                        if !(b'0'..=b'7').contains(&d2) || !(b'0'..=b'7').contains(&d3) {
                            return None;
                        }
                        ((c - b'0') << 6) | ((d2 - b'0') << 3) | (d3 - b'0')
                    }
                    _ => return None,
                });
            }
            b => out.push(b),
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

impl Preflight<'_> {
    /// `symlink_metadata` first: a symlink whose target is a network path is
    /// refused and never followed. `None` when nothing is there.
    fn entry(&self, path: &Path) -> Result<Option<fs::Metadata>, Refusal> {
        if is_network_os(path) {
            return Err(Refusal::NetworkPath);
        }
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unreadable(path, e)),
        };
        if meta.file_type().is_symlink() {
            let target = fs::read_link(path).map_err(|e| unreadable(path, e))?;
            if is_network_os(&target) {
                return Err(Refusal::NetworkPath);
            }
            return match fs::metadata(path) {
                Ok(meta) => Ok(Some(meta)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(unreadable(path, e)),
            };
        }
        Ok(Some(meta))
    }

    /// A `.git` entry in `dir`: a directory, or a file whose `gitdir:` line
    /// names the git directory.
    fn dot_git(&self, dir: &Path) -> Result<(), Refusal> {
        let dot_git = dir.join(".git");
        let Some(meta) = self.entry(&dot_git)? else {
            return Ok(());
        };
        let git_dir = if meta.is_file() {
            let text = read_metadata_file(&dot_git)?;
            // Git trims trailing line endings, then wants "gitdir: ".
            let value = text
                .trim_end_matches(['\n', '\r'])
                .strip_prefix("gitdir: ")
                .ok_or_else(|| unreadable(&dot_git, "not a gitdir file"))?;
            reject_network(value)?;
            let path = dir.join(value);
            if self.entry(&path)?.is_none() {
                return Ok(());
            }
            path
        } else {
            dot_git
        };
        self.git_dir(&git_dir)
    }

    fn git_dir(&self, git_dir: &Path) -> Result<(), Refusal> {
        let commondir_file = git_dir.join("commondir");
        let common = match self.entry(&commondir_file)? {
            Some(meta) if meta.is_file() => {
                let text = read_metadata_file(&commondir_file)?;
                let value = text.trim_end_matches(['\n', '\r']);
                reject_network(value)?;
                let path = git_dir.join(value);
                self.entry(&path)?;
                path
            }
            _ => git_dir.to_path_buf(),
        };
        let mut configs = vec![common.join("config")];
        if common != git_dir {
            configs.push(git_dir.join("config"));
        }
        configs.push(git_dir.join("config.worktree"));
        for config in configs {
            if self.entry(&config)?.is_some() {
                self.config(&config, git_dir, 0)?;
            }
        }
        let objects = common.join("objects");
        if self.entry(&objects)?.is_some() {
            self.alternates(&objects, 0)?;
        }
        Ok(())
    }

    /// The include and `core.worktree` values of one config file, then its
    /// include targets, recursively.
    fn config(&self, file: &Path, git_dir: &Path, depth: usize) -> Result<(), Refusal> {
        if depth > MAX_INCLUDE_DEPTH {
            return Err(unreadable(file, "includes nest too deep"));
        }
        let file_arg = file
            .to_str()
            .ok_or_else(|| unreadable(file, "not a UTF-8 path"))?;
        let args = hardened_args(&[
            "config",
            "--file",
            file_arg,
            "--no-includes",
            "-z",
            "--get-regexp",
            PREFLIGHT_KEYS,
        ]);
        let out = self
            .runner
            .run(&GitInvocation {
                cwd: &self.neutral,
                args: &args,
                stdin: None,
                limits: GitLimits::CHIP,
                cancel: None,
                ceiling: self.ceiling.as_deref(),
            })
            .map_err(Refusal::Run)?;
        match out.code {
            Some(0) if !out.truncated => {}
            // No matching key.
            Some(1) => return Ok(()),
            _ => {
                let detail = out.stderr.lines().find(|l| !l.trim().is_empty());
                return Err(unreadable(file, detail.unwrap_or("git config failed")));
            }
        }
        // `-z`: `key\nvalue\0`, or `key\0` for a key without a value.
        for item in out.stdout.split(|b| *b == 0).filter(|i| !i.is_empty()) {
            let item = String::from_utf8_lossy(item);
            let Some((key, value)) = item.split_once('\n') else {
                continue;
            };
            reject_network(value)?;
            if key == "core.worktree" {
                self.entry(&git_dir.join(value))?;
                continue;
            }
            let Some(target) = include_target(value, file)? else {
                continue;
            };
            match self.entry(&target)? {
                None => {}
                Some(meta) if meta.is_file() => self.config(&target, git_dir, depth + 1)?,
                Some(_) => return Err(unreadable(&target, "include target is not a file")),
            }
        }
        Ok(())
    }

    /// `objects/info/alternates`, then each alternate's own, recursively.
    fn alternates(&self, objects: &Path, depth: usize) -> Result<(), Refusal> {
        if depth > MAX_ALTERNATES_DEPTH {
            return Err(unreadable(objects, "alternates nest too deep"));
        }
        let info = objects.join("info");
        if self.entry(&info)?.is_none() {
            return Ok(());
        }
        let file = info.join("alternates");
        if self.entry(&file)?.is_none() {
            return Ok(());
        }
        for line in read_metadata_file(&file)?.split('\n') {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let unquoted = c_unquote(line);
            reject_network(line)?;
            if let Some(unquoted) = &unquoted {
                reject_network(unquoted)?;
            }
            let alternate = objects.join(unquoted.as_deref().unwrap_or(line));
            if let Some(meta) = self.entry(&alternate)?
                && meta.is_dir()
            {
                self.alternates(&alternate, depth + 1)?;
            }
        }
        Ok(())
    }
}

/// Where git looks for an include value: `~/` is the home directory, a
/// relative path is relative to the including file. `%(prefix)/` (git's
/// install prefix, local) needs no check: `None`. `~user/` is refused.
fn include_target(value: &str, including: &Path) -> Result<Option<PathBuf>, Refusal> {
    if value.starts_with("%(prefix)/") {
        return Ok(None);
    }
    if let Some(rest) = value.strip_prefix("~/") {
        let home = std::env::home_dir().ok_or_else(|| unreadable(including, "no home"))?;
        return Ok(Some(home.join(rest)));
    }
    if value.starts_with('~') {
        return Err(unreadable(including, "include of another user's home"));
    }
    let base = including.parent().unwrap_or(Path::new("."));
    Ok(Some(base.join(value)))
}

// ---------------------------------------------------------------------------
// Status

/// Status of `files` (project-relative, e.g. `db/migrations/schemahouse.toml`)
/// for the project at `project_root`, using the git binary at `git` with the
/// chip's limits. `repo_bound` is the repository root the app chose (or the
/// project folder when it found none): git's discovery never goes above it.
/// Never writes to the repository.
pub fn git_status<P: AsRef<Path>>(
    git: &Path,
    repo_bound: &Path,
    project_root: &Path,
    files: &[P],
) -> GitStatus {
    git_status_with(&ProcessGitRunner::new(git), repo_bound, project_root, files)
}

/// [`git_status`] over any [`GitRunner`].
pub fn git_status_with<P: AsRef<Path>>(
    runner: &dyn GitRunner,
    repo_bound: &Path,
    project_root: &Path,
    files: &[P],
) -> GitStatus {
    match collect(runner, repo_bound, project_root, files) {
        Ok(repo) => GitStatus::Repo(repo),
        Err(status) => status,
    }
}

fn run_error_status(e: GitRunError) -> GitStatus {
    match e {
        GitRunError::NotFound => GitStatus::Unknown(UnknownReason::GitNotFound),
        GitRunError::TimedOut => GitStatus::Unknown(UnknownReason::TimedOut),
        GitRunError::Cancelled => failed("git was cancelled"),
        GitRunError::Io(message) => failed(&message),
    }
}

fn refusal_status(refusal: Refusal) -> GitStatus {
    match refusal {
        Refusal::NetworkPath => GitStatus::Unknown(UnknownReason::NetworkPath),
        Refusal::Unreadable(message) => failed(&message),
        Refusal::RootMismatch => failed("git found a repository other than the project's"),
        Refusal::Run(e) => run_error_status(e),
    }
}

struct Git<'a> {
    runner: &'a dyn GitRunner,
    cwd: PathBuf,
    ceiling: Option<PathBuf>,
}

impl Git<'_> {
    /// Run [`hardened_args`]`(sub)`; exit codes outside `ok` are failures.
    fn run(&self, sub: &[&str], stdin: Option<&[u8]>, ok: &[i32]) -> Result<GitOutput, GitStatus> {
        let args = hardened_args(sub);
        let out = self
            .runner
            .run(&GitInvocation {
                cwd: &self.cwd,
                args: &args,
                stdin,
                limits: GitLimits::CHIP,
                cancel: None,
                ceiling: self.ceiling.as_deref(),
            })
            .map_err(run_error_status)?;
        match out.code {
            Some(_) if out.truncated => Err(failed(&format!("git {} printed too much", sub[0]))),
            Some(code) if ok.contains(&code) => Ok(out),
            _ => Err(classify_failure(sub[0], &out.stderr)),
        }
    }
}

fn collect<P: AsRef<Path>>(
    runner: &dyn GitRunner,
    repo_bound: &Path,
    project_root: &Path,
    files: &[P],
) -> Result<RepoStatus, GitStatus> {
    let rels = files
        .iter()
        .map(|p| {
            let p = p.as_ref();
            project_rel_arg(p)
                .ok_or_else(|| GitStatus::Unknown(UnknownReason::InvalidPath(p.to_path_buf())))
        })
        .collect::<Result<Vec<String>, GitStatus>>()?;

    // 0. Network paths in the metadata, before git opens the repository.
    let scope = RepoScope::new(repo_bound, project_root).map_err(refusal_status)?;
    scope.preflight(runner).map_err(refusal_status)?;
    let git = Git {
        runner,
        cwd: scope.project.clone(),
        ceiling: scope.ceiling().map(Path::to_path_buf),
    };

    // 1. Repository-defined filter drivers hide the chip (exit 1 = none).
    let config = git.run(
        &["config", "--show-scope", "--get-regexp", r"^filter\."],
        None,
        &[0, 1],
    )?;
    if config.code == Some(0) && has_local_filter(&config.stdout) {
        return Err(GitStatus::Unknown(UnknownReason::LocalFilterDriver));
    }

    // 2. The repository git opened is the bound's, with local git
    //    directories; where is the project relative to its root?
    let located = git.run(&LOCATE_ARGS, None, &[0])?;
    let located = parse_located(&located.stdout)
        .ok_or_else(|| failed("rev-parse printed unexpected output"))?;
    scope.check_located(&located).map_err(refusal_status)?;
    let prefix = located.prefix;

    // 3. Branch (works with no commits), else detached short id.
    let symref = git.run(&["symbolic-ref", "--short", "-q", "HEAD"], None, &[0, 1])?;
    let commit = git.run(
        &["rev-parse", "--short", "-q", "--verify", "HEAD"],
        None,
        &[0, 1],
    )?;
    let head_commit = (commit.code == Some(0))
        .then(|| first_line(&commit.stdout))
        .filter(|s| !s.is_empty());
    let branch = (symref.code == Some(0))
        .then(|| first_line(&symref.stdout))
        .filter(|s| !s.is_empty());
    let head = match (branch, &head_commit) {
        (Some(branch), _) => GitHead::Branch(branch),
        (None, Some(short)) => GitHead::Detached(short.clone()),
        (None, None) => return Err(failed("HEAD is neither a branch nor a commit")),
    };

    // 4. Per-file state.
    let mut out = Vec::with_capacity(rels.len());
    for (file, rel) in files.iter().zip(&rels) {
        let repo_path = format!("{prefix}{rel}");
        let state = file_state(&git, project_root, rel, &repo_path, head_commit.is_some())?;
        out.push(FileStatus {
            path: file.as_ref().to_path_buf(),
            repo_path,
            state,
        });
    }
    Ok(RepoStatus {
        head,
        head_commit,
        prefix,
        files: out,
    })
}

fn file_state(
    git: &Git<'_>,
    project_root: &Path,
    rel: &str,
    repo_path: &str,
    has_head: bool,
) -> Result<FileState, GitStatus> {
    let abs = project_root.join(rel);
    if !std::fs::metadata(&abs).is_ok_and(|m| m.is_file()) {
        return Ok(FileState::Missing);
    }
    let head = if has_head {
        let out = git.run(
            &["ls-tree", "--full-name", "-z", "HEAD", "--", rel],
            None,
            &[0],
        )?;
        parse_ls_tree(&out.stdout, repo_path)
    } else {
        None
    };
    let out = git.run(
        &["ls-files", "-s", "-z", "--full-name", "--", rel],
        None,
        &[0],
    )?;
    let index = parse_ls_files(&out.stdout, repo_path);

    if head.is_none() && index == IndexEntry::Absent {
        let out = git.run(&["check-ignore", "-q", "--", rel], None, &[0, 1])?;
        return Ok(if out.code == Some(0) {
            FileState::Ignored
        } else {
            FileState::Untracked
        });
    }
    let work_matches_index = match &index {
        IndexEntry::Stage0(oid) => work_matches(git, &abs, rel, oid)?,
        _ => false,
    };
    Ok(classify(head.as_deref(), &index, work_matches_index))
}

/// Does the working file hash to `index_oid`, raw or with CRLF normalised?
fn work_matches(git: &Git<'_>, abs: &Path, rel: &str, index_oid: &str) -> Result<bool, GitStatus> {
    let raw = git.run(&["hash-object", "--no-filters", "--", rel], None, &[0])?;
    if first_line(&raw.stdout) == index_oid {
        return Ok(true);
    }
    let bytes = std::fs::read(abs).map_err(|e| failed(&format!("reading {rel} failed: {e}")))?;
    if !bytes.windows(2).any(|w| w == b"\r\n") {
        return Ok(false);
    }
    let normalised = crlf_to_lf(&bytes);
    let out = git.run(
        &["hash-object", "--no-filters", "--stdin"],
        Some(&normalised),
        &[0],
    )?;
    Ok(first_line(&out.stdout) == index_oid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_safe_paths() {
        assert!(is_copy_safe_path("db/migrations/schemahouse.toml"));
        assert!(is_copy_safe_path("a-b_c.d/E9/x.snapshot.json"));
        for bad in [
            "",
            "a&calc/schemahouse.toml",
            "with space/x",
            "x;rm",
            "$(x)",
            "a\"b",
            "a'b",
            "a`b",
            "a|b",
            "a\\b",
            "caf\u{e9}/x",
            "a\u{202e}b",
            "a\nb",
            "%PATH%",
        ] {
            assert!(!is_copy_safe_path(bad), "{bad:?} must not be copy-safe");
        }
    }

    #[test]
    fn add_command_needs_paths_and_safe_characters() {
        assert_eq!(git_add_command::<&str>(&[]), None);
        assert_eq!(
            git_add_command(&["db/a.toml", "db/b.json"]).as_deref(),
            Some("git add -- db/a.toml db/b.json")
        );
        assert_eq!(git_add_command(&["db/a.toml", "a&calc/b.json"]), None);
    }

    fn repo_with(states: &[(&str, FileState)]) -> RepoStatus {
        RepoStatus {
            head: GitHead::Branch("main".into()),
            head_commit: None,
            prefix: String::new(),
            files: states
                .iter()
                .map(|(p, s)| FileStatus {
                    path: PathBuf::from(p),
                    repo_path: (*p).to_owned(),
                    state: *s,
                })
                .collect(),
        }
    }

    #[test]
    fn repo_add_command_lists_modified_and_untracked_only() {
        let r = repo_with(&[
            ("a.toml", FileState::Modified),
            ("b.json", FileState::Untracked),
            ("c", FileState::Staged),
            ("d", FileState::Ignored),
            ("e", FileState::Missing),
            ("f", FileState::Committed),
        ]);
        assert_eq!(r.add_command().as_deref(), Some("git add -- a.toml b.json"));
        assert!(!r.all_committed());
        let r = repo_with(&[("x&y", FileState::Committed), ("b", FileState::Modified)]);
        assert_eq!(r.add_command(), None, "every path must be safe");
        let r = repo_with(&[("a", FileState::Committed)]);
        assert!(r.all_committed());
        assert_eq!(r.add_command(), None);
    }

    #[test]
    fn config_scopes() {
        assert!(!has_local_filter(b""));
        assert!(!has_local_filter(
            b"global\tfilter.lfs.clean git-lfs clean -- %f\nsystem\tfilter.lfs.required true\n"
        ));
        assert!(has_local_filter(
            b"global\tfilter.lfs.clean x\nlocal\tfilter.x.clean cat\n"
        ));
        assert!(has_local_filter(b"worktree\tfilter.x.smudge cat\n"));
        // A multi-line value cannot hide a local entry, and a value line that
        // merely mentions "local" is not a scope.
        assert!(!has_local_filter(b"global\tfilter.y.clean a\nb local\n"));
    }

    #[test]
    fn ls_tree_parsing() {
        let out = b"100644 blob 1111111111111111111111111111111111111111\tdb/schemahouse.toml\0\
040000 tree 2222222222222222222222222222222222222222\tdb/sub\0";
        assert_eq!(
            parse_ls_tree(out, "db/schemahouse.toml").as_deref(),
            Some("1111111111111111111111111111111111111111")
        );
        assert_eq!(parse_ls_tree(out, "db/sub"), None, "trees are not files");
        assert_eq!(parse_ls_tree(out, "db/other"), None);
        assert_eq!(parse_ls_tree(b"", "x"), None);
        let spaced = b"100644 blob abc\tdir with space/f.toml\0";
        assert_eq!(
            parse_ls_tree(spaced, "dir with space/f.toml").as_deref(),
            Some("abc")
        );
    }

    #[test]
    fn ls_files_parsing() {
        let out = b"100644 aaaa 0\tdb/a.toml\x00100644 bbbb 0\tdb/b.json\x00";
        assert_eq!(
            parse_ls_files(out, "db/a.toml"),
            IndexEntry::Stage0("aaaa".into())
        );
        assert_eq!(parse_ls_files(out, "db/c"), IndexEntry::Absent);
        let conflicted =
            b"100644 aaaa 1\tdb/a.toml\x00100644 bbbb 2\tdb/a.toml\x00100644 cccc 3\tdb/a.toml\x00";
        assert_eq!(
            parse_ls_files(conflicted, "db/a.toml"),
            IndexEntry::Conflicted
        );
    }

    #[test]
    fn classification() {
        let s0 = |o: &str| IndexEntry::Stage0(o.into());
        assert_eq!(classify(Some("a"), &s0("a"), true), FileState::Committed);
        assert_eq!(classify(Some("a"), &s0("a"), false), FileState::Modified);
        assert_eq!(classify(Some("a"), &s0("b"), true), FileState::Staged);
        assert_eq!(classify(Some("a"), &s0("b"), false), FileState::Modified);
        assert_eq!(classify(None, &s0("b"), true), FileState::Staged);
        assert_eq!(classify(None, &s0("b"), false), FileState::Modified);
        assert_eq!(
            classify(Some("a"), &IndexEntry::Absent, false),
            FileState::Staged
        );
        assert_eq!(
            classify(None, &IndexEntry::Absent, false),
            FileState::Untracked
        );
        assert_eq!(
            classify(Some("a"), &IndexEntry::Conflicted, false),
            FileState::Modified
        );
    }

    #[test]
    fn crlf_normalisation() {
        assert_eq!(crlf_to_lf(b"a\r\nb\r\n"), b"a\nb\n");
        assert_eq!(crlf_to_lf(b"a\rb\r"), b"a\rb\r");
        assert_eq!(crlf_to_lf(b"\r\r\n"), b"\r\n");
        assert_eq!(crlf_to_lf(b""), b"");
    }

    #[test]
    fn project_relative_arguments() {
        assert_eq!(
            project_rel_arg(Path::new("db/migrations/schemahouse.toml")).as_deref(),
            Some("db/migrations/schemahouse.toml")
        );
        assert_eq!(
            project_rel_arg(Path::new("./db/x.json")).as_deref(),
            Some("db/x.json")
        );
        assert_eq!(project_rel_arg(Path::new("../x")), None);
        assert_eq!(project_rel_arg(Path::new("")), None);
        assert_eq!(project_rel_arg(Path::new("/abs/x")), None);
        #[cfg(windows)]
        {
            assert_eq!(
                project_rel_arg(Path::new(r"db\migrations\x.toml")).as_deref(),
                Some("db/migrations/x.toml")
            );
            assert_eq!(project_rel_arg(Path::new(r"C:\x")), None);
        }
    }

    #[test]
    fn located_and_lines() {
        let located = parse_located(b"C:/r\nC:/r/.git\nC:/r/.git\napp/sub dir/\n").unwrap();
        assert_eq!(located.toplevel, "C:/r");
        assert_eq!(located.git_dir, "C:/r/.git");
        assert_eq!(located.prefix, "app/sub dir/");
        let at_root = parse_located(b"C:/r\nC:/r/.git\nC:/r/.git\n\n").unwrap();
        assert_eq!(at_root.prefix, "");
        // A path with a newline, or a missing line, fails closed.
        assert_eq!(parse_located(b"C:/r\nx\nC:/r/.git\nC:/r/.git\n\n"), None);
        assert_eq!(parse_located(b"C:/r\nC:/r/.git\nC:/r/.git"), None);
        assert_eq!(first_line(b"main\n"), "main");
        assert_eq!(first_line(b""), "");
    }

    #[test]
    fn network_paths() {
        for network in [
            r"\\localhost\C$\x",
            "//localhost/C$/x",
            r"\/localhost/C$",
            r"/\localhost\C$",
            r"\??\UNC\localhost\C$",
            r"\\?\UNC\server\share",
            r"\\.\pipe\x",
            r"\\?\Volume{x}\p",
        ] {
            assert!(is_network_path(network), "{network}");
        }
        for local in [
            r"C:\x",
            "C:/x",
            r"\\?\C:\x",
            "/home/x",
            "relative/x",
            r"\x",
            "",
        ] {
            assert!(!is_network_path(local), "{local}");
        }
    }

    #[test]
    fn alternates_unquoting() {
        assert_eq!(
            c_unquote(r#""\\\\localhost\\C$\\objects""#).as_deref(),
            Some(r"\\localhost\C$\objects")
        );
        assert_eq!(c_unquote(r#""a\tb\101""#).as_deref(), Some("a\tbA"));
        assert_eq!(c_unquote("plain"), None);
        assert_eq!(c_unquote(r#""unterminated"#), None);
        assert_eq!(c_unquote(r#""bad\q""#), None);
    }

    #[test]
    fn include_targets() {
        let including = Path::new("/r/.git/config");
        assert_eq!(
            include_target("inner.cfg", including).unwrap(),
            Some(PathBuf::from("/r/.git/inner.cfg"))
        );
        assert_eq!(include_target("%(prefix)/etc/x", including).unwrap(), None);
        assert!(include_target("~other/x", including).is_err());
    }

    #[test]
    fn scrubbed_environment() {
        let names = [
            "GIT_CONFIG_KEY_0",
            "git_config_value_3",
            "GIT_TRACE2_EVENT",
            "GIT_TRACE",
            "PATH",
            "GIT_CONFIG_GLOBAL",
        ];
        let removed = prefixed_env_names(names.iter().map(OsString::from));
        assert_eq!(
            removed,
            [
                "GIT_CONFIG_KEY_0",
                "git_config_value_3",
                "GIT_TRACE2_EVENT",
                "GIT_TRACE"
            ]
            .map(OsString::from)
        );
        for name in [
            "GIT_CONFIG",
            "GIT_CONFIG_COUNT",
            "GIT_EXTERNAL_DIFF",
            "GIT_DIFF_OPTS",
            "PAGER",
            "GIT_EDITOR",
            "GIT_SEQUENCE_EDITOR",
            "GIT_SSH",
            "GIT_SSH_COMMAND",
            "GIT_ASKPASS",
            "GIT_REPLACE_REF_BASE",
            "GIT_SHALLOW_FILE",
            "GIT_ATTR_SOURCE",
            "GIT_EXEC_PATH",
            "GIT_LITERAL_PATHSPECS",
            "GIT_GLOB_PATHSPECS",
            "GIT_NOGLOB_PATHSPECS",
            "GIT_ICASE_PATHSPECS",
            "GIT_REDIRECT_STDIN",
            "GIT_REDIRECT_STDOUT",
            "GIT_REDIRECT_STDERR",
        ] {
            assert!(SCRUBBED_ENV.contains(&name), "{name} is not scrubbed");
        }
        // User-owned config stays.
        for name in [
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
        ] {
            assert!(!SCRUBBED_ENV.contains(&name), "{name} is scrubbed");
        }
        for pin in [
            ("GIT_PAGER", "cat"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_ADVICE", "0"),
            ("GIT_PROTOCOL_FROM_USER", "0"),
            ("GIT_ALLOW_PROTOCOL", ""),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("LC_ALL", "C"),
        ] {
            assert!(PINNED_ENV.contains(&pin), "{pin:?} is not pinned");
        }
        assert!(PINNED_ENV.iter().any(|(k, _)| *k == "GIT_GRAFT_FILE"));
    }

    #[test]
    fn failure_classification() {
        assert_eq!(
            classify_failure(
                "rev-parse",
                "fatal: detected dubious ownership in repository at 'X'\n"
            ),
            GitStatus::Unknown(UnknownReason::DubiousOwnership)
        );
        assert_eq!(
            classify_failure(
                "rev-parse",
                "fatal: not a git repository (or any of the parent directories): .git\n"
            ),
            GitStatus::NotARepo
        );
        assert_eq!(
            classify_failure("ls-tree", "\nfatal: bad\n"),
            GitStatus::Unknown(UnknownReason::Failed(
                "git ls-tree failed: fatal: bad".into()
            ))
        );
    }

    #[test]
    fn verbatim_prefix_is_stripped() {
        assert_eq!(
            plain_path(Path::new(r"\\?\C:\work\proj")),
            PathBuf::from(r"C:\work\proj")
        );
        assert_eq!(
            plain_path(Path::new(r"\\?\UNC\server\share\p")),
            PathBuf::from(r"\\server\share\p")
        );
        assert_eq!(plain_path(Path::new("/home/x")), PathBuf::from("/home/x"));
        // A verbatim path without a drive letter stays verbatim.
        assert_eq!(
            plain_path(Path::new(r"\\?\Volume{x}\p")),
            PathBuf::from(r"\\?\Volume{x}\p")
        );
    }

    #[test]
    fn hardening_flags_precede_every_subcommand() {
        let log = std::cell::RefCell::new(Vec::new());
        let runner = |inv: &GitInvocation<'_>| {
            log.borrow_mut().push(inv.args.to_vec());
            Ok(GitOutput {
                code: Some(128),
                stdout: Vec::new(),
                stderr: "fatal: not a git repository\n".into(),
                truncated: false,
            })
        };
        let tmp = std::env::temp_dir();
        assert_eq!(
            git_status_with(&runner, &tmp, &tmp, &["x.toml"]),
            GitStatus::NotARepo
        );
        let log = log.into_inner();
        assert_eq!(log.len(), 1);
        let n = HARDENING_ARGS.len();
        assert_eq!(&log[0][..n], HARDENING_ARGS);
        assert_eq!(log[0][n], "config");
    }

    #[test]
    fn hardening_args_close_the_known_program_paths() {
        let pairs: Vec<(&str, &str)> = HARDENING_ARGS
            .windows(2)
            .filter(|w| w[0] == "-c")
            .map(|w| (w[0], w[1]))
            .collect();
        for pair in [
            "core.fsmonitor=",
            "safe.bareRepository=explicit",
            "log.showSignature=false",
            "log.follow=false",
            "diff.orderFile=/dev/null",
            "core.attributesFile=",
            "core.excludesFile=",
            "core.multiPackIndex=false",
        ] {
            assert!(pairs.contains(&("-c", pair)), "missing -c {pair}");
        }
        for flag in [
            "--no-lazy-fetch",
            "--no-optional-locks",
            "--no-pager",
            "--no-replace-objects",
        ] {
            assert!(HARDENING_ARGS.contains(&flag), "missing {flag}");
        }
        // Every element is a `-c key=value` pair or a `--` global option, so
        // nothing in the list can be taken for the subcommand.
        let mut i = 0;
        while i < HARDENING_ARGS.len() {
            if HARDENING_ARGS[i] == "-c" {
                assert!(HARDENING_ARGS[i + 1].contains('='));
                i += 2;
            } else {
                assert!(HARDENING_ARGS[i].starts_with("--"));
                i += 1;
            }
        }
    }
}
