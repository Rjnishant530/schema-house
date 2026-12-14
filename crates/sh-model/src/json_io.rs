//! `schemahouse.snapshot.json`: sorted, pretty, deterministic JSON (KTD6,
//! KTD7).
//!
//! Object keys are sorted byte-wise by our own printer (independent of
//! `serde_json`'s `preserve_order` feature), indentation is two spaces,
//! line endings are LF and the file ends with a newline. The schema is
//! [normalized](crate::SchemaModel::normalize) before writing.
//!
//! `format_version` follows the policy in [`crate::toml_io`] (KTD1) with its
//! own [`SNAPSHOT_FORMAT_VERSION`]: new fields are optional and never bump
//! it, and a snapshot with fields this build does not know is read
//! leniently ([`from_json_str_lenient`]) for display only.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::SNAPSHOT_FORMAT_VERSION;
use crate::atomic::{WriteOutcome, write_atomic};
use crate::error::{Error, Lenient, Result};
use crate::fingerprint::normalize_for_fingerprint;
use crate::known_keys;
use crate::limits;
use crate::schema::SchemaModel;
use crate::snapshot::{BuiltFrom, Provenance, Snapshot};
use crate::toml_io::{check_conflict_markers, check_version};

#[derive(Serialize)]
struct OutSnapshot<'a> {
    format_version: u32,
    provenance: &'a Provenance,
    built_from: &'a [BuiltFrom],
    schema: &'a SchemaModel,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSnapshot {
    #[allow(dead_code)]
    format_version: u64,
    provenance: Provenance,
    #[serde(default)]
    built_from: Vec<BuiltFrom>,
    schema: SchemaModel,
}

#[derive(Deserialize)]
struct VersionProbe {
    #[serde(default)]
    format_version: Option<Value>,
}

/// Serializes `snap` to the canonical JSON text.
pub fn to_json_string(snap: &Snapshot) -> String {
    let schema = snap.schema.normalized();
    let out = OutSnapshot {
        format_version: SNAPSHOT_FORMAT_VERSION,
        provenance: &snap.provenance,
        built_from: &snap.built_from,
        schema: &schema,
    };
    // Serializing plain data structs into a Value cannot fail.
    let value = serde_json::to_value(&out).unwrap_or(Value::Null);
    let mut text = String::new();
    write_sorted(&mut text, &value, 0);
    text.push('\n');
    text
}

/// Parses snapshot JSON (BOM and CRLF tolerated). Rejects conflict markers,
/// unknown keys, nesting deeper than [`limits::MAX_JSON_DEPTH`], a missing or
/// newer `format_version`, and anything over the KTD17 limits.
pub fn from_json_str(text: &str) -> Result<Snapshot> {
    let text = prepare(text)?;
    let raw: RawSnapshot = serde_json::from_str(&text).map_err(json_err)?;
    raw.into_snapshot()
}

/// Reads snapshot JSON for display under the format-version policy (KTD1).
/// Like [`from_json_str`], except that fields this build does not know,
/// anywhere in the document, are skipped and listed in
/// [`Lenient::unknown_keys`]. Every other problem is still an error. Never
/// write the value of an unclean read back.
pub fn from_json_str_lenient(text: &str) -> Result<Lenient<Snapshot>> {
    let text = prepare(text)?;
    match serde_json::from_str::<RawSnapshot>(&text) {
        Ok(raw) => Ok(Lenient {
            value: raw.into_snapshot()?,
            unknown_keys: Vec::new(),
        }),
        Err(e) => {
            let strict = json_err(e);
            let Ok(mut value) = serde_json::from_str::<Value>(&text) else {
                return Err(strict);
            };
            let unknown_keys = known_keys::prune(&known_keys::SNAPSHOT, &mut value);
            if unknown_keys.is_empty() {
                return Err(strict);
            }
            let raw: RawSnapshot = serde_json::from_value(value).map_err(json_err)?;
            Ok(Lenient {
                value: raw.into_snapshot()?,
                unknown_keys,
            })
        }
    }
}

/// The checks both reads run before parsing the document. Returns the
/// LF-normalized text.
fn prepare(text: &str) -> Result<String> {
    limits::check_size(text, limits::MAX_SNAPSHOT_FILE_BYTES)?;
    let text = normalize_for_fingerprint(text);
    check_conflict_markers(&text)?;

    let probe: VersionProbe = serde_json::from_str(&text).map_err(json_err)?;
    let version = match probe.format_version {
        None => None,
        Some(Value::Number(n)) if n.as_u64().is_some() => n.as_u64(),
        Some(other) => {
            return Err(Error::InvalidFormatVersion(limits::short(
                &other.to_string(),
            )));
        }
    };
    check_version(version, SNAPSHOT_FORMAT_VERSION)?;
    Ok(text)
}

impl RawSnapshot {
    fn into_snapshot(self) -> Result<Snapshot> {
        let snap = Snapshot {
            provenance: self.provenance,
            built_from: self.built_from,
            schema: self.schema,
        };
        limits::check_snapshot(&snap)?;
        Ok(snap)
    }
}

/// Loads and validates `path`. Never writes.
pub fn load_snapshot(path: &Path) -> Result<Snapshot> {
    let bytes = limits::read_file_capped(path, limits::MAX_SNAPSHOT_FILE_BYTES)?;
    let text = String::from_utf8(bytes).map_err(|_| Error::NotUtf8)?;
    from_json_str(&text)
}

/// Loads `path` leniently ([`from_json_str_lenient`]). Never writes.
pub fn load_snapshot_lenient(path: &Path) -> Result<Lenient<Snapshot>> {
    let bytes = limits::read_file_capped(path, limits::MAX_SNAPSHOT_FILE_BYTES)?;
    let text = String::from_utf8(bytes).map_err(|_| Error::NotUtf8)?;
    from_json_str_lenient(&text)
}

/// Validates `snap` and writes it atomically to `path`, skipping the write
/// when the existing file already holds the same text modulo line endings.
pub fn save_snapshot(path: &Path, snap: &Snapshot) -> Result<WriteOutcome> {
    limits::check_snapshot(snap)?;
    let text = to_json_string(snap);
    limits::check_size(&text, limits::MAX_SNAPSHOT_FILE_BYTES)?;
    write_atomic(path, text.as_bytes()).map_err(|e| Error::io(path, e))
}

fn json_err(e: serde_json::Error) -> Error {
    // serde_json messages never echo input content.
    Error::Syntax(format!("invalid schemahouse.snapshot.json: {e}"))
}

fn write_sorted(out: &mut String, value: &Value, indent: usize) {
    match value {
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push_str("{\n");
            for (i, (k, v)) in entries.iter().enumerate() {
                push_indent(out, indent + 1);
                push_json_string(out, k);
                out.push_str(": ");
                write_sorted(out, v, indent + 1);
                if i + 1 < entries.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push('}');
        }
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (i, v) in items.iter().enumerate() {
                push_indent(out, indent + 1);
                write_sorted(out, v, indent + 1);
                if i + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push(']');
        }
        Value::String(s) => push_json_string(out, s),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Null => out.push_str("null"),
    }
}

fn push_indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push_str("  ");
    }
}

fn push_json_string(out: &mut String, s: &str) {
    // A &str always serializes; fall back to an empty string defensively.
    out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()));
}
