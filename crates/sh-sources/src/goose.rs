//! The goose SQL adapter (U5; R1, R4, R7, R8, R10, R13, R14).
//!
//! Reads a goose migrations folder the way `goose up` does on a fresh
//! database. Behavior was checked on 2026-12-04 against goose v3
//! (`provider_collect.go`, `migrate.go`, `migration.go`,
//! `internal/sqlparser/parser.go`, `provider_run.go`, MIT) and its
//! annotation docs:
//!
//! - **Files:** direct children ending in `.sql` or `.go` (not `_test.go`),
//!   as goose globs them. The version is the text before the first `_`, a
//!   positive integer (`strconv.ParseInt`, so `001` and `+1` are version
//!   1). A `.sql` name without one is malformed, as in goose's CLI; a `.go`
//!   file without one is a helper goose skips. Other files and folders are
//!   ignored, so the SchemaHouse files live in the folder
//!   ([`SidecarLocation::Folder`]; KTD10: goose only globs `*.sql` and
//!   `*.go`, and SchemaHouse never writes either).
//! - **Go migrations:** goose would run a versioned `.go` migration too, and
//!   SchemaHouse never runs project code, so the whole folder is unsupported,
//!   naming the first one in version order (R4, AE6).
//! - **Units:** one per `.sql` file in numeric version order (`order_key` is
//!   the version zero-padded to 20 digits, `id` the version in decimal).
//!   Two files with one version are malformed, naming both.
//! - **Parsing** ([`parse_migration`], goose's state machine): an annotation
//!   is a line that starts with `--` (after trimming) and contains `+goose`;
//!   it must not be indented, and its command (`Up`, `Down`,
//!   `StatementBegin`, `StatementEnd`, `NO TRANSACTION`, `ENVSUB ON`,
//!   `ENVSUB OFF`) is matched case-insensitively. `up_sql` is the text from
//!   the `Up` line to the `Down` line (or the end of the file), exactly as on
//!   disk, so the annotations stay in it as SQL comments (KTD11) and the
//!   down section is never applied or fingerprinted. A leading BOM is
//!   ignored.
//! - **Transactions:** `NO TRANSACTION` anywhere in the file makes the unit
//!   non-transactional.
//! - **ENVSUB:** a unit whose up section has an `ENVSUB ON` region carries
//!   [`Substitution::goose`] (KTD7); the regions are rendered between the
//!   adapter and the engine. An `ENVSUB` annotation before the `Up` line
//!   still covers the section, so `up_sql` then starts at the first such
//!   annotation. Values are never read from `.env` files (A8).
//!
//! Not reproduced: goose's check that every statement ends with `;`.
//! Statement splitting stays with the engine's client (KTD11), which runs a
//! final statement without one.
//!
//! Dialect hints: `GOOSE_DRIVER` and the scheme of a URL-shaped
//! `GOOSE_DBSTRING` from `.env*` and compose files (goose loads `.env` by
//! default), then the `DATABASE_URL` scheme and compose database images,
//! through [`crate::env_hints`]; no value but a driver name or scheme is
//! kept.

use std::collections::BTreeMap;
use std::path::Path;

use crate::adapter::{
    Confidence, DialectHint, DialectHints, HintOrigin, HintStrength, MigrationAdapter,
    MigrationUnit, SchemaDump, SidecarLocation,
};
use crate::env_hints::{self, FoundSetting, KeySet, SettingKey};
use crate::error::AdapterError;
use crate::layouts::is_goose_folder;
use crate::paths::{EntryKind, FolderEntry, MAX_UNITS, SourceFolder, add_migration_bytes};
use crate::substitution::Substitution;

/// Adapter id written to `schemahouse.toml`.
pub const GOOSE_ID: &str = "goose";

/// The settings read for dialect hints: goose's own, then `DATABASE_URL`.
const HINT_KEYS: KeySet = &[
    SettingKey::GooseDriver,
    SettingKey::GooseDbString,
    SettingKey::MigrateDatabaseUrl,
];

/// The goose SQL adapter. Stateless.
#[derive(Debug, Clone, Copy, Default)]
pub struct GooseAdapter;

/// A file goose collects, by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Sql,
    Go,
}

/// The kind of file goose would collect (`*.sql`, `*.go` but not
/// `_test.go`), or `None`.
pub fn file_kind(name: &str) -> Option<FileKind> {
    if name.ends_with(".sql") {
        Some(FileKind::Sql)
    } else if name.ends_with(".go") && !name.ends_with("_test.go") {
        Some(FileKind::Go)
    } else {
        None
    }
}

/// goose's `NumericComponent`: the positive integer before the first `_`.
pub fn parse_version(name: &str) -> Result<i64, &'static str> {
    let Some((head, _)) = name.split_once('_') else {
        return Err("has no '_' after a version number");
    };
    let version: i64 = head
        .parse()
        .map_err(|_| "does not start with a version number goose can read")?;
    if version < 1 {
        return Err("has a version below 1");
    }
    Ok(version)
}

/// A migration file's up section as goose applies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMigration {
    /// From the `Up` annotation (or an earlier `ENVSUB` annotation) to the
    /// `Down` annotation or the end of the file, as on disk.
    pub up_sql: String,
    /// `false` when the file has a `NO TRANSACTION` annotation anywhere.
    pub transactional: bool,
    /// The up section has an `ENVSUB ON` region.
    pub envsub: bool,
}

/// Why goose would refuse a migration file. Lines are 1-based; no SQL text
/// is repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("goose requires the migration to start with a '-- +goose Up' annotation")]
    MissingUp,
    #[error(
        "line {0}: statements before the '-- +goose Up' annotation; goose requires the \
         migration to start with it"
    )]
    StatementsBeforeUp(usize),
    #[error("line {0}: duplicate '-- +goose Up' annotations")]
    DuplicateUp(usize),
    #[error(
        "line {0}: '-- +goose Down' must come once, after '-- +goose Up' and outside a \
         StatementBegin block"
    )]
    MisplacedDown(usize),
    #[error(
        "line {0}: '-- +goose StatementBegin' must be defined after '-- +goose Up' or \
         '-- +goose Down' annotation, outside another block"
    )]
    MisplacedStatementBegin(usize),
    #[error("line {0}: '-- +goose StatementEnd' must be defined after '-- +goose StatementBegin'")]
    MisplacedStatementEnd(usize),
    #[error("missing '-- +goose StatementEnd' annotation")]
    MissingStatementEnd,
    #[error("line {0}: a '+goose' annotation has leading whitespace, which goose rejects")]
    LeadingWhitespace(usize),
    #[error(
        "line {0}: not an annotation goose accepts (Up, Down, StatementBegin, StatementEnd, \
         NO TRANSACTION, ENVSUB ON, ENVSUB OFF)"
    )]
    UnknownAnnotation(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Annotation {
    Up,
    Down,
    StatementBegin,
    StatementEnd,
    NoTransaction,
    EnvsubOn,
    EnvsubOff,
}

/// goose's `extractAnnotation` for a line that starts with `--` (after
/// trimming) and contains `+goose`. `line` has no line terminator.
fn annotation(line: &str, n: usize) -> Result<Annotation, ParseError> {
    if line.starts_with([' ', '\t']) {
        return Err(ParseError::LeadingWhitespace(n));
    }
    let cmd = line.replace("--", "").replacen("+goose", "", 1);
    if cmd.contains("+goose") {
        return Err(ParseError::UnknownAnnotation(n));
    }
    Ok(match cmd.trim().to_ascii_lowercase().as_str() {
        "up" => Annotation::Up,
        "down" => Annotation::Down,
        "statementbegin" => Annotation::StatementBegin,
        "statementend" => Annotation::StatementEnd,
        "no transaction" => Annotation::NoTransaction,
        "envsub on" => Annotation::EnvsubOn,
        "envsub off" => Annotation::EnvsubOff,
        _ => return Err(ParseError::UnknownAnnotation(n)),
    })
}

/// Where goose's parser is in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Start,
    Up,
    UpBlock,
    Down,
    DownBlock,
}

/// Parses a migration file's text as goose does (see the module docs).
pub fn parse_migration(contents: &str) -> Result<ParsedMigration, ParseError> {
    let text = sh_model::strip_bom(contents);
    let mut state = State::Start;
    let mut transactional = true;
    let mut envsub = false;
    // Where `up_sql` starts: the first ENVSUB annotation before `Up`, else
    // the `Up` line.
    let mut first_envsub: Option<usize> = None;
    let mut up_start = 0;
    let mut up_end = text.len();
    let mut offset = 0;
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        let n = i + 1;
        let at = offset;
        offset += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let trimmed = line.trim();
        if !(trimmed.starts_with("--") && line.contains("+goose")) {
            if state == State::Start && !trimmed.is_empty() && !trimmed.starts_with("--") {
                return Err(ParseError::StatementsBeforeUp(n));
            }
            continue;
        }
        match annotation(line, n)? {
            Annotation::Up => {
                if state != State::Start {
                    return Err(ParseError::DuplicateUp(n));
                }
                state = State::Up;
                up_start = first_envsub.unwrap_or(at);
            }
            Annotation::Down => {
                if state != State::Up {
                    return Err(ParseError::MisplacedDown(n));
                }
                state = State::Down;
                up_end = at;
            }
            Annotation::StatementBegin => {
                state = match state {
                    State::Up => State::UpBlock,
                    State::Down => State::DownBlock,
                    _ => return Err(ParseError::MisplacedStatementBegin(n)),
                };
            }
            Annotation::StatementEnd => {
                state = match state {
                    State::UpBlock => State::Up,
                    State::DownBlock => State::Down,
                    _ => return Err(ParseError::MisplacedStatementEnd(n)),
                };
            }
            Annotation::NoTransaction => transactional = false,
            a @ (Annotation::EnvsubOn | Annotation::EnvsubOff) => {
                let on = a == Annotation::EnvsubOn;
                match state {
                    State::Start => {
                        first_envsub.get_or_insert(at);
                        envsub |= on;
                    }
                    State::Up | State::UpBlock => envsub |= on,
                    State::Down | State::DownBlock => {}
                }
            }
        }
    }
    match state {
        State::Start => Err(ParseError::MissingUp),
        State::UpBlock | State::DownBlock => Err(ParseError::MissingStatementEnd),
        State::Up | State::Down => Ok(ParsedMigration {
            up_sql: text[up_start..up_end].to_string(),
            transactional,
            envsub,
        }),
    }
}

impl MigrationAdapter for GooseAdapter {
    fn id(&self) -> &'static str {
        GOOSE_ID
    }

    fn display_name(&self) -> &'static str {
        "goose"
    }

    /// `High` when a numbered `.sql` file holds `-- +goose Up` (the layout
    /// table's goose marker); otherwise `NotDetected`.
    fn detect(&self, folder: &SourceFolder) -> Confidence {
        if is_goose_folder(folder) {
            Confidence::High
        } else {
            Confidence::NotDetected
        }
    }

    /// `detect` is the goose row's marker, so the layout table recognizes
    /// every folder it detects.
    fn detects_only_recognized(&self) -> bool {
        true
    }

    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        // Resolve links first: escaping ones are refused, folders skipped.
        let mut files: Vec<(FileKind, FolderEntry)> = Vec::new();
        for entry in folder.entries()? {
            if !matches!(entry.kind, EntryKind::File | EntryKind::Symlink) {
                continue;
            }
            let Some(kind) = file_kind(&entry.name) else {
                continue;
            };
            if folder.is_dir_link(&entry)? {
                continue;
            }
            files.push((kind, entry));
        }
        files.sort_by(|a, b| a.1.name.cmp(&b.1.name));

        // A versioned Go migration refuses the whole folder (R4).
        let go = files
            .iter()
            .filter(|(kind, _)| *kind == FileKind::Go)
            .filter_map(|(_, e)| parse_version(&e.name).ok().map(|v| (v, e)))
            .min_by_key(|(v, _)| *v);
        if let Some((_, entry)) = go {
            return Err(AdapterError::Unsupported {
                path: entry.path.clone(),
                reason: format!(
                    "{} is a Go migration; goose would run it too, and SchemaHouse doesn't \
                     run code, so it can't build this folder",
                    entry.name
                ),
            });
        }

        // Names and duplicate versions, before reading anything.
        let mut by_version: BTreeMap<i64, FolderEntry> = BTreeMap::new();
        for (kind, entry) in files {
            if kind != FileKind::Sql {
                continue;
            }
            let version = parse_version(&entry.name).map_err(|why| AdapterError::Malformed {
                reason: format!(
                    "{why}; goose fails on .sql files it cannot version (name it \
                     <version>_<name>.sql or move it out of the folder)"
                ),
                path: entry.path.clone(),
            })?;
            if let Some(first) = by_version.get(&version) {
                return Err(AdapterError::Malformed {
                    reason: format!(
                        "has the same version {version} as {}; goose fails on duplicate \
                         versions (rename one of {} and {})",
                        first.name, first.name, entry.name
                    ),
                    path: entry.path,
                });
            }
            if by_version.len() >= MAX_UNITS {
                return Err(AdapterError::TooMany {
                    what: "migration files",
                    limit: MAX_UNITS as u64,
                });
            }
            by_version.insert(version, entry);
        }

        let mut units = Vec::with_capacity(by_version.len());
        let mut total: u64 = 0;
        for (version, entry) in by_version {
            let sql = folder.read_migration_file(&entry.path)?;
            add_migration_bytes(&mut total, &sql)?;
            let parsed = parse_migration(&sql).map_err(|e| AdapterError::Malformed {
                path: entry.path.clone(),
                reason: e.to_string(),
            })?;
            units.push(
                MigrationUnit::new(
                    version.to_string(),
                    format!("{version:020}"),
                    entry.path,
                    parsed.up_sql,
                    parsed.transactional,
                )
                .with_substitution(parsed.envsub.then(Substitution::goose)),
            );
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
        let mut found = env_hints::collect_project_files(folder, HINT_KEYS);
        out.problems.extend(found.problems);

        // goose's own settings first, then DATABASE_URL.
        found
            .settings
            .sort_by_key(|s| HINT_KEYS.iter().position(|k| *k == s.key));
        for FoundSetting {
            path,
            key,
            kind,
            line,
        } in found.settings
        {
            // goose itself never reads DATABASE_URL.
            let strength = match key {
                SettingKey::GooseDriver | SettingKey::GooseDbString => HintStrength::Definitive,
                _ => HintStrength::Strong,
            };
            out.push_db_kind(
                path,
                kind,
                strength,
                |file| match key {
                    SettingKey::GooseDriver => HintOrigin::DriverSetting { file },
                    _ => HintOrigin::UrlScheme { file },
                },
                Some(format!(
                    "line {line}: {} names a database goose does not know (value not shown)",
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
        tracing::debug!(
            hints = out.hints.len(),
            problems = out.problems.len(),
            "goose dialect hints"
        );
        out
    }

    /// goose only collects `*.sql` and `*.go`, so the SchemaHouse files stay
    /// next to the migrations.
    fn sidecar_location(&self, _folder: &SourceFolder) -> SidecarLocation {
        SidecarLocation::Folder
    }

    /// Every file goose collects: a new `.sql` or `.go` file can add a unit
    /// or refuse the folder.
    fn is_migration_file(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| file_kind(n).is_some())
    }

    /// goose keeps no schema dump; parse-only replays the units.
    fn schema_dump(&self, _folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_follow_parse_int() {
        assert_eq!(parse_version("00001_a.sql"), Ok(1));
        assert_eq!(parse_version("+7_a.sql"), Ok(7));
        assert_eq!(parse_version("20240101120000_a.sql"), Ok(20240101120000));
        assert!(parse_version("0_a.sql").is_err());
        assert!(parse_version("-3_a.sql").is_err());
        assert!(parse_version("a_1.sql").is_err());
        assert!(parse_version("1.sql").is_err());
        assert!(parse_version("9223372036854775808_a.sql").is_err());
    }

    #[test]
    fn annotation_commands() {
        assert_eq!(annotation("-- +goose Up", 1), Ok(Annotation::Up));
        assert_eq!(annotation("--+goose   UP  ", 1), Ok(Annotation::Up));
        assert_eq!(
            annotation("-- +goose NO TRANSACTION", 1),
            Ok(Annotation::NoTransaction)
        );
        assert_eq!(
            annotation("-- +goose no  transaction", 3),
            Err(ParseError::UnknownAnnotation(3))
        );
        assert_eq!(
            annotation("\t-- +goose Up", 2),
            Err(ParseError::LeadingWhitespace(2))
        );
    }

    #[test]
    fn up_sql_runs_from_the_up_line_to_the_down_line() {
        let p = parse_migration("-- header\n-- +goose Up\nA;\n-- +goose Down\nB;\n").unwrap();
        assert_eq!(p.up_sql, "-- +goose Up\nA;\n");
        let p = parse_migration("-- +goose Up\nA;").unwrap();
        assert_eq!(p.up_sql, "-- +goose Up\nA;");
        assert!(p.transactional && !p.envsub);
    }
}
