//! Explicit rename extraction (KTD8).

use sh_model::{Dialect, QualifiedName};

use crate::replay::Replay;

/// The table and view renames `sql` performs, as `(old, new)` pairs in
/// statement order.
///
/// Recognized statements:
/// - `ALTER TABLE a RENAME TO b` / `ALTER TABLE a RENAME AS b`;
/// - `ALTER VIEW a RENAME TO b`, `ALTER VIEW a SET SCHEMA s`;
/// - MySQL / MariaDB `RENAME TABLE a TO b, c TO d`;
/// - SQL Server `EXEC sp_rename 'schema.old', 'new'` (with no third argument
///   or `'OBJECT'`; such a pair may name a constraint rather than a table, so
///   callers should ignore pairs whose old name is not a known table).
///
/// Names are resolved exactly as [`crate::parse_ddl`] resolves them
/// (case folding, default schema, `SET search_path`). An unqualified new name
/// stays in the old name's schema. Chains (`a -> b`, then `b -> c`) are
/// returned as written, not collapsed. Statements that fail to parse are
/// skipped.
pub fn explicit_renames(sql: &str, dialect: Dialect) -> Vec<(QualifiedName, QualifiedName)> {
    Replay::run(sql, dialect).renames
}
