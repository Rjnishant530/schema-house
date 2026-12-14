//! The Prisma Migrate adapter, Prisma 7 and earlier (U6; R1, R7, R8, R9,
//! R12, R13, R14, AE3, AE4).
//!
//! Reads a Prisma migrations folder the way `prisma migrate deploy` does on a
//! fresh database. Behavior was checked on 2026-12-04 against prisma 7.9.x
//! (`packages/migrate/src/utils/listMigrations.ts`), prisma-engines
//! (`migrations_directory.rs`, the PostgreSQL connector) and the Prisma 7.4.0
//! release notes (Apache-2.0):
//!
//! - **Layout:** `migration_lock.toml` beside `<timestamp>_<name>/`
//!   subfolders, each holding `migration.sql`. The layout table decides the
//!   folder ([`crate::layouts`]); Prisma 8 (`migration.ts`, `ops.json`) and
//!   Drizzle (`snapshot.json`) folders are matched by earlier rows and never
//!   reach this adapter.
//! - **Units:** one per non-hidden subfolder, sorted by name. Prisma sorts
//!   with `localeCompare`, which for its `<timestamp>_<name>` folders is byte
//!   order. `id` and `order_key` are the folder name, `source_path` is
//!   `<folder>/migration.sql` (KTD4). A subfolder without `migration.sql` is
//!   malformed, as Prisma reports it as an error. Root-level files are not
//!   migrations.
//! - **Transactions:** `transactional` is `false`. Prisma 7.4 and later send
//!   each statement separately with no transaction, and earlier versions'
//!   implicit transaction never changes the schema of a fresh database.
//! - **Dialect:** the first line of `migration_lock.toml` starting with
//!   `provider` is definitive. `mongodb`, or a provider Prisma does not
//!   list, fails [`MigrationAdapter::units`] with
//!   [`AdapterError::UnsupportedDialect`] (KTD12, AE4). Without a lock file
//!   the dialect comes from the SQL markers alone. Only the provider name is
//!   read; it is never kept as text.
//! - **SchemaHouse files** sit at the migrations root
//!   ([`SidecarLocation::Folder`]; KTD10): Prisma ignores root-level files and
//!   SchemaHouse never creates a subfolder there.

use std::path::{Path, PathBuf};

use crate::adapter::{
    Confidence, DialectHints, HintOrigin, HintStrength, MigrationAdapter, MigrationUnit,
    SchemaDump, SidecarLocation, WatchMode,
};
use crate::env_hints::{DbKind, classify_prisma_provider};
use crate::error::AdapterError;
use crate::layouts::{Recognition, Tool, recognize};
use crate::paths::{EntryKind, MAX_PROJECT_FILE_BYTES, SourceFolder, add_migration_bytes};
use crate::per_folder::migration_folders;

/// Adapter id written to `schemahouse.toml`.
pub const PRISMA_ID: &str = "prisma";

/// The lock file Prisma writes at the migrations root.
pub const LOCK_FILE: &str = "migration_lock.toml";

/// The SQL file in every migration subfolder.
pub const MIGRATION_FILE: &str = "migration.sql";

/// The Prisma Migrate adapter. Stateless.
#[derive(Debug, Clone, Copy, Default)]
pub struct PrismaAdapter;

/// The `provider` of a `migration_lock.toml`: the first line starting with
/// `provider`, its value after `=` with the quotes removed. `None` when no
/// such line has a value. A leading BOM is ignored.
pub fn lock_provider(text: &str) -> Option<&str> {
    let line = sh_model::strip_bom(text)
        .lines()
        .find(|l| l.starts_with("provider"))?;
    let value = line["provider".len()..]
        .trim_start()
        .strip_prefix('=')?
        .trim();
    let value = match value.strip_prefix('"') {
        Some(rest) => &rest[..rest.find('"')?],
        None => value.split_whitespace().next()?,
    };
    (!value.is_empty()).then_some(value)
}

/// What the lock file says, if the folder has one.
enum Lock {
    Missing,
    Provider { path: PathBuf, kind: DbKind },
}

fn read_lock(folder: &SourceFolder) -> Result<Lock, AdapterError> {
    let path = folder.dir().join(LOCK_FILE);
    if !folder
        .entries()?
        .iter()
        .any(|e| e.name == LOCK_FILE && matches!(e.kind, EntryKind::File | EntryKind::Symlink))
    {
        return Ok(Lock::Missing);
    }
    let text = folder.read_repo_file(&path, MAX_PROJECT_FILE_BYTES)?;
    let Some(provider) = lock_provider(&text) else {
        return Err(AdapterError::Malformed {
            path,
            reason: "has no provider line; Prisma writes `provider = \"...\"` into every lock \
                     file (run `prisma migrate dev` to recreate it)"
                .into(),
        });
    };
    let kind = classify_prisma_provider(provider);
    Ok(Lock::Provider { path, kind })
}

impl MigrationAdapter for PrismaAdapter {
    fn id(&self) -> &'static str {
        PRISMA_ID
    }

    fn display_name(&self) -> &'static str {
        "Prisma Migrate"
    }

    /// `High` when the layout table reads the folder as Prisma; otherwise
    /// `NotDetected`.
    fn detect(&self, folder: &SourceFolder) -> Confidence {
        match recognize(folder) {
            Some(Recognition::Supported {
                tool: Tool::Prisma, ..
            }) => Confidence::High,
            _ => Confidence::NotDetected,
        }
    }

    /// `detect` is its layout-table row.
    fn detects_only_recognized(&self) -> bool {
        true
    }

    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        // The provider decides first (KTD12): nothing is read for MongoDB.
        if let Lock::Provider { path, kind } = read_lock(folder)? {
            match kind {
                DbKind::Supported(_) => {}
                DbKind::Unsupported(database) => {
                    return Err(AdapterError::UnsupportedDialect { path, database });
                }
                DbKind::Unrecognized => {
                    return Err(AdapterError::UnsupportedDialect {
                        path,
                        database: "unrecognized",
                    });
                }
            }
        }

        // Every subfolder must hold its migration, before any is read.
        let mut files = Vec::new();
        for f in migration_folders(folder, MIGRATION_FILE)? {
            let Some(path) = f.file else {
                return Err(AdapterError::Malformed {
                    reason: format!(
                        "the migration folder {} has no {MIGRATION_FILE}; Prisma fails on it \
                         (add the file or move the folder out of the migrations folder)",
                        f.dir.name
                    ),
                    path: f.dir.path,
                });
            };
            files.push((f.dir.name, path));
        }

        let mut units = Vec::with_capacity(files.len());
        let mut total: u64 = 0;
        for (name, path) in files {
            let sql = folder.read_migration_file(&path)?;
            add_migration_bytes(&mut total, &sql)?;
            units.push(MigrationUnit::new(name.clone(), name, path, sql, false));
        }
        if units.is_empty() {
            return Err(AdapterError::NoMigrations {
                folder: folder.dir().to_path_buf(),
            });
        }
        Ok(units)
    }

    /// The lock file's `provider`, as a definitive driver setting.
    fn dialect_hints(&self, folder: &SourceFolder) -> DialectHints {
        let mut out = DialectHints::default();
        match read_lock(folder) {
            Ok(Lock::Missing) => {}
            Ok(Lock::Provider { path, kind }) => out.push_db_kind(
                path,
                kind,
                HintStrength::Definitive,
                |file| HintOrigin::DriverSetting { file },
                Some("provider names a database Prisma does not know (value not shown)".into()),
            ),
            Err(e) => out.problems.push(e),
        }
        tracing::debug!(
            hints = out.hints.len(),
            problems = out.problems.len(),
            "prisma dialect hints"
        );
        out
    }

    /// Prisma ignores files at the migrations root, so the SchemaHouse files
    /// stay there (SchemaHouse never creates a subfolder).
    fn sidecar_location(&self, _folder: &SourceFolder) -> SidecarLocation {
        SidecarLocation::Folder
    }

    /// A `migration.sql` in any subfolder, and the lock file, whose
    /// provider can refuse the folder.
    fn is_migration_file(&self, path: &Path) -> bool {
        path.file_name()
            .is_some_and(|n| n == MIGRATION_FILE || n == LOCK_FILE)
    }

    /// Prisma keeps no schema dump next to its migrations; parse-only
    /// replays the units.
    fn schema_dump(&self, _folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError> {
        Ok(None)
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
    fn lock_provider_reads_the_first_provider_line() {
        let lock = "# Please do not edit this file manually\n\
                    # It should be added in your version-control system (e.g., Git)\n\
                    provider = \"postgresql\"\n";
        assert_eq!(lock_provider(lock), Some("postgresql"));
        assert_eq!(lock_provider("\u{feff}provider = \"mysql\""), Some("mysql"));
        assert_eq!(lock_provider("provider=\"sqlite\" # x"), Some("sqlite"));
        assert_eq!(
            lock_provider("provider = \"mongodb\"\nprovider = \"mysql\""),
            Some("mongodb")
        );
        assert_eq!(lock_provider("  provider = \"mysql\""), None, "indented");
        assert_eq!(lock_provider("provider = \"\""), None);
        assert_eq!(lock_provider("provider"), None);
        assert_eq!(lock_provider("# nothing\n"), None);
    }
}
