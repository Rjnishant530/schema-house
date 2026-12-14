//! The review model (migration-review plan U5): one egui-free answer to
//! "what does this branch change in the schema", read by the review canvas,
//! the change panel, the Markdown and the image.
//!
//! [`Review::new`] diffs the base snapshot against the head (KTD10),
//! pre-accepts every rename suggestion, places every removed table once as
//! a ghost (KTD11, with the canonical metric) and builds the scene: the
//! head schema and layout plus the ghosts, and extra edges for foreign keys
//! removed from head tables. [`Review::set_rename`] and
//! [`Review::set_changed_only`] recompute marks, counts, the change list and
//! the scene's `hidden` flags; ghost positions never change.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use sh_geometry::{DiagramGeometry, EdgeGeometry, EdgeKind, ExtraEdge};
use sh_layout::GhostInput;
use sh_model::diff::MAX_HEURISTIC_PAIRS;
use sh_model::{
    AcceptedChanges, ChangeCounts, ChangeSet, DiagramDoc, Dialect, Direction, FkGraph, ForeignKey,
    ItemChange, NeighborhoodQuery, Provenance, QualifiedName, RenameSource, SchemaModel, Snapshot,
    Table, TableChange, TableLayout, diff,
};

use crate::escape::display_value;

/// Commit ids in every output are this many leading characters of the full
/// id, so the text is the same in every clone (KTD6).
pub const SHORT_ID_LEN: usize = 12;

/// What every surface says when the compared tables are identical (R19).
pub const NO_SCHEMA_CHANGES: &str = "No schema changes";

/// The first [`SHORT_ID_LEN`] characters of `id`.
pub fn short_id(id: &str) -> &str {
    id.char_indices()
        .nth(SHORT_ID_LEN)
        .map_or(id, |(i, _)| &id[..i])
}

/// The two sides a review names in its header (R3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewHeader {
    pub base: BaseLabel,
    pub head: HeadLabel,
}

/// The base side: a ref (or the typed text) and the commit it pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseLabel {
    /// The short ref name, or the text the developer typed.
    pub label: String,
    /// The full commit id.
    pub commit: String,
    pub mode: BaseMode,
    /// The base commit is the current HEAD commit.
    pub is_head: bool,
}

impl BaseLabel {
    pub fn short_id(&self) -> &str {
        short_id(&self.commit)
    }
}

/// Whether the base is the merge-base with the ref or the ref's tip (R2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseMode {
    MergeBase,
    Tip,
}

/// The head side: always the working copy (Key Decisions).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadLabel {
    /// The checked-out branch; `None` when HEAD is detached.
    pub branch: Option<String>,
    /// The full HEAD commit id; `None` before the first commit.
    pub commit: Option<String>,
}

impl HeadLabel {
    pub fn short_id(&self) -> Option<&str> {
        self.commit.as_deref().map(short_id)
    }
}

/// A piece of a message: fixed wording, or a value from the schema, git
/// or the filesystem that each surface escapes its own way (KTD12): a code
/// span in Markdown, [`display_value`] elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    Value(String),
}

fn text(s: impl Into<String>) -> Segment {
    Segment::Text(s.into())
}

fn value(s: impl Into<String>) -> Segment {
    Segment::Value(s.into())
}

/// Writes `segments` as plain text, values through [`display_value`].
pub fn plain_text(segments: &[Segment]) -> String {
    segments
        .iter()
        .map(|s| match s {
            Segment::Text(t) => t.clone(),
            Segment::Value(v) => display_value(v).into_owned(),
        })
        .collect()
}

impl ReviewHeader {
    /// `main (merge-base a1b2c3d4e5f6)`, `v1 (tip ...)`; a base equal to HEAD
    /// adds ", the current commit".
    pub fn base_segments(&self) -> Vec<Segment> {
        let b = &self.base;
        let mode = match b.mode {
            BaseMode::MergeBase => " (merge-base ",
            BaseMode::Tip => " (tip ",
        };
        let mut out = vec![value(&b.label), text(mode), value(b.short_id())];
        if b.is_head {
            out.push(text(", the current commit"));
        }
        out.push(text(")"));
        out
    }

    /// `working copy of feature/audit`, of the 12-character commit id when
    /// detached, or just `working copy` before the first commit.
    pub fn head_segments(&self) -> Vec<Segment> {
        let h = &self.head;
        match (&h.branch, h.short_id()) {
            (Some(branch), _) => vec![text("working copy of "), value(branch)],
            (None, Some(id)) => vec![text("working copy of "), value(id)],
            (None, None) => vec![text("working copy")],
        }
    }

    /// [`ReviewHeader::base_segments`] as plain text (values through
    /// [`display_value`]).
    pub fn base_line(&self) -> String {
        plain_text(&self.base_segments())
    }

    /// [`ReviewHeader::head_segments`] as plain text (values through
    /// [`display_value`]).
    pub fn head_line(&self) -> String {
        plain_text(&self.head_segments())
    }
}

/// `n` and the noun for it: `1 migration`, `2 migrations`.
pub(crate) fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A warning the review keeps on screen and in every export. The app or a
/// CLI maps its own results into these, so this crate never depends on
/// `sh-project`. [`Review::notices`] lists them in this declaration order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The base snapshot does not match the base commit's migrations (R8).
    Stale {
        /// Migrations at the base commit that are not in the snapshot.
        missing: usize,
        /// Migrations that differ from (or are absent at) the commit.
        differing: usize,
        /// The migration tool's settings differ.
        settings_differ: bool,
    },
    /// The staleness check could not run (KTD8).
    FreshnessNotChecked { reason: String },
    /// Migrations on disk that the head snapshot was not built from (R10).
    Drift { unbuilt: usize },
    /// The two snapshots were produced differently (R11). Computed by
    /// [`Review::new`] from the two provenances.
    ProvenanceDiffers {
        /// `(base, head)` `executed` flags, when they differ.
        executed: Option<(bool, bool)>,
        dialect: Option<(Dialect, Dialect)>,
        introspector_version: Option<(String, String)>,
    },
    /// A base file held keys this build does not know; it was read
    /// leniently and still compared (`message` names the first).
    BaseUnknownKeys { file: String, message: String },
    /// Several merge-bases; the lowest commit id was chosen (KTD5).
    MultipleMergeBases,
    /// The repository is a shallow clone.
    Shallow,
    /// Too many removed × added tables for rename suggestions (KTD14).
    /// Computed by [`Review::new`].
    HeuristicSkipped,
    /// Enums, composite types and unrepresented objects are not compared
    /// (KTD14): how many each side has, and whether they differ. Computed by
    /// [`Review::new`] when either side has any.
    NotCompared {
        base: usize,
        head: usize,
        differ: bool,
    },
}

impl Notice {
    fn rank(&self) -> u8 {
        match self {
            Notice::Stale { .. } => 0,
            Notice::FreshnessNotChecked { .. } => 1,
            Notice::Drift { .. } => 2,
            Notice::ProvenanceDiffers { .. } => 3,
            Notice::BaseUnknownKeys { .. } => 4,
            Notice::MultipleMergeBases => 5,
            Notice::Shallow => 6,
            Notice::HeuristicSkipped => 7,
            Notice::NotCompared { .. } => 8,
        }
    }

    /// The notice's wording, with values marked for escaping.
    pub fn segments(&self) -> Vec<Segment> {
        match self {
            Notice::Stale {
                missing,
                differing,
                settings_differ,
            } => {
                let mut parts = Vec::new();
                if *missing > 0 {
                    let verb = if *missing == 1 { "is" } else { "are" };
                    parts.push(format!(
                        "{} at this commit {verb} not in it",
                        count(*missing, "migration", "migrations")
                    ));
                }
                if *differing > 0 {
                    let verb = if *differing == 1 { "differs" } else { "differ" };
                    parts.push(format!(
                        "{} at this commit {verb} from it",
                        count(*differing, "migration", "migrations")
                    ));
                }
                if *settings_differ {
                    parts.push("migration settings differ".to_owned());
                }
                vec![text(format!(
                    "Base snapshot is stale: {}",
                    parts.join("; ")
                ))]
            }
            Notice::FreshnessNotChecked { reason } => {
                vec![text("Base snapshot freshness not checked: "), value(reason)]
            }
            Notice::Drift { unbuilt } => vec![text(format!(
                "{} not built yet; the review shows the last built schema",
                count(*unbuilt, "migration", "migrations")
            ))],
            Notice::ProvenanceDiffers {
                executed,
                dialect,
                introspector_version,
            } => {
                let built = |e: bool| if e { "executed" } else { "parse-only" };
                let mut out = vec![text("The two sides were produced differently (")];
                let mut sep = "";
                if let Some((b, h)) = executed {
                    out.push(text(format!("{} versus {}", built(*b), built(*h))));
                    sep = "; ";
                }
                if let Some((b, h)) = dialect {
                    out.push(text(format!("{sep}dialect {b} versus {h}")));
                    sep = "; ";
                }
                if let Some((b, h)) = introspector_version {
                    out.push(text(format!("{sep}introspector ")));
                    out.push(value(b));
                    out.push(text(" versus "));
                    out.push(value(h));
                }
                out.push(text("); some reported changes may come from that"));
                out
            }
            Notice::BaseUnknownKeys { file, message } => vec![
                text("Base file "),
                value(file),
                text(" holds keys this version does not know; it was read for display only: "),
                value(message),
            ],
            Notice::MultipleMergeBases => vec![text(
                "Several merge-bases; the one with the lowest commit id is used",
            )],
            Notice::Shallow => vec![text(
                "The repository is a shallow clone; the merge-base may not be where the branch started",
            )],
            Notice::HeuristicSkipped => {
                vec![text("Rename suggestions skipped (too many tables)")]
            }
            Notice::NotCompared { base, head, differ } => {
                let tail = if *differ { "; they differ" } else { "" };
                vec![text(format!(
                    "Not compared: enums, composite types and other objects SchemaHouse does not \
                     model (base {base}, head {head}){tail}"
                ))]
            }
        }
    }
}

/// Plain text, values escaped with [`display_value`].
impl fmt::Display for Notice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&plain_text(&self.segments()))
    }
}

/// The one marker set (KTD13): every state has a word and a text glyph, so
/// no marking relies on colour alone (R13). The canvas, its legend, the
/// change panel, the Markdown and the image legend all use it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Marker {
    Added,
    Removed,
    Renamed,
    Changed,
    Unchanged,
    GhostEdge,
}

impl Marker {
    pub const ALL: [Marker; 6] = [
        Marker::Added,
        Marker::Removed,
        Marker::Renamed,
        Marker::Changed,
        Marker::Unchanged,
        Marker::GhostEdge,
    ];

    pub fn word(self) -> &'static str {
        match self {
            Marker::Added => "added",
            Marker::Removed => "removed",
            Marker::Renamed => "renamed",
            Marker::Changed => "changed",
            Marker::Unchanged => "unchanged",
            Marker::GhostEdge => "removed relationship",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Marker::Added => "+",
            Marker::Removed => "-",
            Marker::Renamed => "→",
            Marker::Changed => "~",
            Marker::Unchanged => "=",
            Marker::GhostEdge => "×",
        }
    }

    /// `glyph word`, e.g. `+ added`: a legend row's text.
    pub fn label(self) -> String {
        format!("{} {}", self.glyph(), self.word())
    }
}

/// What happened to one table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableState {
    Added,
    /// Drawn as a ghost from the base schema.
    Removed,
    /// An accepted rename; the definition changes are in the mark.
    Renamed {
        from: QualifiedName,
        source: RenameSource,
    },
    Changed,
    Unchanged,
}

impl TableState {
    pub fn marker(&self) -> Marker {
        match self {
            TableState::Added => Marker::Added,
            TableState::Removed => Marker::Removed,
            TableState::Renamed { .. } => Marker::Renamed,
            TableState::Changed => Marker::Changed,
            TableState::Unchanged => Marker::Unchanged,
        }
    }
}

static UNCHANGED: TableState = TableState::Unchanged;

/// How one column, key, constraint or index changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ItemState {
    Added,
    Removed,
    Altered,
}

impl ItemState {
    /// The marker of a column, key, constraint or index change.
    pub fn marker(self) -> Marker {
        match self {
            ItemState::Added => Marker::Added,
            ItemState::Removed => Marker::Removed,
            ItemState::Altered => Marker::Changed,
        }
    }
}

impl<T> From<&ItemChange<T>> for ItemState {
    fn from(c: &ItemChange<T>) -> Self {
        match c {
            ItemChange::Added(_) => ItemState::Added,
            ItemChange::Removed(_) => ItemState::Removed,
            ItemChange::Altered { .. } => ItemState::Altered,
        }
    }
}

/// The kinds of table badge for key, constraint and index changes (R16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BadgeKind {
    PrimaryKey,
    Unique,
    Check,
    Index,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Badge {
    pub kind: BadgeKind,
    pub change: ItemState,
}

impl BadgeKind {
    /// The badge's word: `PK`, `unique`, `check` or `index`.
    pub fn word(self) -> &'static str {
        match self {
            BadgeKind::PrimaryKey => "PK",
            BadgeKind::Unique => "unique",
            BadgeKind::Check => "check",
            BadgeKind::Index => "index",
        }
    }
}

impl Badge {
    /// The badge's text, e.g. `PK ~` or `index +`.
    pub fn text(&self) -> String {
        format!("{} {}", self.kind.word(), self.change.marker().glyph())
    }
}

/// Which drawn edge a foreign-key change is, for matching against
/// `sh_geometry::EdgeGeometry` (`kind`, `source`, `fk_index`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EdgeRef {
    /// The `fk_index`-th key of the table in the scene schema.
    Schema { fk_index: usize },
    /// The `index`-th entry of [`Scene::extra_edges`].
    Extra { index: usize },
}

/// One changed foreign key of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FkMark {
    pub change: ItemState,
    /// The head key (added or altered) or the base key (removed).
    pub fk: ForeignKey,
    /// The edge that draws it; `None` for a removed key whose target is not
    /// in the scene (listed in the change list only).
    pub edge: Option<EdgeRef>,
}

/// Everything the review marks on one table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableMark {
    pub state: TableState,
    /// Added and altered columns, by head column name (R15). Empty for
    /// added and removed tables, which are marked whole.
    pub columns: BTreeMap<String, ItemState>,
    /// How many columns were removed: a count on the header (R15).
    pub removed_columns: usize,
    /// Primary key, unique, check and index changes (R16).
    pub badges: BTreeSet<Badge>,
    /// Foreign-key changes. An added table lists every key as added; a
    /// ghost lists none (all its edges are ghost edges).
    pub foreign_keys: Vec<FkMark>,
}

impl TableMark {
    /// The table's caption: `glyph word` (`+ added`, `- removed`,
    /// `~ changed`) or `→ renamed from <from>` with the name through
    /// [`display_value`].
    pub fn caption(&self) -> String {
        let marker = self.state.marker();
        match &self.state {
            TableState::Renamed { from, .. } => format!(
                "{} renamed from {}",
                marker.glyph(),
                display_value(&from.to_string())
            ),
            _ => marker.label(),
        }
    }

    /// The header count of removed columns (R15), e.g. `-2 columns`; `None`
    /// when none were removed.
    pub fn removed_columns_text(&self) -> Option<String> {
        let n = self.removed_columns;
        (n > 0).then(|| {
            format!(
                "{}{}",
                Marker::Removed.glyph(),
                count(n, "column", "columns")
            )
        })
    }

    /// A removed table, drawn as a ghost from the base.
    pub fn is_ghost(&self) -> bool {
        self.state == TableState::Removed
    }

    fn whole(state: TableState) -> TableMark {
        TableMark {
            state,
            columns: BTreeMap::new(),
            removed_columns: 0,
            badges: BTreeSet::new(),
            foreign_keys: Vec::new(),
        }
    }
}

/// How a drawn relationship line is marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EdgeState {
    Added,
    /// A ghost line: a removed key, or any key of a ghost table.
    Removed,
    Changed,
    Unchanged,
}

impl EdgeState {
    pub fn marker(self) -> Marker {
        match self {
            EdgeState::Added => Marker::Added,
            EdgeState::Removed => Marker::GhostEdge,
            EdgeState::Changed => Marker::Changed,
            EdgeState::Unchanged => Marker::Unchanged,
        }
    }
}

/// One table's entry in the change list (R18).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEntry {
    /// The table's name in the scene (the head name; a ghost's base name).
    pub table: QualifiedName,
    pub state: TableState,
    /// `sh-model`'s summary lines for this table, unchanged: the rename
    /// line first for a rename, then the definition changes.
    pub lines: Vec<String>,
}

impl ChangeEntry {
    /// The entry's heading: its glyph, the table, and its word or
    /// `renamed from <from>, explicit|suggested`, e.g. `+ public.audit_log
    /// (added)`. The Markdown section heading and the change panel use it.
    pub fn heading(&self) -> Vec<Segment> {
        let marker = self.state.marker();
        let mut out = vec![
            text(format!("{} ", marker.glyph())),
            value(self.table.to_string()),
            text(" ("),
        ];
        match &self.state {
            TableState::Renamed { from, source } => {
                let how = match source {
                    RenameSource::Explicit => "explicit",
                    RenameSource::Heuristic => "suggested",
                };
                out.push(text("renamed from "));
                out.push(value(from.to_string()));
                out.push(text(format!(", {how})")));
            }
            _ => out.push(text(format!("{})", marker.word()))),
        }
        out
    }
}

/// What the review draws: the head schema and layout plus ghost tables.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    /// The head schema plus every ghost with its base foreign keys, targets
    /// remapped through accepted renames.
    pub schema: SchemaModel,
    /// The head doc plus ghost entries. Visibility lives in its `hidden`
    /// flags (KTD11): changed tables and ghosts show, the user's flags on
    /// unchanged tables are kept, accepted renames' ghosts and (with
    /// "changed only") tables outside the subset are hidden.
    pub doc: DiagramDoc,
    /// Foreign keys removed from head tables whose target is in the scene,
    /// for `DiagramGeometry::build_with_extra_edges`.
    pub extra_edges: Vec<ExtraEdge>,
}

/// The plain-data inputs of a review. Callers map their own results into
/// them; nothing here reads git or files (KTD10, R25).
#[derive(Debug, Clone)]
pub struct ReviewInput<'a> {
    pub base: &'a Snapshot,
    /// The base layout; `None` when the base has no `schemahouse.toml`.
    pub base_doc: Option<&'a DiagramDoc>,
    /// The head: the last built schema of the working copy.
    pub head: &'a Snapshot,
    pub head_doc: &'a DiagramDoc,
    /// Explicit `(from, to)` renames in apply order (KTD9).
    pub explicit_renames: &'a [(QualifiedName, QualifiedName)],
    pub header: ReviewHeader,
    /// The caller's notices (staleness, drift, merge-base, ...). Provenance,
    /// heuristic-skipped and not-compared notices are added here.
    pub notices: Vec<Notice>,
}

/// One review of a base snapshot against the head.
#[derive(Debug, Clone)]
pub struct Review {
    header: ReviewHeader,
    notices: Vec<Notice>,
    /// The notices [`Review::new`] computed (provenance, heuristic skipped,
    /// not compared), kept for [`Review::set_notices`].
    computed: Vec<Notice>,
    changes: ChangeSet,
    accepted: AcceptedChanges,
    base_schema: SchemaModel,
    ghosts: BTreeMap<QualifiedName, (i32, i32)>,
    /// The scene doc before rename and filter hiding.
    baseline: DiagramDoc,
    changed_only: bool,
    scene: Scene,
    marks: BTreeMap<QualifiedName, TableMark>,
    counts: ChangeCounts,
    entries: Vec<ChangeEntry>,
    subset: BTreeSet<QualifiedName>,
}

impl Review {
    pub fn new(input: ReviewInput<'_>) -> Review {
        let base = &input.base.schema;
        let head = &input.head.schema;
        let changes = diff(base, head, input.explicit_renames);
        let accepted = AcceptedChanges::suggested(&changes);

        let ghosts = sh_pipeline::canonical_ghosts(&GhostInput {
            head_schema: head,
            head_doc: input.head_doc,
            base_schema: base,
            base_doc: input.base_doc,
            ghosts: &changes.removed_tables,
        })
        .positions;
        let baseline = baseline_doc(input.head_doc, input.base_doc, &changes, &ghosts);

        let computed = computed_notices(
            &input.base.provenance,
            &input.head.provenance,
            base,
            head,
            &changes,
        );
        let notices = merged_notices(input.notices, &computed);

        let mut review = Review {
            header: input.header,
            notices,
            computed,
            changes,
            accepted,
            base_schema: base.clone(),
            ghosts,
            baseline: baseline.clone(),
            changed_only: false,
            scene: Scene {
                schema: head.clone(),
                doc: baseline,
                extra_edges: Vec::new(),
            },
            marks: BTreeMap::new(),
            counts: ChangeCounts::default(),
            entries: Vec::new(),
            subset: BTreeSet::new(),
        };
        review.recompute();
        review
    }

    pub fn header(&self) -> &ReviewHeader {
        &self.header
    }

    /// Warnings in their fixed order: staleness, drift, provenance, unknown
    /// keys, multiple merge-bases, shallow, heuristic skipped, not compared.
    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    /// Replaces the caller's notices ([`ReviewInput::notices`]), keeping the
    /// computed ones; ordered and deduplicated as [`Review::new`] does.
    pub fn set_notices(&mut self, notices: Vec<Notice>) {
        self.notices = merged_notices(notices, &self.computed);
    }

    /// The raw diff (rename candidates included).
    pub fn changes(&self) -> &ChangeSet {
        &self.changes
    }

    pub fn accepted(&self) -> &AcceptedChanges {
        &self.accepted
    }

    /// True when the compared tables are identical ("No schema changes").
    /// A [`Notice::NotCompared`] may still say uncompared objects differ.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Ticks or unticks the rename suggestion `from → to` (R17). Returns
    /// false, changing nothing, when it is not a suggestion.
    pub fn set_rename(&mut self, from: &QualifiedName, to: &QualifiedName, on: bool) -> bool {
        let candidate = self
            .changes
            .rename_candidates
            .iter()
            .any(|c| &c.from == from && &c.to == to);
        if !candidate {
            return false;
        }
        self.accepted.set_rename(from.clone(), to.clone(), on);
        self.recompute();
        true
    }

    /// Unticks every rename suggestion in `declined` and, when
    /// `changed_only`, turns "changed only" on, recomputing once: the same
    /// result as [`Review::set_rename`] with `false` for each, then
    /// [`Review::set_changed_only`]`(true)` when `changed_only`.
    pub fn apply_choices<'a>(
        &mut self,
        declined: impl IntoIterator<Item = &'a (QualifiedName, QualifiedName)>,
        changed_only: bool,
    ) {
        let mut unticked = false;
        for (from, to) in declined {
            let candidate = self
                .changes
                .rename_candidates
                .iter()
                .any(|c| &c.from == from && &c.to == to);
            if candidate {
                self.accepted.set_rename(from.clone(), to.clone(), false);
                unticked = true;
            }
        }
        if changed_only {
            self.changed_only = true;
        }
        if unticked {
            self.recompute();
        } else if changed_only {
            self.apply_hiding();
        }
    }

    /// Hides every table outside [`Review::changed_only_subset`] (R19).
    pub fn set_changed_only(&mut self, on: bool) {
        self.changed_only = on;
        self.apply_hiding();
    }

    pub fn changed_only(&self) -> bool {
        self.changed_only
    }

    /// Whether "changed only" is what hides `name` now (KTD17): the filter
    /// is on, the table is outside [`Review::changed_only_subset`] and it
    /// would be shown without the filter.
    pub fn hidden_by_filter(&self, name: &QualifiedName) -> bool {
        self.changed_only && !self.subset.contains(name) && !self.export_hidden(name)
    }

    /// Whether `name` is hidden with the filter off.
    fn export_hidden(&self, name: &QualifiedName) -> bool {
        let renamed_ghost = self.ghosts.contains_key(name) && !self.marks.contains_key(name);
        renamed_ghost || self.baseline.is_hidden(name)
    }

    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    /// Every ghost's top-left, accepted renames' `from` tables included
    /// (hidden while the rename is ticked). Never changes.
    pub fn ghost_positions(&self) -> &BTreeMap<QualifiedName, (i32, i32)> {
        &self.ghosts
    }

    /// A removed table drawn as a ghost now (not the `from` of an accepted
    /// rename).
    pub fn is_ghost(&self, name: &QualifiedName) -> bool {
        self.ghosts.contains_key(name) && self.marks.get(name).is_some_and(TableMark::is_ghost)
    }

    /// The base definition of a removed table (the inspector shows it
    /// read-only).
    pub fn base_table(&self, name: &QualifiedName) -> Option<&Table> {
        self.base_schema.table(name)
    }

    /// The marks of every table that is not unchanged, ghosts included.
    pub fn marks(&self) -> &BTreeMap<QualifiedName, TableMark> {
        &self.marks
    }

    pub fn mark(&self, name: &QualifiedName) -> Option<&TableMark> {
        self.marks.get(name)
    }

    pub fn table_state(&self, name: &QualifiedName) -> &TableState {
        self.marks.get(name).map_or(&UNCHANGED, |m| &m.state)
    }

    /// The diff preview's counts for the current rename choices.
    pub fn counts(&self) -> &ChangeCounts {
        &self.counts
    }

    /// The counts as lines: tables always (`Tables: 1 added, 0 removed, 1
    /// renamed, 2 changed`), columns, constraints, foreign keys and indexes
    /// when any changed. The Markdown summary and the change panel use them.
    pub fn count_lines(&self) -> Vec<String> {
        let c = &self.counts;
        let mut out = vec![format!(
            "Tables: {} added, {} removed, {} renamed, {} changed",
            c.tables_added, c.tables_removed, c.tables_renamed, c.tables_changed
        )];
        let groups = [
            (
                "Columns",
                c.columns_added,
                c.columns_removed,
                c.columns_altered,
            ),
            (
                "Constraints",
                c.constraints_added,
                c.constraints_removed,
                c.constraints_altered,
            ),
            (
                "Foreign keys",
                c.foreign_keys_added,
                c.foreign_keys_removed,
                c.foreign_keys_altered,
            ),
            (
                "Indexes",
                c.indexes_added,
                c.indexes_removed,
                c.indexes_altered,
            ),
        ];
        for (what, added, removed, altered) in groups {
            if added + removed + altered > 0 {
                out.push(format!(
                    "{what}: {added} added, {removed} removed, {altered} altered"
                ));
            }
        }
        out
    }

    /// The change list, grouped by table in `ChangeSet::summary` order:
    /// renames, added, removed, then changed tables.
    pub fn entries(&self) -> &[ChangeEntry] {
        &self.entries
    }

    /// The changed tables (ghosts included) plus their direct foreign-key
    /// neighbours on the scene schema (KTD16): the "changed only" view and
    /// the default image scope.
    pub fn changed_only_subset(&self) -> BTreeSet<QualifiedName> {
        self.subset.clone()
    }

    /// The markers `geometry` (built from the scene) draws among the tables
    /// for which `in_scope` holds and the lines between two of them: the
    /// states a legend lists (KTD13).
    pub fn markers_drawn(
        &self,
        geometry: &DiagramGeometry,
        in_scope: &dyn Fn(&QualifiedName) -> bool,
    ) -> BTreeSet<Marker> {
        let mut present = BTreeSet::new();
        for t in geometry.tables.iter().filter(|t| in_scope(&t.name)) {
            present.insert(self.table_state(&t.name).marker());
        }
        for e in geometry
            .edges
            .iter()
            .filter(|e| in_scope(&e.source) && in_scope(&e.target))
        {
            let state = self.edge_state(e);
            if state != EdgeState::Unchanged {
                present.insert(state.marker());
            }
        }
        present
    }

    /// How a line drawn from the scene geometry is marked.
    pub fn edge_state(&self, edge: &EdgeGeometry) -> EdgeState {
        if edge.kind == EdgeKind::Extra
            || self.is_ghost(&edge.source)
            || self.is_ghost(&edge.target)
        {
            return EdgeState::Removed;
        }
        let Some(mark) = self.marks.get(&edge.source) else {
            return EdgeState::Unchanged;
        };
        if mark.state == TableState::Added {
            return EdgeState::Added;
        }
        let here = Some(EdgeRef::Schema {
            fk_index: edge.fk_index,
        });
        mark.foreign_keys
            .iter()
            .find(|f| f.edge == here)
            .map_or(EdgeState::Unchanged, |f| match f.change {
                ItemState::Added => EdgeState::Added,
                ItemState::Altered => EdgeState::Changed,
                ItemState::Removed => EdgeState::Removed,
            })
    }

    /// Recomputes everything that depends on the accepted renames.
    fn recompute(&mut self) {
        let renames = self.accepted.effective_renames(&self.changes);
        let renamed_from: BTreeMap<&QualifiedName, &QualifiedName> =
            renames.iter().map(|(f, t)| (f, t)).collect();
        let renamed_to: BTreeSet<&QualifiedName> = renames.iter().map(|(_, t)| t).collect();
        let remap = |q: &QualifiedName| renamed_from.get(q).map_or(q, |t| *t).clone();

        // Ghosts with their base keys, targets following accepted renames.
        for name in self.ghosts.keys() {
            let mut t = self.base_schema.tables[name].clone();
            for fk in &mut t.foreign_keys {
                fk.referenced_table = remap(&fk.referenced_table);
            }
            self.scene.schema.insert_table(t);
        }

        let mut marks = BTreeMap::new();
        let mut extra_edges = Vec::new();
        let mut mark_change = |state: TableState, change: &TableChange| {
            let head = &self.scene.schema.tables[&change.table];
            let mark = change_mark(
                state,
                change,
                head,
                &self.scene.schema,
                &remap,
                &mut extra_edges,
            );
            marks.insert(change.table.clone(), mark);
        };
        for (from, to) in &renames {
            let c = self
                .changes
                .rename_candidates
                .iter()
                .find(|c| &c.from == from && &c.to == to)
                .expect("set_rename accepts candidates only");
            let state = TableState::Renamed {
                from: from.clone(),
                source: c.source,
            };
            mark_change(state, &c.changes);
        }
        for c in &self.changes.changed_tables {
            mark_change(TableState::Changed, c);
        }
        for name in &self.changes.added_tables {
            if renamed_to.contains(name) {
                continue;
            }
            let mut mark = TableMark::whole(TableState::Added);
            let t = &self.scene.schema.tables[name];
            mark.foreign_keys = t
                .foreign_keys
                .iter()
                .enumerate()
                .map(|(i, fk)| FkMark {
                    change: ItemState::Added,
                    fk: fk.clone(),
                    edge: Some(EdgeRef::Schema { fk_index: i }),
                })
                .collect();
            marks.insert(name.clone(), mark);
        }
        for name in &self.changes.removed_tables {
            if !renamed_from.contains_key(name) {
                marks.insert(name.clone(), TableMark::whole(TableState::Removed));
            }
        }

        let summary = self.changes.summary(&self.accepted);
        let mut lines = summary.lines.into_iter();
        let mut entries = Vec::new();
        let mut entry = |table: &QualifiedName, count: usize| {
            let state = marks[table].state.clone();
            entries.push(ChangeEntry {
                table: table.clone(),
                state,
                lines: lines.by_ref().take(count).collect(),
            });
        };
        for (from, to) in &renames {
            let c = self
                .changes
                .rename_candidates
                .iter()
                .find(|c| &c.from == from && &c.to == to)
                .expect("candidate");
            entry(to, 1 + c.changes.summary_lines().len());
        }
        for name in &self.changes.added_tables {
            if !renamed_to.contains(name) {
                entry(name, 1);
            }
        }
        for name in &self.changes.removed_tables {
            if !renamed_from.contains_key(name) {
                entry(name, 1);
            }
        }
        for c in &self.changes.changed_tables {
            entry(&c.table, c.summary_lines().len());
        }
        debug_assert!(lines.next().is_none(), "every summary line has an entry");

        let graph = FkGraph::new(&self.scene.schema);
        let mut subset = graph.reach(&NeighborhoodQuery {
            seeds: marks.keys().cloned().collect(),
            hops: 1,
            direction: Direction::Both,
            exclude: BTreeSet::new(),
        });
        subset.retain(|n| !renamed_from.contains_key(n));

        self.marks = marks;
        self.scene.extra_edges = extra_edges;
        self.counts = summary.counts;
        self.entries = entries;
        self.subset = subset;
        self.apply_hiding();
    }

    /// Sets the scene doc from [`Review::doc_with`] and the current filter.
    fn apply_hiding(&mut self) {
        self.scene.doc = self.doc_with(self.changed_only);
    }

    /// The baseline doc minus accepted renames' ghosts and, with
    /// `changed_only`, every table outside the subset.
    fn doc_with(&self, changed_only: bool) -> DiagramDoc {
        let mut doc = self.baseline.clone();
        for (name, layout) in &mut doc.tables {
            // A ghost without a mark is an accepted rename's `from`.
            let renamed_ghost = self.ghosts.contains_key(name) && !self.marks.contains_key(name);
            if renamed_ghost || (changed_only && !self.subset.contains(name)) {
                layout.hidden = true;
            }
        }
        doc
    }

    /// The scene doc as if "changed only" were off (KTD17): only accepted
    /// renames' ghosts are hidden on top of the baseline. Image export starts
    /// from it, so the export's scope alone decides what the image shows.
    pub fn export_doc(&self) -> DiagramDoc {
        self.doc_with(false)
    }
}

/// The mark of a table that exists in the head with definition `change`,
/// pushing an extra edge for every removed key whose (remapped) target is
/// in the scene.
fn change_mark(
    state: TableState,
    change: &TableChange,
    head: &Table,
    scene: &SchemaModel,
    remap: &dyn Fn(&QualifiedName) -> QualifiedName,
    extra_edges: &mut Vec<ExtraEdge>,
) -> TableMark {
    let mut mark = TableMark::whole(state);
    for c in &change.columns {
        match c {
            ItemChange::Added(col) => {
                mark.columns.insert(col.name.clone(), ItemState::Added);
            }
            ItemChange::Altered { new, .. } => {
                mark.columns.insert(new.name.clone(), ItemState::Altered);
            }
            ItemChange::Removed(_) => mark.removed_columns += 1,
        }
    }
    let mut badge = |kind: BadgeKind, change: ItemState| {
        mark.badges.insert(Badge { kind, change });
    };
    if let Some(pk) = &change.primary_key {
        badge(BadgeKind::PrimaryKey, pk.into());
    }
    for u in &change.unique_constraints {
        badge(BadgeKind::Unique, u.into());
    }
    for k in &change.check_constraints {
        badge(BadgeKind::Check, k.into());
    }
    for i in &change.indexes {
        badge(BadgeKind::Index, i.into());
    }
    let schema_edge = |fk: &ForeignKey| {
        head.foreign_keys
            .iter()
            .position(|f| f == fk)
            .map(|fk_index| EdgeRef::Schema { fk_index })
    };
    for c in &change.foreign_keys {
        let (fk, edge) = match c {
            ItemChange::Added(fk) | ItemChange::Altered { new: fk, .. } => (fk, schema_edge(fk)),
            ItemChange::Removed(fk) => {
                let mut ghost = fk.clone();
                ghost.referenced_table = remap(&fk.referenced_table);
                let edge = scene.tables.contains_key(&ghost.referenced_table).then(|| {
                    extra_edges.push(ExtraEdge {
                        source: change.table.clone(),
                        fk: ghost,
                    });
                    EdgeRef::Extra {
                        index: extra_edges.len() - 1,
                    }
                });
                (fk, edge)
            }
        };
        mark.foreign_keys.push(FkMark {
            change: c.into(),
            fk: fk.clone(),
            edge,
        });
    }
    mark
}

/// The head doc plus ghost entries, with changed tables, ghosts and the
/// schemas holding them shown (KTD11). An unchanged table keeps the user's
/// effective flag, also when its schema's flag is cleared.
fn baseline_doc(
    head_doc: &DiagramDoc,
    base_doc: Option<&DiagramDoc>,
    changes: &ChangeSet,
    ghosts: &BTreeMap<QualifiedName, (i32, i32)>,
) -> DiagramDoc {
    let mut doc = head_doc.clone();
    for (name, &(x, y)) in ghosts {
        let mut layout = TableLayout::at(x, y);
        if let Some(b) = base_doc.and_then(|d| d.table(name)) {
            layout.collapsed = b.collapsed;
            layout.color = b.color.clone();
        }
        doc.tables.insert(name.clone(), layout);
    }
    let shown: BTreeSet<&QualifiedName> = changes
        .added_tables
        .iter()
        .chain(&changes.removed_tables)
        .chain(changes.changed_tables.iter().map(|c| &c.table))
        .collect();
    let schemas: BTreeSet<&str> = shown.iter().map(|n| n.schema.as_str()).collect();
    for s in schemas {
        let Some(layout) = doc.schemas.get_mut(s).filter(|l| l.hidden) else {
            continue;
        };
        layout.hidden = false;
        for (name, t) in &mut doc.tables {
            if name.schema == s {
                t.hidden = true;
            }
        }
    }
    for name in shown {
        if let Some(t) = doc.tables.get_mut(name) {
            t.hidden = false;
        }
    }
    doc
}

/// The caller's notices and the computed ones in [`Notice`] declaration
/// order, duplicates dropped.
fn merged_notices(mut notices: Vec<Notice>, computed: &[Notice]) -> Vec<Notice> {
    notices.extend_from_slice(computed);
    notices.sort_by_key(Notice::rank);
    notices.dedup();
    notices
}

/// Provenance, heuristic-skipped and not-compared notices (R11, KTD14).
fn computed_notices(
    base_prov: &Provenance,
    head_prov: &Provenance,
    base: &SchemaModel,
    head: &SchemaModel,
    changes: &ChangeSet,
) -> Vec<Notice> {
    let mut out = Vec::new();
    let executed = (base_prov.executed != head_prov.executed)
        .then_some((base_prov.executed, head_prov.executed));
    let dialect =
        (base_prov.dialect != head_prov.dialect).then_some((base_prov.dialect, head_prov.dialect));
    let introspector_version = (base_prov.introspector_version != head_prov.introspector_version)
        .then(|| {
            (
                base_prov.introspector_version.clone(),
                head_prov.introspector_version.clone(),
            )
        });
    if executed.is_some() || dialect.is_some() || introspector_version.is_some() {
        out.push(Notice::ProvenanceDiffers {
            executed,
            dialect,
            introspector_version,
        });
    }

    // The same bound `diff` applies after setting explicit renames aside.
    let explicit = changes
        .rename_candidates
        .iter()
        .filter(|c| c.source == RenameSource::Explicit)
        .count();
    let pool_removed = changes.removed_tables.len() - explicit;
    let pool_added = changes.added_tables.len() - explicit;
    if pool_removed.saturating_mul(pool_added) > MAX_HEURISTIC_PAIRS {
        out.push(Notice::HeuristicSkipped);
    }

    let uncompared = |s: &SchemaModel| s.enums.len() + s.composites.len() + s.unrepresented.len();
    let (b, h) = (uncompared(base), uncompared(head));
    if b > 0 || h > 0 {
        out.push(Notice::NotCompared {
            base: b,
            head: h,
            differ: base.enums != head.enums
                || base.composites != head.composites
                || base.unrepresented != head.unrepresented,
        });
    }
    out
}
