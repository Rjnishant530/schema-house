//! The Flyway SQL adapter (U8; R1, R2, R4, R6 to R14, AE2, AE7).
//!
//! Reads one Flyway location the way `flyway migrate` runs it on an empty
//! database. Behavior was checked on 2026-12-09 against the Flyway OSS 11.20
//! CLI (`flyway/flyway:11` image, PostgreSQL 17) and Flyway's
//! `MigrationVersion`, `ResolvedMigrationComparator`, `ResourceNameParser`
//! and callback event list (Apache-2.0):
//!
//! - **Location:** the opened folder, read recursively (Flyway scans
//!   locations recursively). The layout table decides it is the location
//!   ([`crate::layouts`]): the single `locations` entry of the nearest
//!   `flyway.toml` (else `flyway.conf`), Flyway's default when unset, or a
//!   folder of Flyway-named scripts with no config above it. Several
//!   locations are unsupported (R6). Links to folders are skipped.
//! - **Names:** `V<version>__<desc>.sql`, `B<version>__<desc>.sql`,
//!   `R__<desc>.sql` and `U<version>__<desc>.sql`, case-sensitive. A version
//!   is digits separated by `.` or `_`. Names Flyway cannot parse
//!   (`Vendor__x.sql`, `R1__x.sql`, `notes.sql`) are skipped, as Flyway does
//!   with its default `validateMigrationNaming = false`. Undo (`U`) scripts
//!   are never applied.
//! - **Order:** versioned scripts by version (numeric parts compared as
//!   integers, trailing zero parts dropped, so `1.1 < 1.10` and
//!   `1.0 == 1`), then repeatables by description, byte order. One version
//!   twice, or one repeatable description twice, is malformed. When `B`
//!   scripts exist, the highest is applied first and versioned scripts at
//!   or below it are skipped, as on a new database.
//! - **Callbacks:** `<event>.sql` and `<event>__<desc>.sql` for the events
//!   `migrate` fires once on an empty database, in Flyway's order:
//!   `beforeValidate`, `afterValidate` (unless `validateOnMigrate = false`),
//!   `createSchema`, `beforeCreateSchema`, `beforeMigrate`, the versioned
//!   scripts, `afterVersioned`, `beforeRepeatables` (only with repeatables),
//!   the repeatables, `afterMigrateApplied`, `afterMigrate`. Callbacks of one
//!   event run by description. They are repeatable units (KTD8).
//!   Per-statement, per-migration and per-connection callbacks
//!   ([`REFUSED_CALLBACKS`]) make the folder unsupported, naming the file.
//!   `skipDefaultCallbacks = true` drops them all.
//! - **Units:** `id` is the file name (callbacks: the path inside the
//!   location, `/`-separated, as one event may have a callback in several
//!   subfolders). Unit ids stay unique because versions and repeatable
//!   descriptions are.
//! - **Transactions:** one per script, unless `<script>.sql.conf` sets
//!   `executeInTransaction=false`. Flyway's `mixed` handling is not
//!   mirrored (KTD11). `placeholderReplacement=false` there turns
//!   placeholders off for that script; `shouldExecute` is unsupported.
//! - **Config** (nearest `flyway.toml` or `flyway.conf`, never build files or
//!   Spring Boot properties, A4): `placeholders.*`, `placeholderPrefix`,
//!   `placeholderSuffix`, `placeholderReplacement` (KTD7), `defaultSchema`
//!   and `schemas` (the preamble), `createSchemas`, `skipDefaultCallbacks`,
//!   `validateOnMigrate`, and the URL scheme. In `flyway.toml` the active
//!   environment is `[flyway] environment` (default `default`, else the only
//!   environment); its `url` and `schemas` are read, and its `flyway`
//!   table overrides `[flyway]`. Settings that change which scripts Flyway
//!   runs (custom prefixes, `target`, `cherryPick`, Java `callbacks`,
//!   `resolvers`, `skipExecutingMigrations`) are unsupported, naming the
//!   key. A value that refers to something resolved at run time (`${env.X}`,
//!   secrets) is never resolved: a placeholder with such a value needs a
//!   throwaway value instead, and such a URL is no evidence.
//! - **Code migrations** (R4): for a location under
//!   `<module>/src/main/resources/<path>`, Java and Kotlin classes in
//!   `<module>/src/main/{java,kotlin}/<path>` named `V<version>__*` or `R__*`
//!   make the folder unsupported, naming the first in Flyway's order.
//! - **Schemas** ([`MigrationAdapter::preamble`]): with `defaultSchema` or
//!   `schemas` on PostgreSQL or CockroachDB, every listed schema is created
//!   (`defaultSchema` first) unless `createSchemas = false`, and every unit
//!   runs with `search_path` set to the default schema, then `"$user",
//!   public`, as Flyway sets it. Other dialects are unsupported.
//! - **Dialect** (KTD12): the scheme of the active environment's `url` (or
//!   `flyway.url`) is definitive; an unsupported database fails
//!   [`MigrationAdapter::units`]. Nothing of the URL but its subprotocol is
//!   read, and user and password are never read.
//! - **SchemaHouse files** sit in the location ([`SidecarLocation::Folder`];
//!   KTD10): Flyway reads only files with the SQL suffix.
//!
//! Context files (KTD14): the config and every `.sql.conf` in the location.
//! The list is taken afresh on every open, so adding or removing a script
//! setting changes the context fingerprint too.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sh_model::Dialect;

use crate::adapter::{
    Confidence, DialectHints, HintOrigin, HintStrength, MigrationAdapter, MigrationUnit, Preamble,
    SchemaDump, SidecarLocation, WatchMode,
};
use crate::env_hints::{DbKind, classify_jdbc_url};
use crate::error::AdapterError;
use crate::layouts::{Recognition, Tool, flyway_config_file, recognize};
use crate::paths::{
    EntryKind, FolderEntry, MAX_DIR_ENTRIES, MAX_UNITS, SourceFolder, add_migration_bytes,
};
use crate::project_files::{KeyValues, parse_key_values, parse_toml};
use crate::substitution::{FlywayPlaceholders, Substitution};

/// Adapter id written to `schemahouse.toml`.
pub const FLYWAY_ID: &str = "flyway";

/// Callback events that run more than once per migrate (per statement, per
/// migration, per connection). SchemaHouse does not emulate them.
pub const REFUSED_CALLBACKS: &[&str] = &[
    "beforeConnect",
    "afterConnect",
    "beforeEachMigrate",
    "afterEachMigrate",
    "afterEachMigrateError",
    "beforeEachMigrateStatement",
    "afterEachMigrateStatement",
    "afterEachMigrateStatementError",
];

/// Where a script runs in a migrate on an empty database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    BeforeValidate,
    AfterValidate,
    CreateSchema,
    BeforeCreateSchema,
    BeforeMigrate,
    Versioned,
    AfterVersioned,
    BeforeRepeatables,
    Repeatable,
    AfterMigrateApplied,
    AfterMigrate,
}

/// Callback events `migrate` fires once on an empty database.
const CALLBACKS: &[(&str, Phase)] = &[
    ("beforeValidate", Phase::BeforeValidate),
    ("afterValidate", Phase::AfterValidate),
    ("createSchema", Phase::CreateSchema),
    ("beforeCreateSchema", Phase::BeforeCreateSchema),
    ("beforeMigrate", Phase::BeforeMigrate),
    ("afterVersioned", Phase::AfterVersioned),
    ("beforeRepeatables", Phase::BeforeRepeatables),
    ("afterMigrateApplied", Phase::AfterMigrateApplied),
    ("afterMigrate", Phase::AfterMigrate),
];

/// Settings that change which scripts Flyway runs, with the value that
/// changes nothing (`None`: any value is unsupported).
const UNSUPPORTED_SETTINGS: &[(&str, Option<&str>)] = &[
    ("sqlMigrationPrefix", Some("V")),
    ("sqlMigrationSeparator", Some("__")),
    ("sqlMigrationSuffixes", Some(".sql")),
    ("repeatableSqlMigrationPrefix", Some("R")),
    ("baselineMigrationPrefix", Some("B")),
    ("undoSqlMigrationPrefix", Some("U")),
    ("target", Some("latest")),
    ("skipExecutingMigrations", Some("false")),
    ("cherryPick", None),
    ("callbacks", None),
    ("callbackLocations", None),
    ("resolvers", None),
];

/// The Flyway SQL adapter. Stateless.
#[derive(Debug, Clone, Copy, Default)]
pub struct FlywayAdapter;

// ------------------------------------------------------------------ names

/// A Flyway version: numeric parts without leading zeros, trailing zero
/// parts dropped. Ordered numerically part by part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version(Vec<String>);

impl Version {
    /// Flyway's `MigrationVersion.fromVersion`: digits separated by `.` or
    /// `_`. `None` when it is not one.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = Vec::new();
        for part in text.split(['.', '_']) {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let trimmed = part.trim_start_matches('0');
            parts.push(if trimmed.is_empty() { "0" } else { trimmed }.to_string());
        }
        while parts.last().is_some_and(|p| p == "0") {
            parts.pop();
        }
        Some(Version(parts))
    }

    /// Byte-sortable form: each part as its two-digit length and digits.
    fn order_key(&self) -> Option<String> {
        let mut out = String::new();
        for (i, part) in self.0.iter().enumerate() {
            if part.len() > 99 {
                return None;
            }
            if i > 0 {
                out.push('.');
            }
            out.push_str(&format!("{:02}{part}", part.len()));
        }
        Some(out)
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        for (a, b) in self.0.iter().zip(&other.0) {
            match a.len().cmp(&b.len()).then_with(|| a.cmp(b)) {
                Ordering::Equal => {}
                o => return o,
            }
        }
        self.0.len().cmp(&other.0.len())
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.is_empty() {
            f.write_str("0")
        } else {
            f.write_str(&self.0.join("."))
        }
    }
}

/// What a script name means to Flyway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptName {
    Versioned(Version),
    Baseline(Version),
    Undo,
    Repeatable(String),
    /// A callback of an event `migrate` fires once (`event`, description).
    Callback(&'static str, String),
    /// A callback of an event SchemaHouse refuses.
    RefusedCallback(String),
}

/// Flyway's reading of a file name with the default settings, or `None`
/// for a name Flyway skips. `suffix` is `.sql` for scripts, `.java` or
/// `.kt` for class names.
pub fn parse_name(name: &str, suffix: &str) -> Option<ScriptName> {
    let stem = name.strip_suffix(suffix)?;
    let (head, desc) = match stem.split_once("__") {
        Some((head, desc)) => (head, Some(desc)),
        None => (stem, None),
    };
    if let Some(&(event, _)) = CALLBACKS.iter().find(|(e, _)| *e == head) {
        return Some(ScriptName::Callback(
            event,
            desc.unwrap_or_default().to_string(),
        ));
    }
    if REFUSED_CALLBACKS.contains(&head) {
        return Some(ScriptName::RefusedCallback(head.to_string()));
    }
    let desc = desc?;
    let mut chars = head.chars();
    let prefix = chars.next()?;
    let version = chars.as_str();
    match prefix {
        'R' if version.is_empty() => Some(ScriptName::Repeatable(desc.to_string())),
        'V' | 'B' | 'U' => {
            let v = Version::parse(version)?;
            Some(match prefix {
                'V' => ScriptName::Versioned(v),
                'B' => ScriptName::Baseline(v),
                _ => ScriptName::Undo,
            })
        }
        _ => None,
    }
}

// ------------------------------------------------------------------ config

/// The Flyway settings SchemaHouse follows, read from the nearest config.
#[derive(Debug, Clone)]
struct Settings {
    /// The config file, if any.
    file: Option<PathBuf>,
    placeholders: FlywayPlaceholders,
    default_schema: Option<String>,
    schemas: Vec<String>,
    create_schemas: bool,
    skip_default_callbacks: bool,
    validate_on_migrate: bool,
    /// The decisive URL's database; `None` without a usable URL. The URL
    /// itself is never kept.
    database: Option<DbKind>,
    /// A setting that changes which scripts Flyway runs.
    unsupported_key: Option<&'static str>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            file: None,
            placeholders: FlywayPlaceholders::default(),
            default_schema: None,
            schemas: Vec::new(),
            create_schemas: true,
            skip_default_callbacks: false,
            validate_on_migrate: true,
            database: None,
            unsupported_key: None,
        }
    }
}

/// One config value as text (TOML arrays joined with `,`). `None` for a
/// table.
fn toml_text(v: &toml::Value) -> Option<String> {
    match v {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Boolean(b) => Some(b.to_string()),
        toml::Value::Integer(i) => Some(i.to_string()),
        toml::Value::Float(f) => Some(f.to_string()),
        toml::Value::Array(items) => Some(
            items
                .iter()
                .filter_map(toml_text)
                .collect::<Vec<_>>()
                .join(","),
        ),
        toml::Value::Datetime(d) => Some(d.to_string()),
        toml::Value::Table(_) => None,
    }
}

/// A value resolved by Flyway at run time (`${env.X}`, a secret
/// resolver): SchemaHouse never resolves it.
fn is_reference(value: &str) -> bool {
    value.contains("${")
}

/// Uniform access to `flyway.toml` and `flyway.conf`.
enum Source {
    Toml {
        flyway: toml::Table,
        /// The active environment's `flyway` table (overrides `flyway`).
        env_flyway: toml::Table,
        env: toml::Table,
    },
    Conf(KeyValues),
}

impl Source {
    fn get(&self, key: &str) -> Option<String> {
        match self {
            Source::Toml {
                flyway, env_flyway, ..
            } => env_flyway
                .get(key)
                .or_else(|| flyway.get(key))
                .and_then(toml_text),
            Source::Conf(kv) => kv.get(&format!("flyway.{key}")).map(str::to_string),
        }
    }

    fn placeholders(&self) -> BTreeMap<String, String> {
        match self {
            Source::Toml {
                flyway, env_flyway, ..
            } => {
                let mut out = BTreeMap::new();
                for table in [flyway, env_flyway] {
                    if let Some(toml::Value::Table(t)) = table.get("placeholders") {
                        for (k, v) in t {
                            if let Some(v) = toml_text(v) {
                                out.insert(k.clone(), v);
                            }
                        }
                    }
                }
                out
            }
            Source::Conf(kv) => kv
                .with_prefix("flyway.placeholders.")
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    /// The environment-level value of `key` (`url`, `schemas`).
    fn env_value(&self, key: &str) -> Option<String> {
        match self {
            Source::Toml { env, .. } => env.get(key).and_then(toml_text),
            Source::Conf(kv) => kv.get(&format!("flyway.{key}")).map(str::to_string),
        }
    }
}

fn bool_setting(
    source: &Source,
    key: &str,
    default: bool,
    file: &Path,
) -> Result<bool, AdapterError> {
    match source.get(key) {
        None => Ok(default),
        Some(v) => parse_bool(&v).ok_or_else(|| not_a_bool(file, key)),
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    let v = value.trim();
    if v.eq_ignore_ascii_case("true") {
        Some(true)
    } else if v.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

fn not_a_bool(file: &Path, key: &str) -> AdapterError {
    AdapterError::Malformed {
        path: file.to_path_buf(),
        reason: format!("`{key}` is not true or false (value not shown)"),
    }
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

impl Settings {
    fn read(folder: &SourceFolder) -> Result<Self, AdapterError> {
        let Some(file) = flyway_config_file(folder) else {
            return Ok(Settings::default());
        };
        let text = folder.read_repo_file(&file, crate::paths::MAX_PROJECT_FILE_BYTES)?;
        let source = if file.file_name().is_some_and(|n| n == "flyway.toml") {
            let table: toml::Table = parse_toml(&text, &file)?;
            let flyway = match table.get("flyway") {
                Some(toml::Value::Table(t)) => t.clone(),
                _ => toml::Table::new(),
            };
            let envs = match table.get("environments") {
                Some(toml::Value::Table(t)) => t.clone(),
                _ => toml::Table::new(),
            };
            let name = flyway
                .get("environment")
                .and_then(|v| v.as_str())
                .unwrap_or("default");
            let env = match envs.get(name) {
                Some(toml::Value::Table(t)) => t.clone(),
                _ if envs.len() == 1 => envs
                    .values()
                    .next()
                    .and_then(|v| v.as_table())
                    .cloned()
                    .unwrap_or_default(),
                _ => toml::Table::new(),
            };
            let env_flyway = match env.get("flyway") {
                Some(toml::Value::Table(t)) => t.clone(),
                _ => toml::Table::new(),
            };
            Source::Toml {
                flyway,
                env_flyway,
                env,
            }
        } else {
            Source::Conf(parse_key_values(&text))
        };

        let unsupported_key = UNSUPPORTED_SETTINGS.iter().find_map(|&(key, ok)| {
            let value = source.get(key)?;
            let fine = match ok {
                Some(default) => value.trim().eq_ignore_ascii_case(default),
                None => value.trim().is_empty(),
            };
            (!fine).then_some(key)
        });
        let default_schema = source
            .get("defaultSchema")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let schemas = source
            .env_value("schemas")
            .map(|v| split_list(&v))
            .unwrap_or_default();
        let defaults = FlywayPlaceholders::default();
        let placeholders = FlywayPlaceholders {
            replacement: bool_setting(&source, "placeholderReplacement", true, &file)?,
            prefix: source.get("placeholderPrefix").unwrap_or(defaults.prefix),
            suffix: source.get("placeholderSuffix").unwrap_or(defaults.suffix),
            default_schema: default_schema.clone().or_else(|| schemas.first().cloned()),
            values: source
                .placeholders()
                .into_iter()
                .filter(|(_, v)| !is_reference(v))
                .collect(),
        };
        Ok(Settings {
            placeholders,
            default_schema,
            schemas,
            create_schemas: bool_setting(&source, "createSchemas", true, &file)?,
            skip_default_callbacks: bool_setting(&source, "skipDefaultCallbacks", false, &file)?,
            validate_on_migrate: bool_setting(&source, "validateOnMigrate", true, &file)?,
            database: source
                .env_value("url")
                .filter(|url| !is_reference(url))
                .map(|url| classify_jdbc_url(&url)),
            unsupported_key,
            file: Some(file),
        })
    }

    fn file_name(&self) -> String {
        self.file
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// `defaultSchema` first, then `schemas`, without repeats.
    fn schema_list(&self) -> Vec<String> {
        let mut out: Vec<String> = self.default_schema.iter().cloned().collect();
        for s in &self.schemas {
            if !out.contains(s) {
                out.push(s.clone());
            }
        }
        out
    }
}

// ------------------------------------------------------------------ scan

/// A script file found in the location.
#[derive(Debug, Clone)]
struct Script {
    entry: FolderEntry,
    /// Path inside the location, `/`-separated.
    rel: String,
    name: ScriptName,
}

/// Every file below `folder` (recursively, links to folders skipped) whose
/// name ends with `suffix`, with its `/`-separated path inside `folder`.
fn walk(folder: &SourceFolder, suffix: &str) -> Result<Vec<(String, FolderEntry)>, AdapterError> {
    let mut out = Vec::new();
    let mut seen = 0usize;
    let mut stack: Vec<(String, Vec<FolderEntry>)> = vec![(String::new(), folder.entries()?)];
    while let Some((prefix, entries)) = stack.pop() {
        for entry in entries {
            seen += 1;
            if seen > MAX_DIR_ENTRIES {
                return Err(AdapterError::TooMany {
                    what: "files in the location",
                    limit: MAX_DIR_ENTRIES as u64,
                });
            }
            let rel = format!("{prefix}{}", entry.name);
            match entry.kind {
                EntryKind::Dir => {
                    let children = folder.child_entries(&entry.path)?;
                    stack.push((format!("{rel}/"), children));
                }
                EntryKind::File | EntryKind::Symlink if entry.name.ends_with(suffix) => {
                    if folder.is_dir_link(&entry)? {
                        continue;
                    }
                    out.push((rel, entry));
                }
                _ => {}
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn scripts(folder: &SourceFolder) -> Result<Vec<Script>, AdapterError> {
    let mut out = Vec::new();
    for (rel, entry) in walk(folder, ".sql")? {
        if let Some(name) = parse_name(&entry.name, ".sql") {
            out.push(Script { entry, rel, name });
        }
    }
    Ok(out)
}

fn conf_path(script: &Path) -> PathBuf {
    let mut p = script.as_os_str().to_owned();
    p.push(".conf");
    PathBuf::from(p)
}

/// A script's `.sql.conf` settings: `(transactional, placeholders on)`.
fn script_config(folder: &SourceFolder, script: &Path) -> Result<(bool, bool), AdapterError> {
    let path = conf_path(script);
    let text = match folder.read_migration_file(&path) {
        Ok(text) => text,
        Err(AdapterError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            return Ok((true, true));
        }
        Err(e) => return Err(e),
    };
    let kv = parse_key_values(&text);
    if kv.get("shouldExecute").is_some() {
        return Err(AdapterError::Unsupported {
            path,
            reason: "sets `shouldExecute`, which SchemaHouse can't evaluate".into(),
        });
    }
    let flag = |key: &str| match kv.get(key) {
        None => Ok(true),
        Some(v) => parse_bool(v).ok_or_else(|| not_a_bool(&path, key)),
    };
    Ok((
        flag("executeInTransaction")?,
        flag("placeholderReplacement")?,
    ))
}

/// R4: Java or Kotlin migrations Flyway would load from the same package.
fn check_code_migrations(folder: &SourceFolder) -> Result<(), AdapterError> {
    let parts: Vec<&std::ffi::OsStr> = folder.dir().iter().collect();
    let Some(at) = parts
        .windows(3)
        .rposition(|w| w[0] == "src" && w[1] == "main" && w[2] == "resources")
    else {
        return Ok(());
    };
    let module: PathBuf = parts[..at].iter().collect();
    let package: PathBuf = parts[at + 3..].iter().collect();
    let mut found: Vec<(ScriptName, FolderEntry)> = Vec::new();
    for (lang, suffix) in [("java", ".java"), ("kotlin", ".kt")] {
        let dir = module.join("src").join("main").join(lang).join(&package);
        if !folder.resolve_in_repo(&dir).is_ok_and(|p| p.is_dir()) {
            continue;
        }
        let Ok(code) = SourceFolder::open_within(&dir, folder) else {
            continue;
        };
        for (_, entry) in walk(&code, suffix)? {
            if let Some(name @ (ScriptName::Versioned(_) | ScriptName::Repeatable(_))) =
                parse_name(&entry.name, suffix)
            {
                found.push((name, entry));
            }
        }
    }
    let first = found.into_iter().min_by(|a, b| match (&a.0, &b.0) {
        (ScriptName::Versioned(x), ScriptName::Versioned(y)) => x.cmp(y),
        (ScriptName::Versioned(_), _) => Ordering::Less,
        (_, ScriptName::Versioned(_)) => Ordering::Greater,
        (ScriptName::Repeatable(x), ScriptName::Repeatable(y)) => x.cmp(y),
        _ => Ordering::Equal,
    });
    match first {
        None => Ok(()),
        Some((_, entry)) => Err(AdapterError::Unsupported {
            reason: format!(
                "{} is a Java or Kotlin migration; Flyway would run it too, and SchemaHouse \
                 doesn't run code, so it can't build this location",
                entry.name
            ),
            path: entry.path,
        }),
    }
}

fn duplicate(first: &Script, second: &Script, what: String) -> AdapterError {
    AdapterError::Malformed {
        path: second.entry.path.clone(),
        reason: format!(
            "has the same {what} as {}; Flyway fails on this (rename one of {} and {})",
            first.rel, first.rel, second.rel
        ),
    }
}

/// The scripts `migrate` runs on an empty database, in order, each with its
/// phase and order key.
fn plan(folder: &SourceFolder, settings: &Settings) -> Result<Vec<(Script, String)>, AdapterError> {
    let mut versioned: BTreeMap<String, (Version, Script)> = BTreeMap::new();
    let mut baselines: BTreeMap<String, (Version, Script)> = BTreeMap::new();
    let mut repeatables: BTreeMap<String, Script> = BTreeMap::new();
    let mut callbacks: Vec<(Phase, String, Script)> = Vec::new();
    for script in scripts(folder)? {
        match script.name.clone() {
            ScriptName::Undo => {}
            ScriptName::RefusedCallback(event) => {
                return Err(AdapterError::Unsupported {
                    path: script.entry.path,
                    reason: format!(
                        "is a Flyway `{event}` callback, which runs more than once per \
                         migrate; SchemaHouse can't mirror it yet"
                    ),
                });
            }
            ScriptName::Callback(event, desc) => {
                let phase = CALLBACKS
                    .iter()
                    .find(|(e, _)| *e == event)
                    .map(|(_, p)| *p)
                    .unwrap_or(Phase::AfterMigrate);
                callbacks.push((phase, desc, script));
            }
            ScriptName::Repeatable(desc) => {
                if let Some(first) = repeatables.get(&desc) {
                    return Err(duplicate(first, &script, format!("description `{desc}`")));
                }
                repeatables.insert(desc, script);
            }
            ScriptName::Versioned(v) | ScriptName::Baseline(v) => {
                let key = v.order_key().ok_or_else(|| AdapterError::Malformed {
                    path: script.entry.path.clone(),
                    reason: "has a version part longer than 99 digits".into(),
                })?;
                let map = if matches!(script.name, ScriptName::Baseline(_)) {
                    &mut baselines
                } else {
                    &mut versioned
                };
                if let Some((_, first)) = map.get(&key) {
                    return Err(duplicate(first, &script, format!("version {v}")));
                }
                map.insert(key, (v, script));
            }
        }
        if versioned.len() + repeatables.len() + callbacks.len() > MAX_UNITS {
            return Err(AdapterError::TooMany {
                what: "migration files",
                limit: MAX_UNITS as u64,
            });
        }
    }

    // A baseline replaces every version at or below it.
    let mut ordered_versions: Vec<(String, Script)> = Vec::new();
    if let Some((key, (base, script))) = baselines.into_iter().next_back() {
        ordered_versions.push((key, script));
        ordered_versions.extend(
            versioned
                .into_iter()
                .filter(|(_, (v, _))| *v > base)
                .map(|(k, (_, s))| (k, s)),
        );
    } else {
        ordered_versions.extend(versioned.into_iter().map(|(k, (_, s))| (k, s)));
    }
    if ordered_versions.is_empty() && repeatables.is_empty() {
        return Err(AdapterError::NoMigrations {
            folder: folder.dir().to_path_buf(),
        });
    }

    let key = |phase: Phase, rest: &str| format!("{:02}:{rest}", phase as u8);
    let mut out: Vec<(Script, String)> = Vec::new();
    for (k, s) in ordered_versions {
        out.push((s, key(Phase::Versioned, &k)));
    }
    let any_repeatable = !repeatables.is_empty();
    for (desc, s) in repeatables {
        out.push((s, key(Phase::Repeatable, &desc)));
    }
    if !settings.skip_default_callbacks {
        for (phase, desc, s) in callbacks {
            let skipped = match phase {
                Phase::BeforeValidate | Phase::AfterValidate => !settings.validate_on_migrate,
                Phase::BeforeRepeatables => !any_repeatable,
                _ => false,
            };
            if !skipped {
                let rest = format!("{desc}\u{0}{}", s.rel);
                out.push((s, key(phase, &rest)));
            }
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(out)
}

/// Fails when the layout table refuses the folder as Flyway (several
/// locations, R6).
fn check_recognition(folder: &SourceFolder) -> Result<(), AdapterError> {
    match recognize(folder) {
        Some(Recognition::Refused(r)) if r.tool == Tool::Flyway => Err(AdapterError::Unsupported {
            path: folder.dir().to_path_buf(),
            reason: r.reason,
        }),
        _ => Ok(()),
    }
}

/// `"name"`, with embedded quotes doubled.
fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl MigrationAdapter for FlywayAdapter {
    fn id(&self) -> &'static str {
        FLYWAY_ID
    }

    fn display_name(&self) -> &'static str {
        "Flyway"
    }

    /// `High` when the layout table reads the folder as Flyway; otherwise
    /// `NotDetected`.
    fn detect(&self, folder: &SourceFolder) -> Confidence {
        match recognize(folder) {
            Some(Recognition::Supported {
                tool: Tool::Flyway, ..
            }) => Confidence::High,
            _ => Confidence::NotDetected,
        }
    }

    /// `detect` is its layout-table row.
    fn detects_only_recognized(&self) -> bool {
        true
    }

    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        check_recognition(folder)?;
        let settings = Settings::read(folder)?;
        let config = || settings.file.clone().unwrap_or_default();
        match settings.database {
            Some(DbKind::Unsupported(database)) => {
                return Err(AdapterError::UnsupportedDialect {
                    path: config(),
                    database,
                });
            }
            Some(DbKind::Supported(_) | DbKind::Unrecognized) | None => {}
        }
        if let Some(key) = settings.unsupported_key {
            return Err(AdapterError::Unsupported {
                path: config(),
                reason: format!(
                    "{} sets `{key}`, which changes the scripts Flyway runs; SchemaHouse \
                     can't follow it yet",
                    settings.file_name()
                ),
            });
        }
        check_code_migrations(folder)?;

        let mut units = Vec::new();
        let mut total: u64 = 0;
        for (script, order_key) in plan(folder, &settings)? {
            let (transactional, replace) = script_config(folder, &script.entry.path)?;
            let sql = folder.read_migration_file(&script.entry.path)?;
            add_migration_bytes(&mut total, &sql)?;
            let (id, repeatable) = match &script.name {
                ScriptName::Callback(..) => (script.rel.clone(), true),
                ScriptName::Repeatable(_) => (script.entry.name.clone(), true),
                _ => (script.entry.name.clone(), false),
            };
            let substitution = if replace {
                Substitution::flyway(settings.placeholders.clone())
            } else {
                None
            };
            units.push(
                MigrationUnit::new(id, order_key, script.entry.path, sql, transactional)
                    .with_repeatable(repeatable)
                    .with_substitution(substitution),
            );
        }
        Ok(units)
    }

    /// The decisive URL's scheme, as a definitive hint.
    fn dialect_hints(&self, folder: &SourceFolder) -> DialectHints {
        let mut out = DialectHints::default();
        match Settings::read(folder) {
            Ok(settings) => {
                if let Some(kind) = settings.database {
                    out.push_db_kind(
                        settings.file.clone().unwrap_or_default(),
                        kind,
                        HintStrength::Definitive,
                        |file| HintOrigin::UrlScheme { file },
                        Some("`url` is not a JDBC URL SchemaHouse knows (value not shown)".into()),
                    );
                }
            }
            Err(e) => out.problems.push(e),
        }
        tracing::debug!(
            hints = out.hints.len(),
            problems = out.problems.len(),
            "flyway dialect hints"
        );
        out
    }

    /// Flyway reads only SQL-suffixed files, so the SchemaHouse files stay
    /// in the location.
    fn sidecar_location(&self, _folder: &SourceFolder) -> SidecarLocation {
        SidecarLocation::Folder
    }

    /// Every `.sql` file and every `.sql.conf` (a script setting added
    /// after the watch started).
    fn is_migration_file(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".sql") || n.ends_with(".sql.conf"))
    }

    /// Flyway keeps no schema dump; parse-only replays the units.
    fn schema_dump(&self, _folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError> {
        Ok(None)
    }

    /// The config file and every `.sql.conf` in the location.
    fn context_files(&self, folder: &SourceFolder) -> Result<Vec<PathBuf>, AdapterError> {
        let mut out: Vec<PathBuf> = flyway_config_file(folder).into_iter().collect();
        out.extend(walk(folder, ".sql.conf")?.into_iter().map(|(_, e)| e.path));
        Ok(out)
    }

    fn watch_mode(&self) -> WatchMode {
        WatchMode::Recursive
    }

    /// With `defaultSchema` or `schemas`: create the schemas and set
    /// `search_path` for every unit, on PostgreSQL and CockroachDB.
    fn preamble(
        &self,
        folder: &SourceFolder,
        dialect: Dialect,
    ) -> Result<Option<Preamble>, AdapterError> {
        let settings = Settings::read(folder)?;
        let schemas = settings.schema_list();
        let Some(first) = schemas.first() else {
            return Ok(None);
        };
        if !matches!(dialect, Dialect::PostgreSql | Dialect::CockroachDb) {
            let key = if settings.default_schema.is_some() {
                "defaultSchema"
            } else {
                "schemas"
            };
            return Err(AdapterError::Unsupported {
                path: settings.file.clone().unwrap_or_default(),
                reason: format!(
                    "{} sets `{key}`; SchemaHouse mirrors Flyway's schema handling only on \
                     PostgreSQL and CockroachDB",
                    settings.file_name()
                ),
            });
        }
        let setup = if settings.create_schemas {
            schemas
                .iter()
                .map(|s| format!("CREATE SCHEMA IF NOT EXISTS {};\n", quote_ident(s)))
                .collect()
        } else {
            String::new()
        };
        Ok(Some(Preamble {
            setup,
            session: format!(
                "SET search_path TO {}, \"$user\", public; ",
                quote_ident(first)
            ),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn version_rules() {
        assert!(v("1.1") < v("1.10"));
        assert!(v("1.2") < v("1.10"));
        assert_eq!(v("1.0"), v("1"));
        assert_eq!(v("1_1"), v("1.1"));
        assert_eq!(v("010"), v("10"));
        assert!(v("1") < v("1.0.1"));
        assert!(v("9") < v("10"));
        assert_eq!(v("1.0.0").to_string(), "1");
        assert!(Version::parse("1.a").is_none());
        assert!(Version::parse("").is_none());
        assert!(Version::parse("1..2").is_none());
        for (a, b) in [("1.1", "1.10"), ("9", "10"), ("1", "1.0.1"), ("2", "10.1")] {
            assert!(
                v(a).order_key().unwrap() < v(b).order_key().unwrap(),
                "{a} {b}"
            );
        }
    }

    #[test]
    fn names() {
        assert_eq!(
            parse_name("V1_1__x.sql", ".sql"),
            Some(ScriptName::Versioned(v("1.1")))
        );
        assert_eq!(
            parse_name("R__Views.sql", ".sql"),
            Some(ScriptName::Repeatable("Views".into()))
        );
        assert_eq!(
            parse_name("afterMigrate.sql", ".sql"),
            Some(ScriptName::Callback("afterMigrate", String::new()))
        );
        assert_eq!(
            parse_name("afterMigrate__x.sql", ".sql"),
            Some(ScriptName::Callback("afterMigrate", "x".into()))
        );
        assert_eq!(
            parse_name("afterEachMigrate.sql", ".sql"),
            Some(ScriptName::RefusedCallback("afterEachMigrate".into()))
        );
        assert_eq!(parse_name("U3__x.sql", ".sql"), Some(ScriptName::Undo));
        assert_eq!(parse_name("R1__x.sql", ".sql"), None);
        assert_eq!(parse_name("Vendor__x.sql", ".sql"), None);
        assert_eq!(parse_name("v1__x.sql", ".sql"), None);
        assert_eq!(parse_name("V1_x.sql", ".sql"), None);
        assert_eq!(
            parse_name("V3__Backfill.java", ".java"),
            Some(ScriptName::Versioned(v("3")))
        );
    }
}
