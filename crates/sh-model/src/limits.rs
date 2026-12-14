//! Resource caps for untrusted input (KTD17), applied on every load and save.
//!
//! Anything over a limit is rejected with an [`Error`]; nothing panics.
//! Coordinates are the one exception: they are clamped, not rejected.

use std::io::Read;
use std::path::Path;

use crate::diagram::{DiagramDoc, SuppressionObject};
use crate::error::{Error, Result};
use crate::ident::QualifiedName;
use crate::schema::SchemaModel;
use crate::snapshot::Snapshot;

/// Largest `schemahouse.toml` accepted (16 MiB).
pub const MAX_DIAGRAM_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Largest `schemahouse.snapshot.json` accepted (64 MiB; big schemas
/// produce large pretty JSON).
pub const MAX_SNAPSHOT_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Identifiers: schema, table, column, constraint, index, type and enum
/// labels, area/note ids, adapter id, image reference, unit ids (1 KiB).
pub const MAX_IDENT_BYTES: usize = 1024;
/// Free text: comments, notes, data types, defaults, expressions, details,
/// fingerprints, versions (64 KiB).
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
/// Large text: view definitions and embedded DDL (8 MiB).
pub const MAX_LARGE_TEXT_BYTES: usize = 8 * 1024 * 1024;

/// Tables (and views) in one model or document.
pub const MAX_TABLES: usize = 50_000;
/// Columns in one table.
pub const MAX_COLUMNS_PER_TABLE: usize = 30_000;
/// Columns summed over all tables.
pub const MAX_TOTAL_COLUMNS: usize = 2_000_000;
/// Foreign keys, unique constraints, check constraints or indexes on one
/// table (each kind separately).
pub const MAX_CONSTRAINTS_PER_TABLE: usize = 10_000;
/// Columns named in one key or index.
pub const MAX_KEY_COLUMNS: usize = 1_000;
/// Schemas, enums, composite types (each).
pub const MAX_TYPES: usize = 50_000;
/// Labels in one enum or fields in one composite type.
pub const MAX_TYPE_MEMBERS: usize = 10_000;
/// Unrepresented objects.
pub const MAX_UNREPRESENTED: usize = 200_000;
/// Migration units in `built_from`.
pub const MAX_UNITS: usize = 100_000;
/// Areas or notes in a document (each).
pub const MAX_AREAS: usize = 10_000;
pub const MAX_NOTES: usize = 10_000;
/// Tables one note can be attached to.
pub const MAX_NOTE_TABLES: usize = 1_000;
/// Lint suppressions on one table.
pub const MAX_SUPPRESSIONS_PER_TABLE: usize = 10_000;
/// Lint rule switches (`[lint.rules."<id>"]`) in a document.
pub const MAX_LINT_RULES: usize = 1_000;

/// Viewpoints (`[viewpoints."<id>"]`) in a document.
pub const MAX_VIEWPOINTS: usize = 1_000;
/// Member tables in one viewpoint.
pub const MAX_VIEWPOINT_TABLES: usize = 10_000;

/// Coordinate clamp range, in canvas units.
pub const COORD_MIN: i32 = -1_000_000;
pub const COORD_MAX: i32 = 1_000_000;

/// Deepest JSON nesting accepted. This is enforced by `serde_json`'s
/// built-in recursion limit (128 levels, so 127 is the deepest that parses);
/// a test pins it so a dependency change cannot silently remove the guard.
/// Our own snapshot types nest far less deeply than this.
pub const MAX_JSON_DEPTH: usize = 127;

/// Clamps a coordinate into [`COORD_MIN`]..=[`COORD_MAX`].
pub fn clamp_coord(v: i64) -> i32 {
    v.clamp(i64::from(COORD_MIN), i64::from(COORD_MAX)) as i32
}

/// Clamps a width/height into `0..=COORD_MAX`.
pub fn clamp_size(v: i64) -> i32 {
    v.clamp(0, i64::from(COORD_MAX)) as i32
}

/// Whether `color` is `#` followed by 3, 4, 6 or 8 hex digits.
pub fn is_valid_color(color: &str) -> bool {
    match color.strip_prefix('#') {
        Some(hex) => {
            matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
        }
        None => false,
    }
}

/// Reads at most `max` bytes of `path`, failing with
/// [`Error::FileTooLarge`] instead of reading a bigger file.
pub fn read_file_capped(path: &Path, max: u64) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path).map_err(|e| Error::io(path, e))?;
    let len = file.metadata().map_err(|e| Error::io(path, e))?.len();
    if len > max {
        return Err(Error::FileTooLarge {
            limit: max,
            actual: len,
        });
    }
    let mut buf = Vec::with_capacity(len as usize);
    file.take(max + 1)
        .read_to_end(&mut buf)
        .map_err(|e| Error::io(path, e))?;
    if buf.len() as u64 > max {
        return Err(Error::FileTooLarge {
            limit: max,
            actual: buf.len() as u64,
        });
    }
    Ok(buf)
}

/// Fails with [`Error::FileTooLarge`] when `text` is over `max` bytes.
pub fn check_size(text: &str, max: u64) -> Result<()> {
    if text.len() as u64 > max {
        return Err(Error::FileTooLarge {
            limit: max,
            actual: text.len() as u64,
        });
    }
    Ok(())
}

/// Validates every cap on a diagram document.
pub fn check_diagram(doc: &DiagramDoc) -> Result<()> {
    let src = &doc.source;
    if src.adapter.is_empty() {
        return Err(Error::Invalid("[source] adapter is empty".into()));
    }
    ident(&src.adapter, || "[source] adapter".into())?;
    if let Some(image) = &src.image {
        ident(image, || "[source] image".into())?;
    }
    if let Some(ddl) = &src.ddl {
        len(ddl, MAX_LARGE_TEXT_BYTES, || "[source] ddl".into())?;
    }
    if let Some(dbml) = &src.dbml {
        if src.ddl.is_some() {
            return Err(Error::Invalid(
                "[source] ddl and [source] dbml cannot both be set".into(),
            ));
        }
        dbml_file_name(dbml)?;
    }

    count(
        doc.lint.disabled_rules.len(),
        MAX_LINT_RULES,
        "lint rule settings",
    )?;
    for rule in &doc.lint.disabled_rules {
        non_empty_id(rule, "lint rule")?;
    }

    count(doc.schemas.len(), MAX_TYPES, "schemas")?;
    for name in doc.schemas.keys() {
        ident(name, || "schema name".into())?;
    }

    count(doc.tables.len(), MAX_TABLES, "tables")?;
    for (qn, t) in &doc.tables {
        qname(qn, "table")?;
        let at = || format!("table {}", short(&qn.to_string()));
        color(t.color.as_deref(), &at)?;
        if let Some(area) = &t.area {
            ident(area, || format!("{} area", at()))?;
        }
        if let Some(note) = &t.note {
            len(note, MAX_TEXT_BYTES, || format!("{} note", at()))?;
        }
        count(
            t.suppress.len(),
            MAX_SUPPRESSIONS_PER_TABLE,
            "suppressions on one table",
        )?;
        for (key, s) in &t.suppress {
            non_empty_id(&key.rule, "suppression rule")?;
            let sat = || format!("{} suppression {}", at(), short(&key.rule));
            match &key.object {
                SuppressionObject::Table => {}
                SuppressionObject::Columns(cols) => {
                    if cols.is_empty() || cols.iter().any(String::is_empty) {
                        return Err(Error::Invalid(format!("{} has an empty column", sat())));
                    }
                    idents(cols, || format!("{} columns", sat()))?;
                }
                SuppressionObject::Index(name) => {
                    if name.is_empty() {
                        return Err(Error::Invalid(format!("{} has an empty index", sat())));
                    }
                    ident(name, || format!("{} index", sat()))?;
                }
            }
            len(&s.reason, MAX_TEXT_BYTES, || format!("{} reason", sat()))?;
        }
    }

    count(doc.areas.len(), MAX_AREAS, "areas")?;
    for (id, a) in &doc.areas {
        non_empty_id(id, "area")?;
        let at = || format!("area {}", short(id));
        ident(&a.label, || format!("{} label", at()))?;
        color(a.color.as_deref(), &at)?;
    }

    count(doc.notes.len(), MAX_NOTES, "notes")?;
    for (id, n) in &doc.notes {
        non_empty_id(id, "note")?;
        let at = || format!("note {}", short(id));
        len(&n.text, MAX_TEXT_BYTES, || format!("{} text", at()))?;
        color(n.color.as_deref(), &at)?;
        count(n.tables.len(), MAX_NOTE_TABLES, "tables attached to a note")?;
        for qn in &n.tables {
            qname(qn, "note table")?;
        }
    }

    count(doc.viewpoints.len(), MAX_VIEWPOINTS, "viewpoints")?;
    for (id, v) in &doc.viewpoints {
        non_empty_id(id, "viewpoint")?;
        let at = || format!("viewpoint {}", short(id));
        ident(&v.name, || format!("{} name", at()))?;
        count(
            v.tables.len(),
            MAX_VIEWPOINT_TABLES,
            "tables in one viewpoint",
        )?;
        for qn in v.tables.keys() {
            qname(qn, "viewpoint table")?;
        }
    }
    Ok(())
}

/// Validates every cap on a snapshot.
pub fn check_snapshot(snap: &Snapshot) -> Result<()> {
    let p = &snap.provenance;
    if let Some(d) = &p.image_digest {
        ident(d, || "provenance image_digest".into())?;
    }
    len(&p.introspector_version, MAX_TEXT_BYTES, || {
        "provenance introspector_version".into()
    })?;
    count(snap.built_from.len(), MAX_UNITS, "built_from units")?;
    for b in &snap.built_from {
        ident(&b.unit_id, || "built_from unit_id".into())?;
        ident(&b.fingerprint, || "built_from fingerprint".into())?;
    }
    check_schema(&snap.schema)
}

/// Validates every cap on a schema model, and that map keys match the
/// names stored in their values.
pub fn check_schema(model: &SchemaModel) -> Result<()> {
    count(model.schemas.len(), MAX_TYPES, "schemas")?;
    for s in &model.schemas {
        ident(s, || "schema name".into())?;
    }

    count(model.tables.len(), MAX_TABLES, "tables")?;
    let mut total_columns = 0usize;
    for (key, t) in &model.tables {
        qname(key, "table")?;
        if key != &t.name {
            return Err(Error::Invalid(format!(
                "table stored under {} is named {}",
                short(&key.to_string()),
                short(&t.name.to_string())
            )));
        }
        let at = || format!("table {}", short(&key.to_string()));
        opt_len(t.comment.as_deref(), MAX_TEXT_BYTES, || {
            format!("{} comment", at())
        })?;
        opt_len(t.view_definition.as_deref(), MAX_LARGE_TEXT_BYTES, || {
            format!("{} view definition", at())
        })?;

        count(
            t.columns.len(),
            MAX_COLUMNS_PER_TABLE,
            "columns in one table",
        )?;
        total_columns += t.columns.len();
        count(total_columns, MAX_TOTAL_COLUMNS, "columns")?;
        for c in &t.columns {
            ident(&c.name, || format!("{} column name", at()))?;
            let cat = || format!("{} column {}", at(), short(&c.name));
            len(&c.data_type, MAX_TEXT_BYTES, || format!("{} type", cat()))?;
            opt_len(c.default.as_deref(), MAX_TEXT_BYTES, || {
                format!("{} default", cat())
            })?;
            opt_len(c.generated.as_deref(), MAX_TEXT_BYTES, || {
                format!("{} generated", cat())
            })?;
            opt_len(c.comment.as_deref(), MAX_TEXT_BYTES, || {
                format!("{} comment", cat())
            })?;
        }

        if let Some(pk) = &t.primary_key {
            opt_ident(pk.name.as_deref(), || format!("{} primary key name", at()))?;
            idents(&pk.columns, || format!("{} primary key", at()))?;
        }
        count(
            t.foreign_keys.len(),
            MAX_CONSTRAINTS_PER_TABLE,
            "foreign keys",
        )?;
        for fk in &t.foreign_keys {
            opt_ident(fk.name.as_deref(), || format!("{} foreign key name", at()))?;
            idents(&fk.columns, || format!("{} foreign key", at()))?;
            idents(&fk.referenced_columns, || format!("{} foreign key", at()))?;
            qname(&fk.referenced_table, "referenced table")?;
        }
        count(
            t.unique_constraints.len(),
            MAX_CONSTRAINTS_PER_TABLE,
            "unique constraints",
        )?;
        for u in &t.unique_constraints {
            opt_ident(u.name.as_deref(), || format!("{} unique name", at()))?;
            idents(&u.columns, || format!("{} unique constraint", at()))?;
        }
        count(
            t.check_constraints.len(),
            MAX_CONSTRAINTS_PER_TABLE,
            "check constraints",
        )?;
        for c in &t.check_constraints {
            opt_ident(c.name.as_deref(), || format!("{} check name", at()))?;
            len(&c.expression, MAX_TEXT_BYTES, || format!("{} check", at()))?;
        }
        count(t.indexes.len(), MAX_CONSTRAINTS_PER_TABLE, "indexes")?;
        for i in &t.indexes {
            ident(&i.name, || format!("{} index name", at()))?;
            count(i.columns.len(), MAX_KEY_COLUMNS, "index columns")?;
            for c in &i.columns {
                len(c, MAX_TEXT_BYTES, || format!("{} index column", at()))?;
            }
            opt_ident(i.method.as_deref(), || format!("{} index method", at()))?;
            opt_len(i.predicate.as_deref(), MAX_TEXT_BYTES, || {
                format!("{} index predicate", at())
            })?;
        }
    }

    count(model.enums.len(), MAX_TYPES, "enums")?;
    for (key, e) in &model.enums {
        qname(key, "enum")?;
        if key != &e.name {
            return Err(Error::Invalid("enum stored under a different name".into()));
        }
        count(e.values.len(), MAX_TYPE_MEMBERS, "enum values")?;
        idents(&e.values, || format!("enum {}", short(&key.to_string())))?;
    }
    count(model.composites.len(), MAX_TYPES, "composite types")?;
    for (key, c) in &model.composites {
        qname(key, "composite type")?;
        if key != &c.name {
            return Err(Error::Invalid(
                "composite type stored under a different name".into(),
            ));
        }
        count(c.fields.len(), MAX_TYPE_MEMBERS, "composite fields")?;
        for f in &c.fields {
            ident(&f.name, || "composite field name".into())?;
            len(&f.data_type, MAX_TEXT_BYTES, || {
                "composite field type".into()
            })?;
        }
    }

    count(
        model.unrepresented.len(),
        MAX_UNREPRESENTED,
        "unrepresented objects",
    )?;
    for o in &model.unrepresented {
        ident(&o.kind, || "unrepresented object kind".into())?;
        ident(&o.schema, || "unrepresented object schema".into())?;
        ident(&o.name, || "unrepresented object name".into())?;
        if let Some(t) = &o.table {
            qname(t, "unrepresented object table")?;
        }
        opt_len(o.detail.as_deref(), MAX_TEXT_BYTES, || {
            "unrepresented object detail".into()
        })?;
    }
    Ok(())
}

/// Truncates `s` for use inside an error message.
pub(crate) fn short(s: &str) -> String {
    crate::text::truncate_chars(s, 60)
}

fn len(s: &str, limit: usize, field: impl FnOnce() -> String) -> Result<()> {
    if s.len() > limit {
        return Err(Error::StringTooLong {
            field: field(),
            limit,
            actual: s.len(),
        });
    }
    Ok(())
}

fn opt_len(s: Option<&str>, limit: usize, field: impl FnOnce() -> String) -> Result<()> {
    match s {
        Some(s) => len(s, limit, field),
        None => Ok(()),
    }
}

/// Why a name can't be used as a portable file name
/// ([`portable_file_name_problem`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileNameProblem {
    /// A control character or one of `/ \ : * ? " < > |`.
    ForbiddenChar,
    /// The name starts or ends with a dot.
    EdgeDot,
    /// The part before the first dot is a Windows device name (`CON`, `PRN`,
    /// `AUX`, `NUL`, `COM0`-`COM9`, `LPT0`-`LPT9`, any case).
    ReservedDevice,
}

/// The first rule `name` breaks for a plain file name that works on every
/// platform, checked in the order of [`FileNameProblem`]'s variants; `None`
/// when it breaks none. Emptiness, length and suffixes are the caller's.
pub fn portable_file_name_problem(name: &str) -> Option<FileNameProblem> {
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Some(FileNameProblem::ForbiddenChar);
    }
    if name.starts_with('.') || name.ends_with('.') {
        return Some(FileNameProblem::EdgeDot);
    }
    let device = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    let numbered = (device.starts_with("COM") || device.starts_with("LPT"))
        && device.len() == 4
        && device.as_bytes()[3].is_ascii_digit();
    if ["CON", "PRN", "AUX", "NUL"].contains(&device.as_str()) || numbered {
        return Some(FileNameProblem::ReservedDevice);
    }
    None
}

/// A DBML document's `[source] dbml`: a bare file name in the TOML's folder
/// ending in `.dbml`, following the same name rules as scratch documents.
fn dbml_file_name(name: &str) -> Result<()> {
    ident(name, || "[source] dbml".into())?;
    let bad = |why: &str| {
        Err(Error::Invalid(format!(
            "[source] dbml {:?} {why}",
            short(name)
        )))
    };
    if name.is_empty() {
        return bad("is empty");
    }
    if name.trim() != name {
        return bad("must not start or end with whitespace");
    }
    let problem = portable_file_name_problem(name);
    match problem {
        Some(FileNameProblem::ForbiddenChar) => {
            return bad("must be a file name in the same folder, not a path");
        }
        Some(FileNameProblem::EdgeDot) => return bad("must not start or end with a dot"),
        // Reported after the suffix checks, as before.
        Some(FileNameProblem::ReservedDevice) | None => {}
    }
    let lower = name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".dbml") else {
        return bad("must end in .dbml");
    };
    if stem.is_empty() {
        return bad("has an empty file name before .dbml");
    }
    if problem == Some(FileNameProblem::ReservedDevice) {
        return bad("is a reserved device name on Windows");
    }
    Ok(())
}

fn ident(s: &str, field: impl FnOnce() -> String) -> Result<()> {
    len(s, MAX_IDENT_BYTES, field)
}

fn opt_ident(s: Option<&str>, field: impl FnOnce() -> String) -> Result<()> {
    opt_len(s, MAX_IDENT_BYTES, field)
}

fn idents(list: &[String], field: impl Fn() -> String) -> Result<()> {
    count(list.len(), MAX_KEY_COLUMNS, "key columns")?;
    for s in list {
        ident(s, &field)?;
    }
    Ok(())
}

fn qname(qn: &QualifiedName, what: &str) -> Result<()> {
    ident(&qn.schema, || format!("{what} schema name"))?;
    ident(&qn.name, || {
        format!("{what} name in schema {}", short(&qn.schema))
    })
}

fn count(actual: usize, limit: usize, what: &str) -> Result<()> {
    if actual > limit {
        return Err(Error::TooMany {
            what: what.to_string(),
            limit,
            actual,
        });
    }
    Ok(())
}

fn color(c: Option<&str>, at: &dyn Fn() -> String) -> Result<()> {
    match c {
        Some(c) if !is_valid_color(c) => Err(Error::Invalid(format!(
            "{} color `{}` is not #rgb, #rgba, #rrggbb or #rrggbbaa",
            at(),
            short(c)
        ))),
        _ => Ok(()),
    }
}

fn non_empty_id(id: &str, what: &str) -> Result<()> {
    if id.is_empty() {
        return Err(Error::Invalid(format!("{what} id is empty")));
    }
    ident(id, || format!("{what} id"))
}
