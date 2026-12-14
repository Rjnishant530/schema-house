//! The dbmate adapter (U5; R4, R6, R10).
//!
//! Reads a dbmate migrations folder the way dbmate itself does. Behavior
//! was checked against dbmate 2.38.2 (`pkg/dbmate/db.go`,
//! `pkg/dbmate/migration.go`, `pkg/driver/*`, MIT):
//!
//! - **Files:** direct children whose name matches `^(\d+).*\.sql$` (ASCII
//!   digits, lowercase `.sql`, no newline in the name). Everything else,
//!   folders included, is ignored, so `schemahouse.toml` and the snapshot can
//!   live in the folder ([`SidecarLocation::Folder`]).
//! - **Order:** by full file name, plain byte-wise string comparison
//!   (`9_b.sql` after `20240101_a.sql`). The leading digits are the version,
//!   the unit's identity; two files with the same version are an error here
//!   (dbmate would fail inserting the second version).
//! - **Parsing:** a leading BOM is ignored. The file is split at every
//!   `-- migrate:up` marker line (`(?m)^--\s*migrate:up(\s*$|\s+\S+)`); only
//!   blank and `--` comment lines may precede the first one. Each section
//!   needs exactly one `-- migrate:down`. A section's up block runs from its
//!   up marker (included) to its down marker (excluded), and dbmate executes
//!   that text as is. Options on the marker line are `key:value` pairs;
//!   `transaction:false` (exactly) disables the transaction.
//! - **Unit:** `up_sql` is the concatenation of every up block in file order,
//!   exactly as on disk (CRLF kept). Down blocks are never included, so
//!   editing one does not change the fingerprint (KTD6). The unit is
//!   transactional only when every up block is.
//!
//! Dialect hints come from project files in this order: `DBMATE_DRIVER` in
//! `.env*` files, the `DATABASE_URL` scheme in `.env*` and compose files, the
//! compose database image, then the `db/schema.sql` signature. Values other
//! than the scheme are never kept ([`crate::env_hints`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use sh_model::Dialect;

use crate::adapter::{
    Confidence, DialectHint, DialectHints, HintOrigin, HintStrength, MigrationAdapter,
    MigrationUnit, SchemaDump, SidecarLocation,
};
use crate::env_hints::{self, DBMATE_KEYS, FoundSetting};
use crate::error::AdapterError;
use crate::layouts::read_prefix;
use crate::paths::{
    EntryKind, MAX_MIGRATION_FILE_BYTES, MAX_UNITS, SourceFolder, add_migration_bytes,
};

/// Adapter id written to `schemahouse.toml`.
pub const DBMATE_ID: &str = "dbmate";

/// dbmate's default schema dump, relative to the project root.
pub const SCHEMA_DUMP_PATH: [&str; 2] = ["db", "schema.sql"];

/// Largest schema dump read.
pub const MAX_SCHEMA_DUMP_BYTES: u64 = MAX_MIGRATION_FILE_BYTES;

/// Files [`MigrationAdapter::detect`] looks into before giving up.
const DETECT_MAX_FILES: usize = 16;

/// The dbmate adapter. Stateless.
#[derive(Debug, Clone, Copy, Default)]
pub struct DbmateAdapter;

impl MigrationAdapter for DbmateAdapter {
    fn id(&self) -> &'static str {
        DBMATE_ID
    }

    fn display_name(&self) -> &'static str {
        "dbmate"
    }

    /// `High` when a dbmate-named file has a `-- migrate:up` marker (within
    /// its first 64 KiB, among the first 16 such files). `Medium` for a
    /// folder at `db/migrations` (dbmate's default) with no dbmate-named
    /// files yet. Numbered `.sql` files without markers are plain SQL
    /// (`NotDetected` here), even in `db/migrations`.
    fn detect(&self, folder: &SourceFolder) -> Confidence {
        let Ok(entries) = folder.entries() else {
            return Confidence::NotDetected;
        };
        let candidates: Vec<_> = entries
            .iter()
            .filter(|e| matches!(e.kind, EntryKind::File | EntryKind::Symlink))
            .filter(|e| is_dbmate_migration_name(&e.name))
            .collect();
        if candidates.is_empty() {
            return if is_default_migrations_dir(folder.dir()) {
                Confidence::Medium
            } else {
                Confidence::NotDetected
            };
        }
        let has_marker = candidates
            .iter()
            .take(DETECT_MAX_FILES)
            .filter_map(|e| read_prefix(folder, &e.path))
            .any(|text| {
                let text = sh_model::strip_bom(&text);
                !marker_positions(text, Marker::Up).is_empty()
            });
        if has_marker {
            Confidence::High
        } else {
            Confidence::NotDetected
        }
    }

    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        let mut entries: Vec<_> = folder
            .entries()?
            .into_iter()
            .filter(|e| matches!(e.kind, EntryKind::File | EntryKind::Symlink))
            .filter(|e| is_dbmate_migration_name(&e.name))
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));

        // Resolve links first: escaping ones are refused, folders skipped.
        let mut files = Vec::with_capacity(entries.len());
        for entry in entries {
            if folder.is_dir_link(&entry)? {
                continue;
            }
            files.push(entry);
        }
        if files.len() > MAX_UNITS {
            return Err(AdapterError::TooMany {
                what: "migration files",
                limit: MAX_UNITS as u64,
            });
        }

        // Duplicate versions, before reading anything.
        let mut by_version: BTreeMap<&str, &str> = BTreeMap::new();
        for entry in &files {
            let version = migration_version(&entry.name).unwrap_or_default();
            if let Some(first) = by_version.insert(version, &entry.name) {
                return Err(AdapterError::Malformed {
                    path: entry.path.clone(),
                    reason: format!(
                        "has the same version {version} as {first}; dbmate migration versions \
                         must be unique (rename one of {first} and {})",
                        entry.name
                    ),
                });
            }
        }

        let mut units = Vec::with_capacity(files.len());
        let mut total: u64 = 0;
        for entry in files {
            let sql = folder.read_migration_file(&entry.path)?;
            add_migration_bytes(&mut total, &sql)?;
            let parsed = parse_migration(&sql).map_err(|e| AdapterError::Malformed {
                path: entry.path.clone(),
                reason: e.to_string(),
            })?;
            let version = migration_version(&entry.name)
                .unwrap_or_default()
                .to_string();
            units.push(MigrationUnit::new(
                version,
                entry.name,
                entry.path,
                parsed.up_sql,
                parsed.transactional,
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
        let found = env_hints::collect_project_files(folder, DBMATE_KEYS);
        out.problems.extend(found.problems);

        // Driver settings first, then URLs.
        let (drivers, urls): (Vec<_>, Vec<_>) =
            found.settings.into_iter().partition(|s| s.key.is_driver());
        for FoundSetting {
            path,
            key,
            kind,
            line,
        } in drivers.into_iter().chain(urls)
        {
            out.push_db_kind(
                path,
                kind,
                HintStrength::Definitive,
                |file| {
                    if key.is_driver() {
                        HintOrigin::DriverSetting { file }
                    } else {
                        HintOrigin::UrlScheme { file }
                    }
                },
                Some(format!(
                    "line {line}: {} names a database dbmate does not know (value not shown)",
                    key.name()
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

        if let Some(path) = schema_dump_path(folder) {
            match folder.read_repo_file(&path, MAX_SCHEMA_DUMP_BYTES) {
                Ok(sql) => {
                    if let Some(dialect) = schema_dump_signature(&sql) {
                        out.hints.push(DialectHint::new(
                            dialect,
                            HintStrength::Strong,
                            HintOrigin::SchemaDump { file: path },
                        ));
                    }
                }
                Err(e) => out.problems.push(e),
            }
        }
        tracing::debug!(
            hints = out.hints.len(),
            problems = out.problems.len(),
            "dbmate dialect hints"
        );
        out
    }

    /// dbmate ignores every file in the migrations folder that is not named
    /// like a migration, so the SchemaHouse files stay next to them.
    fn sidecar_location(&self, _folder: &SourceFolder) -> SidecarLocation {
        SidecarLocation::Folder
    }

    fn is_migration_file(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_dbmate_migration_name)
    }

    /// The nearest `db/schema.sql` found from the folder upward (within the
    /// KTD17 bound: the repo root, or the opened folder without a repo), with
    /// the versions recorded in its dbmate footer.
    fn schema_dump(&self, folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError> {
        let Some(path) = schema_dump_path(folder) else {
            return Ok(None);
        };
        let sql = folder.read_repo_file(&path, MAX_SCHEMA_DUMP_BYTES)?;
        let recorded_versions = parse_recorded_versions(&sql).map_err(|reason| match reason {
            FooterError::TooMany => AdapterError::TooMany {
                what: "recorded versions in the schema dump",
                limit: MAX_UNITS as u64,
            },
            FooterError::Malformed(reason) => AdapterError::Malformed {
                path: path.clone(),
                reason: format!("dbmate schema_migrations footer: {reason}"),
            },
        })?;
        Ok(Some(SchemaDump {
            path,
            sql,
            recorded_versions,
        }))
    }
}

// ------------------------------------------------------------------ names

/// Whether `name` is a dbmate migration file name: dbmate's
/// `^(\d+).*\.sql$` (ASCII digits, case-sensitive `.sql`, `.` not matching a
/// newline).
pub fn is_dbmate_migration_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_digit()) && name.ends_with(".sql") && !name.contains('\n')
}

/// The version of a dbmate migration file name: all its leading digits.
pub fn migration_version(name: &str) -> Option<&str> {
    if !is_dbmate_migration_name(name) {
        return None;
    }
    let end = name
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(name.len());
    Some(&name[..end])
}

/// `.../db/migrations` (case-insensitive), dbmate's default folder.
fn is_default_migrations_dir(dir: &Path) -> bool {
    let mut names = dir
        .components()
        .rev()
        .map(|c| c.as_os_str().to_string_lossy());
    let last = names.next();
    let parent = names.next();
    matches!((parent, last), (Some(p), Some(l))
        if p.eq_ignore_ascii_case("db") && l.eq_ignore_ascii_case("migrations"))
}

// ---------------------------------------------------------------- parsing

/// A parsed dbmate migration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMigration {
    /// Every up block (marker line included) concatenated in file order.
    pub up_sql: String,
    /// False when any up block has `transaction:false`.
    pub transactional: bool,
    /// Number of `-- migrate:up` sections.
    pub sections: usize,
}

/// Why dbmate would refuse a migration file (dbmate's own wording).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("dbmate requires each migration to define an up block with '-- migrate:up'")]
    MissingUp,
    #[error("dbmate requires each migration to define a down block with '-- migrate:down'")]
    MissingDown,
    #[error("dbmate does not support statements preceding the '-- migrate:up' block")]
    StatementsBeforeUp,
    #[error("dbmate requires every '-- migrate:down' to be preceded by a '-- migrate:up'")]
    MultipleDown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Marker {
    Up,
    Down,
}

/// Parses a migration file's text as dbmate does (see the module docs).
pub fn parse_migration(contents: &str) -> Result<ParsedMigration, ParseError> {
    let contents = sh_model::strip_bom(contents);
    let ups = marker_positions(contents, Marker::Up);
    let Some(&first) = ups.first() else {
        return Err(ParseError::MissingUp);
    };
    if statements_precede(&contents[..first]) {
        return Err(ParseError::StatementsBeforeUp);
    }
    let sections: Vec<&str> = ups
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = ups.get(i + 1).copied().unwrap_or(contents.len());
            &contents[start..end]
        })
        .collect();
    let downs: Vec<Vec<usize>> = sections
        .iter()
        .map(|s| marker_positions(s, Marker::Down))
        .collect();
    if downs.iter().any(|d| d.len() > 1) {
        return Err(ParseError::MultipleDown);
    }
    let mut up_sql = String::with_capacity(contents.len());
    let mut transactional = true;
    for (section, down) in sections.iter().zip(&downs) {
        let Some(&down_start) = down.first() else {
            return Err(ParseError::MissingDown);
        };
        let up_block = &section[..down_start];
        transactional &= block_is_transactional(up_block);
        up_sql.push_str(up_block);
    }
    Ok(ParsedMigration {
        up_sql,
        transactional,
        sections: sections.len(),
    })
}

/// Go's `\s` (RE2): `[\t\n\f\r ]`.
fn is_go_space(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

/// Start offsets of every match of dbmate's
/// `(?m)^--\s*migrate:(up|down)(\s*$|\s+\S+)`. A match needs `--` at a line
/// start, optional whitespace (which may span lines), the directive, and then
/// the end of the text or a whitespace character.
fn marker_positions(text: &str, marker: Marker) -> Vec<usize> {
    let directive: &[u8] = match marker {
        Marker::Up => b"migrate:up",
        Marker::Down => b"migrate:down",
    };
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut line_start = 0usize;
    loop {
        if bytes[line_start..].starts_with(b"--") {
            let mut i = line_start + 2;
            while i < bytes.len() && is_go_space(bytes[i]) {
                i += 1;
            }
            if bytes[i..].starts_with(directive) {
                let after = i + directive.len();
                if after == bytes.len() || is_go_space(bytes[after]) {
                    out.push(line_start);
                }
            }
        }
        match bytes[line_start..].iter().position(|&b| b == b'\n') {
            Some(nl) => line_start += nl + 1,
            None => break,
        }
    }
    out
}

/// dbmate's `statementsPrecedeMigrateBlocks`: any line before the first up
/// marker that is neither blank nor a `--` comment.
fn statements_precede(head: &str) -> bool {
    head.split('\n').any(|line| {
        let t = line.trim_start_matches(|c: char| c.is_ascii() && is_go_space(c as u8));
        !t.is_empty() && !t.starts_with("--")
    })
}

/// dbmate's `parseMigrationOptions` on a block's first line, then
/// `Transaction()`: true unless `transaction` is exactly `false`.
fn block_is_transactional(block: &str) -> bool {
    let first_line = block.split('\n').next().unwrap_or("");
    let mut rest = first_line;
    if let Some(after) = rest.strip_prefix("--") {
        let after = after.trim_start_matches(|c: char| c.is_ascii() && is_go_space(c as u8));
        if let Some(r) = after
            .strip_prefix("migrate:up")
            .or_else(|| after.strip_prefix("migrate:down"))
        {
            rest = r;
        }
    }
    let mut transaction: Option<&str> = None;
    for pair in rest.split_ascii_whitespace() {
        let parts: Vec<&str> = pair.split(':').collect();
        if let [key, value] = parts.as_slice()
            && *key == "transaction"
        {
            transaction = Some(value);
        }
    }
    transaction != Some("false")
}

// ------------------------------------------------------------ schema dump

/// The schema dump path: the nearest `db/schema.sql` in the folder or one of
/// its ancestors within the bound (for `<project>/db/migrations` that is
/// `<project>/db/schema.sql`).
fn schema_dump_path(folder: &SourceFolder) -> Option<PathBuf> {
    folder.upward_dirs().into_iter().find_map(|dir| {
        let path = SCHEMA_DUMP_PATH.iter().fold(dir, |p, part| p.join(part));
        std::fs::symlink_metadata(&path).is_ok().then_some(path)
    })
}

/// The dialect a dbmate schema dump was written by, from its signature:
/// a pg_dump header, a MariaDB/MySQL dump (`/*!40101`), a ClickHouse
/// `MergeTree` engine, or SQLite's quoted `"schema_migrations"`.
pub fn schema_dump_signature(sql: &str) -> Option<Dialect> {
    if sql.contains("-- PostgreSQL database dump")
        || sql.contains("\\restrict ")
        || sql.contains("SELECT pg_catalog.set_config('search_path'")
    {
        Some(Dialect::PostgreSql)
    } else if sql.contains("-- MariaDB dump") {
        Some(Dialect::MariaDb)
    } else if sql.contains("/*!40101") {
        Some(Dialect::MySql)
    } else if sql.contains("MergeTree") {
        Some(Dialect::ClickHouse)
    } else if sql.contains("\"schema_migrations\"") {
        Some(Dialect::Sqlite)
    } else {
        None
    }
}

/// Why a dump footer could not be read.
enum FooterError {
    TooMany,
    Malformed(&'static str),
}

const FOOTER_MARKER: &str = "-- Dbmate schema migrations";

/// The versions in a dbmate dump's footer: the `INSERT INTO <table>
/// (version) VALUES ('v1'), ('v2');` statement(s) after the
/// `-- Dbmate schema migrations` comment, in all driver forms (PostgreSQL
/// `quote_literal`, MySQL/SQLite `quote()`, ClickHouse backslash escapes).
/// Without the comment, `INSERT INTO ...schema_migrations... (version)`
/// statements anywhere are used. No footer means no recorded versions.
fn parse_recorded_versions(sql: &str) -> Result<Vec<String>, FooterError> {
    let (region, need_table_name) = match sql.rfind(FOOTER_MARKER) {
        Some(at) => (&sql[at..], false),
        None => (sql, true),
    };
    let bytes = region.as_bytes();
    let mut versions = Vec::new();
    let mut from = 0;
    while let Some(at) = find_ci(bytes, b"INSERT INTO", from) {
        let Some(values) = find_ci(bytes, b"VALUES", at) else {
            break;
        };
        let head = &region[at..values];
        let is_footer = find_ci(head.as_bytes(), b"(version)", 0).is_some()
            && (!need_table_name || find_ci(head.as_bytes(), b"schema_migrations", 0).is_some());
        from = values + "VALUES".len();
        if !is_footer {
            continue;
        }
        from = parse_tuples(bytes, from, &mut versions)?;
    }
    Ok(versions)
}

/// Parses `('v1'), ('v2') ;` starting at `pos`; returns the position after.
fn parse_tuples(bytes: &[u8], mut pos: usize, out: &mut Vec<String>) -> Result<usize, FooterError> {
    let skip_ws = |p: &mut usize| {
        while *p < bytes.len() && bytes[*p].is_ascii_whitespace() {
            *p += 1;
        }
    };
    loop {
        skip_ws(&mut pos);
        if bytes.get(pos) != Some(&b'(') {
            return Err(FooterError::Malformed("expected '(' before a version"));
        }
        pos += 1;
        skip_ws(&mut pos);
        if matches!(bytes.get(pos), Some(b'E' | b'e')) && bytes.get(pos + 1) == Some(&b'\'') {
            pos += 1;
        }
        let mut value = Vec::new();
        if bytes.get(pos) == Some(&b'\'') {
            pos += 1;
            loop {
                match bytes.get(pos) {
                    None => {
                        return Err(FooterError::Malformed("a version literal is never closed"));
                    }
                    Some(b'\'') if bytes.get(pos + 1) == Some(&b'\'') => {
                        value.push(b'\'');
                        pos += 2;
                    }
                    Some(b'\'') => {
                        pos += 1;
                        break;
                    }
                    Some(b'\\') if pos + 1 < bytes.len() => {
                        value.push(bytes[pos + 1]);
                        pos += 2;
                    }
                    Some(&b) => {
                        value.push(b);
                        pos += 1;
                    }
                }
            }
        } else {
            while let Some(&b) = bytes.get(pos) {
                if !(b.is_ascii_alphanumeric() || b == b'_') {
                    break;
                }
                value.push(b);
                pos += 1;
            }
            if value.is_empty() {
                return Err(FooterError::Malformed("expected a version literal"));
            }
        }
        skip_ws(&mut pos);
        if bytes.get(pos) != Some(&b')') {
            return Err(FooterError::Malformed("expected ')' after a version"));
        }
        pos += 1;
        if out.len() >= MAX_UNITS {
            return Err(FooterError::TooMany);
        }
        out.push(String::from_utf8_lossy(&value).into_owned());
        skip_ws(&mut pos);
        match bytes.get(pos) {
            Some(b',') => pos += 1,
            Some(b';') | None => return Ok(pos),
            Some(_) => {
                return Err(FooterError::Malformed(
                    "expected ',' or ';' after a version",
                ));
            }
        }
    }
}

/// ASCII case-insensitive search for `needle` in `hay[from..]`.
fn find_ci(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > hay.len() || needle.len() > hay.len() - from {
        return None;
    }
    (from..=hay.len() - needle.len())
        .find(|&i| hay[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

/// Whether a schema dump matches the migrations folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DumpFreshness {
    /// The dump records exactly the folder's versions.
    Current,
    /// The dump was written for a different set of migrations.
    Stale {
        /// Folder versions the dump does not include (sorted).
        missing_from_dump: Vec<String>,
        /// Versions the dump records that no folder unit has (sorted).
        unknown_to_folder: Vec<String>,
    },
}

impl SchemaDump {
    /// Compares the recorded versions with `units`' ids (dbmate unit ids are
    /// versions) as sets.
    pub fn freshness(&self, units: &[MigrationUnit]) -> DumpFreshness {
        let recorded: BTreeSet<&str> = self.recorded_versions.iter().map(String::as_str).collect();
        let folder: BTreeSet<&str> = units.iter().map(|u| u.id.as_str()).collect();
        let missing_from_dump: Vec<String> = folder
            .difference(&recorded)
            .map(|v| v.to_string())
            .collect();
        let unknown_to_folder: Vec<String> = recorded
            .difference(&folder)
            .map(|v| v.to_string())
            .collect();
        if missing_from_dump.is_empty() && unknown_to_folder.is_empty() {
            DumpFreshness::Current
        } else {
            DumpFreshness::Stale {
                missing_from_dump,
                unknown_to_folder,
            }
        }
    }

    /// Whether the dump records exactly the folder's versions.
    pub fn is_current(&self, units: &[MigrationUnit]) -> bool {
        self.freshness(units) == DumpFreshness::Current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_regex_semantics() {
        let ups = |t: &str| marker_positions(t, Marker::Up);
        assert_eq!(ups("-- migrate:up"), [0]);
        assert_eq!(ups("-- migrate:up\r\nx"), [0]);
        assert_eq!(ups("--migrate:up transaction:false\n"), [0]);
        assert_eq!(ups("--\n  migrate:up\n"), [0], "\\s* spans lines in Go");
        assert_eq!(ups(" -- migrate:up\n"), Vec::<usize>::new());
        assert_eq!(ups("-- migrate:upx\n"), Vec::<usize>::new());
        assert_eq!(ups("-- migrate:up:\n"), Vec::<usize>::new());
        assert_eq!(ups("x\n-- migrate:up\n-- migrate:up\n"), [2, 16]);
        assert_eq!(ups("-- Migrate:Up\n"), Vec::<usize>::new());
    }

    #[test]
    fn options() {
        assert!(!block_is_transactional(
            "-- migrate:up transaction:false\nx"
        ));
        assert!(!block_is_transactional(
            "-- migrate:up  foo:bar transaction:false\r\n"
        ));
        assert!(block_is_transactional("-- migrate:up transaction:FALSE\n"));
        assert!(block_is_transactional(
            "-- migrate:up transaction:false:x\n"
        ));
        assert!(block_is_transactional("-- migrate:up\n"));
        assert!(!block_is_transactional(
            "-- migrate:up transaction:true transaction:false\n"
        ));
    }

    #[test]
    fn parse_keeps_marker_lines_and_drops_bom() {
        let p = parse_migration("\u{feff}-- migrate:up\nA;\n-- migrate:down\nB;\n").unwrap();
        assert_eq!(p.up_sql, "-- migrate:up\nA;\n");
        assert_eq!(p.sections, 1);
        assert!(p.transactional);
        assert_eq!(parse_migration(""), Err(ParseError::MissingUp));
        assert_eq!(
            parse_migration("-- migrate:down\n-- migrate:up\nA;\n"),
            Err(ParseError::MissingDown)
        );
    }

    #[test]
    fn versions_and_names() {
        assert_eq!(migration_version("20240101_a.sql"), Some("20240101"));
        assert_eq!(migration_version("007.sql"), Some("007"));
        assert_eq!(migration_version("x1.sql"), None);
        assert!(is_default_migrations_dir(Path::new("/p/DB/Migrations")));
        assert!(!is_default_migrations_dir(Path::new("/p/migrations")));
    }

    #[test]
    fn footer_escapes() {
        let v = |s: &str| parse_recorded_versions(s).ok().unwrap();
        assert_eq!(
            v(
                "-- Dbmate schema migrations\nINSERT INTO t (version) VALUES ('a''b'), (E'c\\\\d'), (42);\n"
            ),
            ["a'b", "c\\d", "42"]
        );
        // Without the footer comment, only schema_migrations inserts count.
        assert_eq!(
            v(
                "INSERT INTO other (version) VALUES ('x');\nINSERT INTO schema_migrations (version) VALUES ('1');"
            ),
            ["1"]
        );
        assert!(
            parse_recorded_versions(
                "-- Dbmate schema migrations\nINSERT INTO t (version) VALUES ('1' 'x');"
            )
            .is_err()
        );
    }
}
