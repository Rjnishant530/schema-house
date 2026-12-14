//! DBML import and export (KTD1-KTD3 of the DBML plan).
//!
//! [`parse`] turns DBML text into a [`SchemaModel`], layout [`Hints`] and
//! line-numbered [`Warning`]s. It never fails as a whole: constructs it does
//! not support, and constructs it cannot make sense of, are skipped with a
//! warning and the rest of the file still imports. [`emit`] writes a
//! [`SchemaModel`] (and, optionally, the table colours and areas of a
//! [`DiagramDoc`]) as deterministic DBML that [`parse`] reads back to the
//! same schema for everything both formats represent.
//!
//! Written from the public DBML specification
//! (<https://dbml.dbdiagram.io/docs>) only; see `docs/clean-room.md`.
//!
//! Nothing here panics or recurses without bound on untrusted input: input
//! is capped at [`MAX_DBML_BYTES`], brace / bracket / parenthesis nesting at
//! [`MAX_NESTING_DEPTH`] and the number of warnings at [`MAX_WARNINGS`].

mod emit;
mod lexer;
pub mod mapping;
mod parse;

use std::collections::BTreeMap;

pub use emit::emit;
pub use mapping::{database_type_for, default_schema, dialect_from_database_type};
pub use parse::parse;
pub use sh_model::{DiagramDoc, Dialect, QualifiedName, SchemaModel};

/// Largest input accepted (8 MiB, `sh_model::limits::MAX_LARGE_TEXT_BYTES`).
/// Larger input yields an empty model and one warning.
pub const MAX_DBML_BYTES: usize = sh_model::limits::MAX_LARGE_TEXT_BYTES;

/// Deepest `{` / `[` / `(` nesting accepted; deeper input is skipped with a
/// warning.
pub const MAX_NESTING_DEPTH: usize = 40;

/// Longest warning message, in characters (input is never echoed at length).
pub const MAX_WARNING_CHARS: usize = 300;

/// Most warnings reported for one input; one more warning says the rest
/// were suppressed.
pub const MAX_WARNINGS: usize = 500;

/// Something in the input that was skipped or only partly imported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// 1-based line the problem starts on; `0` when it is about the whole
    /// input (size cap, warning cap).
    pub line: usize,
    /// Human-readable reason, at most [`MAX_WARNING_CHARS`] characters.
    pub message: String,
}

/// The `Project` block, when the file has one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectInfo {
    pub name: Option<String>,
    /// `database_type` exactly as written; see [`dialect_from_database_type`].
    pub database_type: Option<String>,
}

/// One `TableGroup`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupHint {
    pub name: String,
    /// Lowercase `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
    pub color: Option<String>,
    pub note: Option<String>,
    /// Member tables that exist in the schema, in declaration order.
    pub tables: Vec<QualifiedName>,
}

/// Layout hints found in the file. They never change the schema.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hints {
    /// `headercolor` per table, lowercase `#rgb` / `#rgba` / `#rrggbb` /
    /// `#rrggbbaa` (the forms `sh_model::limits::is_valid_color` accepts).
    pub table_colors: BTreeMap<QualifiedName, String>,
    /// `TableGroup`s in declaration order.
    pub groups: Vec<GroupHint>,
}

/// The outcome of [`parse`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DbmlImport {
    /// The parsed schema, normalized ([`SchemaModel::normalize`]).
    pub schema: SchemaModel,
    pub project: ProjectInfo,
    pub hints: Hints,
    /// Warnings ordered by line.
    pub warnings: Vec<Warning>,
}
