//! Opened folders are untrusted input (KTD17, R10).
//!
//! [`SourceFolder`] is the only way adapters touch the file system:
//!
//! - every path is canonicalized;
//! - a migration file must resolve inside the opened folder, so a symlink or
//!   junction pointing elsewhere is refused (its target is never read and
//!   never named in an error);
//! - paths an adapter derives outside the folder (a parent-folder sidecar, a
//!   schema dump next to the migrations) must stay inside the *bound*: the
//!   repo's `.git` root, or the opened folder itself when there is no repo;
//! - upward searches (`.env`, compose files) stop at the bound and never go
//!   above `$HOME`;
//! - file reads are size-capped before anything is read.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::adapter::SidecarLocation;
use crate::error::AdapterError;

/// Largest single migration file SchemaHouse reads (KTD17).
pub const MAX_MIGRATION_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Largest total size of all migration files in one folder.
pub const MAX_TOTAL_MIGRATION_BYTES: u64 = 512 * 1024 * 1024;

/// Largest project file read for hints (`.env`, compose files, ...).
pub const MAX_PROJECT_FILE_BYTES: u64 = 1024 * 1024;

/// Most entries listed from one directory.
pub const MAX_DIR_ENTRIES: usize = 200_000;

/// Most migration units one folder may yield (shared with the snapshot cap).
pub const MAX_UNITS: usize = sh_model::limits::MAX_UNITS;

/// A folder SchemaHouse reads migrations from, with its KTD17 bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFolder {
    dir: PathBuf,
    bound: PathBuf,
    repo_root: Option<PathBuf>,
    home: Option<PathBuf>,
}

/// What a directory entry is, without following links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    /// A symlink (or, on Windows, a junction or other name-surrogate
    /// reparse point). Resolve it with [`SourceFolder::resolve_inside`].
    Symlink,
    Other,
}

/// One direct child of a [`SourceFolder`] (or of one of its subfolders,
/// see [`SourceFolder::child_entries`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    /// The file name (lossy for non-UTF-8 names).
    pub name: String,
    /// `folder.dir().join(name)` (or the listed child's path joined with
    /// the name); not resolved.
    pub path: PathBuf,
    pub kind: EntryKind,
}

impl SourceFolder {
    /// Opens a folder the developer chose. The bound is the enclosing `.git`
    /// root (searched upward, never above `$HOME`), else the folder itself.
    pub fn open(path: &Path) -> Result<Self, AdapterError> {
        Self::open_with_home(path, home_dir().as_deref())
    }

    /// [`SourceFolder::open`] with an explicit home directory (tests, or
    /// callers that already resolved it). `None` means no home ceiling.
    pub fn open_with_home(path: &Path, home: Option<&Path>) -> Result<Self, AdapterError> {
        let dir = canonical_dir(path)?;
        let home = home.and_then(|h| fs::canonicalize(h).ok());
        let repo_root = find_repo_root(&dir, home.as_deref());
        let bound = repo_root.clone().unwrap_or_else(|| dir.clone());
        Ok(SourceFolder {
            dir,
            bound,
            repo_root,
            home,
        })
    }

    /// Opens a folder found below `outer` (a candidate from the registry's
    /// scan). It keeps `outer`'s bound, so without a repo it may still reach
    /// up to the folder the developer opened. Fails if `path` resolves
    /// outside that bound.
    pub fn open_within(path: &Path, outer: &SourceFolder) -> Result<Self, AdapterError> {
        let dir = canonical_dir(path)?;
        if !dir.starts_with(&outer.bound) {
            return Err(AdapterError::OutsideFolder {
                path: path.to_path_buf(),
                bound: outer.bound.clone(),
            });
        }
        Ok(SourceFolder {
            dir,
            bound: outer.bound.clone(),
            repo_root: outer.repo_root.clone(),
            home: outer.home.clone(),
        })
    }

    /// The canonical folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The outermost location derived paths may reach: the repo root, or the
    /// opened folder when there is no repo.
    pub fn bound(&self) -> &Path {
        &self.bound
    }

    /// The enclosing `.git` root, if any (within the `$HOME` ceiling).
    pub fn repo_root(&self) -> Option<&Path> {
        self.repo_root.as_deref()
    }

    /// The canonical home directory used as the upward-search ceiling.
    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    /// Direct children, sorted by name. Links are reported as
    /// [`EntryKind::Symlink`], not followed.
    pub fn entries(&self) -> Result<Vec<FolderEntry>, AdapterError> {
        list_dir(&self.dir)
    }

    /// The entries of one folder inside this folder (a per-migration
    /// subfolder, KTD4), sorted by name. `child` is the path as seen inside
    /// the folder (usually a [`FolderEntry::path`]); it must resolve inside
    /// this folder, so a link or junction leaving it is refused with
    /// [`AdapterError::OutsideFolder`] naming `child`. Entry paths are
    /// the child's path joined with the name, not resolved; links inside are reported as
    /// [`EntryKind::Symlink`], not followed. Read a listed file with
    /// [`SourceFolder::read_migration_file`], which applies the same rules.
    pub fn child_entries(&self, child: &Path) -> Result<Vec<FolderEntry>, AdapterError> {
        let real = self.resolve_inside(child)?;
        if !real.is_dir() {
            return Err(AdapterError::NotAFolder {
                path: child.to_path_buf(),
            });
        }
        let mut entries = list_dir(&real)?;
        for entry in &mut entries {
            if let Some(name) = entry.path.file_name() {
                entry.path = child.join(name);
            }
        }
        Ok(entries)
    }

    /// Canonicalizes `path` and requires it to be inside this folder.
    /// Errors name `path`, never the resolved target.
    pub fn resolve_inside(&self, path: &Path) -> Result<PathBuf, AdapterError> {
        resolve_under(path, &self.dir)
    }

    /// Whether `entry` is a link to a directory, which migration listings skip.
    /// A link that leaves this folder is refused.
    pub(crate) fn is_dir_link(&self, entry: &FolderEntry) -> Result<bool, AdapterError> {
        Ok(entry.kind == EntryKind::Symlink && self.resolve_inside(&entry.path)?.is_dir())
    }

    /// Canonicalizes `path` and requires it to be inside the bound (repo).
    pub fn resolve_in_repo(&self, path: &Path) -> Result<PathBuf, AdapterError> {
        resolve_under(path, &self.bound)
    }

    /// Reads a migration file: it must resolve inside this folder, be a
    /// regular file, be at most [`MAX_MIGRATION_FILE_BYTES`] and be UTF-8.
    /// The text is returned exactly as on disk.
    pub fn read_migration_file(&self, path: &Path) -> Result<String, AdapterError> {
        let real = self.resolve_inside(path)?;
        read_regular_file(&real, path, MAX_MIGRATION_FILE_BYTES)
    }

    /// Reads a project file anywhere inside the bound (a schema dump, a
    /// `.env` found by [`SourceFolder::find_upward`]), capped at `cap` bytes.
    pub fn read_repo_file(&self, path: &Path, cap: u64) -> Result<String, AdapterError> {
        let real = self.resolve_in_repo(path)?;
        read_regular_file(&real, path, cap)
    }

    /// The folder for `schemahouse.toml` and the snapshot. `Parent` must stay
    /// inside the bound (KTD6, KTD17).
    pub fn sidecar_dir(&self, location: SidecarLocation) -> Result<PathBuf, AdapterError> {
        match location {
            SidecarLocation::Folder => Ok(self.dir.clone()),
            SidecarLocation::Parent => match self.dir.parent() {
                Some(parent) if parent.starts_with(&self.bound) => Ok(parent.to_path_buf()),
                _ => Err(AdapterError::OutsideFolder {
                    path: self.dir.join(".."),
                    bound: self.bound.clone(),
                }),
            },
        }
    }

    /// This folder and its ancestors, nearest first, up to and including the
    /// bound, and never above `$HOME` when the folder is inside it.
    pub fn upward_dirs(&self) -> Vec<PathBuf> {
        let home = self
            .home
            .as_deref()
            .filter(|home| self.dir.starts_with(home));
        let mut out = Vec::new();
        for dir in self.dir.ancestors() {
            if !dir.starts_with(&self.bound) {
                break;
            }
            if let Some(home) = home
                && !dir.starts_with(home)
            {
                break;
            }
            out.push(dir.to_path_buf());
            if dir == self.bound {
                break;
            }
        }
        out
    }

    /// Regular files whose name satisfies `matches`, searched in
    /// [`SourceFolder::upward_dirs`] (nearest folder first, names sorted
    /// within a folder). A symlink is included only when it resolves to a
    /// regular file inside the bound; unreadable folders are skipped.
    pub fn find_upward(&self, matches: impl Fn(&str) -> bool) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for dir in self.upward_dirs() {
            let Ok(entries) = list_dir(&dir) else {
                tracing::debug!(dir = %dir.display(), "skipping unreadable folder in upward search");
                continue;
            };
            for entry in entries {
                if !matches(&entry.name) {
                    continue;
                }
                let ok = match entry.kind {
                    EntryKind::File => true,
                    EntryKind::Symlink => resolve_under(&entry.path, &self.bound)
                        .map(|real| real.is_file())
                        .unwrap_or(false),
                    EntryKind::Dir | EntryKind::Other => false,
                };
                if ok {
                    found.push(entry.path);
                }
            }
        }
        found
    }
}

/// The nearest ancestor of `dir` (itself included) containing a `.git` entry
/// (folder, or file for worktrees and submodules). The search checks `home`
/// itself but never goes above it when `dir` is inside `home`.
pub fn find_repo_root(dir: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let home = home.filter(|home| dir.starts_with(home));
    for candidate in dir.ancestors() {
        if fs::symlink_metadata(candidate.join(".git")).is_ok() {
            return Some(candidate.to_path_buf());
        }
        if Some(candidate) == home {
            break;
        }
    }
    None
}

/// Adds one migration file's SQL to the folder's running total, refusing a
/// folder whose migrations together exceed [`MAX_TOTAL_MIGRATION_BYTES`].
pub(crate) fn add_migration_bytes(total: &mut u64, sql: &str) -> Result<(), AdapterError> {
    *total += sql.len() as u64;
    if *total > MAX_TOTAL_MIGRATION_BYTES {
        return Err(AdapterError::TooMany {
            what: "bytes of migration SQL",
            limit: MAX_TOTAL_MIGRATION_BYTES,
        });
    }
    Ok(())
}

/// The current user's canonical home directory, if known.
pub fn home_dir() -> Option<PathBuf> {
    std::env::home_dir().and_then(|home| fs::canonicalize(home).ok())
}

fn canonical_dir(path: &Path) -> Result<PathBuf, AdapterError> {
    let dir = fs::canonicalize(path).map_err(|e| AdapterError::io(path, e))?;
    if !dir.is_dir() {
        return Err(AdapterError::NotAFolder {
            path: path.to_path_buf(),
        });
    }
    Ok(dir)
}

fn resolve_under(path: &Path, bound: &Path) -> Result<PathBuf, AdapterError> {
    let lexical = without_dot_dot(path);
    let real = fs::canonicalize(&lexical).map_err(|e| AdapterError::io(path, e))?;
    if real.starts_with(bound) {
        Ok(real)
    } else {
        Err(AdapterError::OutsideFolder {
            path: path.to_path_buf(),
            bound: bound.to_path_buf(),
        })
    }
}

/// Removes `.` and `..` components lexically. Canonical Windows paths are
/// verbatim (`\\?\C:\...`), where the OS would treat `..` literally; the
/// result is still canonicalized and bound-checked afterwards, so this can
/// never widen what is reachable.
pub(crate) fn without_dot_dot(path: &Path) -> PathBuf {
    use std::path::Component;
    if !path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return path.to_path_buf();
    }
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(c);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn read_regular_file(real: &Path, report_as: &Path, cap: u64) -> Result<String, AdapterError> {
    let meta = fs::metadata(real).map_err(|e| AdapterError::io(report_as, e))?;
    if !meta.is_file() {
        return Err(AdapterError::Malformed {
            path: report_as.to_path_buf(),
            reason: "not a regular file".into(),
        });
    }
    read_capped(real, report_as, cap)
}

fn read_capped(real: &Path, report_as: &Path, cap: u64) -> Result<String, AdapterError> {
    let too_large = |actual| AdapterError::FileTooLarge {
        path: report_as.to_path_buf(),
        limit: cap,
        actual,
    };
    let file = fs::File::open(real).map_err(|e| AdapterError::io(report_as, e))?;
    let len = file
        .metadata()
        .map_err(|e| AdapterError::io(report_as, e))?
        .len();
    if len > cap {
        return Err(too_large(len));
    }
    let mut buf = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(cap + 1)
        .read_to_end(&mut buf)
        .map_err(|e| AdapterError::io(report_as, e))?;
    if buf.len() as u64 > cap {
        return Err(too_large(buf.len() as u64));
    }
    String::from_utf8(buf).map_err(|_| AdapterError::NotUtf8 {
        path: report_as.to_path_buf(),
    })
}

fn list_dir(dir: &Path) -> Result<Vec<FolderEntry>, AdapterError> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| AdapterError::io(dir, e))? {
        let entry = entry.map_err(|e| AdapterError::io(dir, e))?;
        if out.len() >= MAX_DIR_ENTRIES {
            return Err(AdapterError::TooMany {
                what: "entries in one folder",
                limit: MAX_DIR_ENTRIES as u64,
            });
        }
        let path = entry.path();
        let kind = match entry.file_type() {
            Ok(t) if t.is_symlink() => EntryKind::Symlink,
            Ok(t) if t.is_file() => EntryKind::File,
            Ok(t) if t.is_dir() => EntryKind::Dir,
            Ok(_) => EntryKind::Other,
            Err(e) => return Err(AdapterError::io(&path, e)),
        };
        out.push(FolderEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path,
            kind,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}
