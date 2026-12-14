//! The Atlas versioned-migrations adapter (U9; R1, R7, R8, R13, R14).
//!
//! Reads an Atlas migration directory the way `atlas migrate apply` runs it
//! on a clean database. Behavior was checked on 2026-12-09 against the Atlas
//! CLI v1.4.5 (`arigaio/atlas` image, PostgreSQL 17), Atlas's
//! `sql/migrate/dir.go` and the atlasgo.io docs for apply, checkpoints and
//! project files:
//!
//! - **Files:** the folder's direct children named `*.sql` (case-sensitive,
//!   hidden files included), in lexical byte order, as Atlas globs and sorts
//!   them. `20240101000000_init.sql` therefore comes before `9_late.sql`,
//!   unlike plain SQL's natural order. `id` and `order_key` are the file
//!   name. Subfolders, `atlas.sum` and other files are ignored.
//! - **Versions:** the text before the first `_` (the whole stem without
//!   one). Atlas refuses a version that does not start with a digit and two
//!   files with one version (`001` and `1` differ); both are malformed here,
//!   naming the file.
//! - **Directives** ([`header_directives`]): `atlas:` comments count only in
//!   the file header, comment lines starting at the first byte and
//!   separated from the statements by a blank line. `-- atlas:txmode none`
//!   makes the unit non-transactional and `file` is the default; any other
//!   value (Atlas also refuses `all` in a file) or a second `txmode` is
//!   malformed. `-- atlas:delimiter` and every other directive stay in the
//!   applied text (KTD11).
//! - **Checkpoints:** on a clean database Atlas starts at the latest file
//!   whose header holds `-- atlas:checkpoint` (with or without a tag), so the
//!   units start there. Earlier files are still checked for valid names.
//! - **`atlas.sum`** is not verified (A6): Atlas refuses a folder whose sum
//!   does not match, so SchemaHouse is more permissive but never builds a
//!   different schema from the files.
//! - **SchemaHouse files** sit in the folder ([`SidecarLocation::Folder`];
//!   KTD10): `atlas.sum` covers only top-level `*.sql` files.
//!
//! Dialect hints: the scheme of every string-literal `url` or `dev` in the
//! nearest `atlas.hcl` (read with a line scanner, not an HCL parser;
//! `docker://postgres/16/dev` means PostgreSQL) is definitive. Then the
//! scheme of `DATABASE_URL` in `.env*` and compose files, the variable
//! `atlas.hcl` files commonly read with `getenv` (strong), and compose
//! database images (supporting). Nothing of a URL but its scheme (and the
//! database name of a `docker://` URL) is read; credentials never are.

use std::path::Path;

use sh_model::Dialect;

use crate::adapter::{
    Confidence, DialectHint, DialectHints, HintOrigin, HintStrength, MigrationAdapter,
    MigrationUnit, SchemaDump, SidecarLocation,
};
use crate::env_hints::{self, ATLAS_KEYS, DbKind, FoundSetting, classify_atlas_url};
use crate::error::AdapterError;
use crate::layouts::{Recognition, Tool, recognize};
use crate::paths::{
    EntryKind, FolderEntry, MAX_PROJECT_FILE_BYTES, MAX_UNITS, SourceFolder, add_migration_bytes,
};

/// Adapter id written to `schemahouse.toml`.
pub const ATLAS_ID: &str = "atlas";

/// The Atlas project file searched upward for dialect hints.
pub const ATLAS_HCL: &str = "atlas.hcl";

/// The Atlas adapter. Stateless.
#[derive(Debug, Clone, Copy, Default)]
pub struct AtlasAdapter;

/// A file Atlas reads: `*.sql`, case-sensitive.
fn is_atlas_file(name: &str) -> bool {
    name.ends_with(".sql")
}

/// Atlas's version of a file: the stem up to the first `_`.
fn version(name: &str) -> &str {
    let stem = name.strip_suffix(".sql").unwrap_or(name);
    stem.split_once('_').map_or(stem, |(v, _)| v)
}

/// The `atlas:<name> [args]` directives in the file header, in order, as
/// `(name, args)` with `args` trimmed. The header is the run of lines
/// starting with `--` or `#` at the very start of the file; it counts only
/// when a blank line follows it (otherwise the comments belong to the first
/// statement and Atlas reads no directive). A BOM or an indented first
/// comment means no header.
pub fn header_directives(sql: &str) -> Vec<(&str, &str)> {
    let mut comments = Vec::new();
    let mut rest = sql;
    while rest.starts_with("--") || rest.starts_with('#') {
        let Some(end) = rest.find('\n') else {
            return Vec::new();
        };
        comments.push(rest[..end].trim());
        rest = &rest[end + 1..];
    }
    if !rest.trim_start_matches([' ', '\t', '\r']).starts_with('\n') {
        return Vec::new();
    }
    comments.into_iter().filter_map(directive).collect()
}

/// `-- atlas:name args` (or `#`, any spacing after the comment marker).
fn directive(comment: &str) -> Option<(&str, &str)> {
    let body = comment
        .strip_prefix("--")
        .or_else(|| comment.strip_prefix('#'))?
        .trim_start();
    let body = body.strip_prefix("atlas:")?;
    let end = body
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(body.len());
    if end == 0 {
        return None;
    }
    let (name, args) = body.split_at(end);
    if !args.is_empty() && !args.starts_with(char::is_whitespace) {
        return None;
    }
    Some((name, args.trim()))
}

/// What the header says about one file.
struct Header {
    transactional: bool,
    checkpoint: bool,
}

fn read_header(sql: &str, path: &Path) -> Result<Header, AdapterError> {
    let directives = header_directives(sql);
    let malformed = |reason: &str| AdapterError::Malformed {
        path: path.to_path_buf(),
        reason: reason.into(),
    };
    let mut txmodes = directives
        .iter()
        .filter(|(name, _)| *name == "txmode")
        .map(|(_, args)| *args);
    let transactional = match (txmodes.next(), txmodes.next()) {
        (None, _) => true,
        (Some(_), Some(_)) => {
            return Err(malformed(
                "sets `atlas:txmode` more than once; Atlas reads one transaction mode per file",
            ));
        }
        (Some("none"), None) => false,
        (Some("file"), None) => true,
        (Some("all"), None) => {
            return Err(malformed(
                "sets `atlas:txmode all`, which Atlas refuses in a file directive; use `file`",
            ));
        }
        (Some(_), None) => {
            return Err(malformed(
                "sets an `atlas:txmode` Atlas does not know; use `none` or `file`",
            ));
        }
    };
    let checkpoint = directives.iter().any(|(name, _)| *name == "checkpoint");
    Ok(Header {
        transactional,
        checkpoint,
    })
}

/// The `.sql` files Atlas reads, in its order, after the name checks.
fn files(folder: &SourceFolder) -> Result<Vec<FolderEntry>, AdapterError> {
    // Resolve links first: escaping ones are refused, folders skipped.
    let mut files = Vec::new();
    for entry in folder.entries()? {
        if !matches!(entry.kind, EntryKind::File | EntryKind::Symlink)
            || !is_atlas_file(&entry.name)
        {
            continue;
        }
        if folder.is_dir_link(&entry)? {
            continue;
        }
        files.push(entry);
    }
    files.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    if files.len() > MAX_UNITS {
        return Err(AdapterError::TooMany {
            what: "migration files",
            limit: MAX_UNITS as u64,
        });
    }

    let mut seen: Vec<(&str, &FolderEntry)> = Vec::with_capacity(files.len());
    for entry in &files {
        let v = version(&entry.name);
        if !v.starts_with(|c: char| c.is_ascii_digit()) {
            return Err(AdapterError::Malformed {
                path: entry.path.clone(),
                reason: "Atlas needs a version before the first `_` that starts with a digit \
                         (for example 20240101000000_init.sql) and refuses this file"
                    .into(),
            });
        }
        if let Some((_, first)) = seen.iter().find(|(seen_v, _)| *seen_v == v) {
            return Err(AdapterError::Malformed {
                path: entry.path.clone(),
                reason: format!(
                    "has the same version {v} as {}; Atlas refuses several files with one \
                     version (rename one of {} and {})",
                    first.name, first.name, entry.name
                ),
            });
        }
        seen.push((v, entry));
    }
    Ok(files)
}

impl MigrationAdapter for AtlasAdapter {
    fn id(&self) -> &'static str {
        ATLAS_ID
    }

    fn display_name(&self) -> &'static str {
        "Atlas"
    }

    /// `High` when the layout table reads the folder as Atlas (it holds
    /// `atlas.sum`); otherwise `NotDetected`.
    fn detect(&self, folder: &SourceFolder) -> Confidence {
        match recognize(folder) {
            Some(Recognition::Supported {
                tool: Tool::Atlas, ..
            }) => Confidence::High,
            _ => Confidence::NotDetected,
        }
    }

    /// `detect` is its layout-table row.
    fn detects_only_recognized(&self) -> bool {
        true
    }

    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        let mut units = Vec::new();
        let mut start = 0;
        let mut total: u64 = 0;
        for entry in files(folder)? {
            let sql = folder.read_migration_file(&entry.path)?;
            add_migration_bytes(&mut total, &sql)?;
            let header = read_header(&sql, &entry.path)?;
            if header.checkpoint {
                start = units.len();
            }
            units.push(MigrationUnit::new(
                entry.name.clone(),
                entry.name,
                entry.path,
                sql,
                header.transactional,
            ));
        }
        // A clean database starts at the latest checkpoint.
        units.drain(..start);
        if units.is_empty() {
            return Err(AdapterError::NoMigrations {
                folder: folder.dir().to_path_buf(),
            });
        }
        Ok(units)
    }

    fn dialect_hints(&self, folder: &SourceFolder) -> DialectHints {
        let mut out = DialectHints::default();
        if let Some(path) = folder.find_upward(|n| n == ATLAS_HCL).into_iter().next() {
            hcl_hints(folder, &path, &mut out);
        }

        let found = env_hints::collect_project_files(folder, ATLAS_KEYS);
        out.problems.extend(found.problems);
        for FoundSetting { path, kind, .. } in found.settings {
            // Atlas itself never reads DATABASE_URL; projects pass it in. An
            // unrecognized scheme is no problem: it is only a convention, and
            // it may well be another program's URL.
            out.push_db_kind(
                path,
                kind,
                HintStrength::Strong,
                |file| HintOrigin::UrlScheme { file },
                None,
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
            "atlas dialect hints"
        );
        out
    }

    /// `atlas.sum` covers only top-level `*.sql` files, so the SchemaHouse
    /// files stay next to the migrations.
    fn sidecar_location(&self, _folder: &SourceFolder) -> SidecarLocation {
        SidecarLocation::Folder
    }

    /// Every `*.sql` file: a new one can add a unit, move the checkpoint or
    /// refuse the folder.
    fn is_migration_file(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_atlas_file)
    }

    /// Atlas keeps no schema dump; parse-only replays the units.
    fn schema_dump(&self, _folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError> {
        Ok(None)
    }
}

/// Definitive hints from the string-literal `url` and `dev` attributes of
/// `atlas.hcl`, one per database. References (`getenv(...)`, `var.x`,
/// `"${...}"`) and commented-out lines are no evidence. The file's text is
/// dropped when this returns; problems name the file and line only.
fn hcl_hints(folder: &SourceFolder, path: &Path, out: &mut DialectHints) {
    let text = match folder.read_repo_file(path, MAX_PROJECT_FILE_BYTES) {
        Ok(text) => text,
        Err(e) => {
            out.problems.push(e);
            return;
        }
    };
    let mut dialects: Vec<Dialect> = Vec::new();
    let mut unsupported: Vec<&'static str> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let Some(value) = url_literal(line) else {
            continue;
        };
        match classify_atlas_url(value) {
            DbKind::Supported(dialect) => {
                if !dialects.contains(&dialect) {
                    dialects.push(dialect);
                }
            }
            DbKind::Unsupported(database) => {
                if !unsupported.contains(&database) {
                    unsupported.push(database);
                }
            }
            DbKind::Unrecognized => out.problems.push(AdapterError::Malformed {
                path: path.to_path_buf(),
                reason: format!(
                    "line {}: `url` or `dev` is not a database URL Atlas knows (value not shown)",
                    n + 1
                ),
            }),
        }
    }
    for dialect in dialects {
        out.hints.push(DialectHint::new(
            dialect,
            HintStrength::Definitive,
            HintOrigin::UrlScheme {
                file: path.to_path_buf(),
            },
        ));
    }
    for database in unsupported {
        out.problems.push(AdapterError::UnsupportedDialect {
            path: path.to_path_buf(),
            database,
        });
    }
}

/// The string literal of a `url = "..."` or `dev = "..."` line, unless it
/// interpolates (`"${...}"`).
fn url_literal(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let rest = t.strip_prefix("url").or_else(|| t.strip_prefix("dev"))?;
    let value = rest.trim_start().strip_prefix('=')?.trim_start();
    let inner = value.strip_prefix('"')?;
    let literal = &inner[..inner.find('"')?];
    (!literal.contains("${")).then_some(literal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(version("20240101000000_init.sql"), "20240101000000");
        assert_eq!(version("1.2_a_b.sql"), "1.2");
        assert_eq!(version("0.sql"), "0");
        assert_eq!(version(".sql"), "");
    }

    #[test]
    fn url_literals() {
        assert_eq!(url_literal("  url = \"mysql://h\""), Some("mysql://h"));
        assert_eq!(
            url_literal("dev=\"docker://postgres/16\" # x"),
            Some("docker://postgres/16")
        );
        assert_eq!(url_literal("devurl = \"mysql://h\""), None);
        assert_eq!(url_literal("url = getenv(\"X\")"), None);
        assert_eq!(url_literal("url = \"${var.u}\""), None);
        assert_eq!(url_literal("# url = \"mysql://h\""), None);
        assert_eq!(url_literal("url = \"unterminated"), None);
    }
}
