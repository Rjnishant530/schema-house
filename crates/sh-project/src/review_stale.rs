//! Migration review: is the base snapshot built from exactly the base
//! commit's migrations? (migration-review plan U3; R8, KTD8)
//!
//! Fingerprints depend on adapter parsing (dbmate fingerprints only the
//! `-- migrate:up` section), so raw blob hashes cannot be compared. Instead
//! the base commit's migrations folder is written into a fresh temporary
//! directory, at the same repository-relative paths, and the adapter reads
//! it there:
//!
//! 1. List the migrations folder at the commit, as deep as the adapter
//!    watches ([`WatchMode`]): direct children, or one recursive listing.
//! 2. Keep regular files only (symlinks and submodules are skipped, and
//!    subfolders for a direct-children adapter). Refuse the whole check if
//!    a path component could not be written faithfully on any supported
//!    system (Windows device names, reserved characters, a trailing dot or
//!    space, a case-insensitive collision), and enforce the entry, file and
//!    total size caps before writing anything.
//! 3. Read the contents with one `cat-file --batch` and create each file
//!    with `create_new`, so a collision that got past the checks (8.3 short
//!    names, Unicode normalisation) fails instead of overwriting.
//! 4. Context files ([`MigrationAdapter::context_files`], such as
//!    `flyway.toml` or `diesel.toml`) may sit in folders above the
//!    migrations folder, found by name. Those folders' regular files are
//!    first written as empty placeholders so the adapter can name the ones
//!    it wants; those get their real content and the rest are removed.
//! 5. Open the temporary root as its own bound (so no upward search leaves
//!    it) and call only `units()` and `context_files()`: never
//!    `dialect_hints` or `schema_dump`, which read `.env`, compose files and
//!    dumps.
//! 6. Compare `(unit id, fingerprint)` with the base `built_from`, and the
//!    context fingerprint when the base snapshot records one.
//!
//! Unit fingerprints are those of the committed `up_sql` (placeholders are
//! rendered only when a build applies the text), so the comparison needs no
//! [`crate::prepare_units`].
//!
//! Any obstacle gives [`Staleness::NotChecked`] with a reason that names
//! repository paths only; the temporary directory is removed on every path.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use sh_model::limits::MAX_UNITS;
use sh_sources::paths::{
    MAX_MIGRATION_FILE_BYTES, MAX_PROJECT_FILE_BYTES, MAX_TOTAL_MIGRATION_BYTES,
};
use sh_sources::{AdapterError, MigrationAdapter, Registry, SourceFolder, WatchMode};

use crate::git_read::{BlobRead, DirRead, GitReadError, GitReader, Oid, TreeEntryKind};
use crate::review_base::{ReviewBase, ReviewPaths, join, repo_relative};

/// Whether the base snapshot matches the base commit's migrations (R8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Staleness {
    Fresh,
    Stale {
        /// Migrations at the commit that the snapshot was not built from.
        missing: usize,
        /// Migrations whose fingerprint differs from the one built.
        differing: usize,
        /// Migrations the snapshot was built from that are no longer at
        /// the commit. They count as differing in the notice.
        extra: usize,
        /// The context fingerprint (tool settings) differs.
        settings_differ: bool,
    },
    /// The check could not run; the review continues with this notice.
    NotChecked {
        reason: String,
    },
}

impl Staleness {
    /// The warning the review keeps on screen and in every export; `None`
    /// when fresh.
    pub fn notice(&self) -> Option<String> {
        match self {
            Staleness::Fresh => None,
            Staleness::Stale {
                missing,
                differing,
                extra,
                settings_differ,
            } => {
                let mut parts = Vec::new();
                if *missing > 0 {
                    let verb = if *missing == 1 { "is" } else { "are" };
                    parts.push(format!(
                        "{} at this commit {verb} not in it",
                        migrations(*missing)
                    ));
                }
                let differing = differing + extra;
                if differing > 0 {
                    let verb = if differing == 1 { "differs" } else { "differ" };
                    parts.push(format!(
                        "{} at this commit {verb} from it",
                        migrations(differing)
                    ));
                }
                if *settings_differ {
                    parts.push("migration settings differ".to_owned());
                }
                Some(format!("Base snapshot is stale: {}", parts.join("; ")))
            }
            Staleness::NotChecked { reason } => {
                Some(format!("Base snapshot freshness not checked: {reason}"))
            }
        }
    }
}

fn migrations(n: usize) -> String {
    if n == 1 {
        "1 migration".to_owned()
    } else {
        format!("{n} migrations")
    }
}

/// Check `base` against the migrations at its commit (KTD8), in a fresh
/// temporary directory under `temp_parent` (the system's by default) that
/// is removed afterwards. `head_adapter_id` is used when the base has no
/// `schemahouse.toml`; adapters come from `registry` only. Blocking.
pub fn check_staleness(
    reader: &GitReader<'_>,
    base: &ReviewBase,
    paths: &ReviewPaths,
    head_adapter_id: &str,
    registry: &Registry,
    temp_parent: Option<&Path>,
) -> Staleness {
    let mut builder = tempfile::Builder::new();
    builder.prefix("schemahouse-review-");
    let dir = match temp_parent {
        Some(parent) => builder.tempdir_in(parent),
        None => builder.tempdir(),
    };
    let dir = match dir {
        Ok(dir) => dir,
        Err(e) => {
            return Staleness::NotChecked {
                reason: format!("could not create a temporary folder: {e}"),
            };
        }
    };
    let result = check_staleness_in(reader, base, paths, head_adapter_id, registry, dir.path());
    if let Err(e) = dir.close() {
        tracing::warn!(error = %e, "could not remove the review's temporary folder");
    }
    result
}

/// [`check_staleness`] in an existing, empty directory `root`, which the
/// caller removes. Exposed for tests of the `create_new` guard.
#[doc(hidden)]
pub fn check_staleness_in(
    reader: &GitReader<'_>,
    base: &ReviewBase,
    paths: &ReviewPaths,
    head_adapter_id: &str,
    registry: &Registry,
    root: &Path,
) -> Staleness {
    let adapter_id = base
        .doc
        .as_ref()
        .map(|d| d.source.adapter.as_str())
        .filter(|id| !id.is_empty())
        .unwrap_or(head_adapter_id);
    let Some(adapter) = registry.get(adapter_id) else {
        return Staleness::NotChecked {
            reason: format!("unknown migration format `{adapter_id}`"),
        };
    };
    let check = Check {
        reader,
        commit: &base.base.commit,
        dir: &paths.migrations_dir,
        adapter,
        root,
    };
    match check.run(base) {
        Ok(result) => result,
        Err(reason) => Staleness::NotChecked {
            reason: check.scrub(&reason),
        },
    }
}

struct Check<'a> {
    reader: &'a GitReader<'a>,
    commit: &'a Oid,
    /// The migrations folder, repository-relative.
    dir: &'a str,
    adapter: &'a dyn MigrationAdapter,
    root: &'a Path,
}

/// A file to write: its repository-relative path and blob.
struct Planned {
    path: String,
    oid: Oid,
}

const NOT_LOCAL: &str = "a migration file is not available locally";

fn git_reason(e: GitReadError) -> String {
    match e {
        GitReadError::NotLocal => NOT_LOCAL.to_owned(),
        GitReadError::TooLarge(_) => total_too_large(),
        e => e.to_string(),
    }
}

fn total_too_large() -> String {
    format!(
        "the migration files together are over the {} MiB limit",
        MAX_TOTAL_MIGRATION_BYTES >> 20
    )
}

impl Check<'_> {
    fn run(&self, base: &ReviewBase) -> Result<Staleness, String> {
        let recursive = self.adapter.watch_mode() == WatchMode::Recursive;
        let listing = self
            .reader
            .list_dir(self.commit, self.dir, recursive)
            .map_err(git_reason)?;
        let entries = match listing {
            DirRead::Entries(entries) => entries,
            DirRead::Absent => Vec::new(),
            DirRead::NotLocal => return Err(NOT_LOCAL.to_owned()),
        };

        let mut names = CaseNames::default();
        let mut files = Vec::new();
        let mut total: u64 = 0;
        for entry in entries {
            if entry.kind != TreeEntryKind::Blob || !is_regular(&entry.mode) {
                continue;
            }
            if !recursive && entry.name.contains('/') {
                continue;
            }
            let path = join(self.dir, &entry.name);
            check_path(&path)?;
            names.insert(&path)?;
            let size = entry.size.unwrap_or(0);
            if size > MAX_MIGRATION_FILE_BYTES {
                return Err(format!(
                    "`{path}` is over the {} MiB limit for one migration file",
                    MAX_MIGRATION_FILE_BYTES >> 20
                ));
            }
            total += size;
            files.push(Planned {
                path,
                oid: entry.oid,
            });
        }
        if total > MAX_TOTAL_MIGRATION_BYTES {
            return Err(total_too_large());
        }
        let placeholders = self.placeholders(&mut names)?;
        if files.len() + placeholders.len() > MAX_UNITS {
            return Err(format!(
                "more than {MAX_UNITS} files in the migrations folder"
            ));
        }

        let oids: Vec<Oid> = files.iter().map(|f| f.oid.clone()).collect();
        let blobs = self
            .reader
            .read_blobs(&oids, MAX_MIGRATION_FILE_BYTES, MAX_TOTAL_MIGRATION_BYTES)
            .map_err(git_reason)?;
        for (file, blob) in files.iter().zip(blobs) {
            self.write_new(
                &file.path,
                &found(blob, &file.path, MAX_MIGRATION_FILE_BYTES)?,
            )?;
        }
        for file in &placeholders {
            self.write_new(&file.path, b"")?;
        }
        fs::create_dir_all(self.local(self.dir))
            .map_err(|e| format!("could not create `{}`: {e}", self.dir))?;

        let outer = SourceFolder::open_with_home(self.root, Some(self.root))
            .map_err(|e| self.adapter_reason(e))?;
        let folder = if self.dir.is_empty() {
            outer
        } else {
            SourceFolder::open_within(&self.local(self.dir), &outer)
                .map_err(|e| self.adapter_reason(e))?
        };
        let context = self
            .adapter
            .context_files(&folder)
            .map_err(|e| self.adapter_reason(e))?;
        self.fill_context(&folder, &context, placeholders)?;

        let units = match self.adapter.units(&folder) {
            Ok(units) => units,
            Err(AdapterError::NoMigrations { .. }) => Vec::new(),
            Err(e) => return Err(self.adapter_reason(e)),
        };
        let settings_differ = match &base.snapshot.provenance.context_fingerprint {
            None => false,
            Some(stored) => {
                let current = sh_sources::context_fingerprint(&folder, &context)
                    .map_err(|e| self.adapter_reason(e))?;
                current.as_deref() != Some(stored.as_str())
            }
        };

        let built: BTreeMap<&str, &str> = base
            .snapshot
            .built_from
            .iter()
            .map(|b| (b.unit_id.as_str(), b.fingerprint.as_str()))
            .collect();
        let current: BTreeMap<&str, &str> = units
            .iter()
            .map(|u| (u.id.as_str(), u.fingerprint.as_str()))
            .collect();
        let mut missing = 0;
        let mut differing = 0;
        for (id, fingerprint) in &current {
            match built.get(id) {
                None => missing += 1,
                Some(b) if b != fingerprint => differing += 1,
                Some(_) => {}
            }
        }
        let extra = built.keys().filter(|id| !current.contains_key(*id)).count();
        Ok(
            if missing == 0 && differing == 0 && extra == 0 && !settings_differ {
                Staleness::Fresh
            } else {
                Staleness::Stale {
                    missing,
                    differing,
                    extra,
                    settings_differ,
                }
            },
        )
    }

    /// The regular files of every folder above the migrations folder (up
    /// to the repository root), to be written empty. Names that cannot be
    /// written faithfully are skipped: they cannot be a context file.
    fn placeholders(&self, names: &mut CaseNames) -> Result<Vec<Planned>, String> {
        let mut out = Vec::new();
        let mut dir = self.dir;
        while !dir.is_empty() {
            dir = dir.rsplit_once('/').map_or("", |(parent, _)| parent);
            let entries = match self
                .reader
                .list_names(self.commit, dir)
                .map_err(git_reason)?
            {
                DirRead::Entries(entries) => entries,
                DirRead::Absent => continue,
                DirRead::NotLocal => return Err(NOT_LOCAL.to_owned()),
            };
            for entry in entries {
                if entry.kind != TreeEntryKind::Blob || !is_regular(&entry.mode) {
                    continue;
                }
                let path = join(dir, &entry.name);
                if check_path(&path).is_ok() && names.insert(&path).is_ok() {
                    out.push(Planned {
                        path,
                        oid: entry.oid,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Give the placeholders the adapter named as context files their real
    /// content, and remove the others.
    fn fill_context(
        &self,
        folder: &SourceFolder,
        context: &[PathBuf],
        placeholders: Vec<Planned>,
    ) -> Result<(), String> {
        let wanted: BTreeSet<String> = context
            .iter()
            .filter_map(|p| repo_relative(folder.bound(), p))
            .collect();
        let (needed, unneeded): (Vec<Planned>, Vec<Planned>) = placeholders
            .into_iter()
            .partition(|p| wanted.contains(&p.path));
        for file in unneeded {
            fs::remove_file(self.local(&file.path))
                .map_err(|e| format!("could not remove `{}`: {e}", file.path))?;
        }
        let oids: Vec<Oid> = needed.iter().map(|f| f.oid.clone()).collect();
        let total = MAX_PROJECT_FILE_BYTES * needed.len() as u64;
        let blobs = self
            .reader
            .read_blobs(&oids, MAX_PROJECT_FILE_BYTES, total)
            .map_err(git_reason)?;
        for (file, blob) in needed.iter().zip(blobs) {
            let bytes = found(blob, &file.path, MAX_PROJECT_FILE_BYTES)?;
            fs::write(self.local(&file.path), bytes)
                .map_err(|e| format!("could not write `{}`: {e}", file.path))?;
        }
        Ok(())
    }

    /// `root` joined with a repository-relative path.
    fn local(&self, path: &str) -> PathBuf {
        path.split('/')
            .filter(|p| !p.is_empty())
            .fold(self.root.to_path_buf(), |p, part| p.join(part))
    }

    fn write_new(&self, path: &str, bytes: &[u8]) -> Result<(), String> {
        let local = self.local(path);
        let write = || -> std::io::Result<()> {
            if let Some(parent) = local.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&local)?
                .write_all(bytes)
        };
        write().map_err(|e| format!("could not write `{path}`: {e}"))
    }

    fn adapter_reason(&self, e: AdapterError) -> String {
        format!(
            "the {} format could not read the migrations at this commit: {e}",
            self.adapter.display_name()
        )
    }

    /// Remove the temporary root from a message, so reasons name only
    /// repository paths (exports hold no local paths).
    fn scrub(&self, reason: &str) -> String {
        let mut roots = vec![self.root.to_path_buf()];
        if let Ok(canonical) = fs::canonicalize(self.root) {
            roots.push(canonical);
        }
        let mut out = reason.to_owned();
        for root in roots {
            let shown = root.display().to_string();
            for sep in [std::path::MAIN_SEPARATOR_STR, "/"] {
                out = out.replace(&format!("{shown}{sep}"), "");
            }
            out = out.replace(&shown, ".");
        }
        out
    }
}

fn found(blob: BlobRead, path: &str, cap: u64) -> Result<Vec<u8>, String> {
    match blob {
        BlobRead::Found(bytes) => Ok(bytes),
        BlobRead::NotLocal | BlobRead::Absent => Err(NOT_LOCAL.to_owned()),
        BlobRead::TooLarge(_) => Err(format!("`{path}` is over the {} MiB limit", cap >> 20)),
    }
}

/// Plain and executable files; never symlinks (`120000`) or submodules.
fn is_regular(mode: &str) -> bool {
    mode == "100644" || mode == "100755"
}

/// Refuse a path with a component that could not be written faithfully
/// (KTD8 step 3).
fn check_path(path: &str) -> Result<(), String> {
    for part in path.split('/') {
        if let Some(why) = bad_component(part) {
            return Err(format!("the file name `{}` {why}", printable(path)));
        }
    }
    Ok(())
}

fn bad_component(part: &str) -> Option<&'static str> {
    if part.is_empty() || part == "." || part == ".." {
        return Some("has an empty, `.` or `..` component");
    }
    if part
        .chars()
        .any(|c| c.is_control() || "\\:<>\"|?*".contains(c))
    {
        return Some("contains a character Windows cannot store");
    }
    if part.ends_with('.') || part.ends_with(' ') {
        return Some("ends with a dot or a space");
    }
    let stem = part
        .split('.')
        .next()
        .unwrap_or(part)
        .trim_end_matches(' ')
        .to_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(p).is_some_and(|n| {
            n.len() == 1 && n.chars().all(|c| c.is_ascii_digit())
                || matches!(n, "\u{b9}" | "\u{b2}" | "\u{b3}")
        })
    });
    device.then_some("is a Windows device name")
}

/// Control characters shown as `\u{..}` so a reason never carries them.
fn printable(path: &str) -> String {
    path.chars()
        .map(|c| {
            if c.is_control() {
                format!("\\u{{{:x}}}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// Every written path and its folders, case-insensitively, so two names
/// differing only in case are refused.
#[derive(Default)]
struct CaseNames(BTreeMap<String, String>);

impl CaseNames {
    fn insert(&mut self, path: &str) -> Result<(), String> {
        let mut prefix = String::new();
        for part in path.split('/') {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            let key = prefix.to_lowercase();
            match self.0.get(&key) {
                Some(seen) if *seen != prefix => {
                    return Err(format!(
                        "the file names `{}` and `{}` differ only in case",
                        printable(seen),
                        printable(&prefix)
                    ));
                }
                Some(_) => {}
                None => {
                    self.0.insert(key, prefix.clone());
                }
            }
        }
        Ok(())
    }
}
