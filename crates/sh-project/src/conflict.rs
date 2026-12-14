//! Git conflicts in the SchemaHouse files and external edits (R17, KTD6).
//!
//! - [`split_conflict`] recovers each side (and the base, for `diff3` /
//!   `zdiff3` markers) from a conflicted file, with the branch or commit
//!   labels from the marker lines.
//! - [`backup_conflicted`] writes `<file>.conflict-<n>` as a new file before
//!   any resolution is applied.
//! - [`merge_three_way`] / [`merge_external`] merge two diagram documents per
//!   table (and per schema, area, note, lint rule switch, lint suppression,
//!   viewpoint, viewpoint member and the `[source]` block): one-sided
//!   changes apply automatically,
//!   entries changed on both sides are listed for a per-entry choice
//!   ([`MergeOutcome::resolve_with`]).
//!
//! Nothing here silently discards either side.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use sh_model::{
    DiagramDoc, QualifiedName, Snapshot, Suppression, SuppressionKey, TableLayout, Viewpoint,
    ViewpointTable,
};

use crate::persist::read_capped;

/// Most backup files probed for one SchemaHouse file.
pub const MAX_CONFLICT_BACKUPS: u32 = 1000;

/// The sides of a conflicted file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictSides {
    /// The file as it is on the current branch (`<<<<<<<` side).
    pub ours: String,
    /// The file as it is on the merged branch (`>>>>>>>` side).
    pub theirs: String,
    /// The merge base, when every conflict region carries one (`|||||||`).
    pub base: Option<String>,
    pub labels: SideLabels,
    /// Number of conflict regions.
    pub regions: usize,
}

/// Branch or commit names from the marker lines, for the resolver's
/// buttons. Defaults: "mine" / "theirs".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideLabels {
    pub ours: String,
    pub theirs: String,
    pub base: Option<String>,
}

/// Why a conflicted file could not be split into sides.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConflictParseError {
    #[error("no conflict markers found")]
    NoMarkers,
    #[error("line {line}: unexpected conflict marker")]
    UnexpectedMarker { line: usize },
    #[error("conflict region starting at line {line} is not closed")]
    Unterminated { line: usize },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Marker {
    Start,
    Base,
    Mid,
    End,
}

/// Classifies a line as a 7-character git conflict marker. Start, base and
/// end markers may carry a label after a space; the separator stands alone.
fn marker(line: &str) -> Option<(Marker, &str)> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    let labelled = |prefix: &str| -> Option<&str> {
        let rest = line.strip_prefix(prefix)?;
        if rest.is_empty() {
            Some("")
        } else {
            rest.strip_prefix(' ').map(str::trim)
        }
    };
    if let Some(l) = labelled("<<<<<<<") {
        return Some((Marker::Start, l));
    }
    if let Some(l) = labelled("|||||||") {
        return Some((Marker::Base, l));
    }
    if let Some(l) = labelled(">>>>>>>") {
        return Some((Marker::End, l));
    }
    if line.trim_end() == "=======" {
        return Some((Marker::Mid, ""));
    }
    None
}

/// Splits a conflicted file (LF or CRLF) into its sides.
///
/// Text outside conflict regions belongs to every side. `base` is set only
/// when every region has a `|||||||` section (git's `diff3`/`zdiff3`
/// styles); with the default style there is no base.
pub fn split_conflict(text: &str) -> Result<ConflictSides, ConflictParseError> {
    #[derive(PartialEq)]
    enum In {
        Common,
        Ours,
        Base,
        Theirs,
    }
    let mut ours = String::new();
    let mut theirs = String::new();
    let mut base = String::new();
    let mut all_have_base = true;
    let mut region_has_base = false;
    let mut regions = 0usize;
    let mut labels = SideLabels {
        ours: String::new(),
        theirs: String::new(),
        base: None,
    };
    let mut state = In::Common;
    let mut start_line = 0usize;

    for (i, line) in text.split_inclusive('\n').enumerate() {
        let n = i + 1;
        match (marker(line), &state) {
            (Some((Marker::Start, l)), In::Common) => {
                state = In::Ours;
                start_line = n;
                region_has_base = false;
                regions += 1;
                if labels.ours.is_empty() {
                    labels.ours = l.to_string();
                }
            }
            (Some((Marker::Base, l)), In::Ours) => {
                state = In::Base;
                region_has_base = true;
                if labels.base.is_none() && !l.is_empty() {
                    labels.base = Some(l.to_string());
                }
            }
            (Some((Marker::Mid, _)), In::Ours | In::Base) => state = In::Theirs,
            (Some((Marker::End, l)), In::Theirs) => {
                state = In::Common;
                all_have_base &= region_has_base;
                if labels.theirs.is_empty() {
                    labels.theirs = l.to_string();
                }
            }
            // A lone `=======` outside a region is ordinary text.
            (Some((Marker::Mid, _)), In::Common) => {
                ours.push_str(line);
                theirs.push_str(line);
                base.push_str(line);
            }
            (Some(_), _) => return Err(ConflictParseError::UnexpectedMarker { line: n }),
            (None, In::Common) => {
                ours.push_str(line);
                theirs.push_str(line);
                base.push_str(line);
            }
            (None, In::Ours) => ours.push_str(line),
            (None, In::Base) => base.push_str(line),
            (None, In::Theirs) => theirs.push_str(line),
        }
    }
    if state != In::Common {
        return Err(ConflictParseError::Unterminated { line: start_line });
    }
    if regions == 0 {
        return Err(ConflictParseError::NoMarkers);
    }
    if labels.ours.is_empty() {
        labels.ours = "mine".into();
    }
    if labels.theirs.is_empty() {
        labels.theirs = "theirs".into();
    }
    if !all_have_base {
        labels.base = None;
    }
    Ok(ConflictSides {
        ours,
        theirs,
        base: all_have_base.then_some(base),
        labels,
        regions,
    })
}

/// Copies the conflicted file `path` to a new `<name>.conflict-<n>` next to
/// it (the lowest free `n` from 1), created with `create_new` so nothing is
/// ever overwritten. When an existing backup already holds exactly these
/// bytes it is reused, so reopening a conflicted project doesn't pile up
/// copies. Returns the backup path.
pub fn backup_conflicted(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?
        .to_string_lossy()
        .into_owned();
    let dir = path.parent().unwrap_or(Path::new("."));
    for n in 1..=MAX_CONFLICT_BACKUPS {
        let candidate = dir.join(format!("{name}.conflict-{n}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut f) => {
                f.write_all(bytes)?;
                f.sync_all()?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let same = std::fs::symlink_metadata(&candidate)
                    .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
                    && matches!(
                        read_capped(&candidate, bytes.len() as u64),
                        Ok(Some(existing)) if existing == bytes
                    );
                if same {
                    return Ok(candidate);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("too many conflict backups of {name}"),
    ))
}

// ------------------------------------------------------------------ diagram

/// `schemahouse.toml` with git conflict markers (AE6).
#[derive(Debug, Clone, PartialEq)]
pub struct DiagramConflict {
    pub path: PathBuf,
    /// The backup written before any resolution.
    pub backup: PathBuf,
    pub labels: SideLabels,
    /// Each side parsed strictly; `Err` holds why that side is unusable.
    pub ours: Result<DiagramDoc, String>,
    pub theirs: Result<DiagramDoc, String>,
    pub base: Option<Result<DiagramDoc, String>>,
    /// Our or their side holds keys this build does not know (KTD1 of the
    /// schema-lint plan): its `Err` starts with "written by a newer
    /// SchemaHouse".
    newer: bool,
}

/// How a conflict side that holds unknown keys is labelled.
const WRITTEN_BY_NEWER: &str = "written by a newer SchemaHouse";

impl DiagramConflict {
    pub(crate) fn from_sides(path: PathBuf, backup: PathBuf, sides: &ConflictSides) -> Self {
        let parse = |t: &str| match DiagramDoc::from_toml_str_lenient(t) {
            Ok(read) => read
                .into_strict()
                .map_err(|e| format!("{WRITTEN_BY_NEWER}: {e}")),
            Err(e) => Err(e.to_string()),
        };
        let ours = parse(&sides.ours);
        let theirs = parse(&sides.theirs);
        let newer = [&ours, &theirs].iter().any(|side| {
            side.as_ref()
                .is_err_and(|e| e.starts_with(WRITTEN_BY_NEWER))
        });
        DiagramConflict {
            path,
            backup,
            labels: sides.labels.clone(),
            ours,
            theirs,
            base: sides.base.as_deref().map(parse),
            newer,
        }
    }

    /// A side was written by a newer SchemaHouse. Every resolution would
    /// drop its unknown keys, so none is offered in this build.
    pub fn written_by_newer(&self) -> bool {
        self.newer
    }

    /// "Use mine" (`None` when unavailable).
    pub fn mine(&self) -> Option<&DiagramDoc> {
        self.ours.as_ref().ok().filter(|_| !self.newer)
    }

    /// "Use theirs" (`None` when unavailable).
    pub fn theirs(&self) -> Option<&DiagramDoc> {
        self.theirs.as_ref().ok().filter(|_| !self.newer)
    }

    /// "Merge per table". `None` when a side doesn't parse.
    pub fn merge_per_table(&self) -> Option<MergeOutcome> {
        let base = match &self.base {
            Some(Ok(b)) => Some(b),
            _ => None,
        };
        Some(merge_three_way(self.mine()?, base, self.theirs()?))
    }
}

/// How the developer resolved a [`DiagramConflict`].
#[derive(Debug, Clone, PartialEq)]
// Built once per resolution and consumed at once: boxing the document would
// only add noise at every call site.
#[allow(clippy::large_enum_variant)]
pub enum DiagramResolution {
    UseMine,
    UseTheirs,
    /// The result of [`MergeOutcome::resolve_with`] (or a clean
    /// [`MergeOutcome::merged`]).
    Merged(DiagramDoc),
}

// ------------------------------------------------------------------ snapshot

/// `schemahouse.snapshot.json` with git conflict markers. Resolved by taking
/// either side (KTD6); drift detection then surfaces the other side's
/// migrations.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotConflict {
    pub path: PathBuf,
    pub backup: PathBuf,
    pub labels: SideLabels,
    pub ours: Result<Snapshot, String>,
    pub theirs: Result<Snapshot, String>,
}

impl SnapshotConflict {
    pub(crate) fn from_sides(path: PathBuf, backup: PathBuf, sides: &ConflictSides) -> Self {
        let parse = |t: &str| Snapshot::from_json_str(t).map_err(|e| e.to_string());
        SnapshotConflict {
            path,
            backup,
            labels: sides.labels.clone(),
            ours: parse(&sides.ours),
            theirs: parse(&sides.theirs),
        }
    }

    pub fn side(&self, side: Side) -> Option<&Snapshot> {
        match side {
            Side::Mine => self.ours.as_ref().ok(),
            Side::Theirs => self.theirs.as_ref().ok(),
        }
    }
}

/// A conflicted file whose sides could not be recovered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableConflict {
    pub path: PathBuf,
    pub backup: Option<PathBuf>,
    pub message: String,
}

/// Conflicts found when opening a project.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Conflicts {
    pub diagram: Option<DiagramConflict>,
    pub snapshot: Option<SnapshotConflict>,
    /// Files with markers that could not be split (or backed up). The app
    /// shows the message; the file is never overwritten.
    pub unreadable: Vec<UnreadableConflict>,
}

impl Conflicts {
    pub fn is_empty(&self) -> bool {
        self.diagram.is_none() && self.snapshot.is_none() && self.unreadable.is_empty()
    }
}

// ------------------------------------------------------------------ merge

/// Which side to keep for one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Side {
    /// The local / current-branch side.
    Mine,
    /// The external / merged-branch side.
    Theirs,
}

/// One mergeable entry of a [`DiagramDoc`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MergeKey {
    /// The `[source]` block (adapter, dialect, image, embedded DDL).
    Source,
    /// `[lint.rules."<id>"]`: one rule switch.
    LintRule(String),
    Schema(String),
    /// A table's layout entry, without its suppressions.
    Table(QualifiedName),
    /// One lint suppression on a table.
    Suppression(QualifiedName, SuppressionKey),
    Area(String),
    Note(String),
    /// A viewpoint's existence and name (focus-views plan KTD7). When one
    /// side deleted it and the other changed it, this one key stands for
    /// the whole viewpoint, members included.
    Viewpoint(String),
    /// One member's position in a viewpoint: viewpoint id, table.
    ViewpointTable(String, QualifiedName),
}

impl fmt::Display for MergeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MergeKey::Source => f.write_str("[source]"),
            MergeKey::LintRule(r) => write!(f, "lint rule {r}"),
            MergeKey::Suppression(t, k) => write!(f, "suppression {k} on table {t}"),
            MergeKey::Schema(s) => write!(f, "schema {s}"),
            MergeKey::Table(t) => write!(f, "table {t}"),
            MergeKey::Area(a) => write!(f, "area {a}"),
            MergeKey::Note(n) => write!(f, "note {n}"),
            MergeKey::Viewpoint(v) => write!(f, "viewpoint {v}"),
            MergeKey::ViewpointTable(v, t) => write!(f, "table {t} in viewpoint {v}"),
        }
    }
}

/// The result of a per-entry merge.
#[derive(Debug, Clone, PartialEq)]
pub struct MergeOutcome {
    /// Every agreed or one-sided change applied. Entries in `conflicts`
    /// provisionally hold the [`Side::Mine`] value.
    pub merged: DiagramDoc,
    /// Entries changed differently on both sides, sorted.
    pub conflicts: Vec<MergeKey>,
    mine: DiagramDoc,
    theirs: DiagramDoc,
    /// Every merged suppression, provisionally [`Side::Mine`] where
    /// conflicted, including those on a table `merged` lacks for now (a
    /// table conflict), so a choice for that table can bring them back.
    suppressions: Suppressions,
}

impl MergeOutcome {
    /// No entry needs a choice.
    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
    }

    pub fn mine(&self) -> &DiagramDoc {
        &self.mine
    }

    pub fn theirs(&self) -> &DiagramDoc {
        &self.theirs
    }

    /// `key` for the resolver: viewpoints are named by their name (mine,
    /// else theirs) rather than their id; every other key is its
    /// `Display` text.
    pub fn label(&self, key: &MergeKey) -> String {
        let name = |id: &str| {
            [&self.mine, &self.theirs]
                .iter()
                .find_map(|d| d.viewpoints.get(id))
                .map(|v| format!("viewpoint {:?}", v.name))
        };
        match key {
            MergeKey::Viewpoint(id) => name(id),
            MergeKey::ViewpointTable(id, t) => name(id).map(|v| format!("table {t} in {v}")),
            _ => None,
        }
        .unwrap_or_else(|| key.to_string())
    }

    /// Applies a choice for every conflicted entry. Missing choices are
    /// returned as the error (nothing is guessed).
    pub fn resolve_with(
        &self,
        choices: &BTreeMap<MergeKey, Side>,
    ) -> Result<DiagramDoc, Vec<MergeKey>> {
        let missing: Vec<MergeKey> = self
            .conflicts
            .iter()
            .filter(|k| !choices.contains_key(*k))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(missing);
        }
        let mut doc = self.merged.clone();
        let mut suppressions = self.suppressions.clone();
        for key in &self.conflicts {
            let from = match choices[key] {
                Side::Mine => &self.mine,
                Side::Theirs => &self.theirs,
            };
            if let MergeKey::Viewpoint(id) = key
                && deleted_on_one_side(&self.mine, &self.theirs, id)
            {
                set_whole_viewpoint(&mut doc, from, id);
                continue;
            }
            copy_entry(&mut doc, &mut suppressions, from, key);
        }
        attach_suppressions(&mut doc, &suppressions);
        Ok(doc)
    }
}

/// Every table's suppressions as one map, each suppression its own entry
/// (schema-lint plan U2). Merged separately from the table layouts, so a
/// suppression added on one side and a move on the other never overwrite
/// each other.
type Suppressions = BTreeMap<(QualifiedName, SuppressionKey), Suppression>;

/// `doc`'s table layouts without their suppressions, and the suppressions.
/// The same split serves any future per-entry list kept inside a table
/// entry: give it its own map and [`MergeKey`] variant.
fn split_tables(doc: &DiagramDoc) -> (BTreeMap<QualifiedName, TableLayout>, Suppressions) {
    let mut layouts = BTreeMap::new();
    let mut suppressions = BTreeMap::new();
    for (name, t) in &doc.tables {
        let mut layout = t.clone();
        for (key, s) in std::mem::take(&mut layout.suppress) {
            suppressions.insert((name.clone(), key), s);
        }
        layouts.insert(name.clone(), layout);
    }
    (layouts, suppressions)
}

/// Sets every table's suppressions from `suppressions`. Suppressions on a
/// table `doc` has no entry for are not written: a table entry resolved to
/// absent takes its suppressions with it, like a drop.
fn attach_suppressions(doc: &mut DiagramDoc, suppressions: &Suppressions) {
    for t in doc.tables.values_mut() {
        t.suppress.clear();
    }
    for ((table, key), s) in suppressions {
        if let Some(t) = doc.tables.get_mut(table) {
            t.suppress.insert(key.clone(), s.clone());
        }
    }
}

/// Every viewpoint's member positions as one map, each member its own
/// entry, keyed by viewpoint id and table.
type Members = BTreeMap<(String, QualifiedName), ViewpointTable>;

/// `doc`'s viewpoint names by id, and the members.
fn split_viewpoints(doc: &DiagramDoc) -> (BTreeMap<String, String>, Members) {
    let mut names = BTreeMap::new();
    let mut members = BTreeMap::new();
    for (id, v) in &doc.viewpoints {
        names.insert(id.clone(), v.name.clone());
        for (table, m) in &v.tables {
            members.insert((id.clone(), table.clone()), *m);
        }
    }
    (names, members)
}

/// Whether viewpoint `id` exists on exactly one side.
fn deleted_on_one_side(mine: &DiagramDoc, theirs: &DiagramDoc, id: &str) -> bool {
    mine.viewpoints.contains_key(id) != theirs.viewpoints.contains_key(id)
}

/// Copies viewpoint `id` with all its members from `from`, or removes it.
fn set_whole_viewpoint(doc: &mut DiagramDoc, from: &DiagramDoc, id: &str) {
    match from.viewpoints.get(id) {
        Some(v) => {
            doc.viewpoints.insert(id.to_string(), v.clone());
        }
        None => {
            doc.viewpoints.remove(id);
        }
    }
}

/// The rule switches as a map, for [`merge_map`].
fn rules(doc: &DiagramDoc) -> BTreeMap<String, ()> {
    doc.lint
        .disabled_rules
        .iter()
        .map(|r| (r.clone(), ()))
        .collect()
}

fn copy_entry(
    doc: &mut DiagramDoc,
    suppressions: &mut Suppressions,
    from: &DiagramDoc,
    key: &MergeKey,
) {
    fn set<K: Ord + Clone, V: Clone>(to: &mut BTreeMap<K, V>, from: Option<&V>, k: &K) {
        match from {
            Some(v) => {
                to.insert(k.clone(), v.clone());
            }
            None => {
                to.remove(k);
            }
        }
    }
    match key {
        MergeKey::Source => doc.source = from.source.clone(),
        MergeKey::LintRule(r) => {
            if from.lint.disabled_rules.contains(r) {
                doc.lint.disabled_rules.insert(r.clone());
            } else {
                doc.lint.disabled_rules.remove(r);
            }
        }
        MergeKey::Schema(k) => set(&mut doc.schemas, from.schemas.get(k), k),
        // The layout only; suppressions are attached afterwards.
        MergeKey::Table(k) => set(&mut doc.tables, from.tables.get(k), k),
        MergeKey::Suppression(t, k) => set(
            suppressions,
            from.tables.get(t).and_then(|l| l.suppress.get(k)),
            &(t.clone(), k.clone()),
        ),
        MergeKey::Area(k) => set(&mut doc.areas, from.areas.get(k), k),
        MergeKey::Note(k) => set(&mut doc.notes, from.notes.get(k), k),
        // Both sides hold the viewpoint (a deletion is copied whole by
        // `resolve_with`): the name only, members are their own entries.
        MergeKey::Viewpoint(id) => {
            if let (Some(v), Some(name)) = (
                doc.viewpoints.get_mut(id),
                from.viewpoints.get(id).map(|v| &v.name),
            ) {
                v.name = name.clone();
            }
        }
        MergeKey::ViewpointTable(id, t) => {
            if let Some(v) = doc.viewpoints.get_mut(id) {
                set(
                    &mut v.tables,
                    from.viewpoints.get(id).and_then(|v| v.tables.get(t)),
                    t,
                );
            }
        }
    }
}

/// Per-entry three-way merge.
///
/// With a `base`: an entry equal on both sides is kept; changed (added,
/// edited or removed) on one side only, that side wins; changed differently
/// on both, it is a conflict. Without a base (git's default conflict style
/// has none): equal entries are kept, an entry present on one side only is
/// kept (a deletion is never applied without knowing it was one), and
/// differing entries are conflicts.
///
/// A table's layout and each of its lint suppressions are separate entries
/// ([`MergeKey::Table`], [`MergeKey::Suppression`]), and so is each rule
/// switch ([`MergeKey::LintRule`]). When a merged suppression's table
/// resolves to absent (one side dropped the table, the other suppressed on
/// it), the table becomes a conflict, so no suppression is left without its
/// table and none is dropped without asking.
///
/// Viewpoints merge the same way (focus-views plan KTD7): a viewpoint's
/// name ([`MergeKey::Viewpoint`]) and each member's position
/// ([`MergeKey::ViewpointTable`]) are separate entries. A viewpoint deleted
/// on one side and changed (renamed, or a member added, moved or removed)
/// on the other is the single conflict [`MergeKey::Viewpoint`], and either
/// choice takes the whole viewpoint from that side, so members never
/// outlive their viewpoint.
pub fn merge_three_way(
    mine: &DiagramDoc,
    base: Option<&DiagramDoc>,
    theirs: &DiagramDoc,
) -> MergeOutcome {
    let mut merged = mine.clone();
    let mut conflicts = Vec::new();

    let source = merge_value(
        Some(&mine.source),
        base.map(|b| Some(&b.source)),
        Some(&theirs.source),
    );
    match source {
        Pick::Value(Some(v)) => merged.source = v.clone(),
        Pick::Value(None) => {}
        Pick::Conflict => conflicts.push(MergeKey::Source),
    }
    merge_map(
        &mut merged.schemas,
        &mine.schemas,
        base.map(|b| &b.schemas),
        &theirs.schemas,
        MergeKey::Schema,
        &mut conflicts,
    );
    let mine_rules = rules(mine);
    let mut merged_rules = mine_rules.clone();
    merge_map(
        &mut merged_rules,
        &mine_rules,
        base.map(rules).as_ref(),
        &rules(theirs),
        MergeKey::LintRule,
        &mut conflicts,
    );
    merged.lint.disabled_rules = merged_rules.into_keys().collect();

    let (mine_tables, mine_suppressions) = split_tables(mine);
    let base_split = base.map(split_tables);
    let (theirs_tables, theirs_suppressions) = split_tables(theirs);
    merged.tables = mine_tables.clone();
    merge_map(
        &mut merged.tables,
        &mine_tables,
        base_split.as_ref().map(|(t, _)| t),
        &theirs_tables,
        MergeKey::Table,
        &mut conflicts,
    );
    let mut suppressions = mine_suppressions.clone();
    merge_map(
        &mut suppressions,
        &mine_suppressions,
        base_split.as_ref().map(|(_, s)| s),
        &theirs_suppressions,
        |(t, k)| MergeKey::Suppression(t, k),
        &mut conflicts,
    );
    let orphaned: BTreeSet<&QualifiedName> = suppressions
        .keys()
        .map(|(t, _)| t)
        .filter(|t| !merged.tables.contains_key(*t))
        .collect();
    for table in orphaned {
        let key = MergeKey::Table(table.clone());
        if !conflicts.contains(&key) {
            conflicts.push(key);
        }
        // A conflicted entry holds the mine value.
        if let Some(layout) = mine_tables.get(table) {
            merged.tables.insert(table.clone(), layout.clone());
        }
    }
    attach_suppressions(&mut merged, &suppressions);
    merge_map(
        &mut merged.areas,
        &mine.areas,
        base.map(|b| &b.areas),
        &theirs.areas,
        MergeKey::Area,
        &mut conflicts,
    );
    merge_map(
        &mut merged.notes,
        &mine.notes,
        base.map(|b| &b.notes),
        &theirs.notes,
        MergeKey::Note,
        &mut conflicts,
    );
    merge_viewpoints(&mut merged, mine, base, theirs, &mut conflicts);
    conflicts.sort();
    MergeOutcome {
        merged,
        conflicts,
        mine: mine.clone(),
        theirs: theirs.clone(),
        suppressions,
    }
}

/// Merges the viewpoints of `mine`, `base` and `theirs` into `merged`
/// (which holds `mine`'s). See [`merge_three_way`].
fn merge_viewpoints(
    merged: &mut DiagramDoc,
    mine: &DiagramDoc,
    base: Option<&DiagramDoc>,
    theirs: &DiagramDoc,
    conflicts: &mut Vec<MergeKey>,
) {
    let (mine_names, mine_members) = split_viewpoints(mine);
    let base_split = base.map(split_viewpoints);
    let (theirs_names, theirs_members) = split_viewpoints(theirs);
    let mut names = mine_names.clone();
    merge_map(
        &mut names,
        &mine_names,
        base_split.as_ref().map(|(n, _)| n),
        &theirs_names,
        MergeKey::Viewpoint,
        conflicts,
    );
    let mut members = mine_members.clone();
    merge_map(
        &mut members,
        &mine_members,
        base_split.as_ref().map(|(_, m)| m),
        &theirs_members,
        |(id, t)| MergeKey::ViewpointTable(id, t),
        conflicts,
    );

    // A deletion against a change: one conflict for the whole viewpoint,
    // provisionally mine.
    let ids: BTreeSet<&String> = mine_names.keys().chain(theirs_names.keys()).collect();
    for id in ids {
        if !deleted_on_one_side(mine, theirs, id) {
            continue;
        }
        let header = MergeKey::Viewpoint(id.clone());
        let member_conflict = |k: &MergeKey| matches!(k, MergeKey::ViewpointTable(v, _) if v == id);
        let orphans = !names.contains_key(id) && members.keys().any(|(v, _)| v == id);
        if !(conflicts.contains(&header) || orphans || conflicts.iter().any(member_conflict)) {
            continue;
        }
        conflicts.retain(|k| !member_conflict(k));
        if !conflicts.contains(&header) {
            conflicts.push(header);
        }
        names.remove(id);
        members.retain(|(v, _), _| v != id);
        if let Some(v) = mine.viewpoints.get(id) {
            names.insert(id.clone(), v.name.clone());
            for (t, m) in &v.tables {
                members.insert((id.clone(), t.clone()), *m);
            }
        }
    }

    merged.viewpoints = names
        .into_iter()
        .map(|(id, name)| {
            (
                id,
                Viewpoint {
                    name,
                    tables: BTreeMap::new(),
                },
            )
        })
        .collect();
    for ((id, t), m) in members {
        // Members of a viewpoint resolved absent were handled above.
        if let Some(v) = merged.viewpoints.get_mut(&id) {
            v.tables.insert(t, m);
        }
    }
}

/// External change while a local save is pending: `base` is the
/// document as last loaded or saved, `local_pending` the in-memory document,
/// `external` the file's new content.
pub fn merge_external(
    local_pending: &DiagramDoc,
    base: &DiagramDoc,
    external: &DiagramDoc,
) -> MergeOutcome {
    merge_three_way(local_pending, Some(base), external)
}

enum Pick<'a, V> {
    /// The merged value (`None` = absent).
    Value(Option<&'a V>),
    Conflict,
}

fn merge_value<'a, V: PartialEq>(
    mine: Option<&'a V>,
    base: Option<Option<&'a V>>,
    theirs: Option<&'a V>,
) -> Pick<'a, V> {
    if mine == theirs {
        return Pick::Value(mine);
    }
    match base {
        Some(b) if b == mine => Pick::Value(theirs),
        Some(b) if b == theirs => Pick::Value(mine),
        Some(_) => Pick::Conflict,
        None => match (mine, theirs) {
            (None, t) => Pick::Value(t),
            (m, None) => Pick::Value(m),
            _ => Pick::Conflict,
        },
    }
}

fn merge_map<K: Ord + Clone, V: Clone + PartialEq>(
    merged: &mut BTreeMap<K, V>,
    mine: &BTreeMap<K, V>,
    base: Option<&BTreeMap<K, V>>,
    theirs: &BTreeMap<K, V>,
    key: impl Fn(K) -> MergeKey,
    conflicts: &mut Vec<MergeKey>,
) {
    let keys: BTreeSet<&K> = mine.keys().chain(theirs.keys()).collect();
    for k in keys {
        match merge_value(mine.get(k), base.map(|b| b.get(k)), theirs.get(k)) {
            Pick::Value(Some(v)) => {
                merged.insert(k.clone(), v.clone());
            }
            Pick::Value(None) => {
                merged.remove(k);
            }
            Pick::Conflict => conflicts.push(key(k.clone())),
        }
    }
}
