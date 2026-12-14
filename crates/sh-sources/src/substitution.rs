//! Throwaway values for placeholders (R10, R11, R14, KTD7).
//!
//! Some tools fill values into a migration before running it: Flyway
//! replaces `${name}` placeholders, goose expands environment variables
//! inside `-- +goose ENVSUB ON` regions. An adapter describes that with a
//! [`Substitution`] on each [`MigrationUnit`]; the unit's `up_sql` stays the
//! committed text, so its fingerprint never follows the values (R11).
//! Rendering happens between the adapter and the engine, for executed and
//! parse-only builds alike (R14):
//!
//! ```text
//! required_values(units)            names that need a throwaway value
//! render_all(units, values, env)    rendered SQL per unit, or NeedsValues
//! ```
//!
//! A value comes, in order, from the project itself ([`Substitution::defined`],
//! Flyway `placeholders.*`), from SchemaHouse's fixed built-ins (Flyway
//! `flyway:*`), or from the developer's local throwaway values. goose
//! values are never read from `.env` files (A8): only defaults written in
//! the SQL and local values count.
//!
//! Values are rendered into the applied SQL, so they can reach the engine,
//! its error messages and the saved schema (KTD5). Errors here name
//! placeholders and lines, never values.

use std::collections::{BTreeMap, BTreeSet};

use sh_model::Dialect;

use crate::adapter::MigrationUnit;
use crate::error::AdapterError;

/// Placeholder rendering for one unit (KTD7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Substitution {
    pub syntax: PlaceholderSyntax,
    /// Values the project defines (Flyway `placeholders.*`), used without
    /// asking and ahead of built-ins and local values.
    pub defined: BTreeMap<String, String>,
}

/// Which placeholder syntax a tool uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaceholderSyntax {
    /// `prefix name suffix` anywhere in the script, on one line; names
    /// match case as written. `flyway:*` built-ins are supplied.
    Flyway {
        prefix: String,
        suffix: String,
        /// The configured `defaultSchema`, else the first of `schemas`.
        default_schema: Option<String>,
    },
    /// goose: `${VAR}`, `$VAR`, `${VAR:-default}`, `${VAR-default}` and
    /// `${VAR:offset[:length]}`, only between `-- +goose ENVSUB ON` and
    /// `-- +goose ENVSUB OFF`. `$$` is a literal `$`.
    GooseEnvsub,
}

/// Flyway's placeholder settings, as an adapter read them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlywayPlaceholders {
    /// `placeholderReplacement`; `false` leaves every script literal.
    pub replacement: bool,
    /// `placeholderPrefix`, default `${`.
    pub prefix: String,
    /// `placeholderSuffix`, default `}`.
    pub suffix: String,
    /// `defaultSchema`, else the first of `schemas`.
    pub default_schema: Option<String>,
    /// `placeholders.*`.
    pub values: BTreeMap<String, String>,
}

impl Default for FlywayPlaceholders {
    fn default() -> Self {
        FlywayPlaceholders {
            replacement: true,
            prefix: "${".into(),
            suffix: "}".into(),
            default_schema: None,
            values: BTreeMap::new(),
        }
    }
}

impl Substitution {
    /// goose `ENVSUB` regions. No project-defined values (A8).
    pub fn goose() -> Self {
        Substitution {
            syntax: PlaceholderSyntax::GooseEnvsub,
            defined: BTreeMap::new(),
        }
    }

    /// Flyway placeholders; `None` when replacement is turned off (or the
    /// prefix or suffix is empty, which Flyway cannot match either).
    pub fn flyway(config: FlywayPlaceholders) -> Option<Self> {
        if !config.replacement || config.prefix.is_empty() || config.suffix.is_empty() {
            return None;
        }
        Some(Substitution {
            syntax: PlaceholderSyntax::Flyway {
                prefix: config.prefix,
                suffix: config.suffix,
                default_schema: config.default_schema,
            },
            defined: config.values,
        })
    }
}

/// The throwaway database a script is rendered for, for built-ins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderEnv {
    pub dialect: Dialect,
    /// The throwaway database's name (`flyway:database`).
    pub database: String,
    /// The user migrations run as (`flyway:user`).
    pub user: String,
    /// The opened folder's name (`flyway:workingDirectory`).
    pub working_directory: String,
}

/// The fixed `flyway:timestamp`, so rebuilds are reproducible.
pub const FLYWAY_TIMESTAMP: &str = "2000-01-01 00:00:00";

/// The Flyway built-ins SchemaHouse supplies.
pub const FLYWAY_BUILTINS: [&str; 8] = [
    "flyway:defaultSchema",
    "flyway:database",
    "flyway:user",
    "flyway:filename",
    "flyway:table",
    "flyway:environment",
    "flyway:workingDirectory",
    "flyway:timestamp",
];

/// Why a unit could not be rendered.
#[derive(Debug, thiserror::Error)]
pub enum SubstitutionError {
    /// Placeholders with no value from the project, the built-ins or the
    /// local values. Sorted, without duplicates.
    #[error("values are needed for {}", names.join(", "))]
    NeedsValues { names: Vec<String> },
    /// A placeholder form the tool does not accept.
    #[error(transparent)]
    Adapter(#[from] AdapterError),
}

/// Whether any unit carries a [`Substitution`].
pub fn uses_substitution(units: &[MigrationUnit]) -> bool {
    units.iter().any(|u| u.substitution.is_some())
}

/// Every placeholder name that needs a local throwaway value: not defined
/// by the project, not a built-in, and without a default in the SQL.
/// Sorted, without duplicates. Fails on a malformed placeholder.
pub fn required_values(units: &[MigrationUnit]) -> Result<Vec<String>, AdapterError> {
    let mut missing = BTreeSet::new();
    for unit in units {
        expand(unit, &Lookup::Required, &mut missing)?;
    }
    Ok(missing.into_iter().collect())
}

/// `unit`'s SQL with every placeholder replaced. `values` are the local
/// throwaway values. A unit without a [`Substitution`] is returned as is.
pub fn render(
    unit: &MigrationUnit,
    values: &BTreeMap<String, String>,
    env: &RenderEnv,
) -> Result<String, SubstitutionError> {
    let mut missing = BTreeSet::new();
    let sql = expand(unit, &Lookup::Render { values, env }, &mut missing)?;
    if missing.is_empty() {
        Ok(sql)
    } else {
        Err(SubstitutionError::NeedsValues {
            names: missing.into_iter().collect(),
        })
    }
}

/// [`render`] for every unit, in order. Missing names are collected over
/// all units first, so one [`SubstitutionError::NeedsValues`] lists them
/// all.
pub fn render_all(
    units: &[MigrationUnit],
    values: &BTreeMap<String, String>,
    env: &RenderEnv,
) -> Result<Vec<String>, SubstitutionError> {
    let lookup = Lookup::Render { values, env };
    let mut missing = BTreeSet::new();
    let mut out = Vec::with_capacity(units.len());
    for unit in units {
        out.push(expand(unit, &lookup, &mut missing)?);
    }
    if missing.is_empty() {
        Ok(out)
    } else {
        Err(SubstitutionError::NeedsValues {
            names: missing.into_iter().collect(),
        })
    }
}

/// Where values come from.
enum Lookup<'a> {
    /// Collecting names that need a local value: project values and
    /// built-ins count as known, local values are not consulted.
    Required,
    Render {
        values: &'a BTreeMap<String, String>,
        env: &'a RenderEnv,
    },
}

/// Resolves names for one unit.
struct Resolver<'a> {
    unit: &'a MigrationUnit,
    sub: &'a Substitution,
    lookup: &'a Lookup<'a>,
}

impl Resolver<'_> {
    /// The value of `name`, or `None` when it needs a local value that is
    /// not there.
    fn value(&self, name: &str) -> Option<String> {
        if let Some(v) = self.sub.defined.get(name) {
            return Some(v.clone());
        }
        if let PlaceholderSyntax::Flyway { default_schema, .. } = &self.sub.syntax
            && FLYWAY_BUILTINS.contains(&name)
        {
            return Some(match self.lookup {
                Lookup::Required => String::new(),
                Lookup::Render { env, .. } => {
                    flyway_builtin(name, self.unit, default_schema.as_deref(), env)
                }
            });
        }
        match self.lookup {
            Lookup::Required => None,
            Lookup::Render { values, .. } => values.get(name).cloned(),
        }
    }
}

fn flyway_builtin(
    name: &str,
    unit: &MigrationUnit,
    default_schema: Option<&str>,
    env: &RenderEnv,
) -> String {
    match name {
        "flyway:defaultSchema" => default_schema
            .map(str::to_string)
            .unwrap_or_else(|| dialect_default_schema(env)),
        "flyway:database" => env.database.clone(),
        "flyway:user" => env.user.clone(),
        "flyway:filename" => unit
            .source_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        "flyway:table" => "flyway_schema_history".into(),
        "flyway:environment" => "default".into(),
        "flyway:workingDirectory" => env.working_directory.clone(),
        "flyway:timestamp" => FLYWAY_TIMESTAMP.into(),
        _ => String::new(),
    }
}

/// The schema unqualified objects land in on the throwaway database.
fn dialect_default_schema(env: &RenderEnv) -> String {
    match env.dialect {
        Dialect::PostgreSql | Dialect::CockroachDb => "public".into(),
        Dialect::SqlServer => "dbo".into(),
        Dialect::Sqlite => "main".into(),
        Dialect::Oracle => env.user.clone(),
        Dialect::MySql | Dialect::MariaDb | Dialect::ClickHouse => env.database.clone(),
    }
}

/// Renders `unit`, adding names without a value to `missing` (they are
/// left as written in the output).
fn expand(
    unit: &MigrationUnit,
    lookup: &Lookup<'_>,
    missing: &mut BTreeSet<String>,
) -> Result<String, AdapterError> {
    let Some(sub) = &unit.substitution else {
        return Ok(unit.up_sql.clone());
    };
    let r = Resolver { unit, sub, lookup };
    match &sub.syntax {
        PlaceholderSyntax::Flyway { prefix, suffix, .. } => {
            Ok(expand_flyway(&unit.up_sql, prefix, suffix, &r, missing))
        }
        PlaceholderSyntax::GooseEnvsub => expand_goose(&unit.up_sql, &r, missing),
    }
}

fn expand_flyway(
    sql: &str,
    prefix: &str,
    suffix: &str,
    r: &Resolver<'_>,
    missing: &mut BTreeSet<String>,
) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(start) = rest.find(prefix) {
        out.push_str(&rest[..start]);
        let after = &rest[start + prefix.len()..];
        let line_end = after.find('\n').unwrap_or(after.len());
        match after[..line_end].find(suffix) {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match r.value(name) {
                    Some(v) => out.push_str(&v),
                    None => {
                        missing.insert(name.to_string());
                        out.push_str(&rest[start..start + prefix.len() + end + suffix.len()]);
                    }
                }
                rest = &after[end + suffix.len()..];
            }
            _ => {
                out.push_str(prefix);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `Some(true)` for `-- +goose ENVSUB ON`, `Some(false)` for `OFF`
/// (case-insensitive, as goose reads annotations).
fn envsub_annotation(line: &str) -> Option<bool> {
    let cmd = line.trim().strip_prefix("--")?.trim_start();
    let cmd = cmd.strip_prefix("+goose")?.trim().to_ascii_lowercase();
    match cmd.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["envsub", "on"] => Some(true),
        ["envsub", "off"] => Some(false),
        _ => None,
    }
}

fn expand_goose(
    sql: &str,
    r: &Resolver<'_>,
    missing: &mut BTreeSet<String>,
) -> Result<String, AdapterError> {
    let mut out = String::with_capacity(sql.len());
    let mut on = false;
    for (i, line) in sql.split_inclusive('\n').enumerate() {
        if let Some(state) = envsub_annotation(line) {
            on = state;
            out.push_str(line);
        } else if on {
            expand_goose_line(line, r, missing, &mut out).map_err(|()| {
                AdapterError::Malformed {
                    path: r.unit.source_path.clone(),
                    reason: format!(
                        "line {}: unsupported ENVSUB expression; goose accepts ${{VAR}}, $VAR, \
                     ${{VAR:-default}}, ${{VAR-default}} and ${{VAR:offset:length}}",
                        i + 1
                    ),
                }
            })?;
        } else {
            out.push_str(line);
        }
    }
    Ok(out)
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Length in bytes of the variable name at the start of `s` (0 = none).
fn name_len(s: &str) -> usize {
    match s.chars().next() {
        Some(c) if is_name_start(c) => s.find(|c| !is_name_char(c)).unwrap_or(s.len()),
        _ => 0,
    }
}

/// One goose expression after its name inside `${...}`.
enum Form<'a> {
    Plain,
    /// `:-default`: used when unset or empty.
    DefaultIfEmpty(&'a str),
    /// `-default`: used when unset.
    DefaultIfUnset(&'a str),
    Substring(usize, Option<usize>),
}

fn parse_form(spec: &str) -> Result<Form<'_>, ()> {
    if spec.is_empty() {
        return Ok(Form::Plain);
    }
    if let Some(d) = spec.strip_prefix(":-") {
        return Ok(Form::DefaultIfEmpty(d));
    }
    if let Some(d) = spec.strip_prefix('-') {
        return Ok(Form::DefaultIfUnset(d));
    }
    let Some(range) = spec.strip_prefix(':') else {
        return Err(());
    };
    let number = |s: &str| -> Result<usize, ()> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        s.parse().map_err(|_| ())
    };
    match range.split_once(':') {
        Some((offset, length)) => Ok(Form::Substring(number(offset)?, Some(number(length)?))),
        None => Ok(Form::Substring(number(range)?, None)),
    }
}

fn expand_goose_line(
    line: &str,
    r: &Resolver<'_>,
    missing: &mut BTreeSet<String>,
    out: &mut String,
) -> Result<(), ()> {
    let mut rest = line;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(tail) = after.strip_prefix('$') {
            out.push('$');
            rest = tail;
        } else if let Some(inner) = after.strip_prefix('{') {
            let close = inner.find('}').ok_or(())?;
            let body = &inner[..close];
            let n = name_len(body);
            if n == 0 {
                return Err(());
            }
            let name = &body[..n];
            let form = parse_form(&body[n..])?;
            let written = &rest[pos..pos + 2 + close + 1];
            match goose_value(name, form, r) {
                Some(v) => out.push_str(&v),
                None => {
                    missing.insert(name.to_string());
                    out.push_str(written);
                }
            }
            rest = &inner[close + 1..];
        } else {
            let n = name_len(after);
            if n == 0 {
                out.push('$');
                rest = after;
                continue;
            }
            let name = &after[..n];
            match r.value(name) {
                Some(v) => out.push_str(&v),
                None => {
                    missing.insert(name.to_string());
                    out.push_str(&rest[pos..pos + 1 + n]);
                }
            }
            rest = &after[n..];
        }
    }
    out.push_str(rest);
    Ok(())
}

fn goose_value(name: &str, form: Form<'_>, r: &Resolver<'_>) -> Option<String> {
    let value = r.value(name);
    match form {
        Form::Plain => value,
        Form::DefaultIfEmpty(d) => Some(value.filter(|v| !v.is_empty()).unwrap_or(d.into())),
        Form::DefaultIfUnset(d) => Some(value.unwrap_or(d.into())),
        Form::Substring(offset, length) => value.map(|v| {
            let chars = v.chars().skip(offset);
            match length {
                Some(l) => chars.take(l).collect(),
                None => chars.collect(),
            }
        }),
    }
}
