//! Canvas surfaces (focus-views U6, KTD9-KTD14): what the canvas shows —
//! the whole diagram, a temporary focus or path session, or a committed
//! viewpoint — and where the canvas's edits go.
//!
//! - A session owns a scratch [`DiagramDoc`] whose one viewpoint
//!   ([`SESSION_ID`]) holds the members and their positions, and its own
//!   [`History`]. Its edits never reach the workspace document, its history
//!   or autosave (R8).
//! - A viewpoint canvas edits `DiagramDoc.viewpoints` through the workspace
//!   history, each step tagged with the viewpoint ([`CanvasTag`]); colour
//!   and collapse pass through to the shared table entries (R16).
//! - Every subset canvas is drawn from [`sh_model::viewpoint::project`]
//!   (KTD3), cached per workspace generation and surface generation.
//! - The shown surface is app state only and is never written to a file
//!   (R19): a new workspace starts on the whole diagram.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Instant;

use eframe::egui;
use sh_layout::LayoutScope;
use sh_model::viewpoint::{Projection, project};
use sh_model::{
    DiagramDoc, Direction, FkGraph, FkPath, NeighborhoodQuery, PathQuery, PathSearch, Placer,
    QualifiedName, SchemaModel, Viewpoint, ViewpointTable,
};
use sh_pipeline::{canonical_chain, canonical_layout, canonical_placer};

use crate::canvas::{
    CanvasMode, CanvasTag, DocCommand, History, SESSION_REASON, VIEWPOINT_ANNOTATION_REASON,
};

use super::actions::UiAction;
use super::dialogs::{CANCEL, Dialog, modal, weak};
use super::events::AppEvent;
use super::focus::FOCUS_LIMIT;
use super::state::{AppState, ArrangePreview, CanvasRequest, Workspace, plural, short_name};
use super::toolbar::{FrameButton, Look};

/// The id of the one viewpoint in a session's scratch document.
pub const SESSION_ID: &str = "session";
/// The header's name for the whole diagram (R12).
pub const WHOLE_DIAGRAM: &str = "Whole diagram";
/// The header's one action back (R12).
pub const BACK_TO_WHOLE: &str = "Back to whole diagram";
/// Closes a focus or path session (back to the canvas it was opened from).
pub const CLOSE_SESSION: &str = "Close";
/// Shown on a viewpoint without members (Assumptions).
pub const EMPTY_VIEWPOINT: &str = "All tables were removed. Add tables or delete this viewpoint.";
/// The inspector's action for a table that is not on the subset canvas.
pub const ADD_TO_CANVAS: &str = "Add to canvas";
/// The inspector's note for a table that is not on the subset canvas.
pub const NOT_ON_CANVAS: &str = "This table is not on this canvas.";
/// Why canvas-only commands are unavailable on the whole diagram.
pub const SUBSET_ONLY: &str = "Open a focus, a path or a viewpoint first.";
/// Why schema and area arrange are unavailable on a subset canvas.
pub const WHOLE_ONLY_ARRANGE: &str = "This arrange works on the whole diagram only.";
/// The focus table itself can't be removed from its focus.
pub const KEEP_FOCUS_TABLE: &str = "The focus table stays on its focus; close the focus instead.";
/// Hops of a new focus (R2).
pub const DEFAULT_HOPS: usize = 1;
/// Most shortest paths a path session searches for (R5).
pub const PATH_LIMIT: usize = 10;

/// The title of the prompt before an add takes a canvas past
/// [`FOCUS_LIMIT`] tables.
pub const CANVAS_LIMIT_TITLE: &str = "This canvas would be large";
/// That prompt's way through.
pub const ADD_ANYWAY: &str = "Add anyway";

/// That prompt's text.
pub fn canvas_too_many(adding: usize, count: usize) -> String {
    format!(
        "Adding {} would put {count} tables on this canvas, more than {FOCUS_LIMIT}.",
        plural(adding, "table", "tables")
    )
}

/// An add ("Follow relations", "Add to canvas") that would take the canvas
/// from at most [`FOCUS_LIMIT`] tables to more: confirmed before anything
/// is added (the R4 check, Assumptions).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasLimitPrompt {
    /// The tables to add, none of them on the canvas yet.
    pub tables: Vec<QualifiedName>,
    /// Tables on the canvas after the add.
    pub count: usize,
}

/// The [`CanvasLimitPrompt`]: "Add anyway" or Cancel.
pub(crate) fn canvas_limit_prompt(
    ctx: &egui::Context,
    p: &CanvasLimitPrompt,
) -> (Option<UiAction>, bool) {
    modal(ctx, "canvas-limit", CANVAS_LIMIT_TITLE, 440.0, |ui| {
        ui.label(canvas_too_many(p.tables.len(), p.count));
        ui.label(weak(
            ui,
            "A large canvas is slower to read. You can remove tables again afterwards.",
        ));
        ui.add_space(10.0);
        let mut out = None;
        ui.horizontal(|ui| {
            if ui.button(ADD_ANYWAY).clicked() {
                out = Some(UiAction::ConfirmAddToCanvas(p.tables.clone()));
            }
            if ui.button(CANCEL).clicked() {
                out = Some(UiAction::CloseDialog);
            }
        });
        out
    })
}

/// The toast when the shown viewpoint stops existing (KTD13).
pub fn viewpoint_gone(name: &str) -> String {
    format!("Viewpoint '{name}' no longer exists")
}

/// The toast when a rebuild took the focus table away (KTD13).
pub fn focus_gone(table: &str) -> String {
    format!("{table} no longer exists; the focus was closed")
}

/// The toast when a rebuild took a path end away (KTD13).
pub fn path_end_gone(table: &str) -> String {
    format!("{table} no longer exists; the path was closed")
}

/// The toast when a rebuild left no path between the ends.
pub fn no_path_any_more(from: &str, to: &str) -> String {
    format!("There is no foreign-key path from {from} to {to} any more; the path was closed")
}

/// Accessible label of a sidebar row's "Add to canvas" button.
pub fn add_label(table: &QualifiedName) -> String {
    format!("Add {table} to canvas")
}

/// Accessible label of a sidebar row's on-canvas marker.
pub fn on_canvas_label(table: &QualifiedName) -> String {
    format!("{table} is on this canvas")
}

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
/// Geometry keys of the subset canvas: never reused in this process.
static NEXT_VIEW_GENERATION: AtomicU64 = AtomicU64::new(1);

/// What the canvas shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Surface {
    #[default]
    Whole,
    /// A temporary focus or path (KTD9).
    Session(Box<Session>),
    /// The viewpoint with this id.
    Viewpoint(String),
}

impl Surface {
    pub fn is_whole(&self) -> bool {
        matches!(self, Surface::Whole)
    }

    /// The canvas mode (KTD11).
    pub fn mode(&self) -> CanvasMode {
        match self {
            Surface::Whole => CanvasMode::Whole,
            Surface::Session(_) => CanvasMode::Session,
            Surface::Viewpoint(_) => CanvasMode::Viewpoint,
        }
    }

    pub fn session(&self) -> Option<&Session> {
        match self {
            Surface::Session(s) => Some(s),
            _ => None,
        }
    }

    pub fn viewpoint(&self) -> Option<&str> {
        match self {
            Surface::Viewpoint(id) => Some(id),
            _ => None,
        }
    }
}

/// The canvas a session closes back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Whole,
    Viewpoint(String),
}

/// A neighbourhood focus (R1-R3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusSettings {
    pub table: QualifiedName,
    /// 1 to 3 (R2).
    pub hops: usize,
    pub direction: Direction,
    /// Removed from the canvas: neither shown nor walked through (R3).
    pub excluded: BTreeSet<QualifiedName>,
    /// Added by "Follow relations" or "Add to canvas": kept through
    /// recomputes until removed (KTD9).
    pub pinned: BTreeSet<QualifiedName>,
}

impl FocusSettings {
    /// The breadth-first walk of this focus, without pins.
    pub fn query(&self) -> NeighborhoodQuery {
        NeighborhoodQuery {
            seeds: [self.table.clone()].into(),
            hops: self.hops,
            direction: self.direction,
            exclude: self.excluded.clone(),
        }
    }

    /// A focus on `table` with the defaults (1 hop, both directions).
    pub fn new(table: QualifiedName) -> Self {
        FocusSettings {
            table,
            hops: DEFAULT_HOPS,
            direction: Direction::Both,
            excluded: BTreeSet::new(),
            pinned: BTreeSet::new(),
        }
    }
}

/// A shortest-path result (R5, R6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathSettings {
    pub from: QualifiedName,
    pub to: QualifiedName,
    pub avoid: BTreeSet<QualifiedName>,
    /// Which of the shortest paths is shown.
    pub index: usize,
}

impl PathSettings {
    pub fn new(from: QualifiedName, to: QualifiedName) -> Self {
        PathSettings {
            from,
            to,
            avoid: BTreeSet::new(),
            index: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionKind {
    Focus(FocusSettings),
    Path(PathSettings),
}

/// A focus or path session (KTD9).
#[derive(Debug, Clone)]
pub struct Session {
    /// Unique in this process.
    pub id: u64,
    pub kind: SessionKind,
    /// Scratch document: its [`SESSION_ID`] viewpoint holds the members.
    pub doc: DiagramDoc,
    /// The session's own undo history.
    pub history: History,
    pub origin: Origin,
    /// Bumped on every change of `doc` or `kind`.
    pub generation: u64,
    /// The workspace schema revision the members were computed for.
    pub schema_revision: u64,
    /// A new focus is being laid out off the UI thread (KTD8): the canvas
    /// shows a placeholder and refuses edits until the layout arrives.
    pub layout_pending: bool,
    /// A path session's latest search (R5-R7); `None` for a focus.
    pub search: Option<PathSearch>,
}

impl PartialEq for Session {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.generation == other.generation
    }
}

impl Session {
    /// The members and their positions.
    pub fn members(&self) -> &BTreeMap<QualifiedName, ViewpointTable> {
        static EMPTY: BTreeMap<QualifiedName, ViewpointTable> = BTreeMap::new();
        self.doc
            .viewpoints
            .get(SESSION_ID)
            .map_or(&EMPTY, |v| &v.tables)
    }

    /// The tables drawn with an accent outline: the focus table, the path
    /// ends.
    pub fn marked(&self) -> BTreeSet<QualifiedName> {
        match &self.kind {
            SessionKind::Focus(f) => [f.table.clone()].into(),
            SessionKind::Path(p) => [p.from.clone(), p.to.clone()].into(),
        }
    }

    /// Whether the session refuses edits: a reconcile is applied
    /// (`applying`) or a new focus is still being laid out.
    fn locked(&self, applying: bool) -> bool {
        applying || self.layout_pending
    }

    /// One undo or redo step on the session's own history; returns whether
    /// there was one.
    fn step(&mut self, undo: bool) -> bool {
        let stepped = if undo {
            self.history.undo(&mut self.doc)
        } else {
            self.history.redo(&mut self.doc)
        };
        if stepped {
            self.generation += 1;
        }
        stepped
    }

    /// One undoable session edit.
    fn apply(&mut self, cmd: DocCommand) {
        self.history.apply(cmd, &mut self.doc);
        self.generation += 1;
    }

    /// Replaces the members (a recompute): not undoable, so the session
    /// history is fenced (its inverses hold whole member lists).
    fn set_members(&mut self, members: BTreeMap<QualifiedName, ViewpointTable>) {
        self.layout_pending = false;
        self.doc.viewpoints.insert(
            SESSION_ID.into(),
            Viewpoint {
                name: SESSION_ID.into(),
                tables: members,
            },
        );
        self.history.fence();
        self.generation += 1;
    }

    /// After an undo or redo: a focus's pins and exclusions follow the
    /// members the step restored.
    fn resync(&mut self, graph: &FkGraph) {
        let members: BTreeSet<QualifiedName> = self.members().keys().cloned().collect();
        if let SessionKind::Focus(f) = &mut self.kind {
            f.excluded.retain(|t| !members.contains(t));
            let reached = neighbourhood(graph, f);
            f.pinned = members
                .iter()
                .filter(|t| !reached.contains(*t))
                .cloned()
                .collect();
        }
    }
}

/// Why a session closed by itself (KTD13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Closed {
    FocusTable(QualifiedName),
    PathEnd(QualifiedName),
    NoPath(QualifiedName, QualifiedName),
}

/// The focus's breadth-first neighbourhood, without pins.
fn neighbourhood(graph: &FkGraph, f: &FocusSettings) -> BTreeSet<QualifiedName> {
    graph.reach(&f.query())
}

/// The tables a session shows (KTD9): a focus's neighbourhood plus its
/// pinned tables less its exclusions, or the chosen shortest path.
pub fn session_members(
    graph: &FkGraph,
    kind: &SessionKind,
) -> Result<BTreeSet<QualifiedName>, Closed> {
    match kind {
        SessionKind::Focus(f) => {
            if !graph.contains(&f.table) {
                return Err(Closed::FocusTable(f.table.clone()));
            }
            let mut members = neighbourhood(graph, f);
            members.extend(f.pinned.iter().filter(|t| graph.contains(t)).cloned());
            members.retain(|t| t == &f.table || !f.excluded.contains(t));
            Ok(members)
        }
        SessionKind::Path(p) => {
            path_tables(p, &path_search(graph, p)).map(|t| t.into_iter().collect())
        }
    }
}

/// The search of a path session (R5): up to [`PATH_LIMIT`] shortest
/// paths, keys taken in both directions, around the avoided tables.
pub fn path_search(graph: &FkGraph, p: &PathSettings) -> PathSearch {
    graph.shortest_paths(&PathQuery {
        from: p.from.clone(),
        to: p.to.clone(),
        avoid: p.avoid.clone(),
        limit: PATH_LIMIT,
    })
}

/// The tables a path session shows, in path order: the chosen path, or
/// the two ends while no path avoids the avoided tables (R7: the Paths
/// panel says why, and its chips can bring a table back).
pub fn path_tables(p: &PathSettings, search: &PathSearch) -> Result<Vec<QualifiedName>, Closed> {
    match search {
        PathSearch::Found { paths, .. } => paths
            .get(clamped(p.index, paths))
            .map(|path| path.tables.clone())
            .ok_or_else(|| Closed::NoPath(p.from.clone(), p.to.clone())),
        PathSearch::SameTable => Ok(vec![p.from.clone()]),
        PathSearch::Unknown(t) => Err(Closed::PathEnd(t.clone())),
        PathSearch::NoPath { .. } if !p.avoid.is_empty() => Ok(vec![p.from.clone(), p.to.clone()]),
        PathSearch::NoPath { .. } | PathSearch::AvoidsEndpoint(_) => {
            Err(Closed::NoPath(p.from.clone(), p.to.clone()))
        }
    }
}

/// A path's tables left to right in path order (KTD8's chain layout,
/// measured with the canonical metric).
pub fn chain_positions(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    tables: &[QualifiedName],
) -> BTreeMap<QualifiedName, ViewpointTable> {
    at_moves(as_moves(canonical_chain(schema, doc, tables).positions)).collect()
}

/// Layout positions as `(table, x, y)` moves.
fn as_moves(
    positions: BTreeMap<QualifiedName, (i32, i32)>,
) -> impl Iterator<Item = (QualifiedName, i32, i32)> {
    positions.into_iter().map(|(q, (x, y))| (q, x, y))
}

/// Moves as viewpoint entries.
fn at_moves(
    moves: impl IntoIterator<Item = (QualifiedName, i32, i32)>,
) -> impl Iterator<Item = (QualifiedName, ViewpointTable)> {
    moves
        .into_iter()
        .map(|(q, x, y)| (q, ViewpointTable::at(x, y)))
}

/// `index` kept within `paths` (0 when there are none).
fn clamped(index: usize, paths: &[FkPath]) -> usize {
    index.min(paths.len().saturating_sub(1))
}

/// Keeps a path's chosen index within the paths found.
fn clamp_index(p: &mut PathSettings, search: &PathSearch) {
    p.index = match search {
        PathSearch::Found { paths, .. } => clamped(p.index, paths),
        _ => 0,
    };
}

/// A path session's search and chain positions (R5-R7, KTD8), with the
/// chosen index kept within the paths found.
fn lay_out_path(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    graph: &FkGraph,
    p: &mut PathSettings,
) -> Result<(BTreeMap<QualifiedName, ViewpointTable>, PathSearch), Closed> {
    let search = path_search(graph, p);
    chain_path(schema, doc, p, search)
}

/// [`lay_out_path`] with `search` already made for `p`.
fn chain_path(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    p: &mut PathSettings,
    search: PathSearch,
) -> Result<(BTreeMap<QualifiedName, ViewpointTable>, PathSearch), Closed> {
    clamp_index(p, &search);
    let tables = path_tables(p, &search)?;
    Ok((chain_positions(schema, doc, &tables), search))
}

/// A new session's positions, pending focus layout and path search.
type SessionStart = (
    BTreeMap<QualifiedName, ViewpointTable>,
    Option<Projection>,
    Option<PathSearch>,
);

/// `members` projected at the origin: what a fresh layout arranges.
pub fn project_members(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    members: &BTreeSet<QualifiedName>,
) -> Projection {
    let zero: BTreeMap<QualifiedName, ViewpointTable> = members
        .iter()
        .map(|q| (q.clone(), ViewpointTable::default()))
        .collect();
    project(schema, doc, &zero)
}

/// A fresh arrangement of `members` (KTD8: the layered layout on the
/// projection).
pub fn layout_members(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    members: &BTreeSet<QualifiedName>,
) -> BTreeMap<QualifiedName, ViewpointTable> {
    arrange_projection(&project_members(schema, doc, members))
}

/// The layered layout of every table of a projection (pure, so a focus
/// runs it off the UI thread). Falls back to placing the tables one by one.
pub fn arrange_projection(p: &Projection) -> BTreeMap<QualifiedName, ViewpointTable> {
    match canonical_layout(&p.schema, &p.doc, &LayoutScope::All) {
        Ok(r) => at_moves(as_moves(r.positions)).collect(),
        Err(e) => {
            tracing::warn!(error = %e, "subset layout failed; placing tables one by one");
            let all: BTreeSet<QualifiedName> = p.schema.tables.keys().cloned().collect();
            at_moves(place_added(&p.schema, &p.doc, &BTreeMap::new(), &all)).collect()
        }
    }
}

/// The next positions of a session whose members changed (KTD9, KTD13):
/// tables still present keep their positions, new members are placed next
/// to the tables they relate to, and a canvas with nothing left is laid out
/// afresh.
pub fn keep_and_place(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    old: &BTreeMap<QualifiedName, ViewpointTable>,
    members: &BTreeSet<QualifiedName>,
) -> BTreeMap<QualifiedName, ViewpointTable> {
    let kept: BTreeMap<QualifiedName, ViewpointTable> = old
        .iter()
        .filter(|(q, _)| members.contains(*q))
        .map(|(q, p)| (q.clone(), *p))
        .collect();
    if kept.is_empty() {
        return layout_members(schema, doc, members);
    }
    let placed = place_added(schema, doc, &kept, members);
    let mut next = kept;
    next.extend(at_moves(placed));
    next
}

/// Positions for `add` in free space next to the members they relate to
/// (KTD3's placement rule): `LayoutPlacer` with the canonical metric, given
/// a sub-schema of the current members plus `add` and a document projected
/// over the current members only. Tables already members or not in the
/// schema are skipped.
pub fn place_added(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    current: &BTreeMap<QualifiedName, ViewpointTable>,
    add: &BTreeSet<QualifiedName>,
) -> Vec<(QualifiedName, i32, i32)> {
    let new: Vec<QualifiedName> = add
        .iter()
        .filter(|q| !current.contains_key(*q) && schema.tables.contains_key(*q))
        .cloned()
        .collect();
    if new.is_empty() {
        return Vec::new();
    }
    let mut with_new = current.clone();
    for q in &new {
        with_new.insert(q.clone(), ViewpointTable::default());
    }
    let sub = project(schema, doc, &with_new).schema;
    let shown = project(schema, doc, current).doc;
    as_moves(canonical_placer().place(&new, &shown, &sub)).collect()
}

/// Maps a canvas command to a subset canvas (KTD10): moves and
/// arrangements move members of viewpoint `id`, "Hide" removes them, and,
/// when `shared`, colour, collapse and suppressions pass through to the
/// shared table entries (R16). Everything else (areas, notes) has no place
/// there and is dropped.
pub fn subset_command(cmd: DocCommand, id: &str, shared: bool) -> Option<DocCommand> {
    match cmd {
        DocCommand::MoveTables { moves } => Some(DocCommand::MoveViewpointTables {
            id: id.into(),
            moves,
        }),
        DocCommand::ApplyArrangement { positions, .. } => Some(DocCommand::MoveViewpointTables {
            id: id.into(),
            moves: as_moves(positions).collect(),
        }),
        DocCommand::SetTableHidden {
            tables,
            hidden: true,
        } => Some(DocCommand::SetViewpointTables {
            id: id.into(),
            add: Vec::new(),
            remove: tables,
        }),
        c @ (DocCommand::SetColor { .. }
        | DocCommand::SetCollapsed { .. }
        | DocCommand::SetSuppression { .. })
            if shared =>
        {
            Some(c)
        }
        DocCommand::Batch(cmds) => {
            let mut mapped: Vec<DocCommand> = cmds
                .into_iter()
                .filter_map(|c| subset_command(c, id, shared))
                .collect();
            match mapped.len() {
                0 => None,
                1 => mapped.pop(),
                _ => Some(DocCommand::Batch(mapped)),
            }
        }
        _ => None,
    }
}

/// What the subset canvas draws this frame (cheap to clone).
#[derive(Debug, Clone)]
pub struct SurfaceView {
    /// The canvas's geometry key: changes whenever the projection does.
    pub generation: u64,
    pub projection: Arc<Projection>,
    /// The projection's tables.
    pub members: Arc<BTreeSet<QualifiedName>>,
    pub outside: Arc<BTreeMap<QualifiedName, usize>>,
    pub marked: Arc<BTreeSet<QualifiedName>>,
    /// A path canvas's tables between its ends: their menu offers "Avoid in
    /// path" (R6). Empty on other canvases.
    pub avoidable: Arc<BTreeSet<QualifiedName>>,
}

/// The projection cache key: workspace generation (shared colours) plus the
/// surface and its generation.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ViewKey {
    Session { ws: u64, id: u64, generation: u64 },
    Viewpoint { ws: u64, id: String },
}

pub(crate) struct SurfaceCache {
    key: ViewKey,
    view: SurfaceView,
}

impl Workspace {
    /// Viewpoint `id` of the document, if it exists.
    pub fn viewpoint(&self, id: &str) -> Option<&Viewpoint> {
        self.doc.as_ref()?.viewpoints.get(id)
    }

    /// Viewpoint `id`'s name, or the id when it is gone.
    fn viewpoint_name(&self, id: &str) -> String {
        self.viewpoint(id)
            .map_or_else(|| id.to_string(), |v| v.name.clone())
    }

    /// Viewpoint `id`'s canvas, or the whole diagram when it is gone.
    fn viewpoint_or_whole(&self, id: &str) -> Surface {
        if self.viewpoint(id).is_some() {
            Surface::Viewpoint(id.to_string())
        } else {
            Surface::Whole
        }
    }

    /// The foreign-key graph of the shown schema, built once per schema
    /// revision.
    pub fn fk_graph(&self) -> Option<Arc<FkGraph>> {
        let schema = self.schema.as_ref()?;
        let mut cache = self
            .derived
            .fk_graph
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((rev, g)) = cache.as_ref()
            && *rev == self.schema_revision
        {
            return Some(g.clone());
        }
        let g = Arc::new(FkGraph::new(schema));
        *cache = Some((self.schema_revision, g.clone()));
        Some(g)
    }

    /// The members and positions of the shown subset canvas; `None` on the
    /// whole diagram or for a viewpoint that no longer exists.
    pub fn surface_positions(&self) -> Option<&BTreeMap<QualifiedName, ViewpointTable>> {
        match &self.surface {
            Surface::Whole => None,
            Surface::Session(s) => Some(s.members()),
            Surface::Viewpoint(id) => self.viewpoint(id).map(|v| &v.tables),
        }
    }

    /// Whether `key` is the projection cache key of the shown surface
    /// (compared in place: no allocation on a cache hit).
    fn is_view_key(&self, key: &ViewKey) -> bool {
        match (&self.surface, key) {
            (Surface::Session(s), ViewKey::Session { ws, id, generation }) => {
                *ws == self.generation && *id == s.id && *generation == s.generation
            }
            (Surface::Viewpoint(shown), ViewKey::Viewpoint { ws, id }) => {
                *ws == self.generation && id == shown
            }
            _ => false,
        }
    }

    /// The subset canvas's projection, outside counts and marks, rebuilt
    /// only when the workspace or the surface changed. `None` on the whole
    /// diagram.
    pub fn surface_view(&self) -> Option<SurfaceView> {
        if self.surface.is_whole() {
            return None;
        }
        let mut cache = self
            .derived
            .surface
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(c) = cache.as_ref()
            && self.is_view_key(&c.key)
        {
            return Some(c.view.clone());
        }
        let key = match &self.surface {
            Surface::Whole => return None,
            Surface::Session(s) => ViewKey::Session {
                ws: self.generation,
                id: s.id,
                generation: s.generation,
            },
            Surface::Viewpoint(id) => ViewKey::Viewpoint {
                ws: self.generation,
                id: id.clone(),
            },
        };
        let (schema, doc) = self.diagram()?;
        let positions = self.surface_positions()?;
        let projection = project(schema, doc, positions);
        let members: BTreeSet<QualifiedName> = projection.schema.tables.keys().cloned().collect();
        let outside = self
            .fk_graph()
            .map(|g| g.outside_counts(&members))
            .unwrap_or_default();
        let marked = self
            .surface
            .session()
            .map(Session::marked)
            .unwrap_or_default();
        let path = self
            .surface
            .session()
            .is_some_and(|s| matches!(s.kind, SessionKind::Path(_)));
        let avoidable = if path {
            members.difference(&marked).cloned().collect()
        } else {
            BTreeSet::new()
        };
        let view = SurfaceView {
            generation: NEXT_VIEW_GENERATION.fetch_add(1, Ordering::Relaxed),
            projection: Arc::new(projection),
            members: Arc::new(members),
            outside: Arc::new(outside),
            marked: Arc::new(marked),
            avoidable: Arc::new(avoidable),
        };
        *cache = Some(SurfaceCache {
            key,
            view: view.clone(),
        });
        Some(view)
    }

    /// The canvas a session opened here closes back to.
    fn origin(&self) -> Origin {
        match &self.surface {
            Surface::Whole => Origin::Whole,
            Surface::Session(s) => s.origin.clone(),
            Surface::Viewpoint(id) => Origin::Viewpoint(id.clone()),
        }
    }
}

impl AppState {
    fn surface_ref(&self) -> Option<&Surface> {
        self.workspace.as_ref().map(|w| &w.surface)
    }

    /// What the canvas shows (the whole diagram when nothing is open).
    pub fn surface_is_whole(&self) -> bool {
        self.surface_ref().is_none_or(Surface::is_whole)
    }

    /// The canvas mode of the shown surface.
    pub fn surface_mode(&self) -> CanvasMode {
        self.surface_ref().map_or(CanvasMode::Whole, Surface::mode)
    }

    /// The header's name for the shown surface (R12): "Whole diagram",
    /// "Focus on orders", "Path: invoices → customers" or the viewpoint's
    /// name.
    pub fn surface_title(&self) -> String {
        let Some(ws) = self.workspace.as_ref() else {
            return WHOLE_DIAGRAM.into();
        };
        let short = |q: &QualifiedName| short_name(q, ws.dialect());
        match &ws.surface {
            Surface::Whole => WHOLE_DIAGRAM.into(),
            Surface::Session(s) => match &s.kind {
                SessionKind::Focus(f) => format!("Focus on {}", short(&f.table)),
                SessionKind::Path(p) => format!("Path: {} → {}", short(&p.from), short(&p.to)),
            },
            Surface::Viewpoint(id) => ws.viewpoint_name(id),
        }
    }

    /// The tables on the shown subset canvas; `None` on the whole diagram.
    pub fn canvas_members(&self) -> Option<BTreeSet<QualifiedName>> {
        Some((*self.canvas_member_set()?).clone())
    }

    /// [`AppState::canvas_members`] without the copy (asked every frame).
    pub fn canvas_member_set(&self) -> Option<Arc<BTreeSet<QualifiedName>>> {
        Some(self.workspace.as_ref()?.surface_view()?.members)
    }

    /// The marked tables of the shown subset canvas.
    pub fn canvas_marked(&self) -> Option<BTreeSet<QualifiedName>> {
        Some((*self.workspace.as_ref()?.surface_view()?.marked).clone())
    }

    /// The tables of the shown path canvas that can be avoided (R6): every
    /// table but the two ends. Empty on other subset canvases.
    pub fn canvas_avoidable(&self) -> Option<BTreeSet<QualifiedName>> {
        Some((*self.workspace.as_ref()?.surface_view()?.avoidable).clone())
    }

    /// The projection the subset canvas draws; `None` on the whole diagram.
    pub fn surface_projection(&self) -> Option<Arc<Projection>> {
        Some(self.workspace.as_ref()?.surface_view()?.projection)
    }

    /// Whether the shown canvas refuses edits (KTD14): the whole diagram and
    /// viewpoints while a reconcile is applied or saving is blocked; a
    /// session only while a reconcile is applied or a new focus is still
    /// being laid out. (The pan tool locks every canvas on top of this.)
    pub fn surface_read_only(&self) -> bool {
        let Some(ws) = self.workspace.as_ref() else {
            return true;
        };
        match &ws.surface {
            Surface::Session(s) => s.locked(ws.applying),
            _ => ws.read_only(),
        }
    }

    /// Why committed table edits (colour, collapse, hide, notes) are off on
    /// the shown canvas (KTD9): only in a session.
    pub fn committed_edit_reason(&self) -> Option<&'static str> {
        matches!(self.surface_ref(), Some(Surface::Session(_))).then_some(SESSION_REASON)
    }

    /// Why new areas and canvas notes are off on the shown canvas (KTD9,
    /// R16).
    pub fn annotation_reason(&self) -> Option<&'static str> {
        match self.surface_ref() {
            Some(Surface::Session(_)) => Some(SESSION_REASON),
            Some(Surface::Viewpoint(_)) => Some(VIEWPOINT_ANNOTATION_REASON),
            _ => None,
        }
    }

    /// Whether undo (or redo) has a step on the shown canvas's history.
    pub fn can_step_history(&self, undo: bool) -> bool {
        let Some(ws) = self.workspace.as_ref() else {
            return false;
        };
        let h = match &ws.surface {
            Surface::Session(s) => &s.history,
            _ => &ws.history,
        };
        if undo { h.can_undo() } else { h.can_redo() }
    }

    /// Shows `surface`. A pending arrangement preview is discarded, and a
    /// subset canvas starts fitted to its tables with nothing selected.
    pub(crate) fn set_surface(&mut self, surface: Surface) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let subset = !surface.is_whole();
        if let Surface::Viewpoint(id) = &surface {
            ws.surface_name = ws.viewpoint_name(id);
        }
        ws.surface = surface;
        if self.arrange.take().is_some() {
            self.ai_intent(super::ai_panel::Intent::PreviewClosed);
        }
        if subset {
            self.canvas_requests.push(CanvasRequest::OpenSurface);
        }
    }

    /// Back to the whole diagram (the header's action).
    pub fn show_whole(&mut self) {
        if !self.surface_is_whole() {
            self.set_surface(Surface::Whole);
        }
    }

    /// Shows viewpoint `id` (ignored when it does not exist).
    pub fn open_viewpoint(&mut self, id: String) {
        let exists = self
            .workspace
            .as_ref()
            .is_some_and(|w| w.viewpoint(&id).is_some());
        if exists {
            self.set_surface(Surface::Viewpoint(id));
        }
    }

    /// Opens a focus with `settings`, replacing any session (R1).
    pub fn open_focus(&mut self, settings: FocusSettings) {
        self.open_session(SessionKind::Focus(settings));
    }

    /// Opens a path session, replacing any session (R5).
    pub fn open_path_session(&mut self, settings: PathSettings) {
        self.open_session(SessionKind::Path(settings));
    }

    fn open_session(&mut self, mut kind: SessionKind) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let (Some((schema, doc)), Some(graph)) = (ws.diagram(), ws.fk_graph()) else {
            return;
        };
        // A focus is laid out off the UI thread (KTD8) and shows a
        // placeholder until then; a path's chain is cheap.
        let start: Result<SessionStart, Closed> = if let SessionKind::Path(p) = &mut kind {
            lay_out_path(schema, doc, &graph, p).map(|(t, search)| (t, None, Some(search)))
        } else {
            session_members(&graph, &kind).map(|m| {
                (
                    BTreeMap::new(),
                    Some(project_members(schema, doc, &m)),
                    None,
                )
            })
        };
        let (positions, job, search) = match start {
            Ok(s) => s,
            Err(closed) => {
                let text = match &closed {
                    Closed::NoPath(a, b) => {
                        let dialect = ws.dialect();
                        super::path_panel::no_path(&short_name(a, dialect), &short_name(b, dialect))
                    }
                    _ => self.closed_text(&closed),
                };
                self.toast(text);
                return;
            }
        };
        let mut scratch = DiagramDoc::new(doc.source.adapter.clone(), doc.source.dialect);
        scratch.viewpoints.insert(
            SESSION_ID.into(),
            Viewpoint {
                name: SESSION_ID.into(),
                tables: positions,
            },
        );
        let id = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        let workspace = ws.id;
        let session = Session {
            id,
            kind,
            doc: scratch,
            history: History::default(),
            origin: ws.origin(),
            generation: 0,
            schema_revision: ws.schema_revision,
            layout_pending: job.is_some(),
            search,
        };
        self.set_surface(Surface::Session(Box::new(session)));
        if let Some(p) = job {
            self.spawn_job(move || AppEvent::FocusLaidOut {
                workspace,
                session: id,
                positions: arrange_projection(&p),
            });
        }
    }

    /// A focus layout finished (KTD8). Shown only when it is for the shown
    /// session and that session still waits for it; a result for an older
    /// focus, or one overtaken by a recompute, is dropped.
    pub(crate) fn on_focus_laid_out(
        &mut self,
        session: u64,
        positions: BTreeMap<QualifiedName, ViewpointTable>,
    ) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        if let Surface::Session(s) = &mut ws.surface
            && s.id == session
            && s.layout_pending
        {
            s.set_members(positions);
            self.canvas_requests.push(CanvasRequest::OpenSurface);
        }
    }

    /// Changes the shown path's settings (R5-R7): searches again and lays
    /// out the chosen path as a chain in the same session. Opens a path
    /// session when none is shown.
    pub(crate) fn update_path(&mut self, mut settings: PathSettings) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let shown = ws
            .surface
            .session()
            .is_some_and(|s| matches!(s.kind, SessionKind::Path(_)));
        if !shown {
            self.open_path_session(settings);
            return;
        }
        let (Some((schema, doc)), Some(graph)) = (ws.diagram(), ws.fk_graph()) else {
            return;
        };
        // Showing another of the listed paths reuses the search; "Search
        // again" (same settings) and avoid changes search afresh.
        let listed = ws
            .surface
            .session()
            .filter(|s| s.schema_revision == ws.schema_revision)
            .and_then(|s| match (&s.kind, &s.search) {
                (SessionKind::Path(old), Some(search))
                    if old.index != settings.index
                        && old.from == settings.from
                        && old.to == settings.to
                        && old.avoid == settings.avoid =>
                {
                    Some(search.clone())
                }
                _ => None,
            });
        let laid_out = match listed {
            Some(search) => chain_path(schema, doc, &mut settings, search),
            None => lay_out_path(schema, doc, &graph, &mut settings),
        };
        match laid_out {
            Ok((next, search)) => {
                if let Surface::Session(s) = &mut ws.surface {
                    s.kind = SessionKind::Path(settings);
                    s.search = Some(search);
                    s.set_members(next);
                }
                // Fit the new chain.
                self.canvas_requests.push(CanvasRequest::OpenSurface);
            }
            Err(closed) => {
                let text = self.closed_text(&closed);
                self.toast(text);
            }
        }
    }

    /// Changes the shown focus's settings (R2, R3): members are recomputed
    /// with the exclusions and pinned tables, tables still present keep
    /// their positions and new ones are placed next to related members.
    /// Opens a new focus when no focus is shown.
    pub(crate) fn update_focus(&mut self, settings: FocusSettings) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(s) = ws
            .surface
            .session()
            .filter(|s| matches!(s.kind, SessionKind::Focus(_)))
        else {
            self.open_focus(settings);
            return;
        };
        let (Some((schema, doc)), Some(graph)) = (ws.diagram(), ws.fk_graph()) else {
            return;
        };
        let kind = SessionKind::Focus(settings);
        match session_members(&graph, &kind) {
            Ok(members) => {
                let next = keep_and_place(schema, doc, s.members(), &members);
                if let Surface::Session(s) = &mut ws.surface {
                    s.kind = kind;
                    s.set_members(next);
                }
            }
            Err(closed) => {
                let text = self.closed_text(&closed);
                self.toast(text);
            }
        }
    }

    /// Closes the session: back to the canvas it was opened from (the
    /// whole diagram when that viewpoint is gone).
    pub fn close_session(&mut self) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let Surface::Session(s) = &ws.surface else {
            return;
        };
        let back = match &s.origin {
            Origin::Viewpoint(id) => ws.viewpoint_or_whole(id),
            Origin::Whole => Surface::Whole,
        };
        self.set_surface(back);
    }

    fn closed_text(&self, closed: &Closed) -> String {
        let dialect = self.workspace.as_ref().and_then(Workspace::dialect);
        let short = |q: &QualifiedName| short_name(q, dialect);
        match closed {
            Closed::FocusTable(t) => focus_gone(&short(t)),
            Closed::PathEnd(t) => path_end_gone(&short(t)),
            Closed::NoPath(a, b) => no_path_any_more(&short(a), &short(b)),
        }
    }

    /// [`AppState::apply_command`] for a step made on `canvas` (KTD10).
    /// Refused while a session is shown (R8) or the layout is read-only.
    pub fn apply_command_on(&mut self, cmd: DocCommand, canvas: CanvasTag) {
        if matches!(self.surface_ref(), Some(Surface::Session(_))) {
            self.toast(SESSION_REASON);
            return;
        }
        self.apply_layout_step(cmd, canvas);
    }

    /// Whether layout edits are refused now (a reconcile is applied or
    /// saving is blocked); says why when saving is blocked (R20).
    pub(crate) fn layout_locked(&mut self) -> bool {
        let Some(ws) = self.workspace.as_ref() else {
            return true;
        };
        if ws.read_only() {
            if ws.save_blocked() {
                self.toast(super::state::EDITS_PAUSED);
            }
            return true;
        }
        false
    }

    /// One step on the workspace history tagged with `canvas`, whatever
    /// the shown surface: saving a session as a viewpoint is the one
    /// workspace edit made from a session. Refused while the layout is
    /// read-only. Returns whether the step was applied.
    pub(crate) fn apply_layout_step(&mut self, cmd: DocCommand, canvas: CanvasTag) -> bool {
        if self.layout_locked() {
            return false;
        }
        let Some(ws) = self.workspace.as_mut() else {
            return false;
        };
        let Some(doc) = ws.doc.as_mut() else {
            return false;
        };
        ws.history.apply_on(cmd, doc, canvas);
        ws.bump();
        ws.autosave.touch(Instant::now());
        true
    }

    /// An edit from the canvas, routed by the shown surface (KTD9, KTD10).
    pub fn apply_canvas_command(&mut self, cmd: DocCommand) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        match &mut ws.surface {
            Surface::Whole => self.apply_command(cmd),
            Surface::Session(s) => {
                if s.locked(ws.applying) {
                    return;
                }
                if let Some(cmd) = subset_command(cmd, SESSION_ID, false) {
                    s.apply(cmd);
                }
            }
            Surface::Viewpoint(id) => {
                let id = id.clone();
                if let Some(cmd) = subset_command(cmd, &id, true) {
                    self.apply_command_on(cmd, CanvasTag::Viewpoint(id));
                }
            }
        }
    }

    /// Adds `tables` to the subset canvas, placed next to the members they
    /// relate to (R9): a session edit, or one "add to viewpoint" step.
    /// Hidden tables can be added (R10). An add that would take the canvas
    /// past [`FOCUS_LIMIT`] tables asks first (the R4 check, Assumptions).
    pub fn add_to_canvas(&mut self, tables: Vec<QualifiedName>) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let (Some(schema), Some(current)) = (ws.schema.as_ref(), ws.surface_positions()) else {
            return;
        };
        let new: BTreeSet<QualifiedName> = tables
            .into_iter()
            .filter(|q| !current.contains_key(q) && schema.tables.contains_key(q))
            .collect();
        let count = current.len() + new.len();
        if current.len() <= FOCUS_LIMIT && count > FOCUS_LIMIT && !self.surface_read_only() {
            self.dialog = Some(Dialog::CanvasLimit(Box::new(CanvasLimitPrompt {
                tables: new.into_iter().collect(),
                count,
            })));
            return;
        }
        self.add_to_canvas_now(new.into_iter().collect());
    }

    /// "Add anyway" in the [`CanvasLimitPrompt`].
    pub(crate) fn confirm_add_to_canvas(&mut self, tables: Vec<QualifiedName>) {
        if matches!(self.dialog, Some(Dialog::CanvasLimit(_))) {
            self.dialog = None;
        }
        self.add_to_canvas_now(tables);
    }

    fn add_to_canvas_now(&mut self, tables: Vec<QualifiedName>) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let (Some((schema, doc)), Some(current)) = (ws.diagram(), ws.surface_positions()) else {
            return;
        };
        let add: BTreeSet<QualifiedName> = tables.into_iter().collect();
        let placed = place_added(schema, doc, current, &add);
        if placed.is_empty() {
            return;
        }
        match &mut ws.surface {
            Surface::Whole => {}
            Surface::Session(s) => {
                if s.locked(ws.applying) {
                    return;
                }
                if let SessionKind::Focus(f) = &mut s.kind {
                    for (q, ..) in &placed {
                        f.excluded.remove(q);
                        f.pinned.insert(q.clone());
                    }
                }
                s.apply(DocCommand::SetViewpointTables {
                    id: SESSION_ID.into(),
                    add: placed,
                    remove: Vec::new(),
                });
            }
            Surface::Viewpoint(id) => {
                let id = id.clone();
                self.apply_command_on(
                    DocCommand::SetViewpointTables {
                        id: id.clone(),
                        add: placed,
                        remove: Vec::new(),
                    },
                    CanvasTag::Viewpoint(id),
                );
            }
        }
    }

    /// "Follow relations" (R9): adds the tables behind `table`'s
    /// relationships that are not on the canvas.
    pub fn follow_relations(&mut self, table: QualifiedName) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let (Some(graph), Some(current)) = (ws.fk_graph(), ws.surface_positions()) else {
            return;
        };
        if !current.contains_key(&table) {
            return;
        }
        let others: Vec<QualifiedName> = graph
            .edges_of(&table)
            .into_iter()
            .map(|e| e.other(&table).clone())
            .filter(|q| !current.contains_key(q))
            .collect();
        self.add_to_canvas(others);
    }

    /// Takes `tables` off the subset canvas: an exclusion in a focus (R3), a
    /// membership removal in a viewpoint.
    pub fn remove_from_canvas(&mut self, tables: Vec<QualifiedName>) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(current) = ws.surface_positions() else {
            return;
        };
        let mut remove: Vec<QualifiedName> = tables
            .into_iter()
            .filter(|q| current.contains_key(q))
            .collect();
        match &mut ws.surface {
            Surface::Whole => {}
            Surface::Session(s) => {
                if s.locked(ws.applying) {
                    return;
                }
                let mut kept_focus = false;
                if let SessionKind::Focus(f) = &mut s.kind {
                    let before = remove.len();
                    remove.retain(|q| q != &f.table);
                    kept_focus = remove.len() != before;
                    for q in &remove {
                        f.pinned.remove(q);
                        f.excluded.insert(q.clone());
                    }
                }
                if !remove.is_empty() {
                    s.apply(DocCommand::SetViewpointTables {
                        id: SESSION_ID.into(),
                        add: Vec::new(),
                        remove,
                    });
                }
                if kept_focus {
                    self.toast(KEEP_FOCUS_TABLE);
                }
            }
            Surface::Viewpoint(id) => {
                if remove.is_empty() {
                    return;
                }
                let id = id.clone();
                self.apply_command_on(
                    DocCommand::SetViewpointTables {
                        id: id.clone(),
                        add: Vec::new(),
                        remove,
                    },
                    CanvasTag::Viewpoint(id),
                );
            }
        }
    }

    /// Arrange on a subset canvas (KTD8): a session is re-laid out at once
    /// as one session step; a viewpoint gets the preview bar, applied as a
    /// "move members" step. Schema and area arranges are whole-diagram only.
    pub(crate) fn arrange_surface(&mut self, scope: &LayoutScope) {
        if *scope != LayoutScope::All {
            self.toast(WHOLE_ONLY_ARRANGE);
            return;
        }
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(view) = ws.surface_view() else {
            return;
        };
        let p = view.projection;
        match &mut ws.surface {
            Surface::Whole => {}
            Surface::Session(s) => {
                if s.locked(ws.applying) {
                    return;
                }
                match canonical_layout(&p.schema, &p.doc, &LayoutScope::All) {
                    Ok(r) => s.apply(DocCommand::MoveViewpointTables {
                        id: SESSION_ID.into(),
                        moves: as_moves(r.positions).collect(),
                    }),
                    Err(e) => self.toast(format!("Arrange failed: {e}")),
                }
            }
            Surface::Viewpoint(id) => {
                let viewpoint = Some(id.clone());
                let generation = ws.generation;
                let workspace = ws.id;
                let label = format!("Arrange viewpoint {}", ws.surface_name);
                self.spawn_job(move || AppEvent::ArrangeReady {
                    workspace,
                    generation,
                    label,
                    viewpoint,
                    result: canonical_layout(&p.schema, &p.doc, &LayoutScope::All)
                        .map_err(|e| e.to_string()),
                });
            }
        }
    }

    /// Applies an arrangement preview made on viewpoint `id` as one "move
    /// members" step (members only).
    pub(crate) fn apply_viewpoint_arrangement(&mut self, id: String, preview: ArrangePreview) {
        let moves = as_moves(preview.positions).collect();
        self.apply_command_on(
            DocCommand::MoveViewpointTables {
                id: id.clone(),
                moves,
            },
            CanvasTag::Viewpoint(id),
        );
    }

    /// One undo or redo step on the shown canvas's history (KTD9, KTD10).
    /// In a session it steps the session's own history. Otherwise a step
    /// made on another canvas first switches to that canvas (or to the
    /// whole diagram when its viewpoint is gone), so no edit changes off
    /// screen.
    pub(crate) fn step_surface_history(&mut self, undo: bool) {
        if self.history_locked() {
            return;
        }
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        if let Surface::Session(s) = &mut ws.surface {
            if s.locked(ws.applying) {
                return;
            }
            if s.step(undo)
                && let Some(g) = ws.fk_graph()
                && let Surface::Session(s) = &mut ws.surface
            {
                s.resync(&g);
            }
            return;
        }
        if ws.read_only() {
            return;
        }
        let tag = if undo {
            ws.history.undo_canvas()
        } else {
            ws.history.redo_canvas()
        };
        let target = match tag {
            None => return,
            Some(CanvasTag::Whole) => Surface::Whole,
            Some(CanvasTag::Viewpoint(id)) => ws.viewpoint_or_whole(id),
        };
        if ws.surface != target {
            self.set_surface(target);
        }
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(doc) = ws.doc.as_mut() else {
            return;
        };
        let stepped = if undo {
            ws.history.undo(doc)
        } else {
            ws.history.redo(doc)
        };
        if stepped {
            ws.bump();
            ws.autosave.touch(Instant::now());
        }
        // The step removed the shown viewpoint (undoing its creation,
        // redoing its delete): back to the whole diagram, without the
        // "no longer exists" toast meant for outside changes.
        if let Surface::Viewpoint(id) = &ws.surface
            && ws.viewpoint(id).is_none()
        {
            self.set_surface(Surface::Whole);
        }
        self.sync_surface();
    }

    /// Keeps the shown surface valid (KTD13); cheap when nothing changed,
    /// so it runs after every event and every tick. A viewpoint that
    /// stopped existing returns to the whole diagram; a session whose schema
    /// changed recomputes its members (present tables keep their positions,
    /// new ones are placed) or closes when its table or path is gone.
    pub fn sync_surface(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        match &ws.surface {
            Surface::Whole => {}
            Surface::Viewpoint(id) => match ws.viewpoint(id) {
                Some(v) => {
                    if v.name != ws.surface_name {
                        ws.surface_name = v.name.clone();
                    }
                }
                None => {
                    let text = viewpoint_gone(&ws.surface_name);
                    self.set_surface(Surface::Whole);
                    self.toast(text);
                }
            },
            Surface::Session(s) => {
                if s.schema_revision == ws.schema_revision {
                    return;
                }
                let revision = ws.schema_revision;
                let (Some((schema, doc)), Some(graph)) = (ws.diagram(), ws.fk_graph()) else {
                    self.set_surface(Surface::Whole);
                    return;
                };
                // A path is searched and chained again; a focus keeps the
                // positions of the tables still present.
                let mut kind = s.kind.clone();
                let result = if let SessionKind::Path(p) = &mut kind {
                    lay_out_path(schema, doc, &graph, p).map(|(t, search)| (t, Some(search)))
                } else {
                    session_members(&graph, &kind)
                        .map(|m| (keep_and_place(schema, doc, s.members(), &m), None))
                };
                match result {
                    Ok((next, search)) => {
                        if let Surface::Session(s) = &mut ws.surface {
                            s.kind = kind;
                            s.search = search;
                            s.set_members(next);
                            s.schema_revision = revision;
                            if let SessionKind::Focus(f) = &mut s.kind {
                                f.pinned.retain(|t| graph.contains(t));
                            }
                        }
                    }
                    Err(closed) => {
                        let text = self.closed_text(&closed);
                        self.close_session();
                        self.toast(text);
                    }
                }
            }
        }
    }
}

/// The canvas header of a subset canvas (R12): what is shown, "Close" for
/// a session (back to where it was opened) and "Back to whole diagram".
/// The focus controls ([`super::focus::controls`]) go below it.
pub fn header(ui: &mut egui::Ui, state: &AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let t = super::toolbar::tokens(ui, state);
    let session = state
        .workspace
        .as_ref()
        .is_some_and(|w| w.surface.session().is_some());
    egui::Frame::new()
        .fill(t.panels)
        .stroke(egui::Stroke::new(1.0, t.lines))
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(state.surface_title())
                        .font(super::fonts::semibold(14.0))
                        .color(t.text),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if FrameButton::text(BACK_TO_WHOLE, None, Look::Outline)
                        .show(ui, t)
                        .clicked()
                    {
                        out.push(UiAction::ShowWholeDiagram);
                    }
                    if session
                        && FrameButton::text(CLOSE_SESSION, None, Look::Ghost)
                            .show(ui, t)
                            .clicked()
                    {
                        out.push(UiAction::CloseSession);
                    }
                });
            });
        });
    out
}
