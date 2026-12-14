//! The plain ordered-SQL-folder adapter (R4).
//!
//! A folder of `.sql` files applied in natural order (digit runs compared
//! numerically, then the full name byte-wise). Each file is one transactional
//! unit whose SQL is the whole file. Sub-folders and non-migration files
//! (`README.md`, `schemahouse.toml`, ...) are ignored. A code-based migration
//! or a down script next to the SQL files is an error, never skipped (R5).
//! A folder in a known tool's layout ([`crate::layouts`]) is never read as
//! plain SQL, even when `schemahouse.toml` names this adapter.

use std::path::Path;

use crate::adapter::{
    Confidence, DialectHints, MigrationAdapter, MigrationUnit, SchemaDump, SidecarLocation,
};
use crate::error::AdapterError;
use crate::layouts::{Recognition, Refusal, has_extension, recognize};
use crate::paths::{EntryKind, MAX_UNITS, SourceFolder, add_migration_bytes};

/// Adapter id written to `schemahouse.toml`.
pub const PLAIN_SQL_ID: &str = "plain-sql";

/// Extensions of code-based migrations (Go, Python, Ruby, JS/TS, PHP, JVM,
/// .NET, Swift, Dart, Rust, Elixir, Clojure).
const CODE_EXTENSIONS: &[&str] = &[
    "go", "py", "rb", "js", "mjs", "cjs", "ts", "mts", "cts", "php", "java", "kt", "kts", "cs",
    "swift", "dart", "rs", "scala", "groovy", "ex", "exs", "clj",
];

/// The plain-SQL adapter. Stateless.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlainSqlAdapter;

impl MigrationAdapter for PlainSqlAdapter {
    fn id(&self) -> &'static str {
        PLAIN_SQL_ID
    }

    fn display_name(&self) -> &'static str {
        "Plain SQL files"
    }

    /// `Medium` when the folder has a `.sql` file whose name starts with a
    /// digit, `Low` for other `.sql` files or a lone code-based migration
    /// (so [`MigrationAdapter::units`] can report it as unsupported),
    /// otherwise `NotDetected`.
    fn detect(&self, folder: &SourceFolder) -> Confidence {
        let Ok(entries) = folder.entries() else {
            return Confidence::NotDetected;
        };
        let mut best = Confidence::NotDetected;
        for entry in entries
            .iter()
            .filter(|e| matches!(e.kind, EntryKind::File | EntryKind::Symlink))
        {
            if is_sql_file(&entry.name) {
                if entry.name.starts_with(|c: char| c.is_ascii_digit()) {
                    return Confidence::Medium;
                }
                best = Confidence::Low;
            } else if looks_like_code_migration(&entry.name) {
                best = Confidence::Low;
            }
        }
        best
    }

    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        if let Some(reason) = recognized_layout(folder) {
            return Err(AdapterError::Unsupported {
                path: folder.dir().to_path_buf(),
                reason,
            });
        }
        let mut entries: Vec<_> = folder
            .entries()?
            .into_iter()
            .filter(|e| matches!(e.kind, EntryKind::File | EntryKind::Symlink))
            .filter(|e| is_sql_file(&e.name) || looks_like_code_migration(&e.name))
            .map(|e| (natural_order_key(&e.name), e))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut units = Vec::new();
        let mut total: u64 = 0;
        for (order_key, entry) in entries {
            // Refuses links leaving the folder before anything else.
            if folder.is_dir_link(&entry)? {
                continue;
            }
            if let Some(reason) = unsupported_reason(&entry.name) {
                return Err(AdapterError::Unsupported {
                    path: entry.path,
                    reason,
                });
            }
            if units.len() >= MAX_UNITS {
                return Err(AdapterError::TooMany {
                    what: "migration files",
                    limit: MAX_UNITS as u64,
                });
            }
            let sql = folder.read_migration_file(&entry.path)?;
            add_migration_bytes(&mut total, &sql)?;
            units.push(MigrationUnit::new(
                entry.name, order_key, entry.path, sql, true,
            ));
        }
        if units.is_empty() {
            return Err(AdapterError::NoMigrations {
                folder: folder.dir().to_path_buf(),
            });
        }
        Ok(units)
    }

    /// Plain SQL folders carry no project settings; the dialect comes from
    /// the SQL itself (see [`crate::dialect::infer_dialect`]).
    fn dialect_hints(&self, _folder: &SourceFolder) -> DialectHints {
        DialectHints::default()
    }

    fn sidecar_location(&self, _folder: &SourceFolder) -> SidecarLocation {
        SidecarLocation::Folder
    }

    fn is_migration_file(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| is_sql_file(name) || looks_like_code_migration(name))
    }

    fn schema_dump(&self, _folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError> {
        Ok(None)
    }
}

/// Why a folder the layout table recognizes is not plain SQL.
fn recognized_layout(folder: &SourceFolder) -> Option<String> {
    Some(match recognize(folder)? {
        Recognition::Refused(Refusal { reason, .. }) => reason,
        Recognition::Supported { tool, .. } => format!(
            "this is a {} project; open it again to read it as one",
            tool.display_name()
        ),
        Recognition::Member { tool, .. } => format!(
            "this folder is one migration of a {} project; open the project folder instead",
            tool.display_name()
        ),
        Recognition::Redirect { tool, .. } => format!(
            "this folder holds a {} config that keeps the migrations in another folder;              open that folder instead",
            tool.display_name()
        ),
    })
}

/// Byte-wise sortable natural-order key: every ASCII digit run becomes its
/// length (3 digits, leading zeros stripped first) followed by the digits, so
/// runs compare numerically; then a NUL and the full name break ties
/// (`01_a.sql` before `1_a.sql`).
pub fn natural_order_key(name: &str) -> String {
    let mut key = String::with_capacity(name.len() * 2 + 8);
    let mut chars = name.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if !c.is_ascii_digit() {
            key.push(c);
            continue;
        }
        let mut end = start + 1;
        while let Some(&(i, d)) = chars.peek() {
            if !d.is_ascii_digit() {
                break;
            }
            end = i + 1;
            chars.next();
        }
        let digits = name[start..end].trim_start_matches('0');
        key.push_str(&format!("{:03}", digits.len().min(999)));
        key.push_str(digits);
    }
    key.push('\0');
    key.push_str(name);
    key
}

fn is_sql_file(name: &str) -> bool {
    has_extension(name, "sql")
}

/// A code-language file named like a migration: a leading digit
/// (`00001_init.go`), or Flyway-style `V1__`, `U1__`, `R__` prefixes.
fn looks_like_code_migration(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if !CODE_EXTENSIONS.iter().any(|c| ext.eq_ignore_ascii_case(c)) {
        return false;
    }
    let mut chars = stem.chars();
    match (chars.next(), chars.next()) {
        (Some(c), _) if c.is_ascii_digit() => true,
        (Some('V' | 'v' | 'U' | 'u'), Some(d)) if d.is_ascii_digit() => true,
        _ => stem.starts_with("R__"),
    }
}

fn unsupported_reason(name: &str) -> Option<String> {
    if looks_like_code_migration(name) {
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
        return Some(format!(
            "code-based migrations (.{ext}) need their project's own toolchain and are not \
             supported; SchemaHouse reads SQL migrations only"
        ));
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".down.sql") {
        return Some(
            "looks like a down migration of an up/down pair (golang-migrate style), a format \
             plain-SQL folders do not support; applying it would undo earlier files"
                .into(),
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        v.sort_by_key(|n| natural_order_key(n));
        v
    }

    #[test]
    fn natural_sort_compares_digit_runs_numerically() {
        assert_eq!(
            sorted(&["10_c.sql", "2_b.sql", "1_a.sql"]),
            ["1_a.sql", "2_b.sql", "10_c.sql"]
        );
        assert_eq!(
            sorted(&["1_a.sql", "01_a.sql", "001_a.sql"]),
            ["001_a.sql", "01_a.sql", "1_a.sql"]
        );
        assert_eq!(
            sorted(&["v10.sql", "v9.sql", "v9a.sql", "v9.1.sql", "v.sql"]),
            ["v.sql", "v9.1.sql", "v9.sql", "v9a.sql", "v10.sql"]
        );
        assert_eq!(
            sorted(&["20240102_x.sql", "20240101_y.sql", "999_z.sql"]),
            ["999_z.sql", "20240101_y.sql", "20240102_x.sql"]
        );
        assert_eq!(sorted(&["0.sql", "00.sql"]), ["0.sql", "00.sql"]);
    }

    #[test]
    fn natural_sort_handles_huge_and_non_ascii_names() {
        let huge = format!("{}_x.sql", "9".repeat(400));
        let keys = sorted(&[&huge, "1_é.sql", "1_e.sql"]);
        assert_eq!(keys, ["1_e.sql", "1_é.sql", huge.as_str()]);
    }

    #[test]
    fn code_migrations_are_recognized() {
        for name in [
            "00001_init.go",
            "20240101_add.py",
            "V2__seed.java",
            "R__views.kt",
            "1.ts",
        ] {
            assert!(looks_like_code_migration(name), "{name}");
        }
        for name in [
            "embed.go",
            "main.py",
            "1_init.sql",
            "notes.txt",
            "Vendor.go",
        ] {
            assert!(!looks_like_code_migration(name), "{name}");
        }
    }

    #[test]
    fn watcher_filter() {
        let a = PlainSqlAdapter;
        assert!(a.is_migration_file(Path::new("x/001_init.sql")));
        assert!(a.is_migration_file(Path::new("x/002_INIT.SQL")));
        assert!(a.is_migration_file(Path::new("x/003_seed.go")));
        assert!(!a.is_migration_file(Path::new("x/schemahouse.toml")));
        assert!(!a.is_migration_file(Path::new("x/.sql")));
    }
}
