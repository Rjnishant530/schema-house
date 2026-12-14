//! Migration provenance (U8, KTD10): which migration unit created, altered
//! or dropped each table.
//!
//! The units are replayed in order into one [`Replay`], and the table set
//! is captured after each unit. Created, altered and dropped tables come
//! from comparing consecutive states. Renames (including `SET SCHEMA` and
//! schema renames) carry a table's identity forward, so a table's creator
//! is the unit that created its earliest ancestor, and the renaming unit
//! counts as altering it. A drop ends an identity: a table dropped and then
//! created again (in the same unit or a later one) has the later creator.
//!
//! The one exception is a rebuild (KTD1): within one unit, an identity that
//! is gone by the end of the unit passes to the table created in that unit
//! which ends it under the identity's pre-unit name, when that table got
//! the name through a rename (SQLite: create `users_new`, drop `users`,
//! rename `users_new` to `users`) or the identity was itself renamed away
//! from it (rename `users` to `users_old`, create `users`, drop
//! `users_old`). The unit counts as altering the table. A plain
//! `DROP TABLE t; CREATE TABLE t` still starts a new identity.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sh_model::{Dialect, QualifiedName, SchemaModel, Table, TableKind, UnrepresentedObject};

use crate::Warning;
use crate::replay::{Replay, TableEvent};

/// What one migration unit did to the tables.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnitProvenance {
    /// The unit id as given (for example the migration file name).
    pub id: String,
    /// Tables and views this unit created, named as they were when the unit
    /// finished. A table created and dropped by the same unit is in no set.
    pub created: BTreeSet<QualifiedName>,
    /// Existing tables and views this unit changed (columns, keys, indexes,
    /// comments, attached triggers, ...) or renamed, named as they were when
    /// the unit finished.
    pub altered: BTreeSet<QualifiedName>,
    /// Tables and views this unit dropped (or replaced by renaming another
    /// table onto their name), named as they were before the unit.
    pub dropped: BTreeSet<QualifiedName>,
    /// Whether at least one statement of this unit could not be parsed (or
    /// the unit was over [`crate::MAX_DDL_BYTES`]). The rest of the unit and
    /// later units still apply.
    pub parse_failed: bool,
    /// Every warning the replay raised for this unit. Statement indexes and
    /// lines are relative to this unit's SQL.
    pub warnings: Vec<Warning>,
    /// The warnings of the statements that could not be parsed (and of an
    /// oversized unit), in order: the subset of `warnings` behind
    /// `parse_failed`. Other warnings (statements parsed but not
    /// represented) are not in it.
    pub parse_errors: Vec<Warning>,
    /// Columns this unit added to base tables that existed before it (or
    /// that it rebuilt), by table name after the unit. Tables the unit
    /// created are not listed: all their columns are new. Only non-empty
    /// sets are present.
    pub columns_added: BTreeMap<QualifiedName, BTreeSet<String>>,
    /// Columns of such tables that this unit renamed or whose type,
    /// nullability or default it changed, by table name after the unit and
    /// column name after the unit. Only non-empty sets are present.
    pub columns_changed: BTreeMap<QualifiedName, BTreeSet<String>>,
    /// The column renames this unit made on such tables, as pre-unit name
    /// to name after the unit, by table name after the unit. Only columns
    /// that survive the unit under a different name are listed.
    pub column_renames: BTreeMap<QualifiedName, BTreeMap<String, String>>,
    /// How the unit changed the table states (KTD3). Folded by
    /// [`Provenance::state_after`].
    pub delta: StepDelta,
}

/// The table states one unit changed (KTD3), by identity (an index into
/// [`Provenance::identities`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StepDelta {
    /// The identities whose table state after the unit differs in any way
    /// from before it, with that state: created, altered, renamed, or with a
    /// foreign key target renamed by another table's rename (which is not an
    /// alteration in [`UnitProvenance::altered`]).
    pub changed: BTreeMap<usize, Arc<TableState>>,
    /// The identities the unit ended (dropped, or replaced by a rename).
    pub ended: BTreeSet<usize>,
}

/// A table or view as provenance tracks it: its definition plus the
/// unrepresented objects attached to it (triggers, partitions, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableState {
    pub table: Table,
    /// Sorted.
    pub attached: Vec<UnrepresentedObject>,
}

/// One table identity over the whole timeline: a table followed through
/// renames and rebuilds, from the unit that created it to the unit that
/// ended it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TableIdentity {
    /// Each name the table had after a unit, with the index of the unit that
    /// gave it that name, in unit order. The first entry is
    /// `(created_in, name after the creating unit)`.
    pub names: Vec<(usize, QualifiedName)>,
    /// Index of the unit that created the table.
    pub created_in: usize,
    /// Indexes of the later units that altered or renamed it, ascending.
    pub altered_in: Vec<usize>,
    /// Index of the unit that dropped it (or replaced it), if any.
    pub ended_in: Option<usize>,
}

impl TableIdentity {
    /// The table's name after the last unit, unless it was dropped.
    pub fn final_name(&self) -> Option<&QualifiedName> {
        match self.ended_in {
            Some(_) => None,
            None => self.names.last().map(|(_, name)| name),
        }
    }

    /// The table's name after unit `unit`, unless it did not exist then.
    pub fn name_at(&self, unit: usize) -> Option<&QualifiedName> {
        if unit < self.created_in || self.ended_in.is_some_and(|end| unit >= end) {
            return None;
        }
        self.names
            .iter()
            .rev()
            .find(|(from, _)| *from <= unit)
            .map(|(_, name)| name)
    }
}

/// The schema after one unit ([`Provenance::state_after`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StepState {
    /// The tables and views that existed after the unit, with their attached
    /// unrepresented objects and the schemas they live in, normalized. Enum
    /// and composite types and free-standing unrepresented objects are not
    /// reconstructed.
    pub schema: SchemaModel,
    /// The identity (an index into [`Provenance::identities`]) of each table
    /// and view in `schema`.
    pub identities: BTreeMap<QualifiedName, usize>,
}

/// Where a table that exists after the last unit came from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TableOrigin {
    /// Index (into [`Provenance::units`]) of the unit that created the
    /// table's earliest ancestor.
    pub created_in: usize,
    /// Indexes of the later units that altered or renamed it, ascending.
    pub altered_in: Vec<usize>,
}

/// Where a column of a base table that exists after the last unit came
/// from (KTD2). Columns are followed through table and column renames and
/// through table rebuilds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColumnOrigin {
    /// Index of the unit that added the column (for a column created with
    /// its table, the table's `created_in`).
    pub added_in: usize,
    /// The column's name when it was added.
    pub added_as: String,
    /// The later units that renamed it or changed its type, nullability or
    /// default, in unit order.
    pub changes: Vec<ColumnChange>,
}

/// One unit's change to a column.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColumnChange {
    /// Index of the unit.
    pub unit: usize,
    /// The column's name before the unit, when the unit renamed it.
    pub renamed_from: Option<String>,
    /// Whether the unit changed the column's data type.
    pub type_changed: bool,
    /// Whether the unit changed the column's nullability.
    pub nullability_changed: bool,
    /// Whether the unit changed the column's default.
    pub default_changed: bool,
}

/// The result of [`migration_provenance`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Provenance {
    /// One entry per input unit, in input order (duplicate ids included).
    pub units: Vec<UnitProvenance>,
    /// Every table and view that exists after the last unit, by its final
    /// name. A table missing here could not be attributed to any unit.
    pub tables: BTreeMap<QualifiedName, TableOrigin>,
    /// The origin of every column of every base table in `tables`, by
    /// final table name and final column name. Views have no entry (they
    /// keep table-level origin).
    pub columns: BTreeMap<QualifiedName, BTreeMap<String, ColumnOrigin>>,
    /// Every table identity the replay saw, including those that were
    /// dropped, in creation order.
    pub identities: Vec<TableIdentity>,
}

impl Provenance {
    /// The tables and views after unit `unit` (an index into `units`): the
    /// fold of the deltas of units `0..=unit`. Past the last unit this is
    /// the state after the last unit; with no units it is empty.
    pub fn state_after(&self, unit: usize) -> StepState {
        let mut states: BTreeMap<usize, &TableState> = BTreeMap::new();
        for u in self.units.iter().take(unit.saturating_add(1)) {
            for id in &u.delta.ended {
                states.remove(id);
            }
            for (id, state) in &u.delta.changed {
                states.insert(*id, state);
            }
        }
        let mut out = StepState::default();
        for (id, state) in states {
            let name = state.table.name.clone();
            if !name.schema.is_empty() {
                out.schema.schemas.insert(name.schema.clone());
            }
            out.schema
                .unrepresented
                .extend(state.attached.iter().cloned());
            out.schema.tables.insert(name.clone(), state.table.clone());
            out.identities.insert(name, id);
        }
        out.schema.normalize();
        out
    }

    /// The table of identity `identity` just before unit `unit`, under its
    /// pre-unit name, with the unit's column renames already applied (so a
    /// diff against the table after the unit sees a renamed column as the
    /// same column). `None` when the identity did not exist before the unit.
    pub fn table_before(&self, unit: usize, identity: usize) -> Option<Table> {
        let state = self.units.get(..unit)?.iter().rev().find_map(|u| {
            if u.delta.ended.contains(&identity) {
                Some(None)
            } else {
                u.delta.changed.get(&identity).map(Some)
            }
        })??;
        let mut table = state.table.clone();
        let renames = self
            .identities
            .get(identity)
            .and_then(|track| track.name_at(unit))
            .and_then(|name| self.units[unit].column_renames.get(name));
        if let Some(renames) = renames {
            rename_columns(&mut table, renames);
        }
        Some(table)
    }

    /// Where column `column` of table `table` (both by final name) came
    /// from.
    pub fn column_origin(&self, table: &QualifiedName, column: &str) -> Option<&ColumnOrigin> {
        self.columns.get(table).and_then(|c| c.get(column))
    }

    /// The unit that created `table` (by its final name).
    pub fn created_in(&self, table: &QualifiedName) -> Option<&UnitProvenance> {
        self.tables
            .get(table)
            .and_then(|o| self.units.get(o.created_in))
    }

    /// Units with at least one statement that could not be parsed.
    pub fn failed_units(&self) -> impl Iterator<Item = &UnitProvenance> {
        self.units.iter().filter(|u| u.parse_failed)
    }

    /// Final names of the existing tables that unit `unit` created or
    /// altered, sorted. Dropped tables are not included.
    pub fn tables_touched_by(&self, unit: usize) -> Vec<QualifiedName> {
        self.tables
            .iter()
            .filter(|(_, o)| o.created_in == unit || o.altered_in.contains(&unit))
            .map(|(name, _)| name.clone())
            .collect()
    }
}

/// Replays `units` (`(unit id, sql)` pairs, in apply order) as `dialect`
/// DDL and reports what each unit did to the tables.
///
/// Pure and never fails: parse failures are recorded on the unit being
/// applied and the replay carries on, so later units still contribute.
/// Session state such as `SET search_path` carries from one unit to the
/// next, as it does in one [`crate::parse_ddl`] call over the concatenated
/// scripts. Each unit is capped at [`crate::MAX_DDL_BYTES`]. Run it off the
/// UI thread on a stack of at least 1 MiB.
pub fn migration_provenance<'a, I>(units: I, dialect: Dialect) -> Provenance
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    migration_provenance_in(units, dialect, None)
}

/// [`migration_provenance`] with unqualified names resolved to
/// `default_schema` instead of the dialect's default, so the replayed names
/// match a schema introspected from a database. Oracle has no fixed default
/// ([`Dialect::default_schema`] is `None`): pass the user the migrations
/// ran as. `None` (or a schemaless dialect) behaves as
/// [`migration_provenance`].
pub fn migration_provenance_in<'a, I>(
    units: I,
    dialect: Dialect,
    default_schema: Option<&str>,
) -> Provenance
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    migration_provenance_after("", units, dialect, default_schema)
}

/// [`migration_provenance_in`] after replaying `setup` first: a script a
/// build applies before the first unit (a migration tool's preamble, such
/// as Flyway's `CREATE SCHEMA` for its managed schemas). The setup is no
/// unit: its warnings are dropped, and a table it creates counts as
/// created by the first unit. An empty `setup` behaves as
/// [`migration_provenance_in`].
pub fn migration_provenance_after<'a, I>(
    setup: &str,
    units: I,
    dialect: Dialect,
    default_schema: Option<&str>,
) -> Provenance
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut replay = match default_schema {
        Some(schema) if dialect.uses_schemas() => Replay::with_default_schema(dialect, schema),
        _ => Replay::new(dialect),
    };
    if !setup.is_empty() {
        replay.apply_script(setup);
    }
    let mut out = Provenance::default();
    // Identity of each table currently in the model, and per identity its
    // track.
    let mut ids: BTreeMap<QualifiedName, usize> = BTreeMap::new();
    let mut identities: Vec<TableIdentity> = Vec::new();
    // Per table identity, the column id of each current column (base
    // tables only), and per column id its origin.
    let mut columns: Vec<BTreeMap<String, usize>> = Vec::new();
    let mut column_origins: Vec<ColumnOrigin> = Vec::new();
    let mut before: BTreeMap<QualifiedName, Arc<TableState>> = BTreeMap::new();

    for (index, (id, sql)) in units.into_iter().enumerate() {
        let events_start = replay.table_events.len();
        let warnings_start = replay.warnings.len();
        let failures_start = replay.parse_failure_warnings.len();
        replay.apply_script(sql);

        let parse_errors: Vec<Warning> = replay.parse_failure_warnings[failures_start..]
            .iter()
            .filter_map(|&i| replay.warnings.get(i).cloned())
            .collect();
        let mut unit = UnitProvenance {
            id: id.to_owned(),
            parse_failed: replay.parse_failure_warnings.len() > failures_start,
            warnings: replay.warnings[warnings_start..].to_vec(),
            parse_errors,
            ..UnitProvenance::default()
        };
        let events = &replay.table_events[events_start..];
        let name_before: BTreeMap<usize, QualifiedName> =
            ids.iter().map(|(name, &id)| (id, name.clone())).collect();
        // Identities renamed in this unit (they count as altered), and
        // those renamed away from their pre-unit name.
        let mut renamed: BTreeSet<usize> = BTreeSet::new();
        let mut renamed_away: BTreeSet<usize> = BTreeSet::new();
        let mut gone: BTreeSet<usize> = BTreeSet::new();
        // Names held by tables created in this unit that got there through a
        // rename.
        let mut fresh_renamed: BTreeSet<QualifiedName> = BTreeSet::new();
        // Column renames on tables that existed before the unit, in order.
        let mut column_renames: BTreeMap<usize, Vec<(&str, &str)>> = BTreeMap::new();

        // Carry identities through this unit's renames and drops, in order.
        for event in events {
            match event {
                TableEvent::Renamed(old, new) => {
                    let moved = ids.remove(old);
                    fresh_renamed.remove(old);
                    if let Some(moved) = moved {
                        renamed.insert(moved);
                        if name_before.get(&moved) == Some(old) {
                            renamed_away.insert(moved);
                        }
                    }
                    // Whatever was at `new` before is replaced.
                    let replaced = match moved {
                        Some(moved) => ids.insert(new.clone(), moved),
                        None => {
                            fresh_renamed.insert(new.clone());
                            ids.remove(new)
                        }
                    };
                    gone.extend(replaced);
                }
                TableEvent::Dropped(name) => {
                    fresh_renamed.remove(name);
                    gone.extend(ids.remove(name));
                }
                // Columns of tables created in this unit are all new.
                TableEvent::ColumnRenamed(table, old, new) => {
                    if let Some(&id) = ids.get(table) {
                        column_renames.entry(id).or_default().push((old, new));
                    }
                }
            }
        }

        let after = snapshot(&replay.model, &before);
        // Safety net: an identity whose table vanished without an event.
        ids.retain(|name, id| {
            let keep = after.contains_key(name);
            if !keep {
                gone.insert(*id);
            }
            keep
        });
        // Rebuilds (KTD1): a gone identity passes to the table created in
        // this unit under its pre-unit name, when a rename was involved.
        gone.retain(|id| {
            let Some(name) = name_before.get(id) else {
                return true;
            };
            let rebuilt = after.contains_key(name)
                && !ids.contains_key(name)
                && (fresh_renamed.contains(name) || renamed_away.contains(id));
            if rebuilt {
                ids.insert(name.clone(), *id);
                renamed.insert(*id);
                // The rebuilt table's columns match the old ones by name.
                column_renames.remove(id);
            }
            !rebuilt
        });
        for id in &gone {
            if let Some(name) = name_before.get(id) {
                unit.dropped.insert(name.clone());
            }
            identities[*id].ended_in = Some(index);
        }
        unit.delta.ended = gone;

        let table_renames: Vec<(&QualifiedName, &QualifiedName)> = events
            .iter()
            .filter_map(|e| match e {
                TableEvent::Renamed(old, new) => Some((old, new)),
                TableEvent::Dropped(_) | TableEvent::ColumnRenamed(..) => None,
            })
            .collect();
        for (name, state) in &after {
            match ids.get(name) {
                Some(&id) => {
                    let old = name_before.get(&id).and_then(|old| before.get(old));
                    let equal = old.is_some_and(|old| old == state);
                    let changed = renamed.contains(&id)
                        || old.is_none_or(|old| !old.same_after(state, equal, &table_renames));
                    if changed {
                        unit.altered.insert(name.clone());
                        identities[id].altered_in.push(index);
                    }
                    if !equal {
                        unit.delta.changed.insert(id, Arc::clone(state));
                    }
                    let track = &mut identities[id];
                    if track.names.last().is_none_or(|(_, last)| last != name) {
                        track.names.push((index, name.clone()));
                    }
                    let renames = column_renames.get(&id).map_or(&[][..], Vec::as_slice);
                    let old_table = old.map(|old| &old.table);
                    // Same columns and no renames: every column keeps its id
                    // and nothing is added or changed.
                    let columns_kept = renames.is_empty()
                        && is_base_table(&state.table)
                        && old_table
                            .is_some_and(|t| is_base_table(t) && t.columns == state.table.columns);
                    if !columns_kept {
                        let mut columns_of = ColumnsOf::new(index, &mut column_origins);
                        columns[id] =
                            columns_of.track(&columns[id], renames, old_table, &state.table);
                        insert_nonempty(&mut unit.columns_added, name, columns_of.added);
                        insert_nonempty(&mut unit.columns_changed, name, columns_of.changed);
                        insert_nonempty(&mut unit.column_renames, name, columns_of.renames);
                    }
                }
                None => {
                    let id = identities.len();
                    ids.insert(name.clone(), id);
                    identities.push(TableIdentity {
                        names: vec![(index, name.clone())],
                        created_in: index,
                        altered_in: Vec::new(),
                        ended_in: None,
                    });
                    unit.delta.changed.insert(id, Arc::clone(state));
                    let mut columns_of = ColumnsOf::new(index, &mut column_origins);
                    columns.push(columns_of.track(&BTreeMap::new(), &[], None, &state.table));
                    unit.created.insert(name.clone());
                }
            }
        }

        before = after;
        out.units.push(unit);
    }

    out.columns = ids
        .iter()
        .filter(|(name, _)| before.get(*name).is_some_and(|s| is_base_table(&s.table)))
        .map(|(name, &id)| {
            let origins = columns[id]
                .iter()
                .map(|(column, &cid)| (column.clone(), column_origins[cid].clone()))
                .collect();
            (name.clone(), origins)
        })
        .collect();
    out.tables = ids
        .into_iter()
        .map(|(name, id)| {
            let track = &identities[id];
            let origin = TableOrigin {
                created_in: track.created_in,
                altered_in: track.altered_in.clone(),
            };
            (name, origin)
        })
        .collect();
    out.identities = identities;
    out
}

fn insert_nonempty<V>(map: &mut BTreeMap<QualifiedName, V>, name: &QualifiedName, value: V)
where
    V: Default + PartialEq,
{
    if value != V::default() {
        map.insert(name.clone(), value);
    }
}

fn is_base_table(table: &Table) -> bool {
    table.kind == TableKind::Table
}

/// Column bookkeeping for one table identity across one unit (KTD2).
struct ColumnsOf<'a> {
    index: usize,
    origins: &'a mut Vec<ColumnOrigin>,
    /// Names (after the unit) of the columns the unit added.
    added: BTreeSet<String>,
    /// Names (after the unit) of the columns the unit renamed or changed.
    changed: BTreeSet<String>,
    /// Pre-unit name to name after the unit, for renamed columns.
    renames: BTreeMap<String, String>,
}

impl<'a> ColumnsOf<'a> {
    fn new(index: usize, origins: &'a mut Vec<ColumnOrigin>) -> Self {
        ColumnsOf {
            index,
            origins,
            added: BTreeSet::new(),
            changed: BTreeSet::new(),
            renames: BTreeMap::new(),
        }
    }

    /// The column ids of `after`'s columns, given the identity's column ids
    /// before the unit (`ids`, by pre-unit name), the unit's column renames
    /// on it in order, and its table before the unit. New columns get new
    /// ids; changes and additions are recorded. A table created in the unit
    /// passes no `before`, and its columns are not listed as added.
    fn track(
        &mut self,
        ids: &BTreeMap<String, usize>,
        renames: &[(&str, &str)],
        before: Option<&Table>,
        after: &Table,
    ) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        if !is_base_table(after) {
            return out;
        }
        let pre_names: BTreeMap<usize, &str> =
            ids.iter().map(|(name, &id)| (id, name.as_str())).collect();
        let mut current = ids.clone();
        for &(old, new) in renames {
            if let Some(id) = current.remove(old) {
                current.insert(new.to_owned(), id);
            }
        }
        for column in &after.columns {
            if out.contains_key(&column.name) {
                continue;
            }
            let id = match current.get(&column.name) {
                Some(&id) => {
                    let pre_name = pre_names.get(&id).copied().unwrap_or_default();
                    let old = before.and_then(|t| t.column(pre_name));
                    let change = ColumnChange {
                        unit: self.index,
                        renamed_from: (pre_name != column.name).then(|| pre_name.to_owned()),
                        type_changed: old.is_some_and(|o| o.data_type != column.data_type),
                        nullability_changed: old.is_some_and(|o| o.nullable != column.nullable),
                        default_changed: old.is_some_and(|o| o.default != column.default),
                    };
                    let changed = change.renamed_from.is_some()
                        || change.type_changed
                        || change.nullability_changed
                        || change.default_changed;
                    if changed {
                        if change.renamed_from.is_some() {
                            self.renames
                                .insert(pre_name.to_owned(), column.name.clone());
                        }
                        self.changed.insert(column.name.clone());
                        self.origins[id].changes.push(change);
                    }
                    id
                }
                None => {
                    if before.is_some() {
                        self.added.insert(column.name.clone());
                    }
                    self.origins.push(ColumnOrigin {
                        added_in: self.index,
                        added_as: column.name.clone(),
                        changes: Vec::new(),
                    });
                    self.origins.len() - 1
                }
            };
            out.insert(column.name.clone(), id);
        }
        out
    }
}

impl TableState {
    /// Whether `self` (a state before a unit) equals `after`, once the
    /// unit's table renames (`renames`, in order) of *other* tables are
    /// applied to this table's foreign key targets (renaming a referenced
    /// table does not alter this one). `equal` is whether `self == after`.
    fn same_after(
        &self,
        after: &TableState,
        equal: bool,
        renames: &[(&QualifiedName, &QualifiedName)],
    ) -> bool {
        if renames.is_empty() {
            return equal;
        }
        let mut rekeyed = self.table.clone();
        for fk in &mut rekeyed.foreign_keys {
            for (old, new) in renames {
                if fk.referenced_table == **old {
                    fk.referenced_table = (*new).clone();
                }
            }
        }
        rekeyed == after.table && self.attached == after.attached
    }
}

/// The tables of `model` with their attached unrepresented objects. A table
/// whose state equals its state in `previous` (under the same name) shares
/// that state.
fn snapshot(
    model: &SchemaModel,
    previous: &BTreeMap<QualifiedName, Arc<TableState>>,
) -> BTreeMap<QualifiedName, Arc<TableState>> {
    let mut attached: BTreeMap<&QualifiedName, Vec<&UnrepresentedObject>> = BTreeMap::new();
    for object in &model.unrepresented {
        if let Some(table) = object
            .table
            .as_ref()
            .filter(|t| model.tables.contains_key(*t))
        {
            attached.entry(table).or_default().push(object);
        }
    }
    model
        .tables
        .iter()
        .map(|(name, table)| {
            let mut objects = attached.remove(name).unwrap_or_default();
            objects.sort();
            let state = match previous.get(name) {
                Some(prev)
                    if prev.table == *table
                        && prev.attached.len() == objects.len()
                        && prev.attached.iter().zip(&objects).all(|(a, b)| a == *b) =>
                {
                    Arc::clone(prev)
                }
                _ => Arc::new(TableState {
                    table: table.clone(),
                    attached: objects.into_iter().cloned().collect(),
                }),
            };
            (name.clone(), state)
        })
        .collect()
}

/// Renames the columns of `table` (and their uses in its keys and indexes)
/// by `renames` (old name to new name), all at once.
fn rename_columns(table: &mut Table, renames: &BTreeMap<String, String>) {
    let rename = |c: &mut String| {
        if let Some(new) = renames.get(c.as_str()) {
            *c = new.clone();
        }
    };
    for c in &mut table.columns {
        rename(&mut c.name);
    }
    if let Some(pk) = &mut table.primary_key {
        pk.columns.iter_mut().for_each(rename);
    }
    for u in &mut table.unique_constraints {
        u.columns.iter_mut().for_each(rename);
    }
    let own = table.name.clone();
    for f in &mut table.foreign_keys {
        f.columns.iter_mut().for_each(rename);
        if f.referenced_table == own {
            f.referenced_columns.iter_mut().for_each(rename);
        }
    }
    for i in &mut table.indexes {
        for c in &mut i.columns {
            // Index entries may carry a suffix such as ` DESC`, and column
            // names may contain spaces: match the whole old name followed
            // by a space, as `Replay::rename_column` does. The longest
            // matching old name wins.
            if let Some(new) = renames.get(c.as_str()) {
                *c = new.clone();
            } else if let Some((rest, new)) = renames
                .iter()
                .filter_map(|(old, new)| {
                    c.strip_prefix(old.as_str())
                        .filter(|r| r.starts_with(' '))
                        .map(|r| (r, new))
                })
                .min_by_key(|(rest, _)| rest.len())
            {
                *c = format!("{new}{rest}");
            }
        }
    }
}
