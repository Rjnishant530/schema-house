//! R2 `fk-without-index`: a foreign key whose columns, in any order, are not
//! exactly the leading columns of the primary key, a unique constraint or a
//! non-partial index of its table.

use std::collections::BTreeSet;

use sh_model::{Dialect, SchemaModel, SuppressionObject, Table};

use super::column_list;
use crate::finding::{Finding, FixHint, Rule, Subject};
use crate::normalize;

pub(super) fn check(schema: &SchemaModel, dialect: Dialect, out: &mut Vec<Finding>) {
    // InnoDB creates these indexes itself.
    if dialect.is_mysql_family() {
        return;
    }
    for table in schema.tables.values() {
        let keys = key_column_lists(table);
        let mut seen = BTreeSet::new();
        for fk in &table.foreign_keys {
            // Two foreign keys on the same columns share one identity (KTD6).
            if !seen.insert(&fk.columns) {
                continue;
            }
            let wanted: BTreeSet<&str> = fk.columns.iter().map(String::as_str).collect();
            if keys.iter().any(|key| covers(key, &wanted)) {
                continue;
            }
            out.push(Finding {
                rule: Rule::FkWithoutIndex,
                table: table.name.clone(),
                object: SuppressionObject::Columns(fk.columns.clone()),
                message: format!(
                    "Foreign key {} to {} has no index on its columns.",
                    column_list(&fk.columns),
                    fk.referenced_table
                ),
                subject: Some(Subject::ForeignKey {
                    columns: fk.columns.clone(),
                    referenced_table: fk.referenced_table.clone(),
                }),
                fix: Some(FixHint::CreateIndex {
                    columns: fk.columns.clone(),
                }),
            });
        }
    }
}

/// The leading column names of every key that can serve the lookup:
/// primary key, unique constraints and non-partial indexes. An entry that is
/// not a plain column ends the usable prefix.
fn key_column_lists(table: &Table) -> Vec<Vec<String>> {
    let mut keys: Vec<Vec<String>> = Vec::new();
    if let Some(pk) = &table.primary_key {
        keys.push(pk.columns.clone());
    }
    keys.extend(table.unique_constraints.iter().map(|u| u.columns.clone()));
    for index in table.indexes.iter().filter(|i| i.predicate.is_none()) {
        let prefix = normalize::index_entries(index, table)
            .iter()
            .map_while(|e| e.column_name().map(str::to_owned))
            .collect();
        keys.push(prefix);
    }
    keys
}

/// Whether the first `wanted.len()` columns of `key` are exactly `wanted`.
fn covers(key: &[String], wanted: &BTreeSet<&str>) -> bool {
    key.len() >= wanted.len()
        && key[..wanted.len()]
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            == *wanted
}
