//! Errors returned by migration adapters and the folder helpers.
//!
//! Messages name files by path only. They never include file contents, and a
//! refused symlink is reported by its own path, never by its target.

use std::io;
use std::path::PathBuf;

/// Everything an adapter, the registry or [`crate::paths`] can fail with.
#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    /// The folder holds a migration this version cannot read (a code-based
    /// migration, a down script, ...). Never skipped silently (R5).
    #[error("unsupported migration file {}: {reason}", path.display())]
    Unsupported { path: PathBuf, reason: String },

    /// The folder has no migration files the adapter recognizes.
    #[error("no migrations found in {}", folder.display())]
    NoMigrations { folder: PathBuf },

    /// A file is over its size cap (KTD17). Nothing of it was read.
    #[error(
        "{} is too large: {actual} bytes, the limit is {limit} bytes",
        path.display()
    )]
    FileTooLarge {
        path: PathBuf,
        limit: u64,
        actual: u64,
    },

    /// A migration (or the sum of all migrations) is over a count or byte cap.
    #[error("too many {what}: the limit is {limit}")]
    TooMany { what: &'static str, limit: u64 },

    /// A file is not UTF-8 text.
    #[error("{} is not UTF-8 text", path.display())]
    NotUtf8 { path: PathBuf },

    /// A path resolves (through a symlink, junction or `..`) to a location
    /// outside the folder it must stay in (KTD17). `path` is the link or
    /// derived path as seen inside the folder; the target is never reported.
    #[error("{} points outside {}; refused", path.display(), bound.display())]
    OutsideFolder { path: PathBuf, bound: PathBuf },

    /// The opened path is not a folder.
    #[error("{} is not a folder", path.display())]
    NotAFolder { path: PathBuf },

    /// A project file names a database SchemaHouse does not support (for
    /// example dbmate's `bigquery`, `spanner-postgres` or `redshift`).
    /// `database` is a fixed product name, never text read from the file.
    #[error(
        "{}: the {database} database is not supported by SchemaHouse",
        path.display()
    )]
    UnsupportedDialect {
        path: PathBuf,
        database: &'static str,
    },

    /// A migration file is malformed for its format (adapter-specific).
    #[error("{}: {reason}", path.display())]
    Malformed { path: PathBuf, reason: String },

    /// An I/O error on `path`.
    #[error("cannot read {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl AdapterError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        AdapterError::Io {
            path: path.into(),
            source,
        }
    }
}
