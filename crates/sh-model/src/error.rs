//! Errors for loading, validating and saving the committed files.

use std::path::PathBuf;

/// Result alias used throughout `sh-model`.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Every way loading or saving a SchemaHouse file can fail. Nothing in this
/// crate panics on untrusted input; it returns one of these instead.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An operating-system error while reading or writing `path`.
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The file is bigger than the KTD17 cap for its kind.
    #[error("file is {actual} bytes, over the {limit}-byte limit")]
    FileTooLarge { limit: u64, actual: u64 },

    /// The file is not valid UTF-8.
    #[error("file is not valid UTF-8")]
    NotUtf8,

    /// Git merge-conflict markers were found (R17).
    #[error("file contains git merge-conflict markers (first at line {line})")]
    ConflictMarkers { line: usize },

    /// TOML or JSON syntax / shape error, with the parser's message.
    #[error("{0}")]
    Syntax(String),

    /// The top-level `format_version` key is absent.
    #[error("file has no format_version")]
    MissingFormatVersion,

    /// `format_version` is present but not a positive integer we know.
    #[error("unsupported format_version {0}")]
    InvalidFormatVersion(String),

    /// The file was written by a newer SchemaHouse.
    #[error(
        "this file was made by a newer SchemaHouse (format_version {found}; this version \
         understands up to {supported}). Update SchemaHouse to open it."
    )]
    FormatVersionTooNew { found: u64, supported: u32 },

    /// The file holds keys this build does not know (KTD1): it probably
    /// comes from a newer SchemaHouse. `paths` lists them in TOML dotted-key
    /// style, e.g. `tables."public"."a".shade`. A lenient read
    /// ([`Lenient`]) shows such a file read-only instead.
    #[error("{}", unknown_keys_message(paths))]
    UnknownKeys { paths: Vec<String> },

    /// A string field exceeds its length cap.
    #[error("{field} is {actual} bytes long, over the {limit}-byte limit")]
    StringTooLong {
        field: String,
        limit: usize,
        actual: usize,
    },

    /// A collection exceeds its entity-count cap.
    #[error("too many {what}: {actual}, the limit is {limit}")]
    TooMany {
        what: String,
        limit: usize,
        actual: usize,
    },

    /// A value is well-formed syntactically but not acceptable (bad color,
    /// empty id, duplicate key, ...).
    #[error("{0}")]
    Invalid(String),
}

fn unknown_keys_message(paths: &[String]) -> String {
    let first = paths.first().map_or("", String::as_str);
    let more = match paths.len() {
        0 | 1 => String::new(),
        2 => " and 1 more".to_string(),
        n => format!(" and {} more", n - 1),
    };
    format!(
        "this file has settings this version of SchemaHouse does not know ({first}{more}).          It may come from a newer SchemaHouse, so what is shown may be incomplete. Update          SchemaHouse to change it."
    )
}

/// A file read for display under the format-version policy (KTD1): the part
/// this build understands, plus the key paths it skipped. With unknown keys
/// the value must never be written back: show it read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lenient<T> {
    pub value: T,
    /// Unknown key paths in document order; empty for a clean read.
    pub unknown_keys: Vec<String>,
}

impl<T> Lenient<T> {
    /// No unknown keys: the value is the whole file.
    pub fn is_clean(&self) -> bool {
        self.unknown_keys.is_empty()
    }

    /// The value when the read was clean, otherwise [`Error::UnknownKeys`].
    pub fn into_strict(self) -> Result<T> {
        if self.is_clean() {
            Ok(self.value)
        } else {
            Err(Error::UnknownKeys {
                paths: self.unknown_keys,
            })
        }
    }
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }
}
