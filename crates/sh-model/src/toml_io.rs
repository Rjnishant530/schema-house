//! `schemahouse.toml`: a hand-written deterministic emitter and a
//! `toml`-crate parser (KTD7).
//!
//! Shape (blocks sorted by key, one blank line between blocks, LF, trailing
//! newline, no timestamps):
//!
//! ```toml
//! format_version = 1
//!
//! [source]
//! adapter = "dbmate"
//! dialect = "postgresql"
//!
//! [lint.rules."isolated-table"]
//! enabled = false
//!
//! [schemas."audit"]
//! hidden = true
//!
//! [tables."public"."accounts"]
//! x = 120
//! y = 40
//! collapsed = false
//! color = "#4f7"
//! area = "billing"
//!
//! [[tables."public"."accounts".suppress]]
//! rule = "fk-without-index"
//! columns = ["owner_id"]
//! reason = "Lookups go through the owner."
//!
//! [areas."billing"]
//! x = 0
//! y = 0
//! w = 800
//! h = 600
//! label = "Billing"
//!
//! [notes."n1"]
//! x = 10
//! y = 10
//! w = 200
//! h = 120
//! tables = [{ schema = "public", name = "accounts" }]
//! text = "..."
//!
//! [viewpoints."billing-3f9a"]
//! name = "Billing"
//! viewpoint = true
//!
//! [viewpoints."billing-3f9a".tables."public"."invoices"]
//! x = 120
//! y = 40
//! member = true
//! ```
//!
//! Keys inside a block have a fixed order: `x`/`y` (the most edited lines)
//! come straight after the header and are never the block's last line, so a
//! block inserted next to a moved table never touches the moved lines.
//!
//! Lint settings (schema-lint plan KTD4, KTD5): one `[lint.rules."<id>"]`
//! block per switched-off rule, after `[source]`, sorted by rule id. A
//! table's suppressions follow its block as an array of tables, sorted by
//! rule, then object (none, `columns`, `index`); `reason` is always written,
//! possibly empty. Keeping suppressions next to their table means
//! suppressions on different tables merge cleanly in git, and they follow
//! the table through renames and drops. A document with no lint settings
//! serializes exactly as before these keys existed.
//!
//! Viewpoints (focus-views plan KTD4) come after notes, sorted by id, each
//! header block followed by its member blocks sorted by table. A header
//! ends with a fixed `viewpoint = true` line and a member with a fixed
//! `member = true` line, so the edited lines (`name` on rename, `x`/`y` on
//! a move) are never a block's last line either. Both fixed lines are
//! rejected when false. Member blocks without a header (a hand-resolved
//! conflict can leave them) load with the id as the viewpoint's name. A
//! document without viewpoints serializes exactly as before they existed.
//! Strings containing a newline use multi-line basic strings, and a content
//! line that would look like a git conflict marker has its first character
//! escaped, so SchemaHouse's own output never trips conflict detection.
//!
//! # Format-version policy (KTD1)
//!
//! This policy covers every feature that adds keys to `schemahouse.toml` or
//! `schemahouse.snapshot.json`.
//!
//! 1. `format_version` (line 1) changes only for a breaking change: a key
//!    removed, renamed, or given a new meaning, unit or default. New optional
//!    keys and sections never bump it, and a new key must never change how
//!    existing keys render. A new value for an existing key (a new dialect
//!    id) is not an unknown key: older builds treat it as invalid.
//! 2. A file whose `format_version` is newer than
//!    [`DIAGRAM_FORMAT_VERSION`] is refused ([`Error::FormatVersionTooNew`]).
//! 3. A file at a supported version that holds keys this build does not
//!    know is read leniently ([`from_toml_str_lenient`]): the document this
//!    build understands, plus the unknown key paths. A migration project
//!    shows it read-only with a notice naming the first unknown key; saving
//!    is blocked in the app and refused again by the storage layer. Pasted-SQL
//!    and DBML documents stay strict and are refused with the same "newer
//!    SchemaHouse" message ([`Error::UnknownKeys`]).
//! 4. Unknown keys are never preserved on write, because a file with unknown
//!    keys is never written. The lenient read is for display only: every
//!    writer re-reads the file strictly, refuses to write when that read is
//!    not clean, and conflict sides are parsed strictly.
//! 5. Nothing version- or time-dependent is written (no app version, no
//!    timestamps).
//! 6. The snapshot follows the same policy with its own
//!    [`crate::SNAPSHOT_FORMAT_VERSION`] ([`crate::json_io`]). New snapshot
//!    fields must be optional (`#[serde(default)]`) so newer builds read older
//!    snapshots. A snapshot with unknown fields anywhere is shown read-only and
//!    never re-serialized (and no DBML mirror is written from it), but a fresh
//!    build may replace it: it is derived data.
//!
//! A feature that adds a key adds it to its `Raw*` type here and to the key
//! shape in `known_keys.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde::{Deserialize, Deserializer};

use crate::DIAGRAM_FORMAT_VERSION;
use crate::atomic::{WriteOutcome, write_atomic};
use crate::diagram::{
    Area, DiagramDoc, LintSettings, Note, SchemaLayout, SourceConfig, Suppression, SuppressionKey,
    SuppressionObject, TableLayout, Viewpoint, ViewpointTable,
};
use crate::dialect::Dialect;
use crate::error::{Error, Lenient, Result};
use crate::fingerprint::normalize_for_fingerprint;
use crate::ident::QualifiedName;
use crate::known_keys;
use crate::limits::{self, clamp_coord, clamp_size};

/// Serializes `doc` to the canonical TOML text. Infallible; limits are
/// checked by [`save_diagram`] and on load. Coordinates are clamped.
pub fn to_toml_string(doc: &DiagramDoc) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "format_version = {DIAGRAM_FORMAT_VERSION}");

    out.push_str("\n[source]\n");
    kv_str(&mut out, "adapter", &doc.source.adapter);
    if let Some(d) = doc.source.dialect {
        kv_str(&mut out, "dialect", d.id());
    }
    if let Some(image) = &doc.source.image {
        kv_str(&mut out, "image", image);
    }
    if let Some(ddl) = &doc.source.ddl {
        kv_str(&mut out, "ddl", ddl);
    }
    if let Some(dbml) = &doc.source.dbml {
        kv_str(&mut out, "dbml", dbml);
    }

    for rule in &doc.lint.disabled_rules {
        let _ = writeln!(out, "\n[lint.rules.{}]", quote_key(rule));
        kv_bool(&mut out, "enabled", false);
    }

    for (name, s) in &doc.schemas {
        let _ = writeln!(out, "\n[schemas.{}]", quote_key(name));
        kv_bool(&mut out, "hidden", s.hidden);
    }

    for (qn, t) in &doc.tables {
        let _ = writeln!(
            out,
            "\n[tables.{}.{}]",
            quote_key(&qn.schema),
            quote_key(&qn.name)
        );
        kv_int(&mut out, "x", clamp_coord(i64::from(t.x)));
        kv_int(&mut out, "y", clamp_coord(i64::from(t.y)));
        kv_bool(&mut out, "collapsed", t.collapsed);
        if let Some(c) = &t.color {
            kv_str(&mut out, "color", c);
        }
        if t.hidden {
            kv_bool(&mut out, "hidden", true);
        }
        if let Some(a) = &t.area {
            kv_str(&mut out, "area", a);
        }
        if let Some(n) = &t.note {
            kv_str(&mut out, "note", n);
        }
        for (key, s) in &t.suppress {
            let _ = writeln!(
                out,
                "\n[[tables.{}.{}.suppress]]",
                quote_key(&qn.schema),
                quote_key(&qn.name)
            );
            kv_str(&mut out, "rule", &key.rule);
            match &key.object {
                SuppressionObject::Table => {}
                SuppressionObject::Columns(cols) => {
                    let list: Vec<String> = cols.iter().map(|c| quote_key(c)).collect();
                    let _ = writeln!(out, "columns = [{}]", list.join(", "));
                }
                SuppressionObject::Index(name) => kv_str(&mut out, "index", name),
            }
            kv_str(&mut out, "reason", &s.reason);
        }
    }

    for (id, a) in &doc.areas {
        let _ = writeln!(out, "\n[areas.{}]", quote_key(id));
        kv_int(&mut out, "x", clamp_coord(i64::from(a.x)));
        kv_int(&mut out, "y", clamp_coord(i64::from(a.y)));
        kv_int(&mut out, "w", clamp_size(i64::from(a.w)));
        kv_int(&mut out, "h", clamp_size(i64::from(a.h)));
        kv_str(&mut out, "label", &a.label);
        if let Some(c) = &a.color {
            kv_str(&mut out, "color", c);
        }
    }

    for (id, n) in &doc.notes {
        let _ = writeln!(out, "\n[notes.{}]", quote_key(id));
        kv_int(&mut out, "x", clamp_coord(i64::from(n.x)));
        kv_int(&mut out, "y", clamp_coord(i64::from(n.y)));
        kv_int(&mut out, "w", clamp_size(i64::from(n.w)));
        kv_int(&mut out, "h", clamp_size(i64::from(n.h)));
        if let Some(c) = &n.color {
            kv_str(&mut out, "color", c);
        }
        if !n.tables.is_empty() {
            out.push_str("tables = [");
            for (i, qn) in n.tables.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(
                    out,
                    "{{ schema = {}, name = {} }}",
                    quote_key(&qn.schema),
                    quote_key(&qn.name)
                );
            }
            out.push_str("]\n");
        }
        kv_str(&mut out, "text", &n.text);
    }

    for (id, v) in &doc.viewpoints {
        let id = quote_key(id);
        let _ = writeln!(out, "\n[viewpoints.{id}]");
        kv_str(&mut out, "name", &v.name);
        kv_bool(&mut out, "viewpoint", true);
        for (qn, m) in &v.tables {
            let _ = writeln!(
                out,
                "\n[viewpoints.{id}.tables.{}.{}]",
                quote_key(&qn.schema),
                quote_key(&qn.name)
            );
            kv_int(&mut out, "x", clamp_coord(i64::from(m.x)));
            kv_int(&mut out, "y", clamp_coord(i64::from(m.y)));
            kv_bool(&mut out, "member", true);
        }
    }
    out
}

/// Parses `schemahouse.toml` text. Accepts CRLF / CR line endings and a BOM.
/// Rejects conflict markers, unknown keys, non-integer coordinates, a
/// missing or newer `format_version`, and anything over the KTD17 limits.
/// Integer coordinates outside the clamp range are clamped.
pub fn from_toml_str(text: &str) -> Result<DiagramDoc> {
    let text = prepare(text)?;
    let raw: RawDoc = toml::from_str(&text).map_err(|e| toml_err(&text, e))?;
    let doc = raw.into_doc()?;
    limits::check_diagram(&doc)?;
    Ok(doc)
}

/// Reads `schemahouse.toml` text for display under the format-version
/// policy (KTD1). Like [`from_toml_str`], except that keys this build does
/// not know are skipped and listed in [`Lenient::unknown_keys`] instead of
/// failing the read. Every other problem (conflict markers, a newer
/// `format_version`, a bad value, a missing key, limits) is still an error,
/// even when unknown keys are present too.
pub fn from_toml_str_lenient(text: &str) -> Result<Lenient<DiagramDoc>> {
    let text = prepare(text)?;
    let (raw, unknown_keys) = match toml::from_str::<RawDoc>(&text) {
        Ok(raw) => (raw, Vec::new()),
        Err(e) => {
            let strict = toml_err(&text, e);
            let Ok(table) = toml::from_str::<toml::Table>(&text) else {
                return Err(strict);
            };
            let mut value = toml::Value::Table(table);
            let unknown = known_keys::prune(&known_keys::DIAGRAM, &mut value);
            if unknown.is_empty() {
                return Err(strict);
            }
            // Spans refer to the original text, so none is reported here.
            let raw: RawDoc = value.try_into().map_err(|e: toml::de::Error| {
                Error::Syntax(format!(
                    "invalid schemahouse.toml: {}",
                    limits::short(e.message().trim())
                ))
            })?;
            (raw, unknown)
        }
    };
    let doc = raw.into_doc()?;
    limits::check_diagram(&doc)?;
    Ok(Lenient {
        value: doc,
        unknown_keys,
    })
}

/// The checks both reads run before parsing the document: size, line
/// endings, conflict markers and `format_version`. Returns the
/// LF-normalized text.
fn prepare(text: &str) -> Result<String> {
    limits::check_size(text, limits::MAX_DIAGRAM_FILE_BYTES)?;
    let text = normalize_for_fingerprint(text);
    check_conflict_markers(&text)?;
    let probe: VersionProbe = toml::from_str(&text).map_err(|e| toml_err(&text, e))?;
    check_version(probe.format_version, DIAGRAM_FORMAT_VERSION)?;
    Ok(text)
}

/// Loads and validates `path`. Never writes.
pub fn load_diagram(path: &Path) -> Result<DiagramDoc> {
    let bytes = limits::read_file_capped(path, limits::MAX_DIAGRAM_FILE_BYTES)?;
    let text = String::from_utf8(bytes).map_err(|_| Error::NotUtf8)?;
    from_toml_str(&text)
}

/// Loads `path` leniently ([`from_toml_str_lenient`]). Never writes.
pub fn load_diagram_lenient(path: &Path) -> Result<Lenient<DiagramDoc>> {
    let bytes = limits::read_file_capped(path, limits::MAX_DIAGRAM_FILE_BYTES)?;
    let text = String::from_utf8(bytes).map_err(|_| Error::NotUtf8)?;
    from_toml_str_lenient(&text)
}

/// Validates `doc` and writes it atomically to `path`, skipping the write
/// when the existing file already holds the same text modulo line endings.
pub fn save_diagram(path: &Path, doc: &DiagramDoc) -> Result<WriteOutcome> {
    limits::check_diagram(doc)?;
    let text = to_toml_string(doc);
    limits::check_size(&text, limits::MAX_DIAGRAM_FILE_BYTES)?;
    write_atomic(path, text.as_bytes()).map_err(|e| Error::io(path, e))
}

/// Fails with [`Error::ConflictMarkers`] when any line starts with a git
/// `<<<<<<<` or `>>>>>>>` marker. Expects LF-normalized text.
pub fn check_conflict_markers(text: &str) -> Result<()> {
    for (i, line) in text.split('\n').enumerate() {
        if line.starts_with("<<<<<<<") || line.starts_with(">>>>>>>") {
            return Err(Error::ConflictMarkers { line: i + 1 });
        }
    }
    Ok(())
}

/// Checks a file's `format_version` against the newest one this build
/// reads (`supported`).
pub(crate) fn check_version(found: Option<u64>, supported: u32) -> Result<()> {
    match found {
        None => Err(Error::MissingFormatVersion),
        Some(0) => Err(Error::InvalidFormatVersion("0".into())),
        Some(v) if v > u64::from(supported) => Err(Error::FormatVersionTooNew {
            found: v,
            supported,
        }),
        Some(_) => Ok(()),
    }
}

/// Builds a syntax error from the parser's message plus a line number,
/// without echoing file content (a hostile line could be megabytes long).
fn toml_err(text: &str, e: toml::de::Error) -> Error {
    let at = match e.span() {
        Some(span) => {
            let start = span.start.min(text.len());
            let line = text.as_bytes()[..start]
                .iter()
                .filter(|&&b| b == b'\n')
                .count()
                + 1;
            format!(" (line {line})")
        }
        None => String::new(),
    };
    Error::Syntax(format!(
        "invalid schemahouse.toml{at}: {}",
        limits::short(e.message().trim())
    ))
}

// ---- emitter helpers -------------------------------------------------------

fn kv_int(out: &mut String, key: &str, v: i32) {
    let _ = writeln!(out, "{key} = {v}");
}

fn kv_bool(out: &mut String, key: &str, v: bool) {
    let _ = writeln!(out, "{key} = {v}");
}

fn kv_str(out: &mut String, key: &str, v: &str) {
    out.push_str(key);
    out.push_str(" = ");
    if v.contains('\n') {
        push_multiline(out, v);
    } else {
        out.push_str(&quote_key(v));
    }
    out.push('\n');
}

/// A TOML basic string (`"..."`) with every character TOML requires escaped.
/// Used for keys and single-line values.
fn quote_key(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        push_escaped(&mut out, c);
    }
    out.push('"');
    out
}

/// A multi-line basic string. The newline after the opening `"""` is
/// trimmed by TOML parsers, so the content starts on its own line.
fn push_multiline(out: &mut String, s: &str) {
    out.push_str("\"\"\"\n");
    for (i, line) in s.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let mut chars = line.chars();
        if looks_like_marker(line)
            && let Some(first) = chars.next()
        {
            let _ = write!(out, "\\u{:04X}", u32::from(first));
        }
        for c in chars {
            push_escaped(out, c);
        }
    }
    out.push_str("\"\"\"");
}

fn looks_like_marker(line: &str) -> bool {
    ["<<<<<<<", ">>>>>>>", "=======", "|||||||"]
        .iter()
        .any(|m| line.starts_with(m))
}

fn push_escaped(out: &mut String, c: char) {
    match c {
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\u{8}' => out.push_str("\\b"),
        '\u{c}' => out.push_str("\\f"),
        c if (c as u32) < 0x20 || c == '\u{7f}' => {
            let _ = write!(out, "\\u{:04X}", c as u32);
        }
        c => out.push(c),
    }
}

// ---- parser ----------------------------------------------------------------

#[derive(Deserialize)]
struct VersionProbe {
    #[serde(default, deserialize_with = "de_version")]
    format_version: Option<u64>,
}

fn de_version<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<u64>, D::Error> {
    let v = toml::Value::deserialize(d)?;
    match v {
        toml::Value::Integer(i) if i >= 0 => Ok(Some(i as u64)),
        other => Err(serde::de::Error::custom(format!(
            "format_version must be a positive integer, found {}",
            limits::short(&other.to_string())
        ))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDoc {
    #[allow(dead_code)]
    format_version: u64,
    source: RawSource,
    #[serde(default)]
    lint: RawLint,
    #[serde(default)]
    schemas: BTreeMap<String, RawSchema>,
    #[serde(default)]
    tables: BTreeMap<String, BTreeMap<String, RawTable>>,
    #[serde(default)]
    areas: BTreeMap<String, RawArea>,
    #[serde(default)]
    notes: BTreeMap<String, RawNote>,
    #[serde(default)]
    viewpoints: BTreeMap<String, RawViewpoint>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSource {
    adapter: String,
    #[serde(default)]
    dialect: Option<Dialect>,
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    ddl: Option<String>,
    #[serde(default)]
    dbml: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawLint {
    #[serde(default)]
    rules: BTreeMap<String, RawRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    /// Defaults to on, so a block a newer build writes for another per-rule
    /// setting does not switch the rule off here.
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSuppression {
    rule: String,
    #[serde(default)]
    columns: Option<Vec<String>>,
    #[serde(default)]
    index: Option<String>,
    #[serde(default)]
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSchema {
    #[serde(default)]
    hidden: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTable {
    #[serde(deserialize_with = "de_coord")]
    x: i32,
    #[serde(deserialize_with = "de_coord")]
    y: i32,
    #[serde(default)]
    collapsed: bool,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    area: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    suppress: Vec<RawSuppression>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArea {
    #[serde(deserialize_with = "de_coord")]
    x: i32,
    #[serde(deserialize_with = "de_coord")]
    y: i32,
    #[serde(deserialize_with = "de_size")]
    w: i32,
    #[serde(deserialize_with = "de_size")]
    h: i32,
    #[serde(default)]
    label: String,
    #[serde(default)]
    color: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNote {
    #[serde(deserialize_with = "de_coord")]
    x: i32,
    #[serde(deserialize_with = "de_coord")]
    y: i32,
    #[serde(deserialize_with = "de_size")]
    w: i32,
    #[serde(deserialize_with = "de_size")]
    h: i32,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    tables: Vec<QualifiedName>,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawViewpoint {
    /// Missing when only member blocks survived (KTD4): the id stands in.
    #[serde(default)]
    name: Option<String>,
    #[serde(default = "default_true", deserialize_with = "de_fixed_true")]
    #[allow(dead_code)]
    viewpoint: bool,
    #[serde(default)]
    tables: BTreeMap<String, BTreeMap<String, RawViewpointTable>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawViewpointTable {
    #[serde(deserialize_with = "de_coord")]
    x: i32,
    #[serde(deserialize_with = "de_coord")]
    y: i32,
    #[serde(default = "default_true", deserialize_with = "de_fixed_true")]
    #[allow(dead_code)]
    member: bool,
}

/// A fixed `= true` line (`viewpoint`, `member`); `false` is an error.
fn de_fixed_true<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    if bool::deserialize(d)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom("must be true"))
    }
}

/// Integer coordinate, clamped. Floats (`9e30`) and other types are errors.
fn de_coord<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<i32, D::Error> {
    Ok(clamp_coord(i64::deserialize(d)?))
}

fn de_size<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<i32, D::Error> {
    Ok(clamp_size(i64::deserialize(d)?))
}

impl RawDoc {
    fn into_doc(self) -> Result<DiagramDoc> {
        // Count before building so a hostile file can't make us allocate a
        // huge map first (the TOML is already capped at 16 MiB).
        let table_count: usize = self.tables.values().map(BTreeMap::len).sum();
        if table_count > limits::MAX_TABLES {
            return Err(Error::TooMany {
                what: "tables".into(),
                limit: limits::MAX_TABLES,
                actual: table_count,
            });
        }
        if self.lint.rules.len() > limits::MAX_LINT_RULES {
            return Err(Error::TooMany {
                what: "lint rule settings".into(),
                limit: limits::MAX_LINT_RULES,
                actual: self.lint.rules.len(),
            });
        }
        let disabled_rules = self
            .lint
            .rules
            .into_iter()
            .filter(|(_, r)| !r.enabled)
            .map(|(id, _)| id)
            .collect();
        let mut tables = BTreeMap::new();
        for (schema, by_name) in self.tables {
            for (name, t) in by_name {
                let qn = QualifiedName {
                    schema: schema.clone(),
                    name,
                };
                let suppress = suppressions(&qn, t.suppress)?;
                tables.insert(
                    qn,
                    TableLayout {
                        x: t.x,
                        y: t.y,
                        collapsed: t.collapsed,
                        color: t.color,
                        hidden: t.hidden,
                        area: t.area,
                        note: t.note,
                        suppress,
                    },
                );
            }
        }
        let schemas = self
            .schemas
            .into_iter()
            .map(|(k, s)| (k, SchemaLayout { hidden: s.hidden }))
            .collect();
        let areas = self
            .areas
            .into_iter()
            .map(|(k, a)| {
                (
                    k,
                    Area {
                        x: a.x,
                        y: a.y,
                        w: a.w,
                        h: a.h,
                        label: a.label,
                        color: a.color,
                    },
                )
            })
            .collect();
        let mut notes = BTreeMap::new();
        for (k, n) in self.notes {
            if n.tables.len() > limits::MAX_NOTE_TABLES {
                return Err(Error::TooMany {
                    what: "tables attached to a note".into(),
                    limit: limits::MAX_NOTE_TABLES,
                    actual: n.tables.len(),
                });
            }
            let note = Note {
                x: n.x,
                y: n.y,
                w: n.w,
                h: n.h,
                color: n.color,
                tables: n.tables.into_iter().collect::<BTreeSet<_>>(),
                text: n.text,
            };
            notes.insert(k, note);
        }
        let viewpoints = viewpoints(self.viewpoints)?;
        Ok(DiagramDoc {
            source: SourceConfig {
                adapter: self.source.adapter,
                dialect: self.source.dialect,
                image: self.source.image,
                ddl: self.source.ddl,
                dbml: self.source.dbml,
            },
            lint: LintSettings { disabled_rules },
            schemas,
            tables,
            areas,
            notes,
            viewpoints,
        })
    }
}

/// The `[viewpoints]` blocks, counted before anything is built.
fn viewpoints(raw: BTreeMap<String, RawViewpoint>) -> Result<BTreeMap<String, Viewpoint>> {
    if raw.len() > limits::MAX_VIEWPOINTS {
        return Err(Error::TooMany {
            what: "viewpoints".into(),
            limit: limits::MAX_VIEWPOINTS,
            actual: raw.len(),
        });
    }
    let mut out = BTreeMap::new();
    for (id, v) in raw {
        let count: usize = v.tables.values().map(BTreeMap::len).sum();
        if count > limits::MAX_VIEWPOINT_TABLES {
            return Err(Error::TooMany {
                what: "tables in one viewpoint".into(),
                limit: limits::MAX_VIEWPOINT_TABLES,
                actual: count,
            });
        }
        let mut tables = BTreeMap::new();
        for (schema, by_name) in v.tables {
            for (name, m) in by_name {
                tables.insert(
                    QualifiedName {
                        schema: schema.clone(),
                        name,
                    },
                    ViewpointTable { x: m.x, y: m.y },
                );
            }
        }
        let name = v.name.unwrap_or_else(|| id.clone());
        out.insert(id, Viewpoint { name, tables });
    }
    Ok(out)
}

/// A table's `suppress` array as a map. An entry naming both `columns` and
/// `index`, or a finding suppressed twice, is an error: picking one would
/// silently drop the other.
fn suppressions(
    table: &QualifiedName,
    raw: Vec<RawSuppression>,
) -> Result<BTreeMap<SuppressionKey, Suppression>> {
    if raw.len() > limits::MAX_SUPPRESSIONS_PER_TABLE {
        return Err(Error::TooMany {
            what: "suppressions on one table".into(),
            limit: limits::MAX_SUPPRESSIONS_PER_TABLE,
            actual: raw.len(),
        });
    }
    let at = || format!("table {}", limits::short(&table.to_string()));
    let mut out = BTreeMap::new();
    for s in raw {
        let object = match (s.columns, s.index) {
            (None, None) => SuppressionObject::Table,
            (Some(cols), None) => SuppressionObject::Columns(cols),
            (None, Some(index)) => SuppressionObject::Index(index),
            (Some(_), Some(_)) => {
                return Err(Error::Invalid(format!(
                    "{} suppression names both columns and an index",
                    at()
                )));
            }
        };
        let key = SuppressionKey {
            rule: s.rule,
            object,
        };
        if out.contains_key(&key) {
            return Err(Error::Invalid(format!(
                "{} suppresses {} twice",
                at(),
                limits::short(&key.to_string())
            )));
        }
        out.insert(key, Suppression { reason: s.reason });
    }
    Ok(out)
}
