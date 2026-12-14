//! Schema diff and rename suggestions (R16, KTD8).
//!
//! [`diff`] compares two [`SchemaModel`]s and returns a [`ChangeSet`]: the
//! tables added, removed and changed (columns, primary key, unique and check
//! constraints, foreign keys, indexes), plus rename candidates. The app shows
//! the change set in the diff preview ([`ChangeSet::summary`]), the developer
//! ticks or unticks the rename candidates ([`AcceptedChanges`]), and
//! [`crate::reconcile::reconcile`] applies the result to the diagram.
//!
//! # Identity
//!
//! Tables are matched by exact [`QualifiedName`] (KTD8). Columns are matched by
//! exact name; reordering columns alone is not a change. Indexes and named
//! constraints are matched by name; unnamed constraints (SQLite foreign keys,
//! for instance) are matched by value, so a changed unnamed constraint shows
//! as one removed plus one added. Enum and composite types and unrepresented
//! objects are not diffed.
//!
//! # Renames
//!
//! A table rename looks like "one table removed, one added". Two kinds of
//! evidence turn such a pair into a [`RenameCandidate`]:
//!
//! - **Explicit:** rename statements extracted from the newly added
//!   migrations (sh-ddl), passed as `explicit_renames`. A pair counts only if
//!   `from` was removed and `to` was added. Chains (`a → b`, `b → c`) collapse
//!   to `a → c`.
//! - **Heuristic:** a removed and an added table of the same [`TableKind`]
//!   whose **column overlap** is at least [`RENAME_OVERLAP_THRESHOLD_PERCENT`]
//!   percent, where
//!
//!   ```text
//!   overlap = |old column names ∩ new column names| / max(|old column names|, |new column names|)
//!   ```
//!
//!   (exact names, duplicates counted once). 9 of 10 columns shared is 90%
//!   and suggested; 5 of 10 is 50% and not. A table with no columns never
//!   matches.
//!
//! When several removed and added tables match each other, pairs are chosen
//! greedily, best first, and no table is used twice. Ranking: higher overlap,
//! then same schema, then longer common name prefix, then `from`, then `to`
//! (byte order). Each chosen candidate lists the other qualifying pairs that
//! share its `from` or its `to` as [`RenameCandidate::alternatives`].
//!
//! Everything here is deterministic: every list is sorted.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::ident::QualifiedName;
use crate::schema::{
    CheckConstraint, Column, ForeignKey, Index, PrimaryKey, SchemaModel, Table, TableKind,
    UniqueConstraint,
};

/// Minimum column overlap, in percent, for a heuristic rename suggestion.
pub const RENAME_OVERLAP_THRESHOLD_PERCENT: u64 = 80;

/// Above this many (removed × added) table pairs the heuristic rename search
/// is skipped. Real migrations are far below it; it only bounds the cost of
/// diffing two unrelated huge schemas.
pub const MAX_HEURISTIC_PAIRS: usize = 250_000;

/// Longest check expression / predicate shown verbatim in summary lines.
const MAX_SUMMARY_EXPR_CHARS: usize = 80;

/// The difference between two schema models.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeSet {
    /// Tables only in the new model, sorted.
    pub added_tables: Vec<QualifiedName>,
    /// Tables only in the old model, sorted.
    pub removed_tables: Vec<QualifiedName>,
    /// Tables in both models whose definition differs, sorted by name.
    pub changed_tables: Vec<TableChange>,
    /// Suggested renames (each pairs one removed and one added table, and no
    /// table appears in two candidates), sorted by `from`. The paired tables
    /// still appear in `added_tables` / `removed_tables`; whether a rename
    /// applies is decided by [`AcceptedChanges`].
    pub rename_candidates: Vec<RenameCandidate>,
}

/// One change to a column, constraint, index or primary key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemChange<T> {
    Added(T),
    Removed(T),
    Altered { old: T, new: T },
}

/// An old and a new value of a table-level property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueChange<T> {
    pub old: T,
    pub new: T,
}

/// How one table's definition changed.
///
/// Columns: removed and altered in old ordinal order, then added in new
/// ordinal order. Named constraints and indexes: by name; then unnamed
/// removed, then unnamed added, each sorted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableChange {
    /// The table's name in the new model.
    pub table: QualifiedName,
    pub kind: Option<ValueChange<TableKind>>,
    pub comment: Option<ValueChange<Option<String>>>,
    pub view_definition: Option<ValueChange<Option<String>>>,
    pub columns: Vec<ItemChange<Column>>,
    pub primary_key: Option<ItemChange<PrimaryKey>>,
    pub unique_constraints: Vec<ItemChange<UniqueConstraint>>,
    pub check_constraints: Vec<ItemChange<CheckConstraint>>,
    pub foreign_keys: Vec<ItemChange<ForeignKey>>,
    pub indexes: Vec<ItemChange<Index>>,
}

impl TableChange {
    /// A change record for `table` with nothing changed.
    pub fn new(table: QualifiedName) -> Self {
        TableChange {
            table,
            kind: None,
            comment: None,
            view_definition: None,
            columns: Vec::new(),
            primary_key: None,
            unique_constraints: Vec::new(),
            check_constraints: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.comment.is_none()
            && self.view_definition.is_none()
            && self.columns.is_empty()
            && self.primary_key.is_none()
            && self.unique_constraints.is_empty()
            && self.check_constraints.is_empty()
            && self.foreign_keys.is_empty()
            && self.indexes.is_empty()
    }

    /// The diff preview's lines for this table, exactly as
    /// [`ChangeSet::summary`] lists them (for example
    /// `public.users: add column nickname text`). Empty when nothing
    /// changed.
    pub fn summary_lines(&self) -> Vec<String> {
        let mut s = ChangeSummary::default();
        summarize_table(self, &mut s);
        s.lines
    }
}

/// Where a rename suggestion came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RenameSource {
    /// A rename statement in a newly added migration.
    Explicit,
    /// Column overlap of a removed and an added table.
    Heuristic,
}

/// A suggested table rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameCandidate {
    pub from: QualifiedName,
    pub to: QualifiedName,
    pub source: RenameSource,
    /// Percent, 0..=100 (rounded down). Explicit renames are always 100;
    /// heuristic ones are the column overlap.
    pub confidence: u8,
    /// Other qualifying heuristic pairs sharing `from` or `to`, best first.
    /// Always empty for explicit renames.
    pub alternatives: Vec<RenameAlternative>,
    /// How the table's definition changed between `from` and `to`
    /// (`changes.table == to`).
    pub changes: TableChange,
}

impl RenameCandidate {
    /// How the rename was found, as the rename checkboxes and the summary's
    /// rename line word it: `explicit`, or `suggested: 92% of columns match`.
    pub fn how(&self) -> String {
        match self.source {
            RenameSource::Explicit => "explicit".to_string(),
            RenameSource::Heuristic => format!("suggested: {}% of columns match", self.confidence),
        }
    }
}

/// A pairing that also qualified but lost to a better one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameAlternative {
    pub from: QualifiedName,
    pub to: QualifiedName,
    /// Column overlap, percent (rounded down).
    pub confidence: u8,
}

/// The developer's choices in the diff preview: which renames to apply.
/// Table additions, removals and definition changes always apply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcceptedChanges {
    /// Accepted `(from, to)` renames.
    pub renames: BTreeSet<(QualifiedName, QualifiedName)>,
}

impl AcceptedChanges {
    /// No renames accepted.
    pub fn none() -> Self {
        AcceptedChanges::default()
    }

    /// Every rename candidate accepted: the pre-checked state of the preview.
    pub fn suggested(changes: &ChangeSet) -> Self {
        AcceptedChanges {
            renames: changes
                .rename_candidates
                .iter()
                .map(|c| (c.from.clone(), c.to.clone()))
                .collect(),
        }
    }

    /// Builder form of [`AcceptedChanges::set_rename`] with `accepted = true`.
    pub fn with_rename(mut self, from: QualifiedName, to: QualifiedName) -> Self {
        self.renames.insert((from, to));
        self
    }

    pub fn set_rename(&mut self, from: QualifiedName, to: QualifiedName, accepted: bool) {
        if accepted {
            self.renames.insert((from, to));
        } else {
            self.renames.remove(&(from, to));
        }
    }

    pub fn is_rename_accepted(&self, from: &QualifiedName, to: &QualifiedName) -> bool {
        self.renames.contains(&(from.clone(), to.clone()))
    }

    /// The renames that actually apply to `changes`, sorted by `from`.
    ///
    /// A pair applies only if `from` is in `removed_tables`, `to` is in
    /// `added_tables`, and they differ. Any accepted pair qualifies, not just
    /// candidates, so the UI may offer an alternative or a manual pairing.
    /// No table is used twice (on either side); on conflict, explicit
    /// candidates win over heuristic ones, which win over other pairs, then
    /// `(from, to)` order decides.
    pub fn effective_renames(&self, changes: &ChangeSet) -> Vec<(QualifiedName, QualifiedName)> {
        let removed: BTreeSet<&QualifiedName> = changes.removed_tables.iter().collect();
        let added: BTreeSet<&QualifiedName> = changes.added_tables.iter().collect();
        let priority = |from: &QualifiedName, to: &QualifiedName| -> u8 {
            changes
                .rename_candidates
                .iter()
                .find(|c| &c.from == from && &c.to == to)
                .map_or(2, |c| match c.source {
                    RenameSource::Explicit => 0,
                    RenameSource::Heuristic => 1,
                })
        };
        let mut pairs: Vec<(u8, &QualifiedName, &QualifiedName)> = self
            .renames
            .iter()
            .filter(|(f, t)| f != t && removed.contains(f) && added.contains(t))
            .map(|(f, t)| (priority(f, t), f, t))
            .collect();
        pairs.sort();
        let mut used: BTreeSet<&QualifiedName> = BTreeSet::new();
        let mut out = Vec::new();
        for (_, f, t) in pairs {
            if used.contains(f) || used.contains(t) {
                continue;
            }
            used.insert(f);
            used.insert(t);
            out.push((f.clone(), t.clone()));
        }
        out.sort();
        out
    }
}

/// Counts shown in the diff preview. "Constraints" are primary keys, unique
/// constraints and check constraints; foreign keys and indexes are counted
/// separately. Column/constraint/index counts include the definition changes
/// of tables renamed by an accepted rename.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeCounts {
    pub tables_added: usize,
    pub tables_removed: usize,
    pub tables_renamed: usize,
    pub tables_changed: usize,
    pub columns_added: usize,
    pub columns_removed: usize,
    pub columns_altered: usize,
    pub constraints_added: usize,
    pub constraints_removed: usize,
    pub constraints_altered: usize,
    pub foreign_keys_added: usize,
    pub foreign_keys_removed: usize,
    pub foreign_keys_altered: usize,
    pub indexes_added: usize,
    pub indexes_removed: usize,
    pub indexes_altered: usize,
}

/// Counts plus human-readable lines for the diff preview.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeSummary {
    pub counts: ChangeCounts,
    /// In order: accepted renames (each followed by its definition changes),
    /// added tables, removed tables, then changed tables, each group sorted
    /// by table name.
    pub lines: Vec<String>,
}

impl ChangeSet {
    /// True when the two models had the same tables with the same
    /// definitions.
    pub fn is_empty(&self) -> bool {
        self.added_tables.is_empty()
            && self.removed_tables.is_empty()
            && self.changed_tables.is_empty()
            && self.rename_candidates.is_empty()
    }

    /// Preview of what applying with `accepted` does. Accepted renames are
    /// listed as renames and their tables are left out of the added/removed
    /// lines and counts.
    pub fn summary(&self, accepted: &AcceptedChanges) -> ChangeSummary {
        let renames = accepted.effective_renames(self);
        let renamed_from: BTreeSet<&QualifiedName> = renames.iter().map(|(f, _)| f).collect();
        let renamed_to: BTreeSet<&QualifiedName> = renames.iter().map(|(_, t)| t).collect();
        let mut s = ChangeSummary::default();

        for (from, to) in &renames {
            s.counts.tables_renamed += 1;
            let candidate = self
                .rename_candidates
                .iter()
                .find(|c| &c.from == from && &c.to == to);
            let why = candidate.map_or_else(String::new, |c| format!(" ({})", c.how()));
            s.lines
                .push(format!("{}{why}", table_rename_line(from, to)));
            if let Some(c) = candidate {
                summarize_table(&c.changes, &mut s);
            }
        }
        for t in &self.added_tables {
            if !renamed_to.contains(t) {
                s.counts.tables_added += 1;
                s.lines.push(format!("Add table {t}"));
            }
        }
        for t in &self.removed_tables {
            if !renamed_from.contains(t) {
                s.counts.tables_removed += 1;
                s.lines.push(format!("Remove table {t}"));
            }
        }
        for c in &self.changed_tables {
            s.counts.tables_changed += 1;
            summarize_table(c, &mut s);
        }
        s
    }
}

/// Compares two models. See the module docs for identity and rename rules.
pub fn diff(
    old: &SchemaModel,
    new: &SchemaModel,
    explicit_renames: &[(QualifiedName, QualifiedName)],
) -> ChangeSet {
    let mut cs = ChangeSet::default();
    for (name, old_t) in &old.tables {
        match new.tables.get(name) {
            None => cs.removed_tables.push(name.clone()),
            // Most tables are untouched by a rebuild; equal tables diff to nothing.
            Some(new_t) if new_t == old_t => {}
            Some(new_t) => {
                let change = diff_table(old_t, new_t);
                if !change.is_empty() {
                    cs.changed_tables.push(change);
                }
            }
        }
    }
    cs.added_tables = new
        .tables
        .keys()
        .filter(|k| !old.tables.contains_key(*k))
        .cloned()
        .collect();

    let removed: BTreeSet<&QualifiedName> = cs.removed_tables.iter().collect();
    let added: BTreeSet<&QualifiedName> = cs.added_tables.iter().collect();

    // Explicit renames, chains collapsed, each table used once.
    let mut used: BTreeSet<QualifiedName> = BTreeSet::new();
    let mut candidates = Vec::new();
    for (from, to) in collapse_chains(explicit_renames) {
        if from == to
            || !removed.contains(&from)
            || !added.contains(&to)
            || used.contains(&from)
            || used.contains(&to)
        {
            continue;
        }
        let changes = diff_table(&old.tables[&from], &new.tables[&to]);
        used.insert(from.clone());
        used.insert(to.clone());
        candidates.push(RenameCandidate {
            from,
            to,
            source: RenameSource::Explicit,
            confidence: 100,
            alternatives: Vec::new(),
            changes,
        });
    }

    candidates.extend(heuristic_renames(old, new, &removed, &added, &used));
    candidates.sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
    cs.rename_candidates = candidates;
    cs
}

/// Applies explicit renames in order, so `a → b` then `b → c` becomes
/// `a → c`.
fn collapse_chains(
    explicit: &[(QualifiedName, QualifiedName)],
) -> Vec<(QualifiedName, QualifiedName)> {
    let mut out: Vec<(QualifiedName, QualifiedName)> = Vec::new();
    for (from, to) in explicit {
        if let Some(entry) = out.iter_mut().find(|(_, t)| t == from) {
            entry.1 = to.clone();
        } else {
            out.push((from.clone(), to.clone()));
        }
    }
    out
}

struct Pair<'a> {
    from: &'a QualifiedName,
    to: &'a QualifiedName,
    common: u64,
    max: u64,
    prefix: usize,
}

impl Pair<'_> {
    fn percent(&self) -> u8 {
        // common <= max and max > 0, so this is 0..=100.
        (self.common * 100 / self.max) as u8
    }

    /// Best first.
    fn rank(&self, other: &Pair<'_>) -> Ordering {
        // Higher overlap first: compare common/max as exact fractions.
        (other.common * self.max)
            .cmp(&(self.common * other.max))
            .then_with(|| {
                let same = |p: &Pair<'_>| p.from.schema == p.to.schema;
                same(other).cmp(&same(self))
            })
            .then_with(|| other.prefix.cmp(&self.prefix))
            .then_with(|| self.from.cmp(other.from))
            .then_with(|| self.to.cmp(other.to))
    }
}

fn column_names(t: &Table) -> BTreeSet<&str> {
    t.columns.iter().map(|c| c.name.as_str()).collect()
}

fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

fn heuristic_renames(
    old: &SchemaModel,
    new: &SchemaModel,
    removed: &BTreeSet<&QualifiedName>,
    added: &BTreeSet<&QualifiedName>,
    used: &BTreeSet<QualifiedName>,
) -> Vec<RenameCandidate> {
    let pool_removed: Vec<(&QualifiedName, &Table, BTreeSet<&str>)> = removed
        .iter()
        .filter(|n| !used.contains(**n))
        .map(|n| (*n, &old.tables[*n], column_names(&old.tables[*n])))
        .collect();
    let pool_added: Vec<(&QualifiedName, &Table, BTreeSet<&str>)> = added
        .iter()
        .filter(|n| !used.contains(**n))
        .map(|n| (*n, &new.tables[*n], column_names(&new.tables[*n])))
        .collect();
    if pool_removed.len().saturating_mul(pool_added.len()) > MAX_HEURISTIC_PAIRS {
        return Vec::new();
    }

    let mut pairs: Vec<Pair<'_>> = Vec::new();
    for (from, old_t, old_cols) in &pool_removed {
        for (to, new_t, new_cols) in &pool_added {
            if old_t.kind != new_t.kind {
                continue;
            }
            let max = old_cols.len().max(new_cols.len()) as u64;
            let min = old_cols.len().min(new_cols.len()) as u64;
            // common <= min, so skip pairs that cannot reach the threshold.
            if max == 0 || min * 100 < RENAME_OVERLAP_THRESHOLD_PERCENT * max {
                continue;
            }
            let common = old_cols.intersection(new_cols).count() as u64;
            if common * 100 < RENAME_OVERLAP_THRESHOLD_PERCENT * max {
                continue;
            }
            pairs.push(Pair {
                from,
                to,
                common,
                max,
                prefix: common_prefix_chars(&from.name, &to.name),
            });
        }
    }
    pairs.sort_by(|a, b| a.rank(b));

    let mut taken: BTreeSet<&QualifiedName> = BTreeSet::new();
    let mut out = Vec::new();
    for (i, p) in pairs.iter().enumerate() {
        if taken.contains(p.from) || taken.contains(p.to) {
            continue;
        }
        taken.insert(p.from);
        taken.insert(p.to);
        let alternatives = pairs
            .iter()
            .enumerate()
            .filter(|(j, q)| *j != i && ((q.from == p.from) ^ (q.to == p.to)))
            .map(|(_, q)| RenameAlternative {
                from: q.from.clone(),
                to: q.to.clone(),
                confidence: q.percent(),
            })
            .collect();
        out.push(RenameCandidate {
            from: p.from.clone(),
            to: p.to.clone(),
            source: RenameSource::Heuristic,
            confidence: p.percent(),
            alternatives,
            changes: diff_table(&old.tables[p.from], &new.tables[p.to]),
        });
    }
    out
}

/// Compares two definitions of one table. The result is keyed by
/// `new.name`.
pub fn diff_table(old: &Table, new: &Table) -> TableChange {
    let mut c = TableChange::new(new.name.clone());
    if old.kind != new.kind {
        c.kind = Some(ValueChange {
            old: old.kind,
            new: new.kind,
        });
    }
    if old.comment != new.comment {
        c.comment = Some(ValueChange {
            old: old.comment.clone(),
            new: new.comment.clone(),
        });
    }
    if old.view_definition != new.view_definition {
        c.view_definition = Some(ValueChange {
            old: old.view_definition.clone(),
            new: new.view_definition.clone(),
        });
    }
    c.columns = diff_columns(&old.columns, &new.columns);
    c.primary_key = match (&old.primary_key, &new.primary_key) {
        (None, None) => None,
        (None, Some(n)) => Some(ItemChange::Added(n.clone())),
        (Some(o), None) => Some(ItemChange::Removed(o.clone())),
        (Some(o), Some(n)) if o != n => Some(ItemChange::Altered {
            old: o.clone(),
            new: n.clone(),
        }),
        (Some(_), Some(_)) => None,
    };
    c.unique_constraints = diff_keyed(&old.unique_constraints, &new.unique_constraints, |u| {
        u.name.as_deref()
    });
    c.check_constraints = diff_keyed(&old.check_constraints, &new.check_constraints, |k| {
        k.name.as_deref()
    });
    c.foreign_keys = diff_keyed(&old.foreign_keys, &new.foreign_keys, |f| f.name.as_deref());
    c.indexes = diff_keyed(&old.indexes, &new.indexes, |i| Some(i.name.as_str()));
    c
}

fn diff_columns(old: &[Column], new: &[Column]) -> Vec<ItemChange<Column>> {
    // First occurrence wins if a (malformed) model repeats a column name.
    let mut new_by_name: BTreeMap<&str, &Column> = BTreeMap::new();
    for col in new {
        new_by_name.entry(col.name.as_str()).or_insert(col);
    }
    let mut old_seen: BTreeSet<&str> = BTreeSet::new();
    let mut out = Vec::new();
    for col in old {
        if !old_seen.insert(col.name.as_str()) {
            continue;
        }
        match new_by_name.get(col.name.as_str()) {
            None => out.push(ItemChange::Removed(col.clone())),
            Some(n) if *n != col => out.push(ItemChange::Altered {
                old: col.clone(),
                new: (*n).clone(),
            }),
            Some(_) => {}
        }
    }
    let mut new_seen: BTreeSet<&str> = BTreeSet::new();
    for col in new {
        if new_seen.insert(col.name.as_str()) && !old_seen.contains(col.name.as_str()) {
            out.push(ItemChange::Added(col.clone()));
        }
    }
    out
}

fn diff_keyed<T, F>(old: &[T], new: &[T], key: F) -> Vec<ItemChange<T>>
where
    T: Clone + Ord,
    F: Fn(&T) -> Option<&str>,
{
    let (old_named, old_unnamed) = partition_by_name(old, &key);
    let (new_named, new_unnamed) = partition_by_name(new, &key);

    let mut out = Vec::new();
    let names: BTreeSet<&str> = old_named.keys().chain(new_named.keys()).copied().collect();
    for name in names {
        match (old_named.get(name), new_named.get(name)) {
            (Some(o), None) => out.push(ItemChange::Removed((*o).clone())),
            (None, Some(n)) => out.push(ItemChange::Added((*n).clone())),
            (Some(o), Some(n)) if o != n => out.push(ItemChange::Altered {
                old: (*o).clone(),
                new: (*n).clone(),
            }),
            _ => {}
        }
    }
    for o in old_unnamed.difference(&new_unnamed) {
        out.push(ItemChange::Removed((*o).clone()));
    }
    for n in new_unnamed.difference(&old_unnamed) {
        out.push(ItemChange::Added((*n).clone()));
    }
    out
}

/// Splits `items` into those with a name (first occurrence of a name wins) and the
/// unnamed rest.
fn partition_by_name<'a, T: Ord>(
    items: &'a [T],
    key: &impl Fn(&T) -> Option<&str>,
) -> (BTreeMap<&'a str, &'a T>, BTreeSet<&'a T>) {
    let mut named = BTreeMap::new();
    let mut unnamed = BTreeSet::new();
    for item in items {
        match key(item) {
            Some(k) => {
                named.entry(k).or_insert(item);
            }
            None => {
                unnamed.insert(item);
            }
        }
    }
    (named, unnamed)
}

// ---------------------------------------------------------------------------
// Summary lines

/// The summary line for a column rename, in the style of
/// [`TableChange::summary_lines`]: `public.accounts: rename column mail →
/// email`. [`diff_table`] never reports renames (it matches columns by
/// name); callers that know of one, such as schema history, add this line.
pub fn column_rename_line(table: &QualifiedName, old: &str, new: &str) -> String {
    format!("{table}: rename column {old} → {new}")
}

/// The summary line for a table rename, as [`ChangeSet::summary`] starts
/// it (without its "(explicit)" or "(suggested: …)" note): `Rename table
/// public.users → public.accounts`.
pub fn table_rename_line(from: &QualifiedName, to: &QualifiedName) -> String {
    format!("Rename table {from} → {to}")
}

fn summarize_table(c: &TableChange, s: &mut ChangeSummary) {
    let t = &c.table;
    if let Some(k) = &c.kind {
        s.lines.push(format!(
            "{t}: kind {} → {}",
            kind_name(k.old),
            kind_name(k.new)
        ));
    }
    if c.comment.is_some() {
        s.lines.push(format!("{t}: comment changed"));
    }
    for ch in &c.columns {
        match ch {
            ItemChange::Added(col) => {
                s.counts.columns_added += 1;
                s.lines
                    .push(format!("{t}: add column {} {}", col.name, col.data_type));
            }
            ItemChange::Removed(col) => {
                s.counts.columns_removed += 1;
                s.lines.push(format!("{t}: remove column {}", col.name));
            }
            ItemChange::Altered { old, new } => {
                s.counts.columns_altered += 1;
                s.lines.push(format!(
                    "{t}: alter column {}: {}",
                    new.name,
                    column_alterations(old, new)
                ));
            }
        }
    }
    if let Some(pk) = &c.primary_key {
        count(
            pk,
            &mut s.counts.constraints_added,
            &mut s.counts.constraints_removed,
            &mut s.counts.constraints_altered,
        );
        push_item_line(s, t, "primary key", pk, pk_desc);
    }
    for u in &c.unique_constraints {
        count(
            u,
            &mut s.counts.constraints_added,
            &mut s.counts.constraints_removed,
            &mut s.counts.constraints_altered,
        );
        push_item_line(s, t, "unique constraint", u, unique_desc);
    }
    for k in &c.check_constraints {
        count(
            k,
            &mut s.counts.constraints_added,
            &mut s.counts.constraints_removed,
            &mut s.counts.constraints_altered,
        );
        push_item_line(s, t, "check constraint", k, check_desc);
    }
    for f in &c.foreign_keys {
        count(
            f,
            &mut s.counts.foreign_keys_added,
            &mut s.counts.foreign_keys_removed,
            &mut s.counts.foreign_keys_altered,
        );
        push_item_line(s, t, "foreign key", f, fk_desc);
    }
    for i in &c.indexes {
        count(
            i,
            &mut s.counts.indexes_added,
            &mut s.counts.indexes_removed,
            &mut s.counts.indexes_altered,
        );
        push_item_line(s, t, "index", i, index_desc);
    }
    if c.view_definition.is_some() {
        s.lines.push(format!("{t}: view definition changed"));
    }
}

fn count<T>(ch: &ItemChange<T>, added: &mut usize, removed: &mut usize, altered: &mut usize) {
    match ch {
        ItemChange::Added(_) => *added += 1,
        ItemChange::Removed(_) => *removed += 1,
        ItemChange::Altered { .. } => *altered += 1,
    }
}

fn push_item_line<T>(
    s: &mut ChangeSummary,
    table: &QualifiedName,
    what: &str,
    ch: &ItemChange<T>,
    desc: fn(&T) -> String,
) {
    let line = match ch {
        ItemChange::Added(x) => format!("{table}: add {what} {}", desc(x)),
        ItemChange::Removed(x) => format!("{table}: remove {what} {}", desc(x)),
        ItemChange::Altered { old, new } => {
            format!("{table}: alter {what} {} → {}", desc(old), desc(new))
        }
    };
    s.lines.push(line);
}

fn kind_name(k: TableKind) -> &'static str {
    match k {
        TableKind::Table => "table",
        TableKind::View => "view",
        TableKind::MaterializedView => "materialized view",
    }
}

fn column_alterations(old: &Column, new: &Column) -> String {
    let mut parts: Vec<String> = Vec::new();
    if old.data_type != new.data_type {
        parts.push(format!("type {} → {}", old.data_type, new.data_type));
    }
    if old.nullable != new.nullable {
        parts.push(if new.nullable {
            "NOT NULL → nullable".into()
        } else {
            "nullable → NOT NULL".into()
        });
    }
    if old.default != new.default {
        parts.push("default changed".into());
    }
    if old.identity != new.identity {
        parts.push("identity changed".into());
    }
    if old.generated != new.generated {
        parts.push("generation expression changed".into());
    }
    if old.comment != new.comment {
        parts.push("comment changed".into());
    }
    parts.join(", ")
}

fn named(name: Option<&str>, rest: String) -> String {
    match name {
        Some(n) => format!("{n} {rest}"),
        None => rest,
    }
}

fn list(items: &[String]) -> String {
    format!("({})", items.join(", "))
}

fn truncate(text: &str) -> String {
    crate::text::truncate_chars(text, MAX_SUMMARY_EXPR_CHARS)
}

fn pk_desc(pk: &PrimaryKey) -> String {
    named(pk.name.as_deref(), list(&pk.columns))
}

fn unique_desc(u: &UniqueConstraint) -> String {
    named(u.name.as_deref(), list(&u.columns))
}

fn check_desc(k: &CheckConstraint) -> String {
    named(k.name.as_deref(), format!("({})", truncate(&k.expression)))
}

fn fk_desc(f: &ForeignKey) -> String {
    named(
        f.name.as_deref(),
        format!(
            "{} → {} {}",
            list(&f.columns),
            f.referenced_table,
            list(&f.referenced_columns)
        ),
    )
}

fn index_desc(i: &Index) -> String {
    let mut s = format!("{} {}", i.name, list(&i.columns));
    if i.unique {
        s.push_str(" unique");
    }
    if let Some(m) = &i.method {
        let _ = write!(s, " using {m}");
    }
    if let Some(p) = &i.predicate {
        let _ = write!(s, " where {}", truncate(p));
    }
    s
}
