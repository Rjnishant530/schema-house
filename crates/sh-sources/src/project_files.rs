//! Tool config files read inside the repo bound (KTD5, KTD17).
//!
//! Adapters read their tools' project files (`migration_lock.toml`,
//! `meta/_journal.json`, `flyway.conf`, ...) through these helpers:
//!
//! - the file must resolve inside the folder's bound and is capped at
//!   [`MAX_PROJECT_FILE_BYTES`] before anything is read;
//! - a parse error names the file and line, never text from the file (a
//!   serde message can quote the offending value, which may be a secret);
//! - values come back typed (TOML and JSON through serde) or as a
//!   [`KeyValues`] whose `Debug` output shows keys only.
//!
//! What an adapter does with a value is its own business: connection keys
//! (`url`, `user`, `password`) must be reduced to a URL scheme or a driver
//! name before anything leaves the adapter (see [`crate::env_hints`]).

use std::fmt;
use std::path::Path;

use serde::de::DeserializeOwned;

use crate::error::AdapterError;
use crate::paths::{MAX_PROJECT_FILE_BYTES, SourceFolder};

/// Reads a TOML file inside `folder`'s bound into `T`.
pub fn read_toml<T: DeserializeOwned>(
    folder: &SourceFolder,
    path: &Path,
) -> Result<T, AdapterError> {
    let text = folder.read_repo_file(path, MAX_PROJECT_FILE_BYTES)?;
    parse_toml(&text, path)
}

/// Reads a JSON file inside `folder`'s bound into `T`.
pub fn read_json<T: DeserializeOwned>(
    folder: &SourceFolder,
    path: &Path,
) -> Result<T, AdapterError> {
    let text = folder.read_repo_file(path, MAX_PROJECT_FILE_BYTES)?;
    parse_json(&text, path)
}

/// Reads a `key=value` file (Java properties style, as `flyway.conf` and
/// `<script>.sql.conf`) inside `folder`'s bound.
pub fn read_key_values(folder: &SourceFolder, path: &Path) -> Result<KeyValues, AdapterError> {
    let text = folder.read_repo_file(path, MAX_PROJECT_FILE_BYTES)?;
    Ok(parse_key_values(&text))
}

/// Parses TOML text read from `path` (named in errors). A leading BOM is
/// ignored.
pub fn parse_toml<T: DeserializeOwned>(text: &str, path: &Path) -> Result<T, AdapterError> {
    let text = sh_model::strip_bom(text);
    toml::from_str(text).map_err(|e| {
        let line = e.span().map(|span| line_at(text, span.start));
        malformed(path, line, "TOML")
    })
}

/// Parses JSON text read from `path` (named in errors). A leading BOM is
/// ignored.
pub fn parse_json<T: DeserializeOwned>(text: &str, path: &Path) -> Result<T, AdapterError> {
    let text = sh_model::strip_bom(text);
    serde_json::from_str(text).map_err(|e| {
        let line = (e.line() > 0).then_some(e.line());
        malformed(path, line, "JSON")
    })
}

/// The settings of a `key=value` file, in file order. The last assignment
/// of a key wins, as in Java properties.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct KeyValues {
    entries: Vec<KeyValue>,
}

#[derive(Clone, PartialEq, Eq)]
struct KeyValue {
    key: String,
    value: String,
    line: usize,
}

impl KeyValues {
    /// The effective value of `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.key == key)
            .map(|e| e.value.as_str())
    }

    /// The 1-based line of the effective assignment of `key`.
    pub fn line_of(&self, key: &str) -> Option<usize> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.key == key)
            .map(|e| e.line)
    }

    /// Effective `(suffix, value)` pairs of every key starting with
    /// `prefix` (for example `flyway.placeholders.`), sorted by suffix.
    pub fn with_prefix(&self, prefix: &str) -> Vec<(&str, &str)> {
        let mut out: Vec<(&str, &str)> = Vec::new();
        for e in &self.entries {
            let Some(suffix) = e.key.strip_prefix(prefix) else {
                continue;
            };
            match out.iter_mut().find(|(k, _)| *k == suffix) {
                Some(slot) => slot.1 = &e.value,
                None => out.push((suffix, &e.value)),
            }
        }
        out.sort_by(|a, b| a.0.cmp(b.0));
        out
    }

    /// Every key, in file order (repeated keys repeat).
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.key.as_str())
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Keys and lines only: values may be credentials.
impl fmt::Debug for KeyValues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(
                self.entries
                    .iter()
                    .map(|e| format!("{} (line {}, value not shown)", e.key, e.line)),
            )
            .finish()
    }
}

/// Parses Java-properties-style text: `#` and `!` comment lines, `key=value`,
/// `key: value` or `key value`, a trailing backslash continuing the logical
/// line, and the escapes `\t`, `\n`, `\r`, `\f`, `\uXXXX` and `\<char>`.
/// Never fails: a line without a value is a key with an empty value.
pub fn parse_key_values(text: &str) -> KeyValues {
    let text = sh_model::strip_bom(text);
    let mut out = KeyValues::default();
    let mut lines = text.lines().enumerate();
    while let Some((i, first)) = lines.next() {
        let first = first.trim_start();
        if first.is_empty() || first.starts_with(['#', '!']) {
            continue;
        }
        let mut logical = String::new();
        let mut part = first;
        loop {
            if continues(part) {
                logical.push_str(&part[..part.len() - 1]);
                match lines.next() {
                    Some((_, next)) => part = next.trim_start(),
                    None => break,
                }
            } else {
                logical.push_str(part);
                break;
            }
        }
        let (key, value) = split_key_value(&logical);
        out.entries.push(KeyValue {
            key: unescape(key),
            value: unescape(value),
            line: i + 1,
        });
    }
    out
}

/// Whether a line ends with an odd number of backslashes.
fn continues(line: &str) -> bool {
    line.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1
}

/// Splits at the first unescaped `=`, `:` or whitespace; whitespace around
/// the separator is dropped.
fn split_key_value(line: &str) -> (&str, &str) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'=' | b':' | b' ' | b'\t' | b'\x0c' => break,
            _ => i += 1,
        }
    }
    let i = i.min(bytes.len());
    let key = &line[..i];
    let mut rest = line[i..].trim_start_matches([' ', '\t', '\x0c']);
    if let Some(r) = rest.strip_prefix(['=', ':']) {
        rest = r.trim_start_matches([' ', '\t', '\x0c']);
    }
    (key, rest)
}

fn unescape(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('f') => out.push('\x0c'),
            Some('u') => {
                let hex: String = chars.clone().take(4).collect();
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(ch) if hex.len() == 4 => {
                        out.push(ch);
                        for _ in 0..4 {
                            chars.next();
                        }
                    }
                    _ => out.push('u'),
                }
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// The 1-based line holding byte `offset` of `text`.
fn line_at(text: &str, offset: usize) -> usize {
    let end = offset.min(text.len());
    text.as_bytes()[..end]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
        + 1
}

fn malformed(path: &Path, line: Option<usize>, format: &str) -> AdapterError {
    let reason = match line {
        Some(line) => {
            format!(
                "line {line}: not valid {format} or not the expected settings (value not shown)"
            )
        }
        None => format!("not valid {format} or not the expected settings (value not shown)"),
    };
    AdapterError::Malformed {
        path: path.to_path_buf(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_value_forms() {
        let kv = parse_key_values(
            "\u{feff}# comment\n! also\nflyway.url=jdbc:postgresql://h/db\n  a : b \nc d\n\
             e\nlong = one \\\n    two\nesc\\=key=x\\ty\\u0041\n",
        );
        assert_eq!(kv.get("flyway.url"), Some("jdbc:postgresql://h/db"));
        assert_eq!(kv.get("a"), Some("b "));
        assert_eq!(kv.get("c"), Some("d"));
        assert_eq!(kv.get("e"), Some(""));
        assert_eq!(kv.get("long"), Some("one two"));
        assert_eq!(kv.get("esc=key"), Some("x\tyA"));
        assert_eq!(kv.line_of("long"), Some(7));
    }

    #[test]
    fn last_assignment_wins_and_prefixes_are_listed() {
        let kv = parse_key_values(
            "flyway.placeholders.b=1\nflyway.placeholders.a=2\nflyway.placeholders.b=3\nx=y\n",
        );
        assert_eq!(kv.get("flyway.placeholders.b"), Some("3"));
        assert_eq!(
            kv.with_prefix("flyway.placeholders."),
            [("a", "2"), ("b", "3")]
        );
    }

    #[test]
    fn debug_never_shows_values() {
        let kv = parse_key_values("flyway.password=hunter2\n");
        let text = format!("{kv:?}");
        assert!(text.contains("flyway.password"), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
    }

    #[test]
    fn line_numbers() {
        assert_eq!(line_at("a\nb\nc", 0), 1);
        assert_eq!(line_at("a\nb\nc", 2), 2);
        assert_eq!(line_at("a\nb\nc", 99), 3);
    }
}
