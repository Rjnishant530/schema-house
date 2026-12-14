//! R5 `isolated-table`: a base table with no foreign key to or from any
//! other table.

use std::collections::BTreeSet;

use sh_model::{QualifiedName, SchemaModel, SuppressionObject, TableKind};

use crate::finding::{Finding, Rule};

pub(super) fn check(schema: &SchemaModel, out: &mut Vec<Finding>) {
    let fks = || {
        schema
            .tables
            .values()
            .flat_map(|t| t.foreign_keys.iter().map(move |fk| (t, fk)))
    };
    // Projects that do not use foreign keys by convention see nothing.
    if fks().next().is_none() {
        return;
    }
    let mut related: BTreeSet<&QualifiedName> = BTreeSet::new();
    for (table, fk) in fks() {
        // A self-reference is not a relationship.
        if fk.referenced_table != table.name {
            related.insert(&table.name);
            related.insert(&fk.referenced_table);
        }
    }
    for table in schema.tables.values() {
        if table.kind == TableKind::Table && !related.contains(&table.name) {
            out.push(Finding {
                rule: Rule::IsolatedTable,
                table: table.name.clone(),
                object: SuppressionObject::Table,
                message: "Table has no foreign key to or from any other table.".to_owned(),
                subject: None,
                fix: None,
            });
        }
    }
}
