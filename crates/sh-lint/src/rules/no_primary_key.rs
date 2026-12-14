//! R1 `no-primary-key`: a base table without a primary key.

use sh_model::{Dialect, SchemaModel, SuppressionObject, TableKind};

use crate::finding::{Finding, Rule};

pub(super) fn check(schema: &SchemaModel, dialect: Dialect, out: &mut Vec<Finding>) {
    // ClickHouse's sorting key plays the role, and log-engine tables
    // legitimately have none.
    if dialect == Dialect::ClickHouse {
        return;
    }
    for table in schema.tables.values() {
        if table.kind == TableKind::Table && table.primary_key.is_none() {
            out.push(Finding {
                rule: Rule::NoPrimaryKey,
                table: table.name.clone(),
                object: SuppressionObject::Table,
                message: "Table has no primary key.".to_owned(),
                subject: None,
                fix: None,
            });
        }
    }
}
