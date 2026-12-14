//! Migration review: the base side (migration-review plan U2; KTD5, KTD7,
//! KTD9).
//!
//! [`load_base`] resolves the developer's base choice to one commit, reads
//! that commit's `schemahouse.snapshot.json` and `schemahouse.toml` through
//! the hardened [`GitReader`] (never a checkout, a fetch or a write),
//! validates them with the same loaders and format-version policy as files
//! opened from disk, and gathers what the review header and the comparison
//! need: header facts for both sides, trust notices (R11) and explicit
//! renames from the head's built migrations (KTD9). Every failure is a
//! precise [`BaseError`]; nothing partial is returned (R6).
//!
//! The result is plain data with no app types, so a headless caller can use
//! the same function. Blocking: run it off the UI thread.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use sh_model::{
    DIAGRAM_FILE_NAME, DiagramDoc, Dialect, Lenient, Provenance, QualifiedName, SNAPSHOT_FILE_NAME,
    Snapshot, limits,
};
use sh_sources::MigrationUnit;

use crate::git_read::{BlobRead, DirRead, FullRefName, GitReadError, GitReader, MergeBase, Oid};
use crate::project::Project;
use crate::update::explicit_renames_in;

/// Where the open project's files are in the repository: `/`-separated,
/// relative to the repository root, without a trailing `/` (empty: the
/// root itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewPaths {
    /// The folder holding `schemahouse.toml` and the snapshot.
    pub sidecar_dir: String,
    /// The migrations folder the project was opened on.
    pub migrations_dir: String,
}

impl ReviewPaths {
    /// The paths of `project`, relative to its repository root. `None` when
    /// the project is not inside a repository, or a path is not UTF-8.
    pub fn of(project: &Project) -> Option<ReviewPaths> {
        let root = project.folder().repo_root()?;
        Some(ReviewPaths {
            sidecar_dir: repo_relative(root, project.files().dir())?,
            migrations_dir: repo_relative(root, project.folder().dir())?,
        })
    }

    /// `schemahouse.snapshot.json`, repository-relative.
    pub fn snapshot_path(&self) -> String {
        join(&self.sidecar_dir, SNAPSHOT_FILE_NAME)
    }

    /// `schemahouse.toml`, repository-relative.
    pub fn diagram_path(&self) -> String {
        join(&self.sidecar_dir, DIAGRAM_FILE_NAME)
    }
}

pub(crate) fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// The repository-relative, `/`-separated form of `path` under `root`;
/// `None` when it is outside `root` or not UTF-8.
pub(crate) fn repo_relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts = rel
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect::<Option<Vec<&str>>>()?;
    Some(parts.join("/"))
}

/// Which commit of a ref the review compares with (R2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BaseMode {
    /// Where HEAD left the ref: `merge-base` of the two (KTD5).
    MergeBase,
    /// The ref's own commit.
    Tip,
}

/// The developer's base choice (R2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseChoice {
    /// The merge-base of HEAD and the default branch (KTD5).
    Default,
    /// A ref picked from [`GitReader::refs`].
    Ref {
        full_name: FullRefName,
        mode: BaseMode,
    },
    /// A ref or commit id the developer typed (checked by KTD4's allowlist
    /// before any git call).
    Typed { input: String, mode: BaseMode },
}

/// The base side of the review header (R3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseFacts {
    /// The pinned base commit.
    pub commit: Oid,
    /// The ref as the developer knows it: the short ref name, or the typed
    /// text.
    pub label: String,
    pub mode: BaseMode,
    /// `merge-base --all` found several; the lowest id was taken (KTD5).
    pub multiple_merge_bases: bool,
    /// The base is HEAD itself.
    pub is_head: bool,
}

impl BaseFacts {
    /// The fixed 12-character id (KTD6).
    pub fn short_id(&self) -> &str {
        self.commit.short()
    }

    /// `origin/main (merge-base a1b2c3d4e5f6)` or `v1.2 (tip a1b2c3d4e5f6)`.
    pub fn describe(&self) -> String {
        let mode = match self.mode {
            BaseMode::MergeBase => "merge-base",
            BaseMode::Tip => "tip",
        };
        format!("{} ({mode} {})", self.label, self.short_id())
    }
}

/// The head side of the review header: the working copy of a branch or of
/// a detached commit (R3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadFacts {
    pub branch: Option<String>,
    pub commit: Option<Oid>,
}

impl HeadFacts {
    /// `working copy of feature/audit`, or of the 12-character id when
    /// detached.
    pub fn label(&self) -> String {
        match (&self.branch, &self.commit) {
            (Some(branch), _) => format!("working copy of {branch}"),
            (None, Some(commit)) => format!("working copy of {}", commit.short()),
            (None, None) => "working copy".to_owned(),
        }
    }
}

/// The open project's side of the comparison.
#[derive(Debug, Clone, Copy)]
pub struct HeadSide<'a> {
    /// The head snapshot (the last built schema, R10).
    pub snapshot: &'a Snapshot,
    /// The migration units on disk, from the project's adapter.
    pub units: &'a [MigrationUnit],
}

/// What a provenance comparison found different, as `(base, head)` pairs
/// (R11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceDiff {
    pub executed: Option<(bool, bool)>,
    pub dialect: Option<(Dialect, Dialect)>,
    pub introspector_version: Option<(String, String)>,
}

impl ProvenanceDiff {
    /// `None` when `executed`, the dialect and the introspector version all
    /// agree.
    pub fn between(base: &Provenance, head: &Provenance) -> Option<ProvenanceDiff> {
        let diff = ProvenanceDiff {
            executed: (base.executed != head.executed).then_some((base.executed, head.executed)),
            dialect: (base.dialect != head.dialect).then_some((base.dialect, head.dialect)),
            introspector_version: (base.introspector_version != head.introspector_version).then(
                || {
                    (
                        base.introspector_version.clone(),
                        head.introspector_version.clone(),
                    )
                },
            ),
        };
        (diff.executed.is_some() || diff.dialect.is_some() || diff.introspector_version.is_some())
            .then_some(diff)
    }
}

/// A warning the review keeps on screen and in every export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseNotice {
    /// The two snapshots were produced differently (R11).
    ProvenanceDiffers(ProvenanceDiff),
    /// A base file holds keys this build does not know (the format-version
    /// policy): it was read for display, and `message` names the first.
    ReadOnly { file: String, message: String },
}

impl fmt::Display for BaseNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BaseNotice::ProvenanceDiffers(d) => {
                let built = |executed: bool| if executed { "executed" } else { "parse-only" };
                let mut parts = Vec::new();
                if let Some((base, head)) = d.executed {
                    parts.push(format!("{} versus {}", built(base), built(head)));
                }
                if let Some((base, head)) = d.dialect {
                    parts.push(format!("dialect {base} versus {head}"));
                }
                if let Some((base, head)) = &d.introspector_version {
                    parts.push(format!("introspector {base} versus {head}"));
                }
                write!(
                    f,
                    "The two sides were produced differently ({}); some reported changes \
                     may come from that",
                    parts.join("; ")
                )
            }
            BaseNotice::ReadOnly { message, .. } => write!(f, "Base {message}"),
        }
    }
}

/// A loaded, validated base.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewBase {
    pub base: BaseFacts,
    pub head: HeadFacts,
    /// The base snapshot.
    pub snapshot: Snapshot,
    /// The base layout; `None` when the base has no `schemahouse.toml`
    /// (ghosts are then placed by neighbours, R14).
    pub doc: Option<DiagramDoc>,
    pub notices: Vec<BaseNotice>,
    /// Explicit renames, `(from, to)` in apply order (KTD9).
    pub renames: Vec<(QualifiedName, QualifiedName)>,
}

/// Why there is no base to compare with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseError {
    /// A git failure: unavailable, an invalid or ambiguous ref, not found,
    /// a timeout, ...
    Git(GitReadError),
    /// No default branch exists; the developer must pick a base (R2).
    NoDefaultBranch,
    /// HEAD has no commit yet, so there is no merge-base.
    NoHeadCommit,
    /// The merge-base is beyond a shallow clone's history (R9).
    HistoryTooShallow,
    /// The two histories share no commit.
    NoCommonAncestor,
    /// The base commit has no snapshot at the project's path (R7).
    NoSnapshot { commit: Oid },
    /// The project folder does not exist at the base commit.
    FolderAbsent { commit: Oid, folder: String },
    /// A base file failed validation (R6).
    Invalid { file: String, reason: String },
    /// A needed object is not in the local repository; nothing was fetched
    /// (R9).
    NotLocal { what: String },
    /// A base file is over its size cap; it was not read.
    TooLarge { file: String, size: u64 },
}

impl fmt::Display for BaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BaseError::Git(e) => e.fmt(f),
            BaseError::NoDefaultBranch => f.write_str("No default branch found; choose a base"),
            BaseError::NoHeadCommit => {
                f.write_str("the current branch has no commit yet; nothing to compare with")
            }
            BaseError::HistoryTooShallow => {
                f.write_str("history too shallow; deepen it with your git tool")
            }
            BaseError::NoCommonAncestor => {
                f.write_str("no common ancestor; compare with the tip instead")
            }
            BaseError::NoSnapshot { commit } => write!(
                f,
                "commit {} has no SchemaHouse snapshot ({SNAPSHOT_FILE_NAME}) at the \
                 project's path",
                commit.short()
            ),
            BaseError::FolderAbsent { commit, folder } => write!(
                f,
                "the project folder {folder} does not exist at commit {}",
                commit.short()
            ),
            BaseError::Invalid { file, reason } => write!(f, "base {file}: {reason}"),
            BaseError::NotLocal { what } => write!(
                f,
                "the base {what} is not available locally; fetch it with your git tool"
            ),
            BaseError::TooLarge { file, size } => {
                write!(f, "the base {file} is {size} bytes, over the size limit")
            }
        }
    }
}

impl std::error::Error for BaseError {}

impl From<GitReadError> for BaseError {
    fn from(e: GitReadError) -> Self {
        match e {
            GitReadError::NotLocal => BaseError::NotLocal {
                what: "commit history".to_owned(),
            },
            e => BaseError::Git(e),
        }
    }
}

/// Resolve `choice` to one commit (KTD4, KTD5) and read the head facts.
pub fn resolve_base(
    reader: &GitReader<'_>,
    choice: &BaseChoice,
) -> Result<(BaseFacts, HeadFacts), BaseError> {
    let head_info = reader.head()?;
    let head = HeadFacts {
        branch: head_info.branch,
        commit: head_info.commit,
    };
    let (label, tip, mode) = match choice {
        BaseChoice::Default => {
            let name = reader.default_branch()?.ok_or(BaseError::NoDefaultBranch)?;
            let tip = reader.resolve_ref(&name)?;
            (name.short().to_owned(), tip, BaseMode::MergeBase)
        }
        BaseChoice::Ref { full_name, mode } => (
            full_name.short().to_owned(),
            reader.resolve_ref(full_name)?,
            *mode,
        ),
        BaseChoice::Typed { input, mode } => (input.clone(), reader.resolve_commit(input)?, *mode),
    };
    let mut multiple_merge_bases = false;
    let commit = match mode {
        BaseMode::Tip => tip,
        BaseMode::MergeBase => {
            let head_commit = head.commit.as_ref().ok_or(BaseError::NoHeadCommit)?;
            match reader.merge_base(head_commit, &tip)? {
                MergeBase::One(oid) => oid,
                MergeBase::Several(oid) => {
                    multiple_merge_bases = true;
                    oid
                }
                MergeBase::Shallow => return Err(BaseError::HistoryTooShallow),
                MergeBase::Unrelated => return Err(BaseError::NoCommonAncestor),
            }
        }
    };
    let base = BaseFacts {
        is_head: head.commit.as_ref() == Some(&commit),
        commit,
        label,
        mode,
        multiple_merge_bases,
    };
    Ok((base, head))
}

/// Resolve the base, read and validate its files at `paths` (KTD7), and
/// gather the notices and explicit renames for comparing it with `head`.
pub fn load_base(
    reader: &GitReader<'_>,
    choice: &BaseChoice,
    paths: &ReviewPaths,
    head: &HeadSide<'_>,
) -> Result<ReviewBase, BaseError> {
    let (base, head_facts) = resolve_base(reader, choice)?;
    let mut notices = Vec::new();

    let snapshot = match read_file(
        reader,
        &base.commit,
        &paths.snapshot_path(),
        SNAPSHOT_FILE_NAME,
        limits::MAX_SNAPSHOT_FILE_BYTES,
        Snapshot::from_json_str_lenient,
        &mut notices,
    )? {
        Some(snapshot) => snapshot,
        None => return Err(missing_snapshot(reader, &base.commit, paths)?),
    };
    let doc = read_file(
        reader,
        &base.commit,
        &paths.diagram_path(),
        DIAGRAM_FILE_NAME,
        limits::MAX_DIAGRAM_FILE_BYTES,
        DiagramDoc::from_toml_str_lenient,
        &mut notices,
    )?;

    if let Some(diff) = ProvenanceDiff::between(&snapshot.provenance, &head.snapshot.provenance) {
        notices.insert(0, BaseNotice::ProvenanceDiffers(diff));
    }
    let renames = head_renames(&snapshot, head);
    Ok(ReviewBase {
        base,
        head: head_facts,
        snapshot,
        doc,
        notices,
        renames,
    })
}

/// KTD9: the head units built into the head snapshot and absent from the
/// base snapshot, scanned for rename statements with the head dialect.
pub fn head_renames(base: &Snapshot, head: &HeadSide<'_>) -> Vec<(QualifiedName, QualifiedName)> {
    let built: BTreeSet<(&str, &str)> = head
        .snapshot
        .built_from
        .iter()
        .map(|b| (b.unit_id.as_str(), b.fingerprint.as_str()))
        .collect();
    let units: Vec<MigrationUnit> = head
        .units
        .iter()
        .filter(|u| built.contains(&(u.id.as_str(), u.fingerprint.as_str())))
        .cloned()
        .collect();
    explicit_renames_in(base, &units, head.snapshot.provenance.dialect)
}

/// R7 or the distinct "folder absent" outcome, for a commit without a
/// snapshot.
fn missing_snapshot(
    reader: &GitReader<'_>,
    commit: &Oid,
    paths: &ReviewPaths,
) -> Result<BaseError, BaseError> {
    let folder = &paths.migrations_dir;
    if !folder.is_empty() && reader.list_names(commit, folder)? == DirRead::Absent {
        return Ok(BaseError::FolderAbsent {
            commit: commit.clone(),
            folder: folder.clone(),
        });
    }
    Ok(BaseError::NoSnapshot {
        commit: commit.clone(),
    })
}

const LFS_POINTER: &str = "version https://git-lfs.github.com/spec/";

/// Read one SchemaHouse file at `commit` and validate it like a file opened
/// from disk. `Ok(None)` when the commit has no such file.
fn read_file<T>(
    reader: &GitReader<'_>,
    commit: &Oid,
    repo_path: &str,
    file: &str,
    cap: u64,
    parse: impl Fn(&str) -> sh_model::Result<Lenient<T>>,
    notices: &mut Vec<BaseNotice>,
) -> Result<Option<T>, BaseError> {
    let bytes = match reader.blob_at(commit, repo_path, cap)? {
        BlobRead::Found(bytes) => bytes,
        BlobRead::Absent => return Ok(None),
        BlobRead::NotLocal => {
            return Err(BaseError::NotLocal {
                what: file.to_owned(),
            });
        }
        BlobRead::TooLarge(size) => {
            return Err(BaseError::TooLarge {
                file: file.to_owned(),
                size,
            });
        }
    };
    let invalid = |reason: String| BaseError::Invalid {
        file: file.to_owned(),
        reason,
    };
    if bytes.starts_with(LFS_POINTER.as_bytes()) {
        return Err(invalid(
            "stored in Git LFS; not readable without a checkout".to_owned(),
        ));
    }
    let text =
        String::from_utf8(bytes).map_err(|_| invalid(sh_model::Error::NotUtf8.to_string()))?;
    let read = parse(&text).map_err(|e| invalid(e.to_string()))?;
    if !read.is_clean() {
        notices.push(BaseNotice::ReadOnly {
            file: file.to_owned(),
            message: format!(
                "{file}: {}",
                sh_model::Error::UnknownKeys {
                    paths: read.unknown_keys
                }
            ),
        });
    }
    Ok(Some(read.value))
}
