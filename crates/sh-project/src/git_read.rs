//! Hardened git reader (migration-review plan KTD1 to KTD4, KTD6).
//!
//! Answers read-only questions about any commit of the opened repository:
//! resolve a ref, find the default branch, list refs, branches and
//! worktrees, merge-base, shallow check, read blobs and directories at a
//! commit, and find the commit that added each file of a folder. Its one
//! write is [`GitReader::switch_branch`] (the git chip): it checks out a
//! local branch and never commits, fetches, pulls or pushes. It never runs
//! a program the repository's configuration names: every
//! invocation carries the chip's hardening ([`crate::git`] module threat
//! model), and [`GitReader::open`] runs the same network-path pre-flight and
//! discovery ceiling.
//!
//! There is no "run any git command" entry point. Each operation builds its
//! arguments from constants plus validated object ids ([`Oid`]), ref names
//! ([`FullRefName`], [`TypedRef`]) and repository paths. Revisions follow
//! `--end-of-options`; pathspecs are literal; parsers read NUL-delimited
//! output and fail closed on anything unexpected.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::git::{
    GitInvocation, GitLimits, GitOutput, GitRunError, GitRunner, LOCATE_ARGS, Refusal, RepoScope,
    hardened_args, has_local_filter, parse_located,
};
use crate::progress::CancelToken;

/// Commit ids in every output use this many leading hex characters (KTD6).
pub const SHORT_ID_LEN: usize = 12;

/// Longest typed ref the reader accepts.
pub const MAX_REF_LEN: usize = 255;

/// Largest `N` in a typed `<ref>~N`.
pub const MAX_ANCESTOR: u32 = 10_000;

/// Default cap on listed refs ([`GitReader::refs`]).
pub const MAX_REFS: usize = 5_000;

/// Default cap on commits [`GitReader::added_in`] reads.
pub const MAX_LOG_COMMITS: usize = 100_000;

/// Metadata calls: resolve, refs, merge-base, ls-tree.
pub const METADATA_LIMITS: GitLimits = GitLimits {
    timeout: Duration::from_secs(5),
    max_output: 8 << 20,
};

/// `log` calls.
pub const LOG_LIMITS: GitLimits = GitLimits {
    timeout: Duration::from_secs(10),
    max_output: 64 << 20,
};

/// Blob and batch reads; the output cap comes from the caller's size cap.
pub const BLOB_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Values

/// A full object id: 40 (sha1) or 64 (sha256) lowercase hex characters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Oid(String);

impl Oid {
    pub fn parse(s: &str) -> Option<Oid> {
        ((s.len() == 40 || s.len() == 64) && s.bytes().all(is_lower_hex)).then(|| Oid(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The first [`SHORT_ID_LEN`] characters (KTD6): the same in every clone,
    /// unlike `rev-parse --short`.
    pub fn short(&self) -> &str {
        &self.0[..SHORT_ID_LEN]
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_lower_hex(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}

/// Does `name` pass `check-ref-format`'s character and component rules,
/// within [`MAX_REF_LEN`] bytes (KTD4)?
fn valid_ref_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_REF_LEN
        && name != "@"
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("//")
        && !name.contains("@{")
        && name
            .chars()
            .all(|c| !c.is_control() && c != ' ' && !"~^:?*[\\".contains(c))
        && name
            .split('/')
            .all(|part| !part.starts_with('.') && !part.ends_with(".lock"))
}

/// A fully qualified ref name under `refs/` (as `for-each-ref` lists it).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FullRefName(String);

impl FullRefName {
    pub fn parse(s: &str) -> Option<FullRefName> {
        (s.starts_with("refs/") && valid_ref_name(s)).then(|| FullRefName(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The name without `refs/heads/`, `refs/remotes/` or `refs/tags/`.
    pub fn short(&self) -> &str {
        ["refs/heads/", "refs/remotes/", "refs/tags/"]
            .iter()
            .find_map(|p| self.0.strip_prefix(p))
            .unwrap_or(&self.0)
    }

    pub fn kind(&self) -> Option<RefKind> {
        if self.0.starts_with("refs/heads/") {
            Some(RefKind::Branch)
        } else if self.0.starts_with("refs/remotes/") {
            Some(RefKind::Remote)
        } else if self.0.starts_with("refs/tags/") {
            Some(RefKind::Tag)
        } else {
            None
        }
    }
}

impl fmt::Display for FullRefName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A ref the developer typed, checked against the KTD4 allowlist before any
/// git call: a ref name in `check-ref-format`'s character set, or 4 to 64
/// hex characters, with at most one trailing `~N` (N up to
/// [`MAX_ANCESTOR`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedRef {
    base: String,
    ancestor: Option<u32>,
}

impl TypedRef {
    pub fn parse(input: &str) -> Result<TypedRef, GitReadError> {
        let invalid = |why: &str| Err(GitReadError::InvalidRef(why.to_owned()));
        if input.is_empty() {
            return invalid("empty");
        }
        if input.len() > MAX_REF_LEN {
            return invalid("longer than 255 bytes");
        }
        let (base, ancestor) = match input.rsplit_once('~') {
            Some((base, n)) => {
                if n.is_empty() || n.len() > 5 || !n.bytes().all(|b| b.is_ascii_digit()) {
                    return invalid("`~` must be followed by a number");
                }
                match n.parse::<u32>() {
                    Ok(n) if n <= MAX_ANCESTOR => (base, Some(n)),
                    _ => return invalid("`~N` is limited to 10000"),
                }
            }
            None => (input, None),
        };
        if !valid_ref_name(base) {
            return invalid("not a branch, tag or commit id");
        }
        Ok(TypedRef {
            base: base.to_owned(),
            ancestor,
        })
    }

    fn is_hex(&self) -> bool {
        (4..=64).contains(&self.base.len()) && self.base.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RefKind {
    Branch,
    Remote,
    Tag,
}

/// A listed ref and the commit it peels to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefInfo {
    pub name: FullRefName,
    pub kind: RefKind,
    pub commit: Oid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadInfo {
    /// `None` in a repository with no commits.
    pub commit: Option<Oid>,
    /// The current branch without `refs/heads/`; `None` when detached.
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeBase {
    One(Oid),
    /// Several merge-bases: the lowest id, so every clone picks the same.
    Several(Oid),
    /// No common ancestor in a complete history.
    Unrelated,
    /// No common ancestor found in a shallow repository.
    Shallow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobRead {
    Found(Vec<u8>),
    /// Nothing (or not a file) at that path in that commit.
    Absent,
    /// The object is not in the local object store (partial clone); nothing
    /// was fetched.
    NotLocal,
    /// Larger than the caller's cap (the size); not transferred.
    TooLarge(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeEntryKind {
    Blob,
    Tree,
    /// A submodule (gitlink).
    Commit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    /// Relative to the listed directory, `/`-separated.
    pub name: String,
    /// Octal mode as git prints it (`100644`, `040000`, ...).
    pub mode: String,
    pub kind: TreeEntryKind,
    pub oid: Oid,
    /// Blob size; `None` for trees and submodules.
    pub size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirRead {
    Entries(Vec<TreeEntry>),
    Absent,
    NotLocal,
}

/// The oldest commit reachable from HEAD that added a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedCommit {
    pub oid: Oid,
    /// [`Oid::short`].
    pub short_id: String,
    pub author_name: String,
    /// Strict ISO 8601 (`%aI`).
    pub author_date: String,
    pub subject: String,
    /// A parentless commit in a shallow repository: it "adds" every file it
    /// contains, so the true adding commit may be older.
    pub shallow_boundary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AddedLog {
    pub repo_shallow: bool,
    /// The output or commit cap cut the walk. Only newer commits are lost,
    /// so a missing path is unknown, and every listed one is still right.
    pub truncated: bool,
    pub by_path: BTreeMap<String, AddedCommit>,
}

/// Why the reader cannot be used for this repository (R4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnavailableReason {
    GitNotFound,
    /// Git older than 2.44 (no `--no-lazy-fetch`).
    GitTooOld,
    NotARepo,
    DubiousOwnership,
    LocalFilterDriver,
    /// Repository metadata names a network path.
    NetworkPath,
    /// Git found a repository other than the bound the app chose.
    RootMismatch,
    /// An unknown repository extension or format version.
    UnsupportedRepository,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitReadError {
    Unavailable(UnavailableReason),
    /// A typed ref failed the KTD4 allowlist (the reason).
    InvalidRef(String),
    /// A name matching several refs, or an ambiguous id prefix.
    AmbiguousRef(String),
    NotFound,
    /// A needed object is not local (partial or shallow clone); nothing was
    /// fetched (R9).
    NotLocal,
    TimedOut,
    Cancelled,
    /// Output exceeded the call's cap.
    Truncated,
    /// A batch read would exceed its total cap (the total size).
    TooLarge(u64),
    Failed(String),
}

impl fmt::Display for GitReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GitReadError::Unavailable(reason) => write!(f, "git is unavailable: {reason:?}"),
            GitReadError::InvalidRef(why) => write!(f, "invalid ref: {why}"),
            GitReadError::AmbiguousRef(name) => {
                write!(f, "{name} is ambiguous; pick it from the list")
            }
            GitReadError::NotFound => f.write_str("not found"),
            GitReadError::NotLocal => {
                f.write_str("not available locally; fetch it with your git tool")
            }
            GitReadError::TimedOut => f.write_str("git timed out"),
            GitReadError::Cancelled => f.write_str("cancelled"),
            GitReadError::Truncated => f.write_str("git printed more than expected"),
            GitReadError::TooLarge(total) => write!(f, "{total} bytes is too large"),
            GitReadError::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for GitReadError {}

fn failed(message: impl Into<String>) -> GitReadError {
    GitReadError::Failed(message.into())
}

fn run_error(e: GitRunError) -> GitReadError {
    match e {
        GitRunError::NotFound => GitReadError::Unavailable(UnavailableReason::GitNotFound),
        GitRunError::TimedOut => GitReadError::TimedOut,
        GitRunError::Cancelled => GitReadError::Cancelled,
        GitRunError::Io(message) => GitReadError::Failed(message),
    }
}

fn refusal_error(refusal: Refusal) -> GitReadError {
    match refusal {
        Refusal::NetworkPath => GitReadError::Unavailable(UnavailableReason::NetworkPath),
        Refusal::RootMismatch => GitReadError::Unavailable(UnavailableReason::RootMismatch),
        Refusal::Unreadable(message) => GitReadError::Failed(message),
        Refusal::Run(e) => run_error(e),
    }
}

/// Stderr from a failed call (git runs with `LC_ALL=C`).
fn classify_failure(what: &str, stderr: &str) -> GitReadError {
    let lower = stderr.to_ascii_lowercase();
    let unavailable = GitReadError::Unavailable;
    if lower.contains("dubious ownership") {
        unavailable(UnavailableReason::DubiousOwnership)
    } else if lower.contains("not a git repository") {
        unavailable(UnavailableReason::NotARepo)
    } else if lower.contains("unknown option") && lower.contains("no-lazy-fetch") {
        unavailable(UnavailableReason::GitTooOld)
    } else if lower.contains("repository extension") || lower.contains("repo version") {
        unavailable(UnavailableReason::UnsupportedRepository)
    } else if is_missing_object(&lower) {
        GitReadError::NotLocal
    } else {
        let detail = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        failed(format!("git {what} failed: {}", detail.trim()))
    }
}

/// Git's messages for an object that is not in the local store. Only ids
/// git itself listed are ever passed, so a missing one is not local.
fn is_missing_object(lower: &str) -> bool {
    [
        "missing",
        "not a tree object",
        "could not fetch",
        "promisor remote",
        "unable to read",
        "could not read",
        "bad object",
        "bad tree object",
        "invalid object",
    ]
    .iter()
    .any(|m| lower.contains(m))
}

/// A repository-relative path: `/`-separated, no empty, `.` or `..`
/// component, no backslash or control character. Empty only when allowed
/// (the root directory).
fn valid_repo_path(path: &str, allow_root: bool) -> bool {
    if path.is_empty() {
        return allow_root;
    }
    !path.chars().any(|c| c == '\\' || c.is_control())
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn check_repo_path(path: &str, allow_root: bool) -> Result<(), GitReadError> {
    if valid_repo_path(path, allow_root) {
        Ok(())
    } else {
        Err(failed(format!("invalid repository path {path:?}")))
    }
}

// ---------------------------------------------------------------------------
// The reader

/// A read-only view of the repository that contains an opened project.
/// Blocking: run it off the UI thread.
pub struct GitReader<'a> {
    runner: &'a dyn GitRunner,
    /// The repository root (the bound), so pathspecs are root-relative.
    cwd: PathBuf,
    ceiling: Option<PathBuf>,
    prefix: String,
    /// `--git-common-dir`, checked local: where the worktree records live.
    common_dir: PathBuf,
    cancel: Option<CancelToken>,
}

/// The `for-each-ref` format every ref query uses (never `%(signature)`).
const REF_FORMAT: &str = "--format=%(refname)%00%(symref)%00%(objectname)%00%(objecttype)\
                          %00%(*objectname)%00%(*objecttype)";

/// The `for-each-ref` format of [`GitReader::local_branches`]. Each field
/// ends in NUL, so a worktree path holding a newline still parses.
const BRANCH_FORMAT: &str = "--format=%(refname)%00%(worktreepath)%00";

/// A local branch and where it is checked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBranch {
    /// The name without `refs/heads/`.
    pub name: String,
    pub checkout: Checkout,
}

/// Where a local branch is checked out. Git refuses `git switch` to a
/// branch another worktree has checked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checkout {
    /// In no worktree.
    Free,
    /// In the worktree at this path (this one or another; the caller
    /// compares it with the repository root).
    Local(PathBuf),
    /// In a worktree git records on a network path. The path is never
    /// returned, so nothing can open it (see the module threat model).
    Network,
}

/// A worktree of the repository, from `git worktree list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: WorktreeHead,
    /// Its folder is gone; `git worktree prune` forgets it.
    pub prunable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeHead {
    /// The branch name without `refs/heads/`.
    Branch(String),
    /// The short id of the detached commit.
    Detached(String),
    /// The main worktree of a bare repository (no checkout).
    Bare,
}

/// `core.hooksPath` for [`GitReader::switch_branch`]: a path that cannot
/// exist (`/dev/null` and Windows' `nul` are not directories), so git finds
/// no hook to run.
const NO_HOOKS: &str = if cfg!(windows) {
    "core.hooksPath=nul/no-hooks"
} else {
    "core.hooksPath=/dev/null/no-hooks"
};

/// A checkout writes every changed file of the working tree: far slower
/// than a metadata read on a large repository.
const SWITCH_LIMITS: GitLimits = GitLimits {
    timeout: Duration::from_secs(120),
    max_output: 1 << 20,
};

/// One `for-each-ref` record.
struct RawRef {
    name: FullRefName,
    symref: Option<FullRefName>,
    /// The commit the ref peels to; `None` when it is not a commit.
    commit: Option<Oid>,
}

impl<'a> GitReader<'a> {
    /// Open the repository that contains `project_root`, confined to
    /// `repo_bound`: the network-path pre-flight, the discovery ceiling, the
    /// local filter-driver check, then `--show-toplevel` must equal the bound
    /// and the git directories must be local.
    pub fn open(
        runner: &'a dyn GitRunner,
        repo_bound: &Path,
        project_root: &Path,
    ) -> Result<GitReader<'a>, GitReadError> {
        let scope = RepoScope::new(repo_bound, project_root).map_err(refusal_error)?;
        scope.preflight(runner).map_err(refusal_error)?;
        let mut reader = GitReader {
            runner,
            cwd: scope.project.clone(),
            ceiling: scope.ceiling().map(Path::to_path_buf),
            prefix: String::new(),
            common_dir: PathBuf::new(),
            cancel: None,
        };
        let config = reader.run(
            &["config", "--show-scope", "--get-regexp", r"^filter\."],
            None,
            &[0, 1],
            METADATA_LIMITS,
        )?;
        if config.code == Some(0) && has_local_filter(&config.stdout) {
            return Err(GitReadError::Unavailable(
                UnavailableReason::LocalFilterDriver,
            ));
        }
        let out = reader.run(&LOCATE_ARGS, None, &[0], METADATA_LIMITS)?;
        let located = parse_located(&out.stdout)
            .ok_or_else(|| failed("rev-parse printed unexpected output"))?;
        scope.check_located(&located).map_err(refusal_error)?;
        reader.cwd = scope.bound;
        reader.prefix = located.prefix;
        reader.common_dir = PathBuf::from(located.common_dir);
        Ok(reader)
    }

    /// Every later call is killed when `token` is cancelled.
    pub fn with_cancel(mut self, token: CancelToken) -> Self {
        self.cancel = Some(token);
        self
    }

    /// The project folder relative to the repository root, `/`-separated
    /// with a trailing `/`, or empty at the root.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The repository root (the bound).
    pub fn root(&self) -> &Path {
        &self.cwd
    }

    fn run(
        &self,
        sub: &[&str],
        stdin: Option<&[u8]>,
        ok: &[i32],
        limits: GitLimits,
    ) -> Result<GitOutput, GitReadError> {
        let args = hardened_args(sub);
        let out = self
            .runner
            .run(&GitInvocation {
                cwd: &self.cwd,
                args: &args,
                stdin,
                limits,
                cancel: self.cancel.as_ref(),
                ceiling: self.ceiling.as_deref(),
            })
            .map_err(run_error)?;
        match out.code {
            Some(code) if ok.contains(&code) => Ok(out),
            _ => Err(classify_failure(sub[0], &out.stderr)),
        }
    }

    /// [`Self::run`], with truncated output an error.
    fn run_whole(
        &self,
        sub: &[&str],
        stdin: Option<&[u8]>,
        ok: &[i32],
        limits: GitLimits,
    ) -> Result<GitOutput, GitReadError> {
        let out = self.run(sub, stdin, ok, limits)?;
        if out.truncated {
            return Err(GitReadError::Truncated);
        }
        Ok(out)
    }

    /// `rev-parse --verify` of a revision built from a full id; `None` when
    /// it names no commit.
    fn verify_commit(&self, rev: &str) -> Result<Option<Oid>, GitReadError> {
        let arg = format!("{rev}^{{commit}}");
        let out = self.run_whole(
            &["rev-parse", "--verify", "-q", "--end-of-options", &arg],
            None,
            &[0, 1],
            METADATA_LIMITS,
        )?;
        if out.code != Some(0) {
            return Ok(None);
        }
        parse_single_oid(&out.stdout).map(Some)
    }

    fn query_refs(
        &self,
        patterns: &[&str],
        count: Option<usize>,
    ) -> Result<Vec<RawRef>, GitReadError> {
        let count_arg = count.map(|n| format!("--count={n}"));
        let mut sub = vec!["for-each-ref", REF_FORMAT];
        sub.extend(count_arg.as_deref());
        sub.push("--end-of-options");
        sub.extend(patterns);
        let out = self.run_whole(&sub, None, &[0], METADATA_LIMITS)?;
        parse_refs(&out.stdout)
    }

    /// Branches, remote-tracking branches and tags, each peeled to its
    /// commit (refs that peel to anything else are left out), in refname
    /// order, at most `limit`.
    pub fn refs(&self, limit: usize) -> Result<Vec<RefInfo>, GitReadError> {
        let raw = self.query_refs(&["refs/heads", "refs/remotes", "refs/tags"], Some(limit))?;
        Ok(raw
            .into_iter()
            .filter_map(|r| {
                Some(RefInfo {
                    kind: r.name.kind()?,
                    commit: r.commit?,
                    name: r.name,
                })
            })
            .collect())
    }

    /// Local branches in refname order, at most `limit`, each with the
    /// worktree it is checked out in (`%(worktreepath)`, which reads
    /// `<commondir>/worktrees/*/gitdir` as text and opens no worktree).
    pub fn local_branches(&self, limit: usize) -> Result<Vec<LocalBranch>, GitReadError> {
        let count = format!("--count={limit}");
        let sub = [
            "for-each-ref",
            BRANCH_FORMAT,
            &count,
            "--end-of-options",
            "refs/heads",
        ];
        let out = self.run_whole(&sub, None, &[0], METADATA_LIMITS)?;
        parse_branches(&out.stdout)
    }

    /// Every worktree, the main one first. `worktree list` checks that
    /// each recorded folder exists, so the records
    /// (`<commondir>/worktrees/*/gitdir`) are read first and a network path
    /// in any of them refuses the whole list before git runs (see the
    /// threat model in [`crate::git`]).
    pub fn worktrees(&self) -> Result<Vec<Worktree>, GitReadError> {
        let records = self.common_dir.join("worktrees");
        if let Ok(entries) = std::fs::read_dir(&records) {
            for entry in entries {
                let gitdir = entry
                    .map_err(|e| failed(format!("the worktree records could not be read: {e}")))?
                    .path()
                    .join("gitdir");
                if !gitdir.is_file() {
                    continue;
                }
                let target = crate::git::read_metadata_file(&gitdir)
                    .map_err(|_| failed("a worktree record could not be read"))?;
                if crate::git::is_network_path(target.trim()) {
                    return Err(failed(
                        "a worktree is recorded on a network path, which SchemaHouse does not read",
                    ));
                }
            }
        }
        let out = self.run_whole(
            &["worktree", "list", "--porcelain", "-z"],
            None,
            &[0],
            METADATA_LIMITS,
        )?;
        parse_worktrees(&out.stdout)
    }

    /// `git switch` to the local branch `name` in this worktree: the one
    /// call of this reader that writes (the working tree and HEAD, never
    /// history). On top of the hardening of every call, hooks are pointed
    /// at a folder that cannot exist, submodules are not touched, and
    /// `--no-guess` never creates a branch from a remote. Git refuses when
    /// local changes would be overwritten or another worktree has the
    /// branch; its first error line is returned.
    pub fn switch_branch(&self, name: &str) -> Result<(), GitReadError> {
        if FullRefName::parse(&format!("refs/heads/{name}")).is_none() {
            return Err(GitReadError::InvalidRef(format!(
                "{name} is not a branch name"
            )));
        }
        let args = hardened_args(&[
            "-c",
            NO_HOOKS,
            "-c",
            "submodule.recurse=false",
            "switch",
            "--no-guess",
            "--no-recurse-submodules",
            "--end-of-options",
            name,
        ]);
        let out = self
            .runner
            .run(&GitInvocation {
                cwd: &self.cwd,
                args: &args,
                stdin: None,
                limits: SWITCH_LIMITS,
                cancel: self.cancel.as_ref(),
                ceiling: self.ceiling.as_deref(),
            })
            .map_err(run_error)?;
        match out.code {
            Some(0) => Ok(()),
            _ => Err(classify_failure("switch", &out.stderr)),
        }
    }

    /// The commit a listed ref peels to.
    pub fn resolve_ref(&self, name: &FullRefName) -> Result<Oid, GitReadError> {
        self.query_refs(&[name.as_str()], None)?
            .into_iter()
            .find(|r| &r.name == name)
            .and_then(|r| r.commit)
            .ok_or(GitReadError::NotFound)
    }

    /// Resolve what the developer typed to a commit id (KTD4). The input
    /// passes [`TypedRef::parse`] before any git call; it is matched against
    /// the full names `refs/heads/<x>`, `refs/remotes/<x>`, `refs/tags/<x>`
    /// (and `<x>` itself when it starts with `refs/`), then, if none exists,
    /// as a hex id prefix. Only full ids reach `rev-parse`.
    pub fn resolve_commit(&self, input: &str) -> Result<Oid, GitReadError> {
        let typed = TypedRef::parse(input)?;
        let base = &typed.base;
        let full = |p: &str| format!("{p}{base}");
        let mut candidates = vec![
            full("refs/heads/"),
            full("refs/remotes/"),
            full("refs/tags/"),
        ];
        if base.starts_with("refs/") {
            candidates.push(base.clone());
        }
        let patterns: Vec<&str> = candidates.iter().map(String::as_str).collect();
        let matched: Vec<RawRef> = self
            .query_refs(&patterns, None)?
            .into_iter()
            .filter(|r| candidates.iter().any(|c| c == r.name.as_str()))
            .collect();
        let start = match matched.as_slice() {
            [] if typed.is_hex() => self.disambiguate(base)?,
            [] => return Err(GitReadError::NotFound),
            [one] => one.commit.clone().ok_or(GitReadError::NotFound)?,
            _ => return Err(GitReadError::AmbiguousRef(base.clone())),
        };
        match typed.ancestor {
            None => Ok(start),
            Some(n) => self
                .verify_commit(&format!("{start}~{n}"))?
                .ok_or(GitReadError::NotFound),
        }
    }

    /// The commit a unique hex prefix names (`rev-parse --disambiguate`,
    /// which lists object ids and never looks at refs).
    fn disambiguate(&self, prefix: &str) -> Result<Oid, GitReadError> {
        let prefix = prefix.to_ascii_lowercase();
        let arg = format!("--disambiguate={prefix}");
        let out = self.run_whole(&["rev-parse", &arg], None, &[0], METADATA_LIMITS)?;
        let ids: Vec<Oid> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(Oid::parse)
            .filter(|oid| oid.as_str().starts_with(&prefix))
            .collect();
        match ids.as_slice() {
            [] => Err(GitReadError::NotFound),
            [one] => self
                .verify_commit(one.as_str())?
                .ok_or(GitReadError::NotFound),
            _ => Err(GitReadError::AmbiguousRef(prefix)),
        }
    }

    /// The default branch (KTD5): the target of `refs/remotes/origin/HEAD`,
    /// then `origin/main`, `origin/master`, `main`, `master`; the first that
    /// peels to a commit. `init.defaultBranch` is never consulted.
    pub fn default_branch(&self) -> Result<Option<FullRefName>, GitReadError> {
        const ORDER: [&str; 4] = [
            "refs/remotes/origin/main",
            "refs/remotes/origin/master",
            "refs/heads/main",
            "refs/heads/master",
        ];
        let mut patterns = vec!["refs/remotes/origin/HEAD"];
        patterns.extend(ORDER);
        let found = self.query_refs(&patterns, None)?;
        let is_commit = |name: &str| {
            found
                .iter()
                .any(|r| r.name.as_str() == name && r.commit.is_some())
        };
        let origin_head = found
            .iter()
            .find(|r| r.name.as_str() == "refs/remotes/origin/HEAD")
            .and_then(|r| r.symref.clone());
        if let Some(target) = origin_head
            && (is_commit(target.as_str()) || self.resolve_ref(&target).is_ok())
        {
            return Ok(Some(target));
        }
        Ok(ORDER
            .iter()
            .find(|name| is_commit(name))
            .and_then(|name| FullRefName::parse(name)))
    }

    /// The current branch and commit.
    pub fn head(&self) -> Result<HeadInfo, GitReadError> {
        let symref = self.run_whole(
            &["symbolic-ref", "-q", "HEAD"],
            None,
            &[0, 1],
            METADATA_LIMITS,
        )?;
        let branch = (symref.code == Some(0))
            .then(|| {
                String::from_utf8_lossy(&symref.stdout)
                    .trim_end_matches('\n')
                    .to_owned()
            })
            .and_then(|name| name.strip_prefix("refs/heads/").map(str::to_owned));
        let commit = self.verify_commit("HEAD")?;
        Ok(HeadInfo { commit, branch })
    }

    /// `rev-parse --is-shallow-repository`.
    pub fn is_shallow(&self) -> Result<bool, GitReadError> {
        let out = self.run_whole(
            &["rev-parse", "--is-shallow-repository"],
            None,
            &[0],
            METADATA_LIMITS,
        )?;
        match String::from_utf8_lossy(&out.stdout).trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(failed(format!("unexpected shallow flag {other:?}"))),
        }
    }

    /// `merge-base --all` of two commits (KTD5).
    pub fn merge_base(&self, a: &Oid, b: &Oid) -> Result<MergeBase, GitReadError> {
        let out = self.run_whole(
            &[
                "merge-base",
                "--all",
                "--end-of-options",
                a.as_str(),
                b.as_str(),
            ],
            None,
            &[0, 1],
            METADATA_LIMITS,
        )?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut bases = text
            .lines()
            .map(|l| Oid::parse(l).ok_or_else(|| failed("merge-base printed a non-id")))
            .collect::<Result<Vec<Oid>, GitReadError>>()?;
        bases.sort();
        Ok(match bases.len() {
            0 if out.code == Some(1) && self.is_shallow()? => MergeBase::Shallow,
            0 if out.code == Some(1) => MergeBase::Unrelated,
            0 => return Err(failed("merge-base printed nothing")),
            1 => MergeBase::One(bases.remove(0)),
            _ => MergeBase::Several(bases.remove(0)),
        })
    }

    /// The bytes of the file at `repo_path` in `commit`, refused without
    /// being transferred when it is larger than `cap`.
    pub fn blob_at(
        &self,
        commit: &Oid,
        repo_path: &str,
        cap: u64,
    ) -> Result<BlobRead, GitReadError> {
        check_repo_path(repo_path, false)?;
        let out = match self.run_whole(
            &[
                "ls-tree",
                "-z",
                "--full-tree",
                commit.as_str(),
                "--",
                repo_path,
            ],
            None,
            &[0],
            METADATA_LIMITS,
        ) {
            Ok(out) => out,
            Err(GitReadError::NotLocal) => return Ok(BlobRead::NotLocal),
            Err(e) => return Err(e),
        };
        let entry = parse_ls_tree(&out.stdout, false)?
            .into_iter()
            .find(|e| e.path == repo_path && e.kind == TreeEntryKind::Blob);
        let Some(entry) = entry else {
            return Ok(BlobRead::Absent);
        };
        Ok(self
            .read_blobs(&[entry.oid], cap, cap)?
            .pop()
            .unwrap_or(BlobRead::Absent))
    }

    /// The entries of `repo_dir` (empty: the root) in `commit`, with sizes;
    /// `recursive` lists the whole subtree (blobs only, `ls-tree -r`).
    pub fn list_dir(
        &self,
        commit: &Oid,
        repo_dir: &str,
        recursive: bool,
    ) -> Result<DirRead, GitReadError> {
        self.ls_dir(commit, repo_dir, recursive, true)
    }

    /// The direct entries of `repo_dir` (empty: the root) in `commit`,
    /// without sizes ([`TreeEntry::size`] is `None`), so no blob is needed:
    /// it works in a blobless clone.
    pub fn list_names(&self, commit: &Oid, repo_dir: &str) -> Result<DirRead, GitReadError> {
        self.ls_dir(commit, repo_dir, false, false)
    }

    fn ls_dir(
        &self,
        commit: &Oid,
        repo_dir: &str,
        recursive: bool,
        sizes: bool,
    ) -> Result<DirRead, GitReadError> {
        check_repo_path(repo_dir, true)?;
        let dir_spec = format!("{repo_dir}/");
        let mut sub = vec!["ls-tree", "-z", "--full-tree"];
        if sizes {
            sub.push("-l");
        }
        if recursive {
            sub.push("-r");
        }
        sub.push(commit.as_str());
        if !repo_dir.is_empty() {
            sub.extend(["--", dir_spec.as_str()]);
        }
        let out = match self.run_whole(&sub, None, &[0], METADATA_LIMITS) {
            Ok(out) => out,
            Err(GitReadError::NotLocal) => return Ok(DirRead::NotLocal),
            Err(e) => return Err(e),
        };
        let strip = if repo_dir.is_empty() {
            ""
        } else {
            dir_spec.as_str()
        };
        let parsed = match parse_ls_tree(&out.stdout, sizes) {
            Ok(parsed) => parsed,
            Err(GitReadError::NotLocal) => return Ok(DirRead::NotLocal),
            Err(e) => return Err(e),
        };
        let entries: Vec<TreeEntry> = parsed
            .into_iter()
            .filter_map(|e| {
                let name = e.path.strip_prefix(strip)?.to_owned();
                (!name.is_empty()).then_some(TreeEntry {
                    name,
                    mode: e.mode,
                    kind: e.kind,
                    oid: e.oid,
                    size: e.size,
                })
            })
            .collect();
        Ok(if entries.is_empty() {
            DirRead::Absent
        } else {
            DirRead::Entries(entries)
        })
    }

    /// Read several blobs with one `cat-file --batch-check` (sizes, so an
    /// oversized blob is never transferred) and one `cat-file --batch`.
    /// Results are in request order. A blob over `per_cap` is
    /// [`BlobRead::TooLarge`]; when the rest together exceed `total_cap` the
    /// whole read fails with [`GitReadError::TooLarge`].
    pub fn read_blobs(
        &self,
        oids: &[Oid],
        per_cap: u64,
        total_cap: u64,
    ) -> Result<Vec<BlobRead>, GitReadError> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        let stdin: String = oids.iter().map(|o| format!("{o}\n")).collect();
        let check_limits = GitLimits {
            timeout: BLOB_TIMEOUT,
            max_output: METADATA_LIMITS.max_output,
        };
        let check = self.run_whole(
            &["cat-file", "--batch-check"],
            Some(stdin.as_bytes()),
            &[0],
            check_limits,
        )?;
        let sizes = parse_batch_check(&check.stdout, oids)?;

        let mut results: Vec<Option<BlobRead>> = Vec::with_capacity(oids.len());
        let mut wanted = Vec::new();
        let mut total: u64 = 0;
        for (oid, size) in oids.iter().zip(&sizes) {
            match size {
                None => results.push(Some(BlobRead::NotLocal)),
                Some(size) if *size > per_cap => results.push(Some(BlobRead::TooLarge(*size))),
                Some(size) => {
                    total += size;
                    wanted.push((oid, *size));
                    results.push(None);
                }
            }
        }
        if total > total_cap {
            return Err(GitReadError::TooLarge(total));
        }
        if !wanted.is_empty() {
            let stdin: String = wanted.iter().map(|(o, _)| format!("{o}\n")).collect();
            // Each record: "<oid> blob <size>\n<bytes>\n".
            let overhead: u64 = wanted
                .iter()
                .map(|(o, s)| (o.as_str().len() + 7 + s.to_string().len() + 2) as u64)
                .sum();
            let limits = GitLimits {
                timeout: BLOB_TIMEOUT,
                max_output: total + overhead,
            };
            let out = self.run_whole(
                &["cat-file", "--batch"],
                Some(stdin.as_bytes()),
                &[0],
                limits,
            )?;
            let mut blobs = parse_batch(&out.stdout, &wanted)?.into_iter();
            for slot in results.iter_mut().filter(|r| r.is_none()) {
                *slot = blobs.next().map(BlobRead::Found);
            }
        }
        results
            .into_iter()
            .map(|r| r.ok_or_else(|| failed("cat-file returned too few objects")))
            .collect()
    }

    /// For each file of interest under `folders`, the oldest commit
    /// reachable from HEAD that added it at that path (schema history's
    /// EXT-1). One `log --diff-filter=A --topo-order --reverse` over literal
    /// folder pathspecs; at most `max_commits` commits are read, oldest
    /// first, so a cut-off walk only misses paths.
    pub fn added_in<F, P>(
        &self,
        folders: &[F],
        files_of_interest: &[P],
        max_commits: usize,
    ) -> Result<AddedLog, GitReadError>
    where
        F: AsRef<str>,
        P: AsRef<str>,
    {
        let mut pathspecs = Vec::with_capacity(folders.len());
        for folder in folders {
            let folder = folder.as_ref();
            check_repo_path(folder, true)?;
            pathspecs.push(if folder.is_empty() {
                ".".to_owned()
            } else {
                format!("{folder}/")
            });
        }
        let wanted: BTreeSet<&str> = files_of_interest.iter().map(AsRef::as_ref).collect();
        let repo_shallow = self.is_shallow()?;
        let mut log = AddedLog {
            repo_shallow,
            ..AddedLog::default()
        };
        if pathspecs.is_empty() || wanted.is_empty() {
            return Ok(log);
        }
        let Some(head) = self.verify_commit("HEAD")? else {
            return Ok(log);
        };
        let mut sub = vec![
            "log",
            "--no-show-signature",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-mailmap",
            "--no-color",
            "--diff-filter=A",
            "--name-only",
            "-z",
            "--topo-order",
            "--reverse",
            LOG_FORMAT,
            "--end-of-options",
            head.as_str(),
            "--",
        ];
        sub.extend(pathspecs.iter().map(String::as_str));
        let out = self.run(&sub, None, &[0], LOG_LIMITS)?;
        let (records, truncated) = parse_log(&out.stdout, out.truncated, max_commits)?;
        log.truncated = truncated;
        for record in records {
            let shallow_boundary = repo_shallow && record.parents.is_empty();
            for path in record.paths {
                if !wanted.contains(path.as_str()) || log.by_path.contains_key(&path) {
                    continue;
                }
                log.by_path.insert(
                    path,
                    AddedCommit {
                        short_id: record.oid.short().to_owned(),
                        oid: record.oid.clone(),
                        author_name: record.author_name.clone(),
                        author_date: record.author_date.clone(),
                        subject: record.subject.clone(),
                        shallow_boundary,
                    },
                );
            }
        }
        Ok(log)
    }
}

/// A leading empty field marks each record (paths are never empty); then
/// `%H %P %an %aI %s`. Only these placeholders (never `%G*`, `%aN`, `%aE`).
const LOG_FORMAT: &str = "--format=%x00%H%x00%P%x00%an%x00%aI%x00%s";

// ---------------------------------------------------------------------------
// Parsers (fail closed: subjects, names and paths are attacker bytes)

fn parse_single_oid(stdout: &[u8]) -> Result<Oid, GitReadError> {
    let text = std::str::from_utf8(stdout).map_err(|_| failed("non-UTF-8 id"))?;
    Oid::parse(text.trim_end_matches('\n')).ok_or_else(|| failed("git printed a non-id"))
}

fn parse_refs(stdout: &[u8]) -> Result<Vec<RawRef>, GitReadError> {
    let mut refs = Vec::new();
    // Ref names cannot hold a newline or NUL, so lines are records.
    for line in stdout.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let fields: Vec<&[u8]> = line.split(|b| *b == 0).collect();
        let [name, symref, oid, kind, peeled, peeled_kind] = fields[..] else {
            return Err(failed("for-each-ref printed an unexpected record"));
        };
        // Names that are not UTF-8 are skipped (KTD4).
        let Some(name) = std::str::from_utf8(name).ok().and_then(FullRefName::parse) else {
            continue;
        };
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let (oid, kind, peeled, peeled_kind) =
            (text(oid), text(kind), text(peeled), text(peeled_kind));
        let commit = match (kind.as_str(), peeled_kind.as_str()) {
            ("commit", _) => Some(Oid::parse(&oid).ok_or_else(|| failed("bad ref id"))?),
            ("tag", "commit") => Some(Oid::parse(&peeled).ok_or_else(|| failed("bad ref id"))?),
            _ => None,
        };
        let symref = std::str::from_utf8(symref)
            .ok()
            .and_then(FullRefName::parse);
        refs.push(RawRef {
            name,
            symref,
            commit,
        });
    }
    Ok(refs)
}

/// `BRANCH_FORMAT` records: `<refname> NUL <worktreepath> NUL LF`. Split
/// on NUL, every name after the first starts with the previous record's LF.
/// Names that are not UTF-8 or not under `refs/heads/` are skipped, like
/// [`parse_refs`]; a worktree path that is not UTF-8 counts as checked out
/// with no usable path, so it is reported as [`Checkout::Network`] (never
/// offered to open).
fn parse_branches(stdout: &[u8]) -> Result<Vec<LocalBranch>, GitReadError> {
    let mut fields = stdout.split(|b| *b == 0);
    let mut branches = Vec::new();
    while let Some(name) = fields.next() {
        let name = name.strip_prefix(b"\n").unwrap_or(name);
        if name.is_empty() {
            break;
        }
        let Some(path) = fields.next() else {
            return Err(failed("for-each-ref printed an unexpected record"));
        };
        let Some(full) = std::str::from_utf8(name).ok().and_then(FullRefName::parse) else {
            continue;
        };
        let Some(short) = full.as_str().strip_prefix("refs/heads/") else {
            continue;
        };
        let checkout = match std::str::from_utf8(path) {
            Ok("") => Checkout::Free,
            Ok(p) if !crate::git::is_network_path(p) => Checkout::Local(PathBuf::from(p)),
            _ => Checkout::Network,
        };
        branches.push(LocalBranch {
            name: short.to_owned(),
            checkout,
        });
    }
    Ok(branches)
}

/// `worktree list --porcelain -z`: NUL-terminated `key[ value]` fields, an
/// empty field ending each record. Lines git may add later are ignored.
fn parse_worktrees(stdout: &[u8]) -> Result<Vec<Worktree>, GitReadError> {
    let mut worktrees = Vec::new();
    let mut fields = stdout.split(|b| *b == 0).peekable();
    while fields.peek().is_some_and(|f| !f.is_empty()) {
        let mut path = None;
        let mut head = None;
        let mut detached_at = None;
        let mut prunable = false;
        for field in fields.by_ref() {
            if field.is_empty() {
                break;
            }
            let text = String::from_utf8_lossy(field);
            let (key, value) = text.split_once(' ').unwrap_or((&text, ""));
            match key {
                "worktree" => path = Some(PathBuf::from(value)),
                "HEAD" => detached_at = Oid::parse(value).map(|o| o.short().to_owned()),
                "branch" => {
                    let name = value.strip_prefix("refs/heads/").unwrap_or(value);
                    head = Some(WorktreeHead::Branch(name.to_owned()));
                }
                "bare" => head = Some(WorktreeHead::Bare),
                "prunable" => prunable = true,
                _ => {}
            }
        }
        let path = path.ok_or_else(|| failed("worktree list printed an unexpected record"))?;
        let head = head
            .or_else(|| detached_at.map(WorktreeHead::Detached))
            .ok_or_else(|| failed("worktree list printed a record without a HEAD"))?;
        worktrees.push(Worktree {
            path,
            head,
            prunable,
        });
    }
    Ok(worktrees)
}

struct LsTreeEntry {
    mode: String,
    kind: TreeEntryKind,
    oid: Oid,
    size: Option<u64>,
    path: String,
}

/// `ls-tree -z [-l]` records: `<mode> SP <type> SP <oid> [SP* <size>] TAB
/// <path> NUL`. Paths that are not UTF-8 are skipped.
fn parse_ls_tree(stdout: &[u8], with_size: bool) -> Result<Vec<LsTreeEntry>, GitReadError> {
    let mut entries = Vec::new();
    for record in stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let tab = record
            .iter()
            .position(|b| *b == b'\t')
            .ok_or_else(|| failed("ls-tree printed an unexpected record"))?;
        let Ok(path) = std::str::from_utf8(&record[tab + 1..]) else {
            continue;
        };
        let meta = String::from_utf8_lossy(&record[..tab]);
        let fields: Vec<&str> = meta.split_whitespace().collect();
        let bad = || failed("ls-tree printed an unexpected record");
        let (mode, kind, oid, size) = match (with_size, fields.as_slice()) {
            (false, [mode, kind, oid]) => (*mode, *kind, *oid, None),
            (true, [mode, kind, oid, size]) => (*mode, *kind, *oid, Some(*size)),
            _ => return Err(bad()),
        };
        let kind = match kind {
            "blob" => TreeEntryKind::Blob,
            "tree" => TreeEntryKind::Tree,
            "commit" => TreeEntryKind::Commit,
            _ => return Err(bad()),
        };
        let size = match size {
            None | Some("-") => None,
            // `-l` prints `BAD` for a blob missing from the local store
            // (a partial clone); nothing is fetched.
            Some("BAD") if kind == TreeEntryKind::Blob => return Err(GitReadError::NotLocal),
            Some(s) => Some(s.parse::<u64>().map_err(|_| bad())?),
        };
        entries.push(LsTreeEntry {
            mode: mode.to_owned(),
            kind,
            oid: Oid::parse(oid).ok_or_else(bad)?,
            size,
            path: path.to_owned(),
        });
    }
    Ok(entries)
}

/// One `--batch-check` line per requested id: its size, or `None` when it
/// is missing. Any other type than `blob` fails.
fn parse_batch_check(stdout: &[u8], oids: &[Oid]) -> Result<Vec<Option<u64>>, GitReadError> {
    let text = std::str::from_utf8(stdout).map_err(|_| failed("cat-file printed non-UTF-8"))?;
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() != oids.len() {
        return Err(failed(
            "cat-file --batch-check returned the wrong number of lines",
        ));
    }
    oids.iter()
        .zip(lines)
        .map(|(oid, line)| {
            let fields: Vec<&str> = line.split(' ').collect();
            match fields.as_slice() {
                [id, "missing"] if *id == oid.as_str() => Ok(None),
                [id, "blob", size] if *id == oid.as_str() => size
                    .parse::<u64>()
                    .map(Some)
                    .map_err(|_| failed("cat-file printed a bad size")),
                _ => Err(failed(format!("cat-file: {} is not a blob", oid))),
            }
        })
        .collect()
}

/// `--batch` records, checked against the ids and sizes `--batch-check`
/// reported.
fn parse_batch(stdout: &[u8], wanted: &[(&Oid, u64)]) -> Result<Vec<Vec<u8>>, GitReadError> {
    let mut rest = stdout;
    let mut blobs = Vec::with_capacity(wanted.len());
    for (oid, size) in wanted {
        let newline = rest
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(|| failed("cat-file --batch output ended early"))?;
        let header = String::from_utf8_lossy(&rest[..newline]);
        let expected = format!("{oid} blob {size}");
        if header != expected {
            return Err(failed(format!(
                "cat-file --batch returned {header:?}, expected {expected:?}"
            )));
        }
        let start = newline + 1;
        let end = start + *size as usize;
        if rest.len() < end + 1 || rest[end] != b'\n' {
            return Err(failed("cat-file --batch output ended early"));
        }
        blobs.push(rest[start..end].to_vec());
        rest = &rest[end + 1..];
    }
    if !rest.is_empty() {
        return Err(failed("cat-file --batch returned extra output"));
    }
    Ok(blobs)
}

struct LogRecord {
    oid: Oid,
    parents: Vec<Oid>,
    author_name: String,
    author_date: String,
    subject: String,
    paths: Vec<String>,
}

/// [`LOG_FORMAT`] with `--name-only -z`. NUL-split tokens: an empty marker,
/// five fields, then the paths (the first prefixed by `\n`) up to the next
/// marker. At most `max_commits` records; with `cut` (output truncated) the
/// last record may be incomplete and is dropped. Returns the records and
/// whether anything was cut.
fn parse_log(
    stdout: &[u8],
    cut: bool,
    max_commits: usize,
) -> Result<(Vec<LogRecord>, bool), GitReadError> {
    let bad = || failed("git log printed an unexpected record");
    let tokens: Vec<&[u8]> = stdout.split(|b| *b == 0).collect();
    let mut records = Vec::new();
    let mut truncated = cut;
    let mut i = 0;
    // The output ends with a NUL, so the last token is empty.
    while i + 1 < tokens.len() {
        if !tokens[i].is_empty() {
            return Err(bad());
        }
        if records.len() == max_commits {
            truncated = true;
            break;
        }
        let Some(fields) = tokens.get(i + 1..i + 6) else {
            if cut {
                break;
            }
            return Err(bad());
        };
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let oid = Oid::parse(&text(fields[0])).ok_or_else(bad)?;
        let parents = text(fields[1])
            .split(' ')
            .filter(|p| !p.is_empty())
            .map(|p| Oid::parse(p).ok_or_else(bad))
            .collect::<Result<Vec<Oid>, GitReadError>>()?;
        let mut paths = Vec::new();
        let mut j = i + 6;
        while j < tokens.len() && !tokens[j].is_empty() {
            let raw = if paths.is_empty() {
                tokens[j].strip_prefix(b"\n").ok_or_else(bad)?
            } else {
                tokens[j]
            };
            // Paths that are not UTF-8 cannot be files of interest.
            if let Ok(path) = std::str::from_utf8(raw) {
                paths.push(path.to_owned());
            }
            j += 1;
        }
        let complete = j < tokens.len() - 1 || !cut;
        if !complete {
            break;
        }
        records.push(LogRecord {
            oid,
            parents,
            author_name: text(fields[2]),
            author_date: text(fields[3]),
            subject: text(fields[4]),
            paths,
        });
        i = j;
    }
    Ok((records, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_records_parse() {
        let id = "a1".repeat(20);
        let out = format!(
            "worktree /r\0HEAD {id}\0branch refs/heads/main\0\0\
             worktree /w/x\0HEAD {id}\0detached\0locked why\0\0\
             worktree /w/gone\0HEAD {id}\0branch refs/heads/old\0prunable gitdir file points to non-existent location\0\0"
        );
        let got = parse_worktrees(out.as_bytes()).unwrap();
        assert_eq!(
            got,
            [
                Worktree {
                    path: "/r".into(),
                    head: WorktreeHead::Branch("main".into()),
                    prunable: false,
                },
                Worktree {
                    path: "/w/x".into(),
                    head: WorktreeHead::Detached("a1a1a1a1a1a1".into()),
                    prunable: false,
                },
                Worktree {
                    path: "/w/gone".into(),
                    head: WorktreeHead::Branch("old".into()),
                    prunable: true,
                },
            ]
        );
        assert_eq!(
            parse_worktrees(b"worktree /b\0bare\0\0").unwrap()[0].head,
            WorktreeHead::Bare
        );
        assert_eq!(parse_worktrees(b"").unwrap(), []);
        assert!(parse_worktrees(b"HEAD x\0\0").is_err());
    }

    #[test]
    fn branch_records_carry_their_worktree() {
        let out = b"refs/heads/a\0\0\nrefs/heads/b\0/w/b\0\nrefs/heads/c\0/w/new\nline\0\n\
refs/heads/d\0\\\\server\\share\0\nrefs/heads/e\0\xff\0\n";
        let got = parse_branches(out).unwrap();
        assert_eq!(
            got,
            [
                LocalBranch {
                    name: "a".into(),
                    checkout: Checkout::Free
                },
                LocalBranch {
                    name: "b".into(),
                    checkout: Checkout::Local("/w/b".into())
                },
                LocalBranch {
                    name: "c".into(),
                    checkout: Checkout::Local("/w/new\nline".into())
                },
                LocalBranch {
                    name: "d".into(),
                    checkout: Checkout::Network
                },
                LocalBranch {
                    name: "e".into(),
                    checkout: Checkout::Network
                },
            ]
        );
        assert_eq!(parse_branches(b"").unwrap(), []);
        assert!(parse_branches(b"refs/heads/a").is_err());
    }

    #[test]
    fn short_ids_are_twelve_characters() {
        let sha1 = Oid::parse(&"a1".repeat(20)).unwrap();
        let sha256 = Oid::parse(&"b2".repeat(32)).unwrap();
        assert_eq!(sha1.short(), "a1a1a1a1a1a1");
        assert_eq!(sha256.short(), "b2b2b2b2b2b2");
        assert_eq!(Oid::parse("abc"), None);
        assert_eq!(Oid::parse(&"A1".repeat(20)), None, "uppercase");
        assert_eq!(Oid::parse(&"g1".repeat(20)), None);
    }

    #[test]
    fn typed_refs() {
        for ok in [
            "main",
            "feature/audit",
            "v1.2",
            "origin/main",
            "main~3",
            "abc1234",
            "x~10000",
        ] {
            assert!(TypedRef::parse(ok).is_ok(), "{ok}");
        }
        let long = "a".repeat(300);
        for bad in [
            "",
            "-x",
            "--output=/tmp/x",
            "main:path",
            "HEAD@{1}",
            "master^{/add}",
            ":/text",
            "a\u{7}b",
            long.as_str(),
            "x~1~2",
            "x~99999",
            "x~",
            "~3",
            "a..b",
            "a b",
            "x.lock",
            "a/.b",
            "a//b",
            "a*",
            "a[1]",
            "a\\b",
            "@",
        ] {
            assert!(
                matches!(TypedRef::parse(bad), Err(GitReadError::InvalidRef(_))),
                "{bad:?} accepted"
            );
        }
        let t = TypedRef::parse("main~3").unwrap();
        assert_eq!((t.base.as_str(), t.ancestor), ("main", Some(3)));
        assert!(TypedRef::parse("DeadBeef").unwrap().is_hex());
        assert!(!TypedRef::parse("abc").unwrap().is_hex());
    }

    #[test]
    fn repo_paths() {
        assert!(valid_repo_path("db/migrations", false));
        assert!(valid_repo_path("", true));
        for bad in ["", "/x", "x/", "a//b", "./x", "a/../b", "a\\b", "a\nb"] {
            assert!(!valid_repo_path(bad, false), "{bad:?}");
        }
    }

    fn oid(c: char) -> String {
        c.to_string().repeat(40)
    }

    #[test]
    fn log_records() {
        let (a, b) = (oid('a'), oid('b'));
        let out = format!(
            "\0{a}\0\0Ann\x002026-01-01T00:00:00+00:00\0first\0\nm/1.sql\0m/x.sql\0\
             \0{b}\0{a}\0Bob\x002026-01-02T00:00:00+00:00\0\0\nm/2.sql\0"
        );
        let (records, truncated) = parse_log(out.as_bytes(), false, 100).unwrap();
        assert!(!truncated);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].oid.as_str(), a);
        assert!(records[0].parents.is_empty());
        assert_eq!(records[0].paths, ["m/1.sql", "m/x.sql"]);
        assert_eq!(records[1].parents[0].as_str(), a);
        assert_eq!(records[1].subject, "");

        // The commit cap stops the parser.
        let (records, truncated) = parse_log(out.as_bytes(), false, 1).unwrap();
        assert_eq!(records.len(), 1);
        assert!(truncated);

        // Cut mid-record: the incomplete record is dropped.
        let cut = &out.as_bytes()[..out.len() - 4];
        let (records, truncated) = parse_log(cut, true, 100).unwrap();
        assert_eq!(records.len(), 1);
        assert!(truncated);

        // Wrong field count or a non-hex id fails.
        let short = format!("\0{a}\0\0Ann\0");
        assert!(parse_log(short.as_bytes(), false, 100).is_err());
        let not_hex = "\0zzzz\0\0Ann\0d\0s\0\nm/1.sql\0";
        assert!(parse_log(not_hex.as_bytes(), false, 100).is_err());
    }

    #[test]
    fn batch_parsing() {
        let a = Oid::parse(&oid('a')).unwrap();
        let b = Oid::parse(&oid('b')).unwrap();
        let check = format!("{a} blob 3\n{b} missing\n");
        assert_eq!(
            parse_batch_check(check.as_bytes(), &[a.clone(), b.clone()]).unwrap(),
            [Some(3), None]
        );
        let tree = format!("{a} tree 3\n");
        assert!(parse_batch_check(tree.as_bytes(), std::slice::from_ref(&a)).is_err());
        let batch = format!("{a} blob 3\nabc\n");
        assert_eq!(
            parse_batch(batch.as_bytes(), &[(&a, 3)]).unwrap(),
            [b"abc".to_vec()]
        );
        assert!(
            parse_batch(batch.as_bytes(), &[(&a, 4)]).is_err(),
            "size mismatch"
        );
        let as_tree = format!("{a} tree 3\nabc\n");
        assert!(parse_batch(as_tree.as_bytes(), &[(&a, 3)]).is_err());
    }

    #[test]
    fn ls_tree_records() {
        let a = oid('a');
        let out =
            format!("100644 blob {a}      12\tdb/m/1.sql\0040000 tree {a}       -\tdb/m/sub\0");
        let entries = parse_ls_tree(out.as_bytes(), true).unwrap();
        assert_eq!(entries[0].size, Some(12));
        assert_eq!(entries[1].kind, TreeEntryKind::Tree);
        assert_eq!(entries[1].size, None);
        assert!(parse_ls_tree(b"garbage\0", false).is_err());
    }
}
