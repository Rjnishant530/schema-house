//! R3 `fk-type-mismatch`: a foreign key column whose type differs from the
//! referenced column's type, after normalization (KTD8).

use sh_model::{Dialect, SchemaModel, SuppressionObject};

use crate::finding::{Finding, Rule, Subject};
use crate::normalize::{column_type, is_user_type};

pub(super) fn check(schema: &SchemaModel, dialect: Dialect, out: &mut Vec<Finding>) {
    for table in schema.tables.values() {
        for fk in &table.foreign_keys {
            let Some(target) = schema.table(&fk.referenced_table) else {
                continue;
            };
            let mut pairs = Vec::new();
            for (col, ref_col) in fk.columns.iter().zip(&fk.referenced_columns) {
                let (Some(from), Some(to)) = (table.column(col), target.column(ref_col)) else {
                    continue;
                };
                // The model cannot see what an enum, composite or domain
                // wraps; a guess would risk a false positive.
                if is_user_type(schema, &from.data_type) || is_user_type(schema, &to.data_type) {
                    continue;
                }
                if column_type(dialect, &from.data_type) != column_type(dialect, &to.data_type) {
                    pairs.push(format!(
                        "{} {} references {} {}",
                        from.name, from.data_type, to.name, to.data_type
                    ));
                }
            }
            if pairs.is_empty() {
                continue;
            }
            out.push(Finding {
                rule: Rule::FkTypeMismatch,
                table: table.name.clone(),
                object: SuppressionObject::Columns(fk.columns.clone()),
                message: format!(
                    "Foreign key to {} has mismatched types: {}.",
                    fk.referenced_table,
                    pairs.join("; ")
                ),
                subject: Some(Subject::ForeignKey {
                    columns: fk.columns.clone(),
                    referenced_table: fk.referenced_table.clone(),
                }),
                fix: None,
            });
        }
    }
}
