//! The five built-in rules (R1-R5), one module each.

use sh_model::{Dialect, SchemaModel};

use crate::finding::Finding;

mod fk_type_mismatch;
mod fk_without_index;
mod isolated_table;
mod no_primary_key;
mod redundant_index;

/// Runs every rule that applies to `dialect`, in no particular order.
pub(crate) fn run(schema: &SchemaModel, dialect: Dialect, out: &mut Vec<Finding>) {
    no_primary_key::check(schema, dialect, out);
    fk_without_index::check(schema, dialect, out);
    fk_type_mismatch::check(schema, dialect, out);
    redundant_index::check(schema, dialect, out);
    isolated_table::check(schema, out);
}

/// `(a, b)`: a column list for messages.
pub(crate) fn column_list(columns: &[String]) -> String {
    format!("({})", columns.join(", "))
}
