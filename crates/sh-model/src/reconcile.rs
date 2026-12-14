//! Applying an accepted change set to a diagram document (R16, KTD8, KTD11).
//!
//! [`reconcile`] is pure: it returns a new document and touches nothing else,
//! so the app can preview the result before applying it (KTD9).

use std::collections::BTreeSet;
use std::collections::btree_map::Entry;

use crate::diagram::{DiagramDoc, SuppressionObject, TableLayout};
use crate::diff::{AcceptedChanges, ChangeSet};
use crate::ident::QualifiedName;
use crate::limits::clamp_coord;
use crate::placer::{GridPlacer, Placer};
use crate::schema::{SchemaModel, Table};

/// Returns `doc` updated for `changes`, with `accepted` renames applied.
///
/// In order:
/// 1. **Renames** ([`AcceptedChanges::effective_renames`]): the `from` entry
///    moves to `to` with everything it holds (position, collapsed, color,
///    hidden, area, note, lint suppressions). If `to` already has an entry
///    (arranged on another branch and merged), that entry's layout wins and
///    `from`'s suppressions that `to` lacks are added to it, so none is
///    lost. Notes attached to `from` are re-attached to `to`. In every
///    viewpoint, a `from` member moves to `to` with its position, unless
///    `to` is already a member there, whose position then wins.
/// 2. **Drops**: layout entries of removed tables that were not renamed are
///    deleted, suppressions included. Each note loses the dropped tables
///    from its attachment set; a note that was attached only to dropped
///    tables is deleted. Notes with no attachments and areas are never
///    deleted (an area may be left empty). Dropped tables leave every
///    viewpoint; a viewpoint left empty stays (focus-views plan R17).
/// 3. **Suppressions** (schema-lint plan R15): for each table in
///    `changes.changed_tables`, a suppression naming an index the new table
///    no longer has, or a foreign-key column list no foreign key of the new
///    table has (same columns, same order), is removed. Suppressions on
///    other tables are never touched, even when stale.
/// 4. **Placement**: added tables with no entry are passed, sorted, to
///    `placer` together with the document so far and `new_schema`. Added
///    tables that already have an entry keep it. Positions for other tables
///    are ignored, missing ones are filled by [`GridPlacer`], and coordinates
///    are clamped. Viewpoints never gain members.
///
/// No other table entry, area, note, viewpoint, schema, lint or source
/// setting is changed, so an empty change set returns an identical document.
pub fn reconcile(
    doc: &DiagramDoc,
    changes: &ChangeSet,
    accepted: &AcceptedChanges,
    new_schema: &SchemaModel,
    placer: &dyn Placer,
) -> DiagramDoc {
    let mut out = doc.clone();
    let renames = accepted.effective_renames(changes);

    // 1. Renames.
    for (from, to) in &renames {
        if let Some(layout) = out.tables.remove(from) {
            match out.tables.entry(to.clone()) {
                Entry::Vacant(e) => {
                    e.insert(layout);
                }
                Entry::Occupied(mut e) => {
                    for (key, s) in layout.suppress {
                        e.get_mut().suppress.entry(key).or_insert(s);
                    }
                }
            }
        }
        for note in out.notes.values_mut() {
            if note.tables.remove(from) {
                note.tables.insert(to.clone());
            }
        }
        for viewpoint in out.viewpoints.values_mut() {
            if let Some(member) = viewpoint.tables.remove(from) {
                viewpoint.tables.entry(to.clone()).or_insert(member);
            }
        }
    }

    // 2. Drops.
    let renamed_from: BTreeSet<&QualifiedName> = renames.iter().map(|(f, _)| f).collect();
    let dropped: BTreeSet<&QualifiedName> = changes
        .removed_tables
        .iter()
        .filter(|t| !renamed_from.contains(t))
        .collect();
    if !dropped.is_empty() {
        out.tables.retain(|name, _| !dropped.contains(name));
        out.notes.retain(|_, note| {
            if note.tables.is_empty() {
                return true;
            }
            note.tables.retain(|t| !dropped.contains(t));
            !note.tables.is_empty()
        });
        for viewpoint in out.viewpoints.values_mut() {
            viewpoint.tables.retain(|name, _| !dropped.contains(name));
        }
    }

    // 3. Suppressions whose object a changed table lost.
    for change in &changes.changed_tables {
        let (Some(layout), Some(table)) = (
            out.tables.get_mut(&change.table),
            new_schema.table(&change.table),
        ) else {
            continue;
        };
        layout
            .suppress
            .retain(|key, _| still_has(table, &key.object));
    }

    // 4. Placement.
    let to_place: Vec<QualifiedName> = changes
        .added_tables
        .iter()
        .filter(|t| !out.tables.contains_key(*t))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if to_place.is_empty() {
        return out;
    }
    let positions = placer.place(&to_place, &out, new_schema);
    let mut missing = Vec::new();
    for name in &to_place {
        match positions.get(name) {
            Some(&(x, y)) => {
                out.tables.insert(name.clone(), layout_at(x, y));
            }
            None => missing.push(name.clone()),
        }
    }
    if !missing.is_empty() {
        let fallback = GridPlacer::default().place(&missing, &out, new_schema);
        for name in missing {
            let (x, y) = fallback.get(&name).copied().unwrap_or((0, 0));
            out.tables.insert(name, layout_at(x, y));
        }
    }
    out
}

/// Whether `table` still has the object a suppression names.
fn still_has(table: &Table, object: &SuppressionObject) -> bool {
    match object {
        SuppressionObject::Table => true,
        SuppressionObject::Columns(cols) => table.foreign_keys.iter().any(|fk| &fk.columns == cols),
        SuppressionObject::Index(name) => table.indexes.iter().any(|i| &i.name == name),
    }
}

fn layout_at(x: i32, y: i32) -> TableLayout {
    TableLayout::at(clamp_coord(i64::from(x)), clamp_coord(i64::from(y)))
}
