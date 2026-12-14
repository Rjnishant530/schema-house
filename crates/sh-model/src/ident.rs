//! Exact-spelling object identity (KTD8).

use std::fmt;

use serde::{Deserialize, Serialize};

/// A `(schema, name)` pair holding the exact introspected spelling.
///
/// No case folding or trimming ever happens here: PostgreSQL's `"Users"` and
/// `users` are two different keys, and a name containing `.` is just a name.
/// Dialects without a schema level (MySQL, MariaDB, SQLite, ClickHouse) use an
/// empty `schema`.
///
/// Ordering is by `schema`, then `name` (byte-wise), which is the order every
/// SchemaHouse file uses.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualifiedName {
    pub schema: String,
    pub name: String,
}

impl QualifiedName {
    pub fn new(schema: impl Into<String>, name: impl Into<String>) -> Self {
        QualifiedName {
            schema: schema.into(),
            name: name.into(),
        }
    }

    /// A name with an empty schema component (schemaless dialects).
    pub fn unqualified(name: impl Into<String>) -> Self {
        QualifiedName::new(String::new(), name)
    }
}

/// Human-readable form: `schema.name`, with each part double-quoted when it
/// is not a plain identifier, and the schema omitted when empty. For display
/// only; never parse it back.
impl fmt::Display for QualifiedName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.schema.is_empty() {
            write_part(f, &self.schema)?;
            f.write_str(".")?;
        }
        write_part(f, &self.name)
    }
}

fn write_part(f: &mut fmt::Formatter<'_>, part: &str) -> fmt::Result {
    let plain = !part.is_empty()
        && !part.starts_with(|c: char| c.is_ascii_digit())
        && part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if plain {
        f.write_str(part)
    } else {
        write!(f, "\"{}\"", part.replace('"', "\"\""))
    }
}
