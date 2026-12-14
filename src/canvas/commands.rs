//! Layout and annotation edits as data (`DocCommand`).
//!
//! Every edit the canvas, sidebar or arrange flow makes to a [`DiagramDoc`]
//! is a [`DocCommand`]. [`DocCommand::apply`] mutates the document and
//! returns the exact inverse (a [`DocCommand::Restore`] of every entry the
//! command touched), which is what [`super::history::History`] stores.

use std::collections::{BTreeMap, BTreeSet};

use sh_model::limits::{
    MAX_IDENT_BYTES, MAX_TEXT_BYTES, MAX_VIEWPOINT_TABLES, MAX_VIEWPOINTS, clamp_coord, clamp_size,
    is_valid_color,
};
use sh_model::{
    Area, DiagramDoc, Note, QualifiedName, SchemaLayout, Suppression, SuppressionKey, TableLayout,
    Viewpoint, ViewpointTable,
};

/// An area created by an arrangement (AI groupings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrangedArea {
    pub id: String,
    pub area: Area,
    pub members: Vec<QualifiedName>,
}

/// The previous value of every entry a command touched (`None` = the entry
/// did not exist). Applying it restores exactly that state.
///
/// A `tables` entry restores everything of the table's layout except its
/// suppressions: the table keeps its current suppression list (schema-lint
/// KTD11). Suppressions are restored one by one through `suppressions`, so
/// undoing an older move never deletes a suppression a clean external merge
/// added since.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Restore {
    pub tables: BTreeMap<QualifiedName, Option<TableLayout>>,
    pub schemas: BTreeMap<String, Option<SchemaLayout>>,
    pub areas: BTreeMap<String, Option<Area>>,
    pub notes: BTreeMap<String, Option<Note>>,
    /// Per table and finding: the suppression (`None` = not suppressed).
    pub suppressions: BTreeMap<(QualifiedName, SuppressionKey), Option<Suppression>>,
    /// Per lint rule id: whether it was enabled.
    pub lint_rules: BTreeMap<String, bool>,
    /// Per viewpoint id: the whole viewpoint (focus-views KTD10).
    pub viewpoints: BTreeMap<String, Option<Viewpoint>>,
}

/// One undoable layout or annotation edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocCommand {
    /// Sets the top-left of each table (entries are created when missing).
    MoveTables {
        moves: Vec<(QualifiedName, i32, i32)>,
    },
    /// Sets (or clears) the header color. Invalid colors are ignored.
    SetColor {
        tables: Vec<QualifiedName>,
        color: Option<String>,
    },
    SetCollapsed {
        tables: Vec<QualifiedName>,
        collapsed: bool,
    },
    SetTableHidden {
        tables: Vec<QualifiedName>,
        hidden: bool,
    },
    SetSchemaHidden {
        schema: String,
        hidden: bool,
    },
    /// Adds an area and makes `members` part of it.
    CreateArea {
        id: String,
        area: Area,
        members: Vec<QualifiedName>,
    },
    /// Replaces an area's geometry, label and color.
    UpdateArea {
        id: String,
        area: Area,
    },
    /// Removes an area; its members become free tables.
    DeleteArea {
        id: String,
    },
    SetAreaMembership {
        tables: Vec<QualifiedName>,
        area: Option<String>,
    },
    CreateNote {
        id: String,
        note: Note,
    },
    UpdateNote {
        id: String,
        note: Note,
    },
    DeleteNote {
        id: String,
    },
    /// A whole arrangement (deterministic or AI) as one step (R13).
    ApplyArrangement {
        positions: BTreeMap<QualifiedName, (i32, i32)>,
        areas: Vec<ArrangedArea>,
    },
    /// Suppresses (`Some`) or unsuppresses (`None`) one lint finding on
    /// `table` (schema-lint R13). Does nothing when the table has no layout
    /// entry. A reason longer than [`MAX_TEXT_BYTES`] is cut.
    SetSuppression {
        table: QualifiedName,
        key: SuppressionKey,
        value: Option<Suppression>,
    },
    /// Turns a lint rule on or off for the project. Rule ids are open
    /// strings (schema-lint KTD4).
    SetRuleEnabled {
        rule: String,
        enabled: bool,
    },
    /// Adds a viewpoint (focus-views KTD10). Ignored when `id` is taken or
    /// the document already holds [`MAX_VIEWPOINTS`]. The name is trimmed;
    /// member positions are clamped.
    CreateViewpoint {
        id: String,
        viewpoint: Viewpoint,
    },
    /// Renames a viewpoint (the name is trimmed). Unknown ids are ignored.
    RenameViewpoint {
        id: String,
        name: String,
    },
    /// Removes a viewpoint with all its members. Unknown ids are ignored.
    DeleteViewpoint {
        id: String,
    },
    /// Sets members' positions inside one viewpoint; tables that are not
    /// members are ignored, so a move never adds one.
    MoveViewpointTables {
        id: String,
        moves: Vec<(QualifiedName, i32, i32)>,
    },
    /// Removes `remove`, then adds (or repositions) `add`, in one viewpoint.
    /// Additions past [`MAX_VIEWPOINT_TABLES`] members are ignored.
    SetViewpointTables {
        id: String,
        add: Vec<(QualifiedName, i32, i32)>,
        remove: Vec<QualifiedName>,
    },
    /// The inverse form produced by [`DocCommand::apply`].
    Restore(Restore),
    /// Several commands applied in order as one undo step (e.g. a drag that
    /// moves tables into an area: `MoveTables` + `SetAreaMembership`).
    Batch(Vec<DocCommand>),
}

#[derive(Default)]
struct Touched {
    tables: BTreeSet<QualifiedName>,
    schemas: BTreeSet<String>,
    areas: BTreeSet<String>,
    notes: BTreeSet<String>,
    suppressions: BTreeSet<(QualifiedName, SuppressionKey)>,
    lint_rules: BTreeSet<String>,
    viewpoints: BTreeSet<String>,
}

impl DocCommand {
    /// A short label for menus ("Undo move").
    pub fn label(&self) -> &'static str {
        match self {
            DocCommand::MoveTables { .. } => "move",
            DocCommand::SetColor { .. } => "color",
            DocCommand::SetCollapsed { .. } => "collapse",
            DocCommand::SetTableHidden { .. } | DocCommand::SetSchemaHidden { .. } => "visibility",
            DocCommand::CreateArea { .. } => "new area",
            DocCommand::UpdateArea { .. } => "area change",
            DocCommand::DeleteArea { .. } => "delete area",
            DocCommand::SetAreaMembership { .. } => "area membership",
            DocCommand::CreateNote { .. } => "new note",
            DocCommand::UpdateNote { .. } => "note change",
            DocCommand::DeleteNote { .. } => "delete note",
            DocCommand::ApplyArrangement { .. } => "arrange",
            DocCommand::SetSuppression { value: Some(_), .. } => "suppress",
            DocCommand::SetSuppression { value: None, .. } => "unsuppress",
            DocCommand::SetRuleEnabled { enabled: false, .. } => "turn rule off",
            DocCommand::SetRuleEnabled { enabled: true, .. } => "turn rule on",
            DocCommand::CreateViewpoint { .. } => "new viewpoint",
            DocCommand::RenameViewpoint { .. } => "rename viewpoint",
            DocCommand::DeleteViewpoint { .. } => "delete viewpoint",
            DocCommand::MoveViewpointTables { .. } => "move",
            DocCommand::SetViewpointTables { add, remove, .. } => {
                match (add.is_empty(), remove.is_empty()) {
                    (false, true) => "add to viewpoint",
                    (true, false) => "remove from viewpoint",
                    _ => "viewpoint membership",
                }
            }
            DocCommand::Restore(_) => "restore",
            DocCommand::Batch(cmds) => cmds.first().map_or("edit", DocCommand::label),
        }
    }

    /// Applies the command and returns its exact inverse.
    pub fn apply(&self, doc: &mut DiagramDoc) -> DocCommand {
        if let DocCommand::Batch(cmds) = self {
            // The inverse keeps, per entry, the value from before the first
            // sub-command that touched it.
            let mut merged = Restore::default();
            for c in cmds {
                if let DocCommand::Restore(r) = c.apply(doc) {
                    keep_first(&mut merged.tables, r.tables);
                    keep_first(&mut merged.schemas, r.schemas);
                    keep_first(&mut merged.areas, r.areas);
                    keep_first(&mut merged.notes, r.notes);
                    keep_first(&mut merged.suppressions, r.suppressions);
                    keep_first(&mut merged.lint_rules, r.lint_rules);
                    keep_first(&mut merged.viewpoints, r.viewpoints);
                }
            }
            return DocCommand::Restore(merged);
        }
        let touched = self.touched(doc);
        let inverse = Restore {
            tables: saved_values(touched.tables, &doc.tables),
            schemas: saved_values(touched.schemas, &doc.schemas),
            areas: saved_values(touched.areas, &doc.areas),
            notes: saved_values(touched.notes, &doc.notes),
            suppressions: touched
                .suppressions
                .into_iter()
                .map(|(q, key)| {
                    let v = doc
                        .tables
                        .get(&q)
                        .and_then(|l| l.suppress.get(&key))
                        .cloned();
                    ((q, key), v)
                })
                .collect(),
            lint_rules: touched
                .lint_rules
                .into_iter()
                .map(|rule| {
                    let enabled = doc.rule_enabled(&rule);
                    (rule, enabled)
                })
                .collect(),
            viewpoints: saved_values(touched.viewpoints, &doc.viewpoints),
        };
        self.mutate(doc);
        DocCommand::Restore(inverse)
    }

    fn touched(&self, doc: &DiagramDoc) -> Touched {
        let mut t = Touched::default();
        match self {
            DocCommand::MoveTables { moves } => {
                t.tables.extend(moves.iter().map(|(q, _, _)| q.clone()));
            }
            DocCommand::SetColor { tables, .. }
            | DocCommand::SetCollapsed { tables, .. }
            | DocCommand::SetTableHidden { tables, .. }
            | DocCommand::SetAreaMembership { tables, .. } => {
                t.tables.extend(tables.iter().cloned());
            }
            DocCommand::SetSchemaHidden { schema, .. } => {
                t.schemas.insert(schema.clone());
            }
            DocCommand::CreateArea { id, members, .. } => {
                t.areas.insert(id.clone());
                t.tables.extend(members.iter().cloned());
            }
            DocCommand::UpdateArea { id, .. } => {
                t.areas.insert(id.clone());
            }
            DocCommand::DeleteArea { id } => {
                t.areas.insert(id.clone());
                t.tables.extend(
                    doc.tables
                        .iter()
                        .filter(|(_, l)| l.area.as_deref() == Some(id))
                        .map(|(q, _)| q.clone()),
                );
            }
            DocCommand::CreateNote { id, .. }
            | DocCommand::UpdateNote { id, .. }
            | DocCommand::DeleteNote { id } => {
                t.notes.insert(id.clone());
            }
            DocCommand::ApplyArrangement { positions, areas } => {
                t.tables.extend(positions.keys().cloned());
                for a in areas {
                    t.areas.insert(a.id.clone());
                    t.tables.extend(a.members.iter().cloned());
                }
            }
            DocCommand::SetSuppression { table, key, .. } => {
                t.suppressions.insert((table.clone(), key.clone()));
            }
            DocCommand::SetRuleEnabled { rule, .. } => {
                t.lint_rules.insert(rule.clone());
            }
            DocCommand::CreateViewpoint { id, .. } => {
                if can_create_viewpoint(doc, id) {
                    t.viewpoints.insert(id.clone());
                }
            }
            DocCommand::RenameViewpoint { id, .. }
            | DocCommand::DeleteViewpoint { id }
            | DocCommand::MoveViewpointTables { id, .. }
            | DocCommand::SetViewpointTables { id, .. } => {
                if doc.viewpoints.contains_key(id) {
                    t.viewpoints.insert(id.clone());
                }
            }
            DocCommand::Restore(r) => {
                t.tables.extend(r.tables.keys().cloned());
                t.schemas.extend(r.schemas.keys().cloned());
                t.areas.extend(r.areas.keys().cloned());
                t.notes.extend(r.notes.keys().cloned());
                t.suppressions.extend(r.suppressions.keys().cloned());
                t.lint_rules.extend(r.lint_rules.keys().cloned());
                t.viewpoints.extend(r.viewpoints.keys().cloned());
            }
            // Handled in `apply` (sub-commands are applied one by one).
            DocCommand::Batch(_) => {}
        }
        t
    }

    fn mutate(&self, doc: &mut DiagramDoc) {
        match self {
            DocCommand::MoveTables { moves } => {
                for (q, x, y) in moves {
                    let l = doc.tables.entry(q.clone()).or_default();
                    (l.x, l.y) = clamp_xy(*x, *y);
                }
            }
            DocCommand::SetColor { tables, color } => {
                if color.as_deref().is_some_and(|c| !is_valid_color(c)) {
                    return;
                }
                for q in tables {
                    doc.tables.entry(q.clone()).or_default().color = color.clone();
                }
            }
            DocCommand::SetCollapsed { tables, collapsed } => {
                for q in tables {
                    doc.tables.entry(q.clone()).or_default().collapsed = *collapsed;
                }
            }
            DocCommand::SetTableHidden { tables, hidden } => {
                for q in tables {
                    doc.tables.entry(q.clone()).or_default().hidden = *hidden;
                }
            }
            DocCommand::SetSchemaHidden { schema, hidden } => {
                doc.schemas.entry(schema.clone()).or_default().hidden = *hidden;
            }
            DocCommand::CreateArea { id, area, members } => {
                doc.areas.insert(id.clone(), clamp_area(area));
                for q in members {
                    doc.tables.entry(q.clone()).or_default().area = Some(id.clone());
                }
            }
            DocCommand::UpdateArea { id, area } => {
                if doc.areas.contains_key(id) {
                    doc.areas.insert(id.clone(), clamp_area(area));
                }
            }
            DocCommand::DeleteArea { id } => {
                doc.areas.remove(id);
                for l in doc.tables.values_mut() {
                    if l.area.as_deref() == Some(id) {
                        l.area = None;
                    }
                }
            }
            DocCommand::SetAreaMembership { tables, area } => {
                if area.as_ref().is_some_and(|a| !doc.areas.contains_key(a)) {
                    return;
                }
                for q in tables {
                    doc.tables.entry(q.clone()).or_default().area = area.clone();
                }
            }
            DocCommand::CreateNote { id, note } | DocCommand::UpdateNote { id, note } => {
                let mut n = note.clone();
                (n.x, n.y) = clamp_xy(n.x, n.y);
                n.w = clamp_size(i64::from(n.w));
                n.h = clamp_size(i64::from(n.h));
                doc.notes.insert(id.clone(), n);
            }
            DocCommand::DeleteNote { id } => {
                doc.notes.remove(id);
            }
            DocCommand::ApplyArrangement { positions, areas } => {
                for (q, (x, y)) in positions {
                    let l = doc.tables.entry(q.clone()).or_default();
                    (l.x, l.y) = clamp_xy(*x, *y);
                }
                for a in areas {
                    doc.areas.insert(a.id.clone(), clamp_area(&a.area));
                    for q in &a.members {
                        doc.tables.entry(q.clone()).or_default().area = Some(a.id.clone());
                    }
                }
            }
            DocCommand::SetSuppression { table, key, value } => {
                set_suppression(doc, table, key, value.as_ref());
            }
            DocCommand::SetRuleEnabled { rule, enabled } => set_rule_enabled(doc, rule, *enabled),
            DocCommand::CreateViewpoint { id, viewpoint } => {
                if can_create_viewpoint(doc, id) {
                    let mut v = Viewpoint {
                        name: viewpoint_name(&viewpoint.name),
                        tables: BTreeMap::new(),
                    };
                    add_members(&mut v, &viewpoint_moves(viewpoint));
                    doc.viewpoints.insert(id.clone(), v);
                }
            }
            DocCommand::RenameViewpoint { id, name } => {
                if let Some(v) = doc.viewpoints.get_mut(id) {
                    v.name = viewpoint_name(name);
                }
            }
            DocCommand::DeleteViewpoint { id } => {
                doc.viewpoints.remove(id);
            }
            DocCommand::MoveViewpointTables { id, moves } => {
                if let Some(v) = doc.viewpoints.get_mut(id) {
                    for (q, x, y) in moves {
                        if let Some(t) = v.tables.get_mut(q) {
                            *t = clamped(*x, *y);
                        }
                    }
                }
            }
            DocCommand::SetViewpointTables { id, add, remove } => {
                if let Some(v) = doc.viewpoints.get_mut(id) {
                    for q in remove {
                        v.tables.remove(q);
                    }
                    add_members(v, add);
                }
            }
            DocCommand::Restore(r) => {
                restore_tables(&mut doc.tables, &r.tables);
                for ((table, key), value) in &r.suppressions {
                    set_suppression(doc, table, key, value.as_ref());
                }
                for (rule, enabled) in &r.lint_rules {
                    set_rule_enabled(doc, rule, *enabled);
                }
                restore_entries(&mut doc.schemas, &r.schemas);
                restore_entries(&mut doc.areas, &r.areas);
                restore_entries(&mut doc.notes, &r.notes);
                restore_entries(&mut doc.viewpoints, &r.viewpoints);
            }
            DocCommand::Batch(cmds) => {
                for c in cmds {
                    c.mutate(doc);
                }
            }
        }
    }
}

/// A position clamped to the document limits.
fn clamp_xy(x: i32, y: i32) -> (i32, i32) {
    (clamp_coord(i64::from(x)), clamp_coord(i64::from(y)))
}

fn clamp_area(a: &Area) -> Area {
    let (x, y) = clamp_xy(a.x, a.y);
    Area {
        x,
        y,
        w: clamp_size(i64::from(a.w)),
        h: clamp_size(i64::from(a.h)),
        label: a.label.clone(),
        color: a.color.clone().filter(|c| is_valid_color(c)),
    }
}

fn can_create_viewpoint(doc: &DiagramDoc, id: &str) -> bool {
    !id.is_empty() && !doc.viewpoints.contains_key(id) && doc.viewpoints.len() < MAX_VIEWPOINTS
}

/// A viewpoint name as stored: trimmed and cut to [`MAX_IDENT_BYTES`].
fn viewpoint_name(name: &str) -> String {
    cut(name.trim(), MAX_IDENT_BYTES).to_string()
}

fn clamped(x: i32, y: i32) -> ViewpointTable {
    let (x, y) = clamp_xy(x, y);
    ViewpointTable::at(x, y)
}

fn viewpoint_moves(v: &Viewpoint) -> Vec<(QualifiedName, i32, i32)> {
    v.tables
        .iter()
        .map(|(q, t)| (q.clone(), t.x, t.y))
        .collect()
}

/// Adds or repositions members, clamped; new members past
/// [`MAX_VIEWPOINT_TABLES`] are ignored.
fn add_members(v: &mut Viewpoint, add: &[(QualifiedName, i32, i32)]) {
    for (q, x, y) in add {
        if v.tables.contains_key(q) || v.tables.len() < MAX_VIEWPOINT_TABLES {
            v.tables.insert(q.clone(), clamped(*x, *y));
        }
    }
}

/// Sets or removes one suppression on `table`; a table without a layout
/// entry, or a key naming no rule or object, is left alone.
fn set_suppression(
    doc: &mut DiagramDoc,
    table: &QualifiedName,
    key: &SuppressionKey,
    value: Option<&Suppression>,
) {
    let Some(layout) = doc.tables.get_mut(table).filter(|_| key.is_well_formed()) else {
        return;
    };
    match value {
        Some(s) => {
            layout.suppress.insert(
                key.clone(),
                Suppression {
                    reason: cut(&s.reason, MAX_TEXT_BYTES).to_string(),
                },
            );
        }
        None => {
            layout.suppress.remove(key);
        }
    }
}

fn set_rule_enabled(doc: &mut DiagramDoc, rule: &str, enabled: bool) {
    if enabled {
        doc.lint.disabled_rules.remove(rule);
    } else if !rule.is_empty() {
        doc.lint.disabled_rules.insert(rule.to_string());
    }
}

/// `text` cut to at most `max` bytes on a character boundary.
fn cut(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

/// [`restore_entries`] for table layouts, keeping each table's current
/// suppressions (KTD11). An entry restored to "absent" stays as a default
/// layout when it holds suppressions, so they are not deleted with it.
fn restore_tables(
    tables: &mut BTreeMap<QualifiedName, TableLayout>,
    saved: &BTreeMap<QualifiedName, Option<TableLayout>>,
) {
    for (q, v) in saved {
        let current = tables
            .get_mut(q)
            .map(|l| std::mem::take(&mut l.suppress))
            .unwrap_or_default();
        match v {
            Some(layout) => {
                tables.insert(
                    q.clone(),
                    TableLayout {
                        suppress: current,
                        ..layout.clone()
                    },
                );
            }
            None if current.is_empty() => {
                tables.remove(q);
            }
            None => {
                tables.insert(
                    q.clone(),
                    TableLayout {
                        suppress: current,
                        ..TableLayout::default()
                    },
                );
            }
        }
    }
}

/// The current value of each key in `map` (`None` = absent): what a
/// [`Restore`] puts back.
fn saved_values<K: Ord + Clone, V: Clone>(
    keys: BTreeSet<K>,
    map: &BTreeMap<K, V>,
) -> BTreeMap<K, Option<V>> {
    keys.into_iter()
        .map(|k| {
            let v = map.get(&k).cloned();
            (k, v)
        })
        .collect()
}

/// Puts each saved value back into `map`; `None` removes the entry.
fn restore_entries<K: Ord + Clone, V: Clone>(
    map: &mut BTreeMap<K, V>,
    saved: &BTreeMap<K, Option<V>>,
) {
    for (k, v) in saved {
        match v {
            Some(v) => {
                map.insert(k.clone(), v.clone());
            }
            None => {
                map.remove(k);
            }
        }
    }
}

/// Adds the entries of `later` that `merged` does not have yet, so each key
/// keeps its value from before the first command that touched it.
fn keep_first<K: Ord, V>(merged: &mut BTreeMap<K, V>, later: BTreeMap<K, V>) {
    for (k, v) in later {
        merged.entry(k).or_insert(v);
    }
}

#[cfg(test)]
mod tests {
    use sh_model::limits::{COORD_MAX, COORD_MIN};

    use super::*;

    fn qn(n: &str) -> QualifiedName {
        QualifiedName::new("public", n)
    }

    fn doc() -> DiagramDoc {
        let mut d = DiagramDoc::new("dbmate", None);
        d.tables.insert(qn("a"), TableLayout::at(0, 0));
        d.tables.insert(qn("b"), TableLayout::at(300, 0));
        d
    }

    #[test]
    fn inverse_restores_exactly() {
        let mut d = doc();
        let before = d.clone();
        let cmds = vec![
            DocCommand::MoveTables {
                moves: vec![(qn("a"), 10, 20), (qn("new"), 5, 5)],
            },
            DocCommand::SetColor {
                tables: vec![qn("b")],
                color: Some("#ff0000".into()),
            },
            DocCommand::CreateArea {
                id: "g".into(),
                area: Area {
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 100,
                    label: "G".into(),
                    color: None,
                },
                members: vec![qn("a")],
            },
            DocCommand::DeleteArea { id: "g".into() },
            DocCommand::SetSchemaHidden {
                schema: "public".into(),
                hidden: true,
            },
        ];
        let mut inverses = Vec::new();
        for c in &cmds {
            inverses.push(c.apply(&mut d));
        }
        assert_ne!(d, before);
        for inv in inverses.iter().rev() {
            inv.apply(&mut d);
        }
        assert_eq!(d, before);
    }

    fn billing() -> Viewpoint {
        Viewpoint {
            name: "Billing".into(),
            tables: [
                (qn("a"), ViewpointTable::at(10, 10)),
                (qn("b"), ViewpointTable::at(200, 10)),
            ]
            .into(),
        }
    }

    fn with_viewpoints() -> DiagramDoc {
        let mut d = doc();
        d.viewpoints.insert("billing-0001".into(), billing());
        d.viewpoints.insert(
            "auth-0002".into(),
            Viewpoint {
                name: "Auth".into(),
                tables: [(qn("a"), ViewpointTable::at(0, 0))].into(),
            },
        );
        d
    }

    /// Applies `cmd`, then its inverse, then the inverse of that (redo),
    /// checking both directions land exactly.
    fn round_trip(d: &mut DiagramDoc, cmd: &DocCommand) {
        let before = d.clone();
        let inverse = cmd.apply(d);
        let after = d.clone();
        assert_ne!(after, before, "{cmd:?} changed nothing");
        let forward = inverse.apply(d);
        assert_eq!(*d, before);
        forward.apply(d);
        assert_eq!(*d, after);
    }

    #[test]
    fn create_viewpoint_undoes_and_redoes_with_same_id_name_and_members() {
        let mut d = doc();
        let cmd = DocCommand::CreateViewpoint {
            id: "billing-0001".into(),
            viewpoint: billing(),
        };
        round_trip(&mut d, &cmd);
        assert_eq!(d.viewpoints["billing-0001"], billing());
    }

    #[test]
    fn move_viewpoint_tables_touches_only_that_viewpoint() {
        let mut d = with_viewpoints();
        let tables = d.tables.clone();
        let auth = d.viewpoints["auth-0002"].clone();
        let cmd = DocCommand::MoveViewpointTables {
            id: "billing-0001".into(),
            moves: vec![(qn("a"), 55, 66), (qn("b"), i32::MAX, -7)],
        };
        round_trip(&mut d, &cmd);
        let b = &d.viewpoints["billing-0001"];
        assert_eq!(b.tables[&qn("a")], ViewpointTable::at(55, 66));
        assert_eq!(b.tables[&qn("b")], ViewpointTable::at(COORD_MAX, -7));
        assert_eq!(d.tables, tables);
        assert_eq!(d.viewpoints["auth-0002"], auth);
    }

    #[test]
    fn moving_a_non_member_does_not_add_it() {
        let mut d = with_viewpoints();
        DocCommand::MoveViewpointTables {
            id: "billing-0001".into(),
            moves: vec![(qn("zzz"), 1, 1)],
        }
        .apply(&mut d);
        assert!(!d.viewpoints["billing-0001"].tables.contains_key(&qn("zzz")));
    }

    #[test]
    fn set_viewpoint_tables_adds_and_removes_in_one_step() {
        let mut d = with_viewpoints();
        let cmd = DocCommand::SetViewpointTables {
            id: "billing-0001".into(),
            add: vec![(qn("c"), 400, 0), (qn("d"), 600, -2_000_000)],
            remove: vec![qn("a")],
        };
        round_trip(&mut d, &cmd);
        let members: Vec<_> = d.viewpoints["billing-0001"]
            .tables
            .keys()
            .cloned()
            .collect();
        assert_eq!(members, vec![qn("b"), qn("c"), qn("d")]);
        assert_eq!(
            d.viewpoints["billing-0001"].tables[&qn("d")],
            ViewpointTable::at(600, COORD_MIN)
        );
        assert_eq!(cmd.label(), "viewpoint membership");
    }

    #[test]
    fn rename_and_delete_viewpoint_undo_exactly() {
        let mut d = with_viewpoints();
        round_trip(
            &mut d,
            &DocCommand::RenameViewpoint {
                id: "billing-0001".into(),
                name: "  Payments ".into(),
            },
        );
        assert_eq!(d.viewpoints["billing-0001"].name, "Payments");
        let before = d.clone();
        let inverse = DocCommand::DeleteViewpoint {
            id: "billing-0001".into(),
        }
        .apply(&mut d);
        assert!(!d.viewpoints.contains_key("billing-0001"));
        inverse.apply(&mut d);
        assert_eq!(d, before);
    }

    #[test]
    fn batch_of_color_and_viewpoint_move_undoes_as_one() {
        let mut d = with_viewpoints();
        let before = d.clone();
        let inverse = DocCommand::Batch(vec![
            DocCommand::SetColor {
                tables: vec![qn("a")],
                color: Some("#00ff00".into()),
            },
            DocCommand::MoveViewpointTables {
                id: "billing-0001".into(),
                moves: vec![(qn("a"), 1, 2)],
            },
            DocCommand::MoveViewpointTables {
                id: "billing-0001".into(),
                moves: vec![(qn("a"), 3, 4)],
            },
        ])
        .apply(&mut d);
        assert_eq!(d.tables[&qn("a")].color.as_deref(), Some("#00ff00"));
        assert_eq!(
            d.viewpoints["billing-0001"].tables[&qn("a")],
            ViewpointTable::at(3, 4)
        );
        inverse.apply(&mut d);
        assert_eq!(d, before);
    }

    #[test]
    fn commands_on_a_missing_viewpoint_change_nothing() {
        let mut d = with_viewpoints();
        let before = d.clone();
        let missing = || "nope-0000".to_string();
        for cmd in [
            DocCommand::RenameViewpoint {
                id: missing(),
                name: "X".into(),
            },
            DocCommand::DeleteViewpoint { id: missing() },
            DocCommand::MoveViewpointTables {
                id: missing(),
                moves: vec![(qn("a"), 1, 1)],
            },
            DocCommand::SetViewpointTables {
                id: missing(),
                add: vec![(qn("a"), 1, 1)],
                remove: vec![qn("b")],
            },
            // An existing id is never overwritten by a create.
            DocCommand::CreateViewpoint {
                id: "billing-0001".into(),
                viewpoint: Viewpoint::default(),
            },
        ] {
            assert_eq!(
                cmd.apply(&mut d),
                DocCommand::Restore(Restore::default()),
                "{cmd:?}"
            );
            assert_eq!(d, before, "{cmd:?}");
        }
    }

    #[test]
    fn viewpoint_labels() {
        let id = || "v".to_string();
        let cases = [
            (
                DocCommand::CreateViewpoint {
                    id: id(),
                    viewpoint: Viewpoint::default(),
                },
                "new viewpoint",
            ),
            (
                DocCommand::RenameViewpoint {
                    id: id(),
                    name: "N".into(),
                },
                "rename viewpoint",
            ),
            (DocCommand::DeleteViewpoint { id: id() }, "delete viewpoint"),
            (
                DocCommand::MoveViewpointTables {
                    id: id(),
                    moves: Vec::new(),
                },
                "move",
            ),
            (
                DocCommand::SetViewpointTables {
                    id: id(),
                    add: vec![(qn("a"), 0, 0)],
                    remove: Vec::new(),
                },
                "add to viewpoint",
            ),
            (
                DocCommand::SetViewpointTables {
                    id: id(),
                    add: Vec::new(),
                    remove: vec![qn("a")],
                },
                "remove from viewpoint",
            ),
        ];
        for (cmd, label) in cases {
            assert_eq!(cmd.label(), label);
        }
    }

    #[test]
    fn invalid_color_is_ignored() {
        let mut d = doc();
        let before = d.clone();
        DocCommand::SetColor {
            tables: vec![qn("a")],
            color: Some("red; injected".into()),
        }
        .apply(&mut d);
        assert_eq!(d, before);
    }
}
