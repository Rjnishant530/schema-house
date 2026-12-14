//! R4 `redundant-index`: an index whose key entries equal, or are a leading
//! prefix of, another index, the primary key or a unique constraint of the
//! same table with the same access method and no predicate (KTD7, KTD9).

use sh_model::{Dialect, Index, SchemaModel, SuppressionObject, Table};

use super::column_list;
use crate::finding::{Finding, FixHint, Rule, Subject};
use crate::normalize::{self, Entry};

/// Something an index can be redundant to.
struct Key<'a> {
    /// `Some` for an index, `None` for the primary key or a constraint.
    index: Option<&'a Index>,
    /// How the message names it.
    label: String,
    unique: bool,
    method: String,
    entries: Vec<Entry>,
}

pub(super) fn check(schema: &SchemaModel, dialect: Dialect, out: &mut Vec<Finding>) {
    for table in schema.tables.values() {
        let keys = keys(table, dialect);
        for key in &keys {
            let Some(index) = key.index else { continue };
            let Some((other, exact)) = redundant_to(key, index, &keys) else {
                continue;
            };
            let how = if exact {
                "an exact duplicate of"
            } else {
                "a prefix of"
            };
            out.push(Finding {
                rule: Rule::RedundantIndex,
                table: table.name.clone(),
                object: SuppressionObject::Index(index.name.clone()),
                message: format!(
                    "Index {} {} is {how} {}.",
                    index.name,
                    column_list(&index.columns),
                    other.label
                ),
                subject: Some(Subject::Index(index.name.clone())),
                fix: Some(FixHint::DropIndex {
                    name: index.name.clone(),
                }),
            });
        }
    }
}

/// Every key of `table` that takes part in the comparison. Partial indexes
/// never do. ClickHouse data-skipping indexes are never redundant to the
/// primary key, so only indexes count there.
fn keys(table: &Table, dialect: Dialect) -> Vec<Key<'_>> {
    let plain = |columns: &[String]| -> Vec<Entry> {
        columns.iter().map(|c| normalize::entry(c, table)).collect()
    };
    let mut keys = Vec::new();
    if dialect != Dialect::ClickHouse {
        if let Some(pk) = &table.primary_key {
            keys.push(Key {
                index: None,
                label: format!("the primary key {}", column_list(&pk.columns)),
                unique: true,
                method: String::new(),
                entries: plain(&pk.columns),
            });
        }
        for uq in &table.unique_constraints {
            let name = uq
                .name
                .as_deref()
                .map(|n| format!(" {n}"))
                .unwrap_or_default();
            keys.push(Key {
                index: None,
                label: format!("unique constraint{name} {}", column_list(&uq.columns)),
                unique: true,
                method: String::new(),
                entries: plain(&uq.columns),
            });
        }
    }
    for index in table.indexes.iter().filter(|i| i.predicate.is_none()) {
        let unique = if index.unique {
            "unique index"
        } else {
            "index"
        };
        keys.push(Key {
            index: Some(index),
            label: format!("{unique} {} {}", index.name, column_list(&index.columns)),
            unique: index.unique,
            method: normalize::method(dialect, index.method.as_deref()),
            entries: normalize::index_entries(index, table),
        });
    }
    keys
}

/// The first key, in [`keys`] order (primary key, unique constraints,
/// indexes), that `index` is redundant to, and whether it is an exact
/// duplicate of it.
fn redundant_to<'k>(
    me: &Key<'_>,
    index: &Index,
    keys: &'k [Key<'k>],
) -> Option<(&'k Key<'k>, bool)> {
    if me.entries.is_empty() {
        return None;
    }
    keys.iter().find_map(|other| {
        if other.index.is_some_and(|o| std::ptr::eq(o, index)) || other.method != me.method {
            return None;
        }
        let exact = other.entries == me.entries;
        if !exact && !other.entries.starts_with(&me.entries) {
            return None;
        }
        // Of two identical indexes of the same strength, the one whose name
        // sorts last is reported.
        if exact && other.unique == me.unique && other.index.is_some_and(|o| index.name <= o.name) {
            return None;
        }
        // A unique index enforces more than a longer or non-unique key.
        if me.unique && !(exact && other.unique) {
            return None;
        }
        Some((other, exact))
    })
}
