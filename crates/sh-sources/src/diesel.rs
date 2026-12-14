//! The Diesel adapter (U10; R1, R7, R8, R12, R13, R14).
//!
//! Reads a Diesel migrations folder the way `diesel migration run` (and
//! `diesel_migrations`' `run_pending_migrations`) runs it on a fresh
//! database. Behavior was checked on 2026-12-09 against diesel_cli 2.4.1
//! (PostgreSQL 17) and diesel's `migrations_internals/src/lib.rs`,
//! `diesel_migrations/src/{file_based_migrations,migration_harness}.rs` and
//! `diesel_cli/src/database.rs` (MIT OR Apache-2.0):
//!
//! - **Folder:** the one `diesel.toml`'s `[migrations_directory] dir` names
//!   (relative to `diesel.toml`), or a folder of `<version>_<name>/up.sql`
//!   subfolders; the layout table decides ([`crate::layouts`]). A `dir`
//!   that resolves outside the repository refuses the folder, naming the
//!   key and never the value: SchemaHouse reads nothing outside the bound.
//! - **Units:** one per non-hidden subfolder. Root files and dot entries
//!   are ignored, and so is a subfolder with no entries at all, as Diesel
//!   ignores them. A subfolder with entries but no `up.sql` is malformed,
//!   as Diesel refuses it. `id` is the folder name, `source_path` its
//!   `up.sql` (KTD4); `down.sql` is never read. An empty `up.sql` is
//!   malformed (Diesel fails with "Attempted to run an empty migration").
//! - **Order:** Diesel's version, the folder name before the first `_` with
//!   every `-` removed, compared as a string (`06_y` before `1_x`;
//!   `20240101000000_a` before `2024-01-02-000000_b`). It is the unit's
//!   `order_key`. Two folders with one version are malformed: Diesel runs
//!   only one of them, so refusing is the only way to a deterministic schema.
//! - **Transactions:** `metadata.toml` beside `up.sql` as Diesel reads it.
//!   Without the file, or when it cannot be read as TOML with a boolean
//!   `run_in_transaction`, the unit is transactional (Diesel's default). A
//!   file that parses without the key is *not* transactional: Diesel's
//!   field default is `false` (confirmed with diesel_cli 2.4.1).
//! - **Dialect hints:** `DATABASE_URL` in `.env*` and compose files, read as
//!   Diesel picks its backend ([`classify_diesel_scheme`]; only the scheme
//!   is kept), and compose database images.
//! - **Context files** (KTD6, KTD14): the nearest `diesel.toml` and every
//!   existing `metadata.toml`, so flipping `run_in_transaction` prompts a
//!   rebuild.
//! - **SchemaHouse files** sit at the migrations root
//!   ([`SidecarLocation::Folder`]; KTD10): Diesel skips plain files there,
//!   and SchemaHouse never creates a subfolder.
//!
//! [`classify_diesel_scheme`]: crate::env_hints::classify_diesel_scheme

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::adapter::{
    Confidence, DialectHint, DialectHints, HintOrigin, HintStrength, MigrationAdapter,
    MigrationUnit, SchemaDump, SidecarLocation, WatchMode,
};
use crate::env_hints::{self, DIESEL_KEYS, FoundSetting};
use crate::error::AdapterError;
use crate::layouts::{Recognition, Tool, recognize};
use crate::paths::{
    EntryKind, MAX_PROJECT_FILE_BYTES, SourceFolder, add_migration_bytes, without_dot_dot,
};
use crate::per_folder::migration_folders;

/// Adapter id written to `schemahouse.toml`.
pub const DIESEL_ID: &str = "diesel";

/// Diesel CLI's project config, searched upward from the folder.
pub const DIESEL_TOML: &str = "diesel.toml";

/// The SQL file Diesel applies in every migration subfolder.
pub const UP_FILE: &str = "up.sql";

/// The per-migration settings file.
pub const METADATA_FILE: &str = "metadata.toml";

/// The Diesel adapter. Stateless.
#[derive(Debug, Clone, Copy, Default)]
pub struct DieselAdapter;

/// Diesel's version of a migration folder: the name before the first `_`,
/// with every `-` removed.
pub fn version(name: &str) -> String {
    name.split('_').next().unwrap_or(name).replace('-', "")
}

/// Where a `diesel.toml` keeps the migrations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MigrationsDir {
    /// The canonical folder, inside the bound.
    At(PathBuf),
    /// Inside the bound, but not there.
    Missing,
    /// Outside the bound (directly, or through a link).
    Outside,
}

/// The nearest `diesel.toml` and the folder it names.
pub(crate) struct DieselConfig {
    pub path: PathBuf,
    pub dir: MigrationsDir,
}

#[derive(Deserialize)]
struct ConfigFile {
    #[serde(default)]
    migrations_directory: Option<MigrationsDirectory>,
}

#[derive(Deserialize)]
struct MigrationsDirectory {
    dir: String,
}

/// The nearest `diesel.toml` at or above `folder` and where its
/// `[migrations_directory] dir` points (`migrations` when unset). `None`
/// when there is none, or it cannot be read as TOML. Only file metadata is
/// looked at for a `dir` outside the bound; nothing there is read.
pub(crate) fn diesel_config(folder: &SourceFolder) -> Option<DieselConfig> {
    let path = folder
        .find_upward(|n| n == DIESEL_TOML)
        .into_iter()
        .next()?;
    let text = folder.read_repo_file(&path, MAX_PROJECT_FILE_BYTES).ok()?;
    let config: ConfigFile = toml::from_str(sh_model::strip_bom(&text)).ok()?;
    let dir = config
        .migrations_directory
        .map_or_else(|| "migrations".to_string(), |m| m.dir);
    let target = path.parent()?.join(dir);
    let dir = match folder.resolve_in_repo(&target) {
        Ok(real) => MigrationsDir::At(real),
        Err(AdapterError::OutsideFolder { .. }) => MigrationsDir::Outside,
        Err(_) if without_dot_dot(&target).starts_with(folder.bound()) => MigrationsDir::Missing,
        Err(_) => MigrationsDir::Outside,
    };
    Some(DieselConfig { path, dir })
}

/// The refusal shown for a `dir` outside the repository; names the key,
/// never the value.
pub(crate) fn outside_reason() -> String {
    format!(
        "This is a Diesel project. {DIESEL_TOML} sets `[migrations_directory] dir` to a folder \
         outside the repository, which SchemaHouse can't read."
    )
}

/// The `metadata.toml` fields Diesel reads.
#[derive(Deserialize)]
struct Metadata {
    /// Diesel's field default: `false` when the file lacks the key.
    #[serde(default)]
    run_in_transaction: bool,
}

/// Whether the migration runs in a transaction, as Diesel decides it from
/// its `metadata.toml`: the file's `run_in_transaction` (default `false`),
/// or `true` when there is no file or Diesel could not read it. A file
/// leaving the folder or over the size cap is still an error.
fn run_in_transaction(folder: &SourceFolder, path: Option<&Path>) -> Result<bool, AdapterError> {
    let Some(path) = path else {
        return Ok(true);
    };
    let text = match folder.read_migration_file(path) {
        Ok(text) => text,
        Err(e @ (AdapterError::OutsideFolder { .. } | AdapterError::FileTooLarge { .. })) => {
            return Err(e);
        }
        Err(_) => return Ok(true),
    };
    Ok(toml::from_str::<Metadata>(&text).map_or(true, |m| m.run_in_transaction))
}

/// One migration folder, checked and ready to read.
struct Migration {
    name: String,
    version: String,
    up: PathBuf,
    metadata: Option<PathBuf>,
}

/// The migration folders in version order, checked before any is read.
fn migrations(folder: &SourceFolder) -> Result<Vec<Migration>, AdapterError> {
    let mut out = Vec::new();
    let mut seen: HashMap<String, String> = HashMap::new();
    for f in migration_folders(folder, UP_FILE)? {
        if f.entries.is_empty() {
            continue;
        }
        let Some(up) = f.file else {
            return Err(AdapterError::Malformed {
                reason: format!(
                    "the migration folder {} has no {UP_FILE}; Diesel refuses it (add the \
                     file, or move the folder out of the migrations folder)",
                    f.dir.name
                ),
                path: f.dir.path,
            });
        };
        let version = version(&f.dir.name);
        if let Some(first) = seen.insert(version.clone(), f.dir.name.clone()) {
            return Err(AdapterError::Malformed {
                reason: format!(
                    "the migration folders {first} and {} have the same version {version}; \
                     Diesel would run only one of them (rename one)",
                    f.dir.name
                ),
                path: f.dir.path,
            });
        }
        let metadata = f
            .entries
            .iter()
            .find(|e| {
                e.name == METADATA_FILE && matches!(e.kind, EntryKind::File | EntryKind::Symlink)
            })
            .map(|e| e.path.clone());
        out.push(Migration {
            name: f.dir.name,
            version,
            up,
            metadata,
        });
    }
    out.sort_by(|a, b| a.version.cmp(&b.version));
    Ok(out)
}

impl MigrationAdapter for DieselAdapter {
    fn id(&self) -> &'static str {
        DIESEL_ID
    }

    fn display_name(&self) -> &'static str {
        "Diesel"
    }

    /// `High` when the layout table reads the folder as Diesel; otherwise
    /// `NotDetected`.
    fn detect(&self, folder: &SourceFolder) -> Confidence {
        match recognize(folder) {
            Some(Recognition::Supported {
                tool: Tool::Diesel, ..
            }) => Confidence::High,
            _ => Confidence::NotDetected,
        }
    }

    /// `detect` is its layout-table row.
    fn detects_only_recognized(&self) -> bool {
        true
    }

    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        if let Some(DieselConfig {
            path,
            dir: MigrationsDir::Outside,
        }) = diesel_config(folder)
        {
            return Err(AdapterError::Unsupported {
                path,
                reason: outside_reason(),
            });
        }
        let migrations = migrations(folder)?;
        let mut units = Vec::with_capacity(migrations.len());
        let mut total: u64 = 0;
        for m in migrations {
            let transactional = run_in_transaction(folder, m.metadata.as_deref())?;
            let sql = folder.read_migration_file(&m.up)?;
            if sql.is_empty() {
                return Err(AdapterError::Malformed {
                    reason: format!(
                        "the migration {} is empty; Diesel refuses to run an empty migration \
                         (add SQL, or a comment)",
                        m.name
                    ),
                    path: m.up,
                });
            }
            add_migration_bytes(&mut total, &sql)?;
            units.push(MigrationUnit::new(
                m.name,
                m.version,
                m.up,
                sql,
                transactional,
            ));
        }
        if units.is_empty() {
            return Err(AdapterError::NoMigrations {
                folder: folder.dir().to_path_buf(),
            });
        }
        Ok(units)
    }

    /// The `DATABASE_URL` scheme in `.env*` and compose files (definitive,
    /// as Diesel picks its backend from it) and compose database images
    /// (supporting).
    fn dialect_hints(&self, folder: &SourceFolder) -> DialectHints {
        let mut out = DialectHints::default();
        let found = env_hints::collect_project_files(folder, DIESEL_KEYS);
        out.problems.extend(found.problems);
        for FoundSetting {
            path, kind, line, ..
        } in found.settings
        {
            out.push_db_kind(
                path,
                kind,
                HintStrength::Definitive,
                |file| HintOrigin::UrlScheme { file },
                Some(format!(
                    "line {line}: DATABASE_URL names a database Diesel does not know \
                     (value not shown)"
                )),
            );
        }
        for (path, dialect) in found.images {
            out.hints.push(DialectHint::new(
                dialect,
                HintStrength::Supporting,
                HintOrigin::ComposeImage { file: path },
            ));
        }
        tracing::debug!(
            hints = out.hints.len(),
            problems = out.problems.len(),
            "diesel dialect hints"
        );
        out
    }

    /// Diesel skips plain files at the migrations root, so the SchemaHouse
    /// files stay there (SchemaHouse never creates a subfolder).
    fn sidecar_location(&self, _folder: &SourceFolder) -> SidecarLocation {
        SidecarLocation::Folder
    }

    /// An `up.sql` or `metadata.toml` in any subfolder. `down.sql` never
    /// changes the units.
    fn is_migration_file(&self, path: &Path) -> bool {
        path.file_name()
            .is_some_and(|n| n == UP_FILE || n == METADATA_FILE)
    }

    /// Diesel's `schema.rs` is Rust, not SQL; parse-only replays the units.
    fn schema_dump(&self, _folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError> {
        Ok(None)
    }

    /// The nearest `diesel.toml` and every existing `metadata.toml` (listed
    /// again on each open, so adding or removing one changes the
    /// fingerprint; a new migration without one does not).
    fn context_files(&self, folder: &SourceFolder) -> Result<Vec<PathBuf>, AdapterError> {
        let mut out: Vec<PathBuf> = folder
            .find_upward(|n| n == DIESEL_TOML)
            .into_iter()
            .take(1)
            .collect();
        for f in migration_folders(folder, METADATA_FILE)? {
            out.extend(f.file);
        }
        Ok(out)
    }

    /// Migrations are subfolders, so a new one must be noticed.
    fn watch_mode(&self) -> WatchMode {
        WatchMode::Recursive
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_drop_dashes_before_the_first_underscore() {
        assert_eq!(
            version("00000000000000_diesel_initial_setup"),
            "00000000000000"
        );
        assert_eq!(
            version("2026-12-09-174411-0000_create_users"),
            "202612091744110000"
        );
        assert_eq!(version("2024-01-01-000000_a_b"), "20240101000000");
        assert_eq!(version("06_y"), "06");
        assert_eq!(version("nounderscore"), "nounderscore");
    }

    #[test]
    fn metadata_follows_diesels_defaults() {
        let parse = |t: &str| toml::from_str::<Metadata>(t).map(|m| m.run_in_transaction);
        assert!(!parse("run_in_transaction = false").unwrap());
        assert!(parse("run_in_transaction = true").unwrap());
        assert!(!parse("").unwrap());
        assert!(parse("run_in_transaction = 1").is_err());
    }
}
