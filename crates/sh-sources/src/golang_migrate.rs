//! The golang-migrate and sqlx up/down adapter (U3; R1, R5, R7, R8, R13).
//!
//! Reads a folder of `<version>_<name>.up.sql` / `.down.sql` pairs the way
//! both tools do on a fresh database. Behavior was checked on 2026-12-04
//! against golang-migrate v4 (`source/parse.go`, `source/iofs/iofs.go`,
//! `database/{postgres,mysql,sqlite3}`, MIT) and sqlx 0.8
//! (`sqlx-core/src/migrate/{source,migrator}.rs`, MIT/Apache-2.0):
//!
//! - **Files:** direct children whose name matches golang-migrate's
//!   `^([0-9]+)_(.*)\.(down|up)\.(.*)$`. Other names and folders are ignored,
//!   as both tools ignore them, so the SchemaHouse files live in the folder
//!   ([`SidecarLocation::Folder`]; KTD10).
//! - **Units:** the up files in numeric version order (`order_key` is the
//!   version zero-padded to 20 digits); `id` is the version as a decimal
//!   number, so `000001` and `1` are the same version. Down files are never
//!   read, so editing one changes no fingerprint.
//! - **Refusals** (each names the file): two up files with one version
//!   (golang-migrate's duplicate error); a version over `u64` (golang-migrate
//!   skips the file, sqlx fails); an up file whose extension is not `sql`
//!   (a non-SQL database such as MongoDB or Cassandra); and any file the two
//!   tools would read differently, so the schema would depend on the tool:
//!   a `.sql` file with a `_` that is not an up/down file (sqlx runs
//!   `001_init.sql` and fails on `seed_data.sql`, golang-migrate skips both)
//!   and an up file with an `.SQL`-cased extension (golang-migrate runs it,
//!   sqlx skips it).
//! - **Transactions:** a unit is non-transactional only when the file starts
//!   with `-- no-transaction` (sqlx's `starts_with` check). golang-migrate
//!   sends each file as one batch, which PostgreSQL runs as one implicit
//!   transaction and its SQLite driver wraps in one, so `true` matches both
//!   tools elsewhere.
//!
//! Dialect hints: the `DATABASE_URL` scheme in `.env*` and compose files
//! (sqlx's convention) and compose database images, through
//! [`crate::env_hints`]; no value but the scheme is kept.

use std::collections::BTreeMap;
use std::path::Path;

use crate::adapter::{
    Confidence, DialectHint, DialectHints, HintOrigin, HintStrength, MigrationAdapter,
    MigrationUnit, SchemaDump, SidecarLocation,
};
use crate::env_hints::{self, FoundSetting, GOLANG_MIGRATE_KEYS};
use crate::error::AdapterError;
use crate::paths::{EntryKind, FolderEntry, MAX_UNITS, SourceFolder, add_migration_bytes};

/// Adapter id written to `schemahouse.toml`.
pub const GOLANG_MIGRATE_ID: &str = "golang-migrate";

/// The SQL that disables the transaction when a file starts with it (sqlx).
const NO_TRANSACTION: &str = "-- no-transaction";

/// The golang-migrate / sqlx up/down adapter. Stateless.
#[derive(Debug, Clone, Copy, Default)]
pub struct GolangMigrateAdapter;

/// Which half of an up/down pair a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

/// A file name matching golang-migrate's
/// `^([0-9]+)_(.*)\.(down|up)\.(.*)$`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MigrationName<'a> {
    /// The leading digits, as written.
    pub version: &'a str,
    pub direction: Direction,
    /// Everything after `.up.` / `.down.` (may contain dots).
    pub extension: &'a str,
}

/// Parses a file name as golang-migrate does. The name part is greedy, so
/// the last `.up.` / `.down.` decides the direction. `.` never matches a
/// newline in Go's regexp.
pub fn parse_name(name: &str) -> Option<MigrationName<'_>> {
    if name.contains('\n') {
        return None;
    }
    let digits = name.find(|c: char| !c.is_ascii_digit())?;
    if digits == 0 || !name[digits..].starts_with('_') {
        return None;
    }
    let rest = &name[digits + 1..];
    let up = rest
        .rfind(".up.")
        .map(|at| (at, Direction::Up, ".up.".len()));
    let down = rest
        .rfind(".down.")
        .map(|at| (at, Direction::Down, ".down.".len()));
    // Greedy `(.*)`: the match that starts last wins.
    let (at, direction, len) = match (up, down) {
        (Some(u), Some(d)) => {
            if u.0 > d.0 {
                u
            } else {
                d
            }
        }
        (Some(m), None) | (None, Some(m)) => m,
        (None, None) => return None,
    };
    Some(MigrationName {
        version: &name[..digits],
        direction,
        extension: &rest[at + len..],
    })
}

/// A file golang-migrate would apply on `migrate up`.
fn is_up_name(name: &str) -> bool {
    parse_name(name).is_some_and(|m| m.direction == Direction::Up)
}

/// A `.sql` file sqlx would read (its name has a `_` and ends in `.sql`)
/// that is not an up/down file, so golang-migrate would skip it.
fn is_sqlx_only_name(name: &str) -> bool {
    name.ends_with(".sql") && name.contains('_') && parse_name(name).is_none()
}

impl MigrationAdapter for GolangMigrateAdapter {
    fn id(&self) -> &'static str {
        GOLANG_MIGRATE_ID
    }

    fn display_name(&self) -> &'static str {
        "golang-migrate / sqlx (up/down files)"
    }

    /// `High` when the folder holds an up file; otherwise `NotDetected`
    /// (the sqlx single-file layout stays plain SQL, R5).
    fn detect(&self, folder: &SourceFolder) -> Confidence {
        let Ok(entries) = folder.entries() else {
            return Confidence::NotDetected;
        };
        let any_up = entries
            .iter()
            .any(|e| matches!(e.kind, EntryKind::File | EntryKind::Symlink) && is_up_name(&e.name));
        if any_up {
            Confidence::High
        } else {
            Confidence::NotDetected
        }
    }

    /// `detect` looks for an up file, which the layout table recognizes too.
    fn detects_only_recognized(&self) -> bool {
        true
    }

    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        // Resolve links first: escaping ones are refused, folders skipped.
        let mut files: Vec<FolderEntry> = Vec::new();
        for entry in folder.entries()? {
            if !matches!(entry.kind, EntryKind::File | EntryKind::Symlink) {
                continue;
            }
            if !is_up_name(&entry.name) && !is_sqlx_only_name(&entry.name) {
                continue;
            }
            if folder.is_dir_link(&entry)? {
                continue;
            }
            files.push(entry);
        }
        files.sort_by(|a, b| a.name.cmp(&b.name));

        // Every refusal and the duplicate check, before reading anything.
        let mut ups: BTreeMap<u64, FolderEntry> = BTreeMap::new();
        for entry in files {
            let Some(name) = parse_name(&entry.name) else {
                return Err(AdapterError::Malformed {
                    path: entry.path,
                    reason: "is a .sql file but not an up/down migration: sqlx would run it \
                             (or fail on its name) and golang-migrate would skip it, so the \
                             schema depends on the tool; rename it to <version>_<name>.up.sql \
                             or move it out of the folder"
                        .into(),
                });
            };
            if name.extension != "sql" {
                if name.extension.eq_ignore_ascii_case("sql") {
                    return Err(AdapterError::Malformed {
                        path: entry.path,
                        reason: "golang-migrate would run this up file and sqlx would skip it \
                                 (sqlx reads only lowercase .up.sql); rename it to end in .up.sql"
                            .into(),
                    });
                }
                return Err(AdapterError::Unsupported {
                    path: entry.path,
                    reason: format!(
                        "a golang-migrate up file for a non-SQL database (.{}); \
                         SchemaHouse reads SQL migrations only",
                        name.extension
                    ),
                });
            }
            let Ok(version) = name.version.parse::<u64>() else {
                return Err(AdapterError::Malformed {
                    path: entry.path,
                    reason: "the version is too large: golang-migrate would skip this file and \
                             sqlx would fail on it"
                        .into(),
                });
            };
            if let Some(first) = ups.get(&version) {
                return Err(AdapterError::Malformed {
                    reason: format!(
                        "has the same version {version} as {}; golang-migrate fails on \
                         duplicate migrations (rename one of {} and {})",
                        first.name, first.name, entry.name
                    ),
                    path: entry.path,
                });
            }
            if ups.len() >= MAX_UNITS {
                return Err(AdapterError::TooMany {
                    what: "migration files",
                    limit: MAX_UNITS as u64,
                });
            }
            ups.insert(version, entry);
        }

        let mut units = Vec::with_capacity(ups.len());
        let mut total: u64 = 0;
        for (version, entry) in ups {
            let sql = folder.read_migration_file(&entry.path)?;
            add_migration_bytes(&mut total, &sql)?;
            let transactional = !sql.starts_with(NO_TRANSACTION);
            units.push(MigrationUnit::new(
                version.to_string(),
                format!("{version:020}"),
                entry.path,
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

    fn dialect_hints(&self, folder: &SourceFolder) -> DialectHints {
        let mut out = DialectHints::default();
        let found = env_hints::collect_project_files(folder, GOLANG_MIGRATE_KEYS);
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
                    "line {line}: DATABASE_URL names a database golang-migrate and sqlx do not \
                     know (value not shown)"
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
            "golang-migrate dialect hints"
        );
        out
    }

    /// Both tools skip every file not named like a migration, so the
    /// SchemaHouse files stay next to them.
    fn sidecar_location(&self, _folder: &SourceFolder) -> SidecarLocation {
        SidecarLocation::Folder
    }

    /// Up files, and `.sql` files that would refuse the folder. Down files
    /// never change the units.
    fn is_migration_file(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| is_up_name(n) || is_sqlx_only_name(n))
    }

    /// Neither tool keeps a schema dump; parse-only replays the units.
    fn schema_dump(&self, _folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_regex_semantics() {
        fn p(n: &str) -> Option<(&str, Direction, &str)> {
            parse_name(n).map(|m| (m.version, m.direction, m.extension))
        }
        assert_eq!(p("1_a.up.sql"), Some(("1", Direction::Up, "sql")));
        assert_eq!(p("001_.down.sql"), Some(("001", Direction::Down, "sql")));
        assert_eq!(p("1_a.up.b.down.sql"), Some(("1", Direction::Down, "sql")));
        assert_eq!(p("1_a.down.b.up.x.y"), Some(("1", Direction::Up, "x.y")));
        assert_eq!(p("1_a.up."), Some(("1", Direction::Up, "")));
        assert_eq!(p("1a_x.up.sql"), None);
        assert_eq!(p("_x.up.sql"), None);
        assert_eq!(p("1_x.UP.sql"), None);
        assert_eq!(p("1_x.sql"), None);
        assert_eq!(p("1_x\n.up.sql"), None);
    }
}
