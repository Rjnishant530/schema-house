//! Parse-only DDL import (U6, R7, KTD8, KTD13).
//!
//! [`parse_ddl`] turns pasted or imported SQL DDL into a [`SchemaModel`]
//! without a database: the script is split into statements, each statement
//! is parsed with `sqlparser` (pinned `=0.64.0`) and replayed in order
//! against an in-memory model. Statements that fail to parse, or that the
//! model can't represent, become [`Warning`]s and the rest still imports.
//! [`explicit_renames`] extracts the table renames a script performs (for
//! diff rename suggestions, KTD8). [`migration_provenance`] replays ordered
//! migration units and reports which unit created, altered or dropped each
//! table (KTD10), and keeps what schema history needs: column origins,
//! table identity tracks and per-unit deltas that fold into the schema after
//! any unit ([`Provenance::state_after`]).
//!
//! Nothing here panics or overflows the stack on untrusted input: input is
//! capped at [`MAX_DDL_BYTES`], parenthesis nesting at [`MAX_NESTING_DEPTH`]
//! and parser recursion at [`RECURSION_LIMIT`].

mod dialect_map;
mod provenance;
mod renames;
mod replay;
mod rewrite;
mod split;

pub use dialect_map::{fold_unquoted, sqlparser_dialect};
pub use provenance::{
    ColumnChange, ColumnOrigin, Provenance, StepDelta, StepState, TableIdentity, TableOrigin,
    TableState, UnitProvenance, migration_provenance, migration_provenance_after,
    migration_provenance_in,
};
pub use renames::explicit_renames;
pub use sh_model::{Dialect, QualifiedName, SchemaModel};

/// Largest script accepted (32 MiB). Larger input yields an empty model and
/// one warning.
pub const MAX_DDL_BYTES: usize = 32 * 1024 * 1024;

/// `sqlparser` recursion limit per statement. Deeper statements become a
/// warning instead of a stack overflow.
pub const RECURSION_LIMIT: usize = 50;

/// Deepest parenthesis nesting accepted in one statement; deeper statements
/// are skipped with a warning before they reach the parser.
pub const MAX_NESTING_DEPTH: usize = 40;

/// Longest warning message, in characters (input is never echoed at length).
pub const MAX_WARNING_CHARS: usize = 300;

/// A statement that was skipped or only partly applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// 0-based index of the statement in the script (empty and comment-only
    /// statements are not counted).
    pub statement_index: usize,
    /// 1-based line where the statement starts; `0` when the warning is about
    /// the whole input (size cap, model limits).
    pub line: usize,
    /// Human-readable reason, at most [`MAX_WARNING_CHARS`] characters.
    pub message: String,
}

/// The outcome of [`parse_ddl`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParseResult {
    /// The replayed schema, normalized ([`SchemaModel::normalize`]).
    pub schema: SchemaModel,
    /// Warnings in statement order.
    pub warnings: Vec<Warning>,
}

/// Parses `sql` as `dialect` DDL and replays it into a [`SchemaModel`].
///
/// Never fails: empty input gives an empty model; oversized input gives an
/// empty model and a warning; bad statements give warnings.
pub fn parse_ddl(sql: &str, dialect: Dialect) -> ParseResult {
    let replay = replay::Replay::run(sql, dialect);
    ParseResult {
        schema: replay.model,
        warnings: replay.warnings,
    }
}
