//! The viewer's schema index: what the script searches, shows in the details
//! panel and centres on, built from the visible-only projection.
//!
//! Tables are listed in name order. Each placed table carries the id of its
//! SVG group (`t<n>`, drawn order, from [`crate::SvgOptions::hooks`]) and its
//! rectangle; a table without a layout entry is listed without either.

use std::collections::{BTreeMap, HashSet};

use serde::Serialize;
use sh_geometry::DiagramGeometry;
use sh_model::{DiagramDoc, ForeignKey, QualifiedName, SchemaModel, TableKind};

use crate::sql::fk_action;
use crate::svg::table_id;

#[derive(Serialize)]
pub(crate) struct TableEntry<'a> {
    /// The SVG group id, when the table is drawn.
    id: Option<String>,
    /// The qualified display name; also the deep-link key.
    name: String,
    schema: &'a str,
    table: &'a str,
    kind: &'static str,
    comment: Option<&'a str>,
    note: Option<&'a str>,
    collapsed: bool,
    /// `[x, y, w, h]` in diagram units.
    rect: Option<[f32; 4]>,
    columns: Vec<ColumnEntry<'a>>,
    indexes: Vec<IndexEntry<'a>>,
    uniques: Vec<UniqueEntry<'a>>,
    checks: Vec<CheckEntry<'a>>,
    outgoing: Vec<FkEntry<'a>>,
    incoming: Vec<FkEntry<'a>>,
    definition: Option<&'a str>,
}

#[derive(Serialize)]
struct ColumnEntry<'a> {
    name: &'a str,
    #[serde(rename = "type")]
    data_type: &'a str,
    nullable: bool,
    default: Option<&'a str>,
    generated: Option<&'a str>,
    pk: bool,
    fk: bool,
    comment: Option<&'a str>,
}

#[derive(Serialize)]
struct IndexEntry<'a> {
    name: &'a str,
    columns: &'a [String],
    unique: bool,
    method: Option<&'a str>,
    predicate: Option<&'a str>,
}

#[derive(Serialize)]
struct UniqueEntry<'a> {
    name: Option<&'a str>,
    columns: &'a [String],
}

#[derive(Serialize)]
struct CheckEntry<'a> {
    name: Option<&'a str>,
    expression: &'a str,
}

/// A foreign key seen from one end: `table` is the other end, `columns` are
/// the referencing columns and `ref_columns` the referenced ones.
#[derive(Serialize)]
struct FkEntry<'a> {
    name: Option<&'a str>,
    table: String,
    columns: &'a [String],
    ref_columns: &'a [String],
    on_delete: Option<&'static str>,
    on_update: Option<&'static str>,
}

/// Builds the index of a projected schema; `geometry` is the drawn diagram.
pub(crate) fn tables<'a>(
    schema: &'a SchemaModel,
    doc: &'a DiagramDoc,
    geometry: &DiagramGeometry,
) -> Vec<TableEntry<'a>> {
    let drawn: BTreeMap<&QualifiedName, (usize, [f32; 4])> = geometry
        .tables
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let r = t.rect;
            let rect = [r.min.x, r.min.y, r.width(), r.height()].map(round2);
            (&t.name, (i, rect))
        })
        .collect();
    let mut incoming: BTreeMap<&QualifiedName, Vec<FkEntry<'a>>> = BTreeMap::new();
    for t in schema.tables.values() {
        for fk in &t.foreign_keys {
            incoming
                .entry(&fk.referenced_table)
                .or_default()
                .push(fk_entry(fk, &t.name));
        }
    }

    schema
        .tables
        .values()
        .map(|t| {
            let layout = doc.table(&t.name);
            let pk_cols: HashSet<&str> = t
                .primary_key
                .iter()
                .flat_map(|p| &p.columns)
                .map(String::as_str)
                .collect();
            let fk_cols: HashSet<&str> = t
                .foreign_keys
                .iter()
                .flat_map(|fk| &fk.columns)
                .map(String::as_str)
                .collect();
            let drawn = drawn.get(&t.name);
            TableEntry {
                id: drawn.map(|(i, _)| table_id(*i)),
                name: t.name.to_string(),
                schema: &t.name.schema,
                table: &t.name.name,
                kind: match t.kind {
                    TableKind::Table => "table",
                    TableKind::View => "view",
                    TableKind::MaterializedView => "materialized view",
                },
                comment: t.comment.as_deref(),
                note: layout.and_then(|l| l.note.as_deref()),
                collapsed: layout.is_some_and(|l| l.collapsed),
                rect: drawn.map(|(_, r)| *r),
                columns: t
                    .columns
                    .iter()
                    .map(|c| ColumnEntry {
                        name: &c.name,
                        data_type: &c.data_type,
                        nullable: c.nullable,
                        default: c.default.as_deref(),
                        generated: c.generated.as_deref(),
                        pk: pk_cols.contains(c.name.as_str()),
                        fk: fk_cols.contains(c.name.as_str()),
                        comment: c.comment.as_deref(),
                    })
                    .collect(),
                indexes: t
                    .indexes
                    .iter()
                    .map(|i| IndexEntry {
                        name: &i.name,
                        columns: &i.columns,
                        unique: i.unique,
                        method: i.method.as_deref(),
                        predicate: i.predicate.as_deref(),
                    })
                    .collect(),
                uniques: t
                    .unique_constraints
                    .iter()
                    .map(|u| UniqueEntry {
                        name: u.name.as_deref(),
                        columns: &u.columns,
                    })
                    .collect(),
                checks: t
                    .check_constraints
                    .iter()
                    .map(|c| CheckEntry {
                        name: c.name.as_deref(),
                        expression: &c.expression,
                    })
                    .collect(),
                outgoing: t
                    .foreign_keys
                    .iter()
                    .map(|fk| fk_entry(fk, &fk.referenced_table))
                    .collect(),
                incoming: incoming.remove(&t.name).unwrap_or_default(),
                definition: t.view_definition.as_deref(),
            }
        })
        .collect()
}

/// `fk` seen from one end, with `other` the table at the other end.
fn fk_entry<'a>(fk: &'a ForeignKey, other: &QualifiedName) -> FkEntry<'a> {
    FkEntry {
        name: fk.name.as_deref(),
        table: other.to_string(),
        columns: &fk.columns,
        ref_columns: &fk.referenced_columns,
        on_delete: fk_action(fk.on_delete),
        on_update: fk_action(fk.on_update),
    }
}

/// Two decimals at most, so the JSON stays short and stable.
fn round2(v: f32) -> f32 {
    if v.is_finite() {
        (v * 100.0).round() / 100.0
    } else {
        0.0
    }
}
