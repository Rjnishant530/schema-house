//! ER canvas: the API the app calls, and its implementation.
//!
//! The app talks to the canvas only through this module's public API
//! (documented in `docs/work-notes/api-app.md`):
//!
//! - [`Canvas`] keeps view state (scene rect), selection, cached geometry
//!   and interaction state between frames.
//! - [`Canvas::ui`] draws one frame from a [`CanvasInput`] and returns a
//!   [`CanvasOutput`]: document edits as [`DocCommand`]s (the app applies them
//!   through its [`history::History`], one undo step each) and
//!   [`CanvasAction`]s (selection, detail panel, arrange requests).
//!
//! Modules: [`render`] (culling, LOD, painting), [`interact`] (gestures,
//! context menus), [`areas`] (area/note geometry and membership),
//! [`notes`] (markdown + KTD17 link policy), [`minimap`].
//!
//! Frame structure: register widgets (areas → tables → notes, later = on
//! top for hit-testing), process their responses (selection, gestures,
//! menus), then paint (areas → edges → tables → notes → ghosts → box).

pub mod areas;
pub mod commands;
pub mod egui_metrics;
pub mod history;
pub mod interact;
pub mod minimap;
pub mod notes;
pub mod render;
pub mod review;
#[cfg(test)]
mod tests;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use eframe::egui;
use egui::emath::TSTransform;
use egui::{Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Vec2};
use sh_geometry::{DiagramGeometry, GeometryStyle, TextMetrics};
use sh_model::{Area, DiagramDoc, Note, QualifiedName, SchemaModel};
use sh_review::EdgeState;

pub use commands::{ArrangedArea, DocCommand, Restore};
pub use egui_metrics::{AppMetrics, EguiMetrics};
pub use history::{CanvasTag, History};
pub use render::{ColumnChangeMark, FindingMarker, Palette, TableChangeMark};
pub use review::{
    REVIEW_LEGEND, ReviewLook, review_badge_label, review_column_label, review_edge_label,
    review_removed_columns_label, review_table_label,
};

use areas::{
    MIN_AREA_SIZE, MIN_NOTE_SIZE, RESIZE_HANDLE, area_rect, handle_rect, label_rect, note_rect,
    resized,
};
use interact::{DraggedTable, Effect, Gesture, Sink};
use render::{EdgeEmphasis, Lod, TableColors, TableLook, TableText, to_egui};

/// Zoom limits (screen points per diagram unit).
pub const MIN_ZOOM: f32 = 0.02;
pub const MAX_ZOOM: f32 = 4.0;
/// Factor of one zoom-in / zoom-out step of the canvas toolbar (KTD11).
pub const ZOOM_STEP: f32 = 1.25;
/// The edges of the selected tables get the accent only while the selection
/// is this small (at most this many tables).
const MAX_EMPHASIS_SELECTION: usize = 64;

/// Everything the canvas needs for one frame. Borrowed from the app state.
pub struct CanvasInput<'a> {
    pub schema: &'a SchemaModel,
    pub doc: &'a DiagramDoc,
    /// Bumped by the app whenever `schema` or `doc` changes (geometry cache key).
    pub generation: u64,
    pub metrics: &'a dyn TextMetrics,
    /// Colours of the current colour theme and mode
    /// ([`Palette::for_theme`] / [`Palette::from_tokens`]). Caches of
    /// theme-dependent colours key on [`Palette::key`].
    pub palette: Palette,
    /// Search matches: tables outside the set are dimmed. `None` = no search.
    pub highlight: Option<&'a BTreeSet<QualifiedName>>,
    /// Arrangement preview (ghost overlay), top-left per table.
    pub preview: Option<&'a BTreeMap<QualifiedName, (i32, i32)>>,
    /// The schema was parsed, not executed (R11): a watermark is drawn.
    pub not_executed: bool,
    /// No edits allowed (e.g. while a reconcile is being applied).
    pub read_only: bool,
    /// Mouse wheel zooms instead of panning (Settings).
    pub scroll_zooms: bool,
    /// Show the minimap (Settings).
    pub minimap: bool,
    /// Open findings per table ([`table_findings`]): a marker on each
    /// table's header (schema-lint R9). `None` draws no markers.
    pub markers: Option<&'a BTreeMap<QualifiedName, TableFindings>>,
    /// Which canvas this is (focus-views KTD11): gates menu items and keeps
    /// drops from changing area membership outside the whole diagram.
    pub mode: CanvasMode,
    /// Tables drawn with an accent outline (the focus table, path ends).
    pub marked: Option<&'a BTreeSet<QualifiedName>>,
    /// Relationships from each table to tables not on the canvas (KTD12),
    /// drawn as a "+N" pill whose click follows them. `None` draws none.
    pub outside: Option<&'a BTreeMap<QualifiedName, usize>>,
    /// Tables whose menu offers "Avoid in path" (a path canvas's tables
    /// between its ends, focus-views R6). `None` offers it nowhere.
    pub avoidable: Option<&'a BTreeSet<QualifiedName>>,
    /// A schema history step's marks (history R8). `None` draws none.
    pub changes: Option<ChangeMarks<'a>>,
    /// A schema review (migration-review U9): `schema` and `doc` are its
    /// scene, its extra edges are drawn as ghost lines and its marks, ghosts
    /// and legend over them ([`review`]). `None` draws none.
    pub review: Option<&'a sh_review::Review>,
}

/// The canvas a [`Canvas`] is drawing (focus-views KTD11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasMode {
    /// The whole diagram: every menu item, drops can join areas.
    #[default]
    Whole,
    /// A temporary focus or path canvas: committed edits are unavailable.
    Session,
    /// A viewpoint: colour and collapse are shared edits, areas and notes
    /// are unavailable.
    Viewpoint,
}

/// Table menu items of every canvas (focus-views R1, R5).
pub const FOCUS_ON: &str = "Focus on table";
pub const FIND_PATH_FROM: &str = "Find path from here";
/// Table menu items of subset canvases.
pub const FOLLOW_RELATIONS: &str = "Follow relations";
pub const REMOVE_FROM_CANVAS: &str = "Remove from canvas";
pub const REMOVE_FROM_VIEWPOINT: &str = "Remove from viewpoint";
/// Table menu item of a path canvas's middle tables (R6).
pub const AVOID_IN_PATH: &str = "Avoid in path";
/// Why committed edits are unavailable on a focus or path canvas (KTD9).
pub const SESSION_REASON: &str = "Save as a viewpoint to keep changes";
/// Why areas and notes are unavailable in a viewpoint (R16).
pub const VIEWPOINT_ANNOTATION_REASON: &str = "Areas and notes are not shown in viewpoints";
/// Why AI arrange is unavailable outside the whole diagram.
pub const AI_ARRANGE_REASON: &str = "AI arrange works on the whole diagram only";

/// The accessible label of a table's off-canvas pill:
/// "public.orders: 3 relationships off canvas".
pub fn outside_label(table: &QualifiedName, count: usize) -> String {
    let noun = if count == 1 {
        "relationship"
    } else {
        "relationships"
    };
    format!("{table}: {count} {noun} off canvas")
}

/// The open findings of one table as the canvas shows them (schema-lint R9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableFindings {
    pub marker: FindingMarker,
    /// The marker's hover text: the messages, one per line.
    pub hover: String,
}

/// The markers of `open` findings, per table: count, highest severity and
/// messages. Built once per findings change, not per frame.
pub fn table_findings(open: &[sh_lint::Finding]) -> BTreeMap<QualifiedName, TableFindings> {
    let mut out: BTreeMap<QualifiedName, TableFindings> = BTreeMap::new();
    for f in open {
        match out.entry(f.table.clone()) {
            Entry::Occupied(mut e) => {
                let t = e.get_mut();
                t.marker.count += 1;
                t.marker.severity = t.marker.severity.max(f.severity());
                t.hover.push('\n');
                t.hover.push_str(&f.message);
            }
            Entry::Vacant(e) => {
                e.insert(TableFindings {
                    marker: FindingMarker {
                        count: 1,
                        severity: f.severity(),
                    },
                    hover: f.message.clone(),
                });
            }
        }
    }
    out
}

/// The accessible label of a table's marker: "public.orders: 2 findings".
pub fn marker_label(table: &QualifiedName, count: usize) -> String {
    let noun = if count == 1 { "finding" } else { "findings" };
    format!("{table}: {count} {noun}")
}

/// What a schema history step did (history R8): the canvas marks the
/// tables it created or altered with a badge, and the columns it added or
/// changed with a "+" or "~" glyph. Names are the step's.
#[derive(Debug, Clone, Copy)]
pub struct ChangeMarks<'a> {
    pub created: &'a BTreeSet<QualifiedName>,
    pub altered: &'a BTreeSet<QualifiedName>,
    pub columns_added: &'a BTreeMap<QualifiedName, BTreeSet<String>>,
    pub columns_changed: &'a BTreeMap<QualifiedName, BTreeSet<String>>,
}

impl ChangeMarks<'_> {
    /// The badge of `table`, if the step created or altered it.
    pub fn table(&self, table: &QualifiedName) -> Option<TableChangeMark> {
        if self.created.contains(table) {
            Some(TableChangeMark::Created)
        } else if self.altered.contains(table) {
            Some(TableChangeMark::Altered)
        } else {
            None
        }
    }

    /// The glyph of `column` of `table`, if the step added or changed it.
    pub fn column(&self, table: &QualifiedName, column: &str) -> Option<ColumnChangeMark> {
        let has = |m: &BTreeMap<QualifiedName, BTreeSet<String>>| {
            m.get(table).is_some_and(|c| c.contains(column))
        };
        if has(self.columns_added) {
            Some(ColumnChangeMark::Added)
        } else if has(self.columns_changed) {
            Some(ColumnChangeMark::Changed)
        } else {
            None
        }
    }

    fn has_columns(&self, table: &QualifiedName) -> bool {
        self.columns_added.contains_key(table) || self.columns_changed.contains_key(table)
    }
}

/// The accessible label of a table's history badge: "sales.orders:
/// created in this step" / "...: altered in this step".
pub fn table_mark_label(table: &QualifiedName, mark: TableChangeMark) -> String {
    format!("{table}: {} in this step", mark.text())
}

/// The accessible label of a column's history glyph: "mail: added in this
/// step" / "mail: changed in this step".
pub fn column_mark_label(column: &str, mark: ColumnChangeMark) -> String {
    format!("{column}: {} in this step", mark.word())
}

/// What a frame produced.
#[derive(Debug, Default)]
pub struct CanvasOutput {
    pub commands: Vec<DocCommand>,
    pub actions: Vec<CanvasAction>,
}

/// Non-edit requests from the canvas to the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanvasAction {
    SelectTable(QualifiedName),
    ClearSelection,
    OpenDetail(QualifiedName),
    ArrangeArea(String),
    ArrangeSchema(String),
    RequestAiArrange,
    /// Open a focus on the table.
    FocusOn(QualifiedName),
    /// Start a path search from the table.
    FindPathFrom(QualifiedName),
    /// Add the tables behind the table's off-canvas relationships.
    FollowRelations(QualifiedName),
    /// Take tables off a subset canvas (an exclusion in a focus, a
    /// membership removal in a viewpoint).
    RemoveFromCanvas(Vec<QualifiedName>),
    /// Search the path again without this table (R6).
    AvoidInPath(QualifiedName),
}

/// An inline editor shown over the canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Editor {
    AreaLabel {
        id: String,
        text: String,
        fresh: bool,
    },
    NoteText {
        id: String,
        text: String,
    },
}

/// Canvas view and interaction state.
pub struct Canvas {
    scene_rect: Rect,
    selection: BTreeSet<QualifiedName>,
    selected_area: Option<String>,
    selected_note: Option<String>,
    geometry: Option<(u64, DiagramGeometry)>,
    gesture: Option<Gesture>,
    pending_fit: bool,
    pending_center: Option<QualifiedName>,
    style: GeometryStyle,
    snap_grid: Option<f32>,
    editor: Option<Editor>,
    link_prompt: Option<notes::LinkPrompt>,
    context_pos: Pos2,
    to_global: TSTransform,
    preview_areas: Vec<Area>,
    /// Bumped on every selection change ([`Canvas::selection_version`]).
    selection_version: u64,
    /// Bumped when the geometry is rebuilt.
    geom_build: u64,
    /// Bumped when the geometry is rebuilt or tables move during a drag.
    geom_rev: u64,
    // Per-frame work cached between frames (R14). Rebuilt with the
    // geometry (new generation, `invalidate`, `reset`).
    /// Header colours per table index: `TableGeometry::color`, else the
    /// schema's swatch (KTD9), tinted for the current theme.
    table_colors: Vec<TableColors>,
    /// Elided table texts, per table index (filled when first drawn).
    table_text: Vec<TableText>,
    /// `(source, target)` columns of composite foreign keys, per edge index
    /// (`None` for single-column keys): the rows their brackets span.
    edge_columns: Vec<Option<Box<CompositeColumns>>>,
    /// [`Palette::key`] the colour and text caches were built for.
    palette_key: Option<(&'static str, bool)>,
    /// Parsed area colors, in `doc.areas` order.
    area_colors: Vec<Option<Color32>>,
    minimap: minimap::MinimapCache,
    /// Parsed note markdown per note id, with the text it came from.
    note_blocks: HashMap<String, (String, Vec<notes::Block>)>,
    selection_marks: Option<SelectionMarks>,
    /// The review's marks per table and edge index, rebuilt with the
    /// geometry; `None` outside a review.
    review_looks: Option<review::ReviewLooks>,
}

/// Selected table indexes and the edges the selection emphasizes, kept
/// while the selection and the geometry are unchanged.
struct SelectionMarks {
    /// `(selection_version, geom_build)`.
    key: (u64, u64),
    tables: HashSet<usize>,
    edges: HashSet<usize>,
}

impl Default for Canvas {
    fn default() -> Self {
        Canvas {
            scene_rect: Rect::NOTHING,
            selection: BTreeSet::new(),
            selected_area: None,
            selected_note: None,
            geometry: None,
            gesture: None,
            pending_fit: true,
            pending_center: None,
            style: GeometryStyle::default(),
            snap_grid: None,
            editor: None,
            link_prompt: None,
            context_pos: Pos2::ZERO,
            to_global: TSTransform::IDENTITY,
            preview_areas: Vec::new(),
            selection_version: 0,
            geom_build: 0,
            geom_rev: 0,
            table_colors: Vec::new(),
            table_text: Vec::new(),
            edge_columns: Vec::new(),
            palette_key: None,
            area_colors: Vec::new(),
            minimap: minimap::MinimapCache::default(),
            note_blocks: HashMap::new(),
            selection_marks: None,
            review_looks: None,
        }
    }
}

impl Canvas {
    /// Fits the whole diagram into view on the next frame.
    pub fn fit_view(&mut self) {
        self.pending_fit = true;
    }

    /// Centers the view on `table` on the next frame (zoom kept).
    pub fn center_on(&mut self, table: &QualifiedName) {
        self.pending_center = Some(table.clone());
    }

    pub fn selection(&self) -> &BTreeSet<QualifiedName> {
        &self.selection
    }

    /// Changes whenever [`Canvas::selection`] may have changed (also across
    /// [`Canvas::reset`]), so callers can cache work derived from it.
    pub fn selection_version(&self) -> u64 {
        self.selection_version
    }

    fn selection_changed(&mut self) {
        self.selection_version = self.selection_version.wrapping_add(1);
    }

    /// Replaces the selection with `table` (sidebar → canvas).
    pub fn select(&mut self, table: &QualifiedName) {
        self.select_many(std::slice::from_ref(table));
    }

    /// Replaces the selection with `tables` (sidebar relationships and
    /// migrations → canvas). An empty list clears it.
    pub fn select_many(&mut self, tables: &[QualifiedName]) {
        self.selection.clear();
        self.selection.extend(tables.iter().cloned());
        self.selection_changed();
        self.selected_area = None;
        self.selected_note = None;
    }

    pub fn clear_selection(&mut self) {
        self.select_many(&[]);
    }

    /// The selected area id, if an area (not tables) is selected.
    pub fn selected_area(&self) -> Option<&str> {
        self.selected_area.as_deref()
    }

    /// The selected note id.
    pub fn selected_note(&self) -> Option<&str> {
        self.selected_note.as_deref()
    }

    /// How the review draws `table` (valid after a frame was drawn with a
    /// review); `None` outside a review or for a table not drawn.
    pub fn review_look(&self, table: &QualifiedName) -> Option<&ReviewLook> {
        let idx = self.geometry()?.table_index(table)?;
        self.review_looks.as_ref()?.tables.get(idx)
    }

    /// Drops cached geometry (e.g. after the metrics changed).
    pub fn invalidate(&mut self) {
        self.geometry = None;
    }

    /// Forgets the view and selection (another document was opened).
    /// Settings (snap-to-grid) are kept.
    pub fn reset(&mut self) {
        let snap = self.snap_grid;
        let version = self.selection_version;
        *self = Canvas::default();
        self.snap_grid = snap;
        self.selection_version = version;
        self.selection_changed();
    }

    /// The diagram-space rectangle currently shown.
    pub fn view_rect(&self) -> Rect {
        self.scene_rect
    }

    /// Shows exactly `rect` (a view saved with [`Canvas::view_rect`]),
    /// dropping a pending fit or centre. A non-finite or empty rect is
    /// ignored.
    pub fn set_view_rect(&mut self, rect: Rect) {
        if !rect.is_finite() || rect.area() <= 0.0 {
            return;
        }
        self.scene_rect = rect;
        self.pending_fit = false;
        self.pending_center = None;
    }

    /// The current zoom (screen pixels per diagram unit; 1.0 = 100 %). It
    /// reflects [`Canvas::zoom_in`] / [`Canvas::zoom_out`] /
    /// [`Canvas::zoom_to`] right away; 1.0 before the first frame (KTD11).
    pub fn zoom(&self) -> f32 {
        self.to_global.scaling
    }

    /// Zooms in one [`ZOOM_STEP`] around the view centre.
    pub fn zoom_in(&mut self) {
        self.zoom_to(self.zoom() * ZOOM_STEP);
    }

    /// Zooms out one [`ZOOM_STEP`] around the view centre.
    pub fn zoom_out(&mut self) {
        self.zoom_to(self.zoom() / ZOOM_STEP);
    }

    /// 100 % around the view centre.
    pub fn reset_zoom(&mut self) {
        self.zoom_to(1.0);
    }

    /// Sets the zoom to `zoom` (clamped to [`MIN_ZOOM`]..=[`MAX_ZOOM`]),
    /// keeping the view centre. Does nothing before the first frame.
    pub fn zoom_to(&mut self, zoom: f32) {
        let current = self.zoom();
        if !self.scene_rect.is_finite()
            || self.scene_rect.area() <= 0.0
            || !current.is_finite()
            || current <= 0.0
        {
            return;
        }
        let target = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let factor = target / current;
        if !factor.is_finite() || (factor - 1.0).abs() < 1e-6 {
            return;
        }
        // The scene fits `scene_rect` into the canvas, so shrinking it by
        // `factor` scales the zoom by `factor` around its centre.
        let center = self.scene_rect.center();
        self.scene_rect = Rect::from_center_size(center, self.scene_rect.size() / factor);
        // Keep last frame's transform consistent until the next frame.
        let pivot = (self.to_global * center).to_vec2();
        self.to_global = TSTransform::from_translation(pivot)
            * TSTransform::from_scaling(factor)
            * TSTransform::from_translation(-pivot)
            * self.to_global;
    }

    /// Snap dragged tables, areas and notes to a 20-unit grid (default off).
    pub fn set_snap_to_grid(&mut self, on: bool) {
        self.snap_grid = on.then_some(interact::DEFAULT_GRID);
    }

    pub fn snap_to_grid(&self) -> bool {
        self.snap_grid.is_some()
    }

    /// Areas an arrangement preview would create (AI arrangement), drawn as
    /// dashed ghosts next to the `CanvasInput::preview` table ghosts. The app
    /// sets this together with the preview and clears it on Apply/Discard.
    pub fn set_preview_areas(&mut self, areas: Vec<Area>) {
        self.preview_areas = areas;
    }

    /// Diagram point → screen point, using last frame's view transform.
    pub fn to_screen(&self, p: Pos2) -> Pos2 {
        self.to_global * p
    }

    /// Screen point → diagram point, using last frame's view transform.
    pub fn from_screen(&self, p: Pos2) -> Pos2 {
        self.to_global.inverse() * p
    }

    /// The cached geometry (valid after a frame was drawn).
    pub fn geometry(&self) -> Option<&DiagramGeometry> {
        self.geometry.as_ref().map(|(_, g)| g)
    }

    fn refresh_geometry(&mut self, input: &CanvasInput<'_>) {
        let stale = match &self.geometry {
            Some((g, _)) => *g != input.generation,
            None => true,
        };
        if stale {
            let geom = match input.review {
                Some(r) => DiagramGeometry::build_with_extra_edges(
                    input.schema,
                    input.doc,
                    input.metrics,
                    &self.style,
                    &r.scene().extra_edges,
                ),
                None => DiagramGeometry::build(input.schema, input.doc, input.metrics, &self.style),
            };
            self.review_looks = input.review.map(|r| review::ReviewLooks::new(r, &geom));
            self.edge_columns = geom
                .edges
                .iter()
                .map(|e| {
                    let extra = input.review.map_or(&[][..], |r| &r.scene().extra_edges);
                    composite_columns(input.schema, extra, e)
                })
                .collect();
            self.palette_key = None;
            self.area_colors = input
                .doc
                .areas
                .values()
                .map(|a| a.color.as_deref().and_then(render::parse_color))
                .collect();
            self.note_blocks
                .retain(|id, _| input.doc.notes.contains_key(id));
            self.geometry = Some((input.generation, geom));
            self.geom_build = self.geom_build.wrapping_add(1);
            self.geom_rev = self.geom_rev.wrapping_add(1);
            if self.gesture.as_ref().is_some_and(Gesture::uses_geometry) {
                self.gesture = None;
            }
            let before = self.selection.len();
            self.selection
                .retain(|q| input.schema.tables.contains_key(q));
            if self.selection.len() != before {
                self.selection_changed();
            }
        }
        if input.review.is_none() {
            self.review_looks = None;
        }
        if self.palette_key != Some(input.palette.key())
            && let Some((_, geom)) = &self.geometry
        {
            let palette = &input.palette;
            self.table_colors = geom
                .tables
                .iter()
                .map(|t| {
                    let c = render::table_color(t.color.as_deref(), &t.name.schema);
                    TableColors::new(c, palette)
                })
                .collect();
            self.table_text = vec![TableText::default(); geom.tables.len()];
            self.palette_key = Some(palette.key());
        }
        if self
            .selected_area
            .as_ref()
            .is_some_and(|id| !input.doc.areas.contains_key(id))
        {
            self.selected_area = None;
        }
        if self
            .selected_note
            .as_ref()
            .is_some_and(|id| !input.doc.notes.contains_key(id))
        {
            self.selected_note = None;
        }
        let editor_gone = match &self.editor {
            Some(Editor::AreaLabel { id, .. }) => !input.doc.areas.contains_key(id),
            Some(Editor::NoteText { id, .. }) => !input.doc.notes.contains_key(id),
            None => false,
        };
        if editor_gone || input.read_only {
            self.editor = None;
        }
        let gesture_gone = match &self.gesture {
            Some(Gesture::MoveArea { id, .. } | Gesture::ResizeArea { id, .. }) => {
                !input.doc.areas.contains_key(id)
            }
            Some(Gesture::MoveNote { id, .. } | Gesture::ResizeNote { id, .. }) => {
                !input.doc.notes.contains_key(id)
            }
            _ => false,
        };
        if gesture_gone
            || (input.read_only && !matches!(self.gesture, Some(Gesture::BoxSelect { .. })))
        {
            self.gesture = None;
        }
    }

    /// Content extent for fit-to-view: tables, edges, areas and notes.
    fn content_bounds(&self, doc: &DiagramDoc) -> Option<Rect> {
        let mut r = self
            .geometry
            .as_ref()
            .and_then(|(_, g)| g.bounds())
            .map(to_egui);
        for a in doc.areas.values() {
            let ar = area_rect(a);
            r = Some(r.map_or(ar, |x| x.union(ar)));
        }
        for n in doc.notes.values() {
            let nr = note_rect(n);
            r = Some(r.map_or(nr, |x| x.union(nr)));
        }
        r
    }

    /// Draws the diagram and handles interaction for one frame.
    pub fn ui(&mut self, ui: &mut egui::Ui, input: CanvasInput<'_>) -> CanvasOutput {
        let mut out = CanvasOutput::default();
        let outer = ui.available_rect_before_wrap();
        let palette = input.palette;
        ui.painter()
            .rect_filled(outer, CornerRadius::ZERO, palette.background);

        self.refresh_geometry(&input);

        // Pending view requests.
        if self.pending_fit || !self.scene_rect.is_finite() || self.scene_rect.area() <= 0.0 {
            self.scene_rect = self
                .content_bounds(input.doc)
                .map(|b| b.expand(48.0))
                .unwrap_or_else(|| Rect::from_min_size(Pos2::ZERO, outer.size()));
            self.pending_fit = false;
        }
        if let Some(q) = self.pending_center.take()
            && let Some(t) = self.geometry().and_then(|g| g.table(&q))
        {
            let c = to_egui(t.rect).center();
            self.scene_rect = Rect::from_center_size(c, self.scene_rect.size());
        }

        let shift = ui.input(|i| i.modifiers.shift);
        let boxing = matches!(self.gesture, Some(Gesture::BoxSelect { .. }));
        let pan_buttons = if shift || boxing {
            egui::DragPanButtons::MIDDLE | egui::DragPanButtons::SECONDARY
        } else {
            egui::DragPanButtons::all()
        };
        let scene = egui::Scene::new()
            .zoom_range(MIN_ZOOM..=MAX_ZOOM)
            .scroll_zooms(input.scroll_zooms)
            .drag_pan_buttons(pan_buttons);
        let mut scene_rect = self.scene_rect;
        let mut effects = Vec::new();
        scene.show(ui, &mut scene_rect, |ui| {
            self.scene_contents(ui, &input, &palette, &mut out, &mut effects);
        });
        self.scene_rect = scene_rect;

        for e in effects {
            match e {
                Effect::Fit => self.pending_fit = true,
                Effect::RenameArea(id) => {
                    if !input.read_only
                        && let Some(a) = input.doc.areas.get(&id)
                    {
                        self.editor = Some(Editor::AreaLabel {
                            id: id.clone(),
                            text: a.label.clone(),
                            fresh: true,
                        });
                        self.selected_area = Some(id);
                    }
                }
                Effect::EditNote(id) => {
                    if !input.read_only {
                        // A note created this frame is not in the doc yet:
                        // start from its default text once it exists.
                        let text = input
                            .doc
                            .notes
                            .get(&id)
                            .map(|n| n.text.clone())
                            .or_else(|| queued_note(&out.commands, &id).map(|n| n.text.clone()))
                            .unwrap_or_default();
                        self.editor = Some(Editor::NoteText {
                            id: id.clone(),
                            text,
                        });
                        self.selected_note = Some(id);
                    }
                }
                Effect::SelectArea(id) => {
                    self.selection.clear();
                    self.selection_changed();
                    self.selected_note = None;
                    self.selected_area = Some(id);
                }
            }
        }

        let ctx = ui.ctx().clone();
        if input.minimap
            && let Some((_, geom)) = &self.geometry
            && let Some(c) = minimap::show(
                &ctx,
                outer,
                &minimap::MinimapScene {
                    geom,
                    doc: input.doc,
                    view: self.scene_rect,
                    palette: &palette,
                    table_colors: &self.table_colors,
                    generation: input.generation,
                    geometry_revision: self.geom_rev,
                },
                &mut self.minimap,
            )
        {
            self.scene_rect = Rect::from_center_size(c, self.scene_rect.size());
        }

        self.overlays(&ctx, outer, &input, &mut out);

        if let Some(looks) = &self.review_looks
            && input.review.is_some()
        {
            review::show_legend(&ctx, outer, &looks.legend, &palette);
        }

        if let Some(p) = &self.link_prompt
            && !notes::show_prompt(&ctx, p)
        {
            self.link_prompt = None;
        }

        if input.not_executed {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Middle,
                egui::Id::unique("sh-canvas-watermark"),
            ));
            painter.with_clip_rect(outer).text(
                outer.left_bottom() + Vec2::new(16.0, -16.0),
                egui::Align2::LEFT_BOTTOM,
                "Not executed",
                egui::FontId::new(20.0, egui_metrics::diagram_family()),
                palette.watermark,
            );
        }

        if input.read_only {
            out.commands.clear();
        }
        out
    }

    /// Widgets, gestures and painting inside the scene (diagram coordinates).
    fn scene_contents(
        &mut self,
        ui: &mut egui::Ui,
        input: &CanvasInput<'_>,
        palette: &Palette,
        out: &mut CanvasOutput,
        effects: &mut Vec<Effect>,
    ) {
        let ctx = ui.ctx().clone();
        let to_global = ctx
            .layer_transform_to_global(ui.layer_id())
            .unwrap_or(TSTransform::IDENTITY);
        self.to_global = to_global;
        let zoom = to_global.scaling;
        let viewport = ui.clip_rect();
        let pointer = ctx
            .input(|i| i.pointer.latest_pos())
            .map(|p| to_global.inverse() * p);
        let shift = ctx.input(|i| i.modifiers.shift);
        let read_only = input.read_only;
        let mode = input.mode;
        let doc = input.doc;
        let grid = self.snap_grid;
        let bg = ui.response();
        let painter = ui.painter().clone();

        let Some((_, geom)) = self.geometry.as_mut() else {
            return;
        };
        let cull = render::cull(geom, viewport, zoom);
        let lod = cull.lod;

        // ---- Phase A: register widgets (later = on top) -----------------
        let scope = ui.scope_id().with("sh-canvas");
        let mut area_widgets = Vec::new();
        for (id, a) in &doc.areas {
            let rect = gesture_area_rect(self.gesture.as_ref(), id, a);
            if !rect.intersects(viewport.expand(render::CULL_MARGIN)) {
                continue;
            }
            let label = ui.interact(
                label_rect(rect),
                scope.with(("area", id)),
                Sense::click_and_drag(),
            );
            let handle = ui.interact(
                handle_rect(rect),
                scope.with(("area-handle", id)),
                Sense::drag(),
            );
            area_widgets.push((id.clone(), label, handle));
        }
        let mut table_widgets = Vec::with_capacity(cull.tables.len());
        // Dragged tables stay interactive when they leave the viewport.
        let mut off_screen_dragged = Vec::new();
        if let Some(Gesture::Tables { tables, .. }) = &self.gesture {
            for t in tables {
                if !cull.tables.contains(&t.index) && !off_screen_dragged.contains(&t.index) {
                    off_screen_dragged.push(t.index);
                }
            }
        }
        for &idx in cull.tables.iter().chain(&off_screen_dragged) {
            let t = &geom.tables[idx];
            let resp = ui.interact(
                to_egui(t.rect),
                scope.with(("table", &t.name)),
                Sense::click_and_drag(),
            );
            table_widgets.push((idx, resp));
        }
        // Finding markers: hover-only, so they never take a table's click
        // or drag; the tooltip lists the messages (R9).
        if lod != Lod::Minimal
            && let Some(markers) = input.markers
        {
            for &idx in &cull.tables {
                let t = &geom.tables[idx];
                let Some(f) = markers.get(&t.name) else {
                    continue;
                };
                let rect = render::marker_rect(to_egui(t.rect), f.marker.count);
                let resp = ui.interact(rect, scope.with(("marker", &t.name)), Sense::hover());
                let label = marker_label(&t.name, f.marker.count);
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::accesskit::Role::Label, true, &label)
                });
                resp.on_hover_text_at_pointer(f.hover.as_str());
            }
        }
        // History marks (R8): hover-only like the finding markers, named
        // for screen readers.
        if lod != Lod::Minimal
            && let Some(changes) = input.changes
        {
            for &idx in &cull.tables {
                let t = &geom.tables[idx];
                let card = to_egui(t.rect);
                if let Some(mark) = changes.table(&t.name) {
                    let rect = render::change_badge_rect(card, mark);
                    let resp = ui.interact(rect, scope.with(("change", &t.name)), Sense::hover());
                    let label = table_mark_label(&t.name, mark);
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::accesskit::Role::Label, true, &label)
                    });
                }
                if lod != Lod::Full || !changes.has_columns(&t.name) {
                    continue;
                }
                for row in &t.rows {
                    let Some(mark) = changes.column(&t.name, &row.name) else {
                        continue;
                    };
                    let rect = render::change_glyph_rect(card, to_egui(row.rect));
                    let id = scope.with(("change", &t.name, &row.name));
                    let resp = ui.interact(rect, id, Sense::hover());
                    let label = column_mark_label(&row.name, mark);
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::accesskit::Role::Label, true, &label)
                    });
                    resp.on_hover_text_at_pointer(label);
                }
            }
        }
        // Review marks (migration-review R13, R15, R16): hover-only like the
        // history marks, named for screen readers.
        if lod != Lod::Minimal
            && let Some(looks) = &self.review_looks
        {
            let label = |resp: &egui::Response, text: &str| {
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::accesskit::Role::Label, true, text)
                });
            };
            for &idx in &cull.tables {
                let t = &geom.tables[idx];
                let Some(look) = looks.tables.get(idx) else {
                    continue;
                };
                let card = to_egui(t.rect);
                for (i, b) in look.badges.iter().enumerate() {
                    let id = scope.with(("review", &t.name, i));
                    label(&ui.interact(b.rect(card), id, Sense::hover()), &b.label);
                }
                if let Some((text, text_label)) = &look.removed_columns {
                    let rect = render::header_pill_rect(to_egui(t.header_rect), text);
                    let id = scope.with(("review-removed", &t.name));
                    label(&ui.interact(rect, id, Sense::hover()), text_label);
                }
                if lod != Lod::Full {
                    continue;
                }
                for c in &look.columns {
                    let Some(row) = t.rows.get(c.row) else {
                        continue;
                    };
                    let rect = render::change_glyph_rect(card, to_egui(row.rect));
                    let id = scope.with(("review", &t.name, &row.name));
                    let resp = ui.interact(rect, id, Sense::hover());
                    label(&resp, &c.label);
                    resp.on_hover_text_at_pointer(&c.label);
                }
            }
            for &ei in &cull.edges {
                let Some((_, Some(text))) = looks.edges.get(ei) else {
                    continue;
                };
                if let Some(rect) = render::edge_glyph_rect(&geom.edges[ei]) {
                    let resp = ui.interact(rect, scope.with(("review-edge", ei)), Sense::hover());
                    label(&resp, text);
                    resp.on_hover_text_at_pointer(text);
                }
            }
        }
        // Off-canvas pills (KTD11): on top of the table, so a click follows
        // relations instead of selecting; drags still reach the table.
        let mut pill_widgets = Vec::new();
        if lod != Lod::Minimal
            && let Some(outside) = input.outside
        {
            for &idx in &cull.tables {
                let t = &geom.tables[idx];
                let Some(&count) = outside.get(&t.name).filter(|c| **c > 0) else {
                    continue;
                };
                let rect = render::outside_pill_rect(to_egui(t.header_rect), count);
                let resp = ui.interact(rect, scope.with(("outside", &t.name)), Sense::click());
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::accesskit::Role::Button,
                        !read_only,
                        outside_label(&t.name, count),
                    )
                });
                pill_widgets.push((t.name.clone(), resp));
            }
        }
        let mut note_widgets = Vec::new();
        for (id, n) in &doc.notes {
            let rect = gesture_note_rect(self.gesture.as_ref(), id, n);
            if !rect.intersects(viewport.expand(render::CULL_MARGIN)) {
                continue;
            }
            let body = ui.interact(rect, scope.with(("note", id)), Sense::click_and_drag());
            let handle = ui.interact(
                handle_rect(rect).expand(2.0),
                scope.with(("note-handle", id)),
                Sense::drag(),
            );
            note_widgets.push((id.clone(), rect, body, handle));
        }

        // ---- Phase B: responses ------------------------------------------
        let mut new_selection: Option<BTreeSet<QualifiedName>> = None;
        let mut hovered: Option<usize> = None;

        for (name, resp) in pill_widgets {
            let resp = resp.on_hover_text(if read_only {
                "Relationships to tables not on the canvas"
            } else {
                "Relationships to tables not on the canvas. Click to add them."
            });
            if resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() && !read_only {
                out.actions.push(CanvasAction::FollowRelations(name));
            }
        }

        // Areas.
        for (id, label, handle) in &area_widgets {
            let Some(area) = doc.areas.get(id) else {
                continue;
            };
            if label.clicked() {
                self.selected_area = Some(id.clone());
                self.selected_note = None;
                if !self.selection.is_empty() {
                    new_selection = Some(BTreeSet::new());
                    out.actions.push(CanvasAction::ClearSelection);
                }
            }
            if label.double_clicked() {
                effects.push(Effect::RenameArea(id.clone()));
            }
            {
                let mut sink = Sink {
                    out,
                    effects,
                    read_only,
                    mode,
                };
                label.context_menu(|ui| interact::area_items(ui, &mut sink, id, area));
            }
            if !read_only && label.drag_started() {
                let members = doc
                    .tables
                    .iter()
                    .filter(|(_, l)| l.area.as_deref() == Some(id.as_str()))
                    .filter_map(|(q, _)| DraggedTable::of(geom, q))
                    .collect();
                self.gesture = Some(Gesture::MoveArea {
                    id: id.clone(),
                    origin: area.clone(),
                    members,
                    total: Vec2::ZERO,
                    applied: Vec2::ZERO,
                });
                self.selected_area = Some(id.clone());
            }
            if label.dragged()
                && let Some(Gesture::MoveArea {
                    id: gid,
                    origin,
                    members,
                    total,
                    applied,
                }) = self.gesture.as_mut()
                && gid == id
            {
                *total += label.drag_delta();
                let o = Pos2::new(origin.x as f32, origin.y as f32);
                let offset = interact::snapped_offset(o, *total, grid);
                let step = offset - *applied;
                if step != Vec2::ZERO {
                    for m in members.iter() {
                        geom.translate_table(m.index, step.x, step.y);
                    }
                    *applied = offset;
                    self.geom_rev = self.geom_rev.wrapping_add(1);
                }
            }
            if !read_only && handle.drag_started() {
                self.gesture = Some(Gesture::ResizeArea {
                    id: id.clone(),
                    origin: area.clone(),
                    total: Vec2::ZERO,
                });
                self.selected_area = Some(id.clone());
            }
            if handle.dragged()
                && let Some(Gesture::ResizeArea { id: gid, total, .. }) = self.gesture.as_mut()
                && gid == id
            {
                *total += handle.drag_delta();
            }
            if handle.hovered() || label.hovered() {
                ctx.set_cursor_icon(if handle.hovered() {
                    egui::CursorIcon::ResizeNwSe
                } else {
                    egui::CursorIcon::Grab
                });
            }
        }

        // Tables.
        for (idx, resp) in &table_widgets {
            let idx = *idx;
            let name = &geom.tables[idx].name;
            if resp.hovered() || resp.dragged() {
                hovered = Some(idx);
            }
            if resp.clicked() {
                let base = new_selection.as_ref().unwrap_or(&self.selection);
                let sel = interact::click_selection(base, name, shift);
                if sel.contains(name) {
                    out.actions.push(CanvasAction::SelectTable(name.clone()));
                    if !shift {
                        out.actions.push(CanvasAction::OpenDetail(name.clone()));
                    }
                }
                new_selection = Some(sel);
                self.selected_area = None;
                self.selected_note = None;
            }
            if resp.double_clicked() {
                out.actions.push(CanvasAction::OpenDetail(name.clone()));
            }
            {
                let mut sink = Sink {
                    out,
                    effects,
                    read_only,
                    mode,
                };
                let sel = &self.selection;
                let geom_ref: &DiagramGeometry = geom;
                let avoid = input.avoidable.is_some_and(|a| a.contains(name));
                resp.context_menu(|ui| {
                    interact::table_menu(ui, &mut sink, doc, geom_ref, sel, name, avoid);
                });
            }
            if !read_only && resp.drag_started() {
                let names: BTreeSet<QualifiedName> = if self.selection.contains(name) {
                    self.selection.clone()
                } else {
                    let s: BTreeSet<_> = [name.clone()].into();
                    new_selection = Some(s.clone());
                    self.selected_area = None;
                    self.selected_note = None;
                    s
                };
                let tables: Vec<DraggedTable> = names
                    .iter()
                    .filter_map(|q| DraggedTable::of(geom, q))
                    .collect();
                let lead = tables.iter().position(|t| t.index == idx).unwrap_or(0);
                self.gesture = Some(Gesture::Tables {
                    tables,
                    lead,
                    total: Vec2::ZERO,
                    applied: Vec2::ZERO,
                });
            }
            if resp.dragged()
                && let Some(Gesture::Tables {
                    tables,
                    lead,
                    total,
                    applied,
                }) = self.gesture.as_mut()
            {
                *total += resp.drag_delta();
                let origin = tables.get(*lead).map_or(Pos2::ZERO, |t| t.origin);
                let offset = interact::snapped_offset(origin, *total, grid);
                let step = offset - *applied;
                if step != Vec2::ZERO {
                    for t in tables.iter() {
                        geom.translate_table(t.index, step.x, step.y);
                    }
                    *applied = offset;
                    self.geom_rev = self.geom_rev.wrapping_add(1);
                }
            }
        }

        // Notes.
        let note_colors = palette.note_colors();
        let mut note_layouts = NoteLayouts::new();
        for (id, rect, body, handle) in &note_widgets {
            let Some(note) = doc.notes.get(id) else {
                continue;
            };
            let mut link_under = |p: Option<Pos2>| -> Option<String> {
                let p = p?;
                if lod == Lod::Minimal {
                    return None;
                }
                let inner = note_inner(*rect);
                let blocks = note_layouts.get(
                    &mut self.note_blocks,
                    &ctx,
                    id,
                    &note.text,
                    inner.width(),
                    &note_colors,
                );
                notes::link_at(blocks, p - inner.min).map(str::to_string)
            };
            if body.hovered()
                && let Some(url) = link_under(pointer)
            {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                body.clone().on_hover_text_at_pointer(url);
            }
            if body.clicked() {
                if let Some(url) = link_under(pointer) {
                    self.link_prompt = Some(notes::LinkPrompt::new(&url));
                } else {
                    self.selected_note = Some(id.clone());
                    self.selected_area = None;
                    if !self.selection.is_empty() {
                        new_selection = Some(BTreeSet::new());
                        out.actions.push(CanvasAction::ClearSelection);
                    }
                }
            }
            if body.double_clicked() {
                if matches!(&self.editor, Some(Editor::NoteText { id: eid, .. }) if eid == id) {
                    commit_editor(&mut self.editor, doc, out);
                } else {
                    effects.push(Effect::EditNote(id.clone()));
                }
            }
            {
                let mut sink = Sink {
                    out,
                    effects,
                    read_only,
                    mode,
                };
                body.context_menu(|ui| interact::note_menu(ui, &mut sink, id, note));
            }
            if !read_only && body.drag_started() {
                self.gesture = Some(Gesture::MoveNote {
                    id: id.clone(),
                    origin: note.clone(),
                    total: Vec2::ZERO,
                });
                self.selected_note = Some(id.clone());
            }
            if !read_only && handle.drag_started() {
                self.gesture = Some(Gesture::ResizeNote {
                    id: id.clone(),
                    origin: note.clone(),
                    total: Vec2::ZERO,
                });
                self.selected_note = Some(id.clone());
            }
            for r in [body, handle] {
                if r.dragged()
                    && let Some(
                        Gesture::MoveNote { id: gid, total, .. }
                        | Gesture::ResizeNote { id: gid, total, .. },
                    ) = self.gesture.as_mut()
                    && gid == id
                {
                    *total += r.drag_delta();
                }
            }
            if handle.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeNwSe);
            }
        }

        // A drag ends when no button is down any more (also covers widgets
        // that scrolled out of the culled set mid-drag).
        if !ctx.input(|i| i.pointer.any_down())
            && self
                .gesture
                .as_ref()
                .is_some_and(|g| !matches!(g, Gesture::BoxSelect { .. }))
            && let Some(g) = self.gesture.take()
            && let Some(c) = finish_gesture(g, doc, geom, grid, mode)
        {
            out.commands.push(c);
        }

        // Background: click clears, Shift-drag box-selects, right-click menu.
        if bg.clicked() && new_selection.is_none() {
            if !self.selection.is_empty() {
                out.actions.push(CanvasAction::ClearSelection);
            }
            new_selection = Some(BTreeSet::new());
            self.selected_area = None;
            self.selected_note = None;
        }
        if bg.secondary_clicked()
            && let Some(p) = pointer
        {
            self.context_pos = p;
        }
        {
            let at = self.context_pos;
            let sel = new_selection.as_ref().unwrap_or(&self.selection);
            let mut sink = Sink {
                out,
                effects,
                read_only,
                mode,
            };
            let geom_ref: &DiagramGeometry = geom;
            bg.context_menu(|ui| interact::background_menu(ui, &mut sink, doc, geom_ref, sel, at));
        }
        if bg.drag_started_by(egui::PointerButton::Primary)
            && shift
            && let Some(p) = pointer
        {
            self.gesture = Some(Gesture::BoxSelect {
                start: p,
                current: p,
            });
        }
        if let Some(Gesture::BoxSelect { current, .. }) = self.gesture.as_mut()
            && let Some(p) = pointer
        {
            *current = p;
        }
        if matches!(self.gesture, Some(Gesture::BoxSelect { .. }))
            && !ctx.input(|i| i.pointer.primary_down())
            && let Some(Gesture::BoxSelect { start, current }) = self.gesture.take()
        {
            let r = Rect::from_two_pos(start, current);
            if r.area() > 0.0 {
                let mut sel = new_selection
                    .take()
                    .unwrap_or_else(|| self.selection.clone());
                sel.extend(interact::box_select(geom, r));
                new_selection = Some(sel);
                self.selected_area = None;
                self.selected_note = None;
            }
        }

        // Keyboard: Delete removes the selected area/note, Escape cancels.
        if !ctx.egui_wants_keyboard_input() && self.editor.is_none() {
            let (del, esc) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
                    i.key_pressed(egui::Key::Escape),
                )
            });
            if del && !read_only {
                if let Some(id) = self.selected_area.take() {
                    out.commands.push(DocCommand::DeleteArea { id });
                } else if let Some(id) = self.selected_note.take() {
                    out.commands.push(DocCommand::DeleteNote { id });
                }
            }
            if esc && self.link_prompt.is_none() {
                if !self.selection.is_empty() {
                    out.actions.push(CanvasAction::ClearSelection);
                }
                new_selection = Some(BTreeSet::new());
                self.selected_area = None;
                self.selected_note = None;
            }
        }

        if let Some(sel) = new_selection {
            self.selection = sel;
            self.selection_version = self.selection_version.wrapping_add(1);
        }

        // ---- Phase C: paint ----------------------------------------------
        // Areas.
        let area_colors_current = self.area_colors.len() == doc.areas.len();
        for (i, (id, a)) in doc.areas.iter().enumerate() {
            let rect = gesture_area_rect(self.gesture.as_ref(), id, a);
            if !rect.intersects(viewport) {
                continue;
            }
            let selected = self.selected_area.as_deref() == Some(id.as_str());
            let color = if area_colors_current {
                self.area_colors[i]
            } else {
                a.color.as_deref().and_then(render::parse_color)
            };
            render::paint_area(
                &painter, rect, &a.label, color, palette, selected, lod, zoom,
            );
        }
        for a in &self.preview_areas {
            let rect = area_rect(a);
            if rect.intersects(viewport) {
                render::dashed_rect(
                    &painter,
                    rect,
                    Stroke::new(render::stroke_width(1.5, zoom, 1.0), palette.ghost_stroke),
                    8.0_f32.max(4.0 / zoom),
                );
                if lod != Lod::Minimal {
                    painter.text(
                        rect.left_top() + Vec2::new(10.0, 14.0),
                        egui::Align2::LEFT_CENTER,
                        &a.label,
                        egui::FontId::new(render::AREA_LABEL_SIZE, egui_metrics::diagram_family()),
                        palette.ghost_stroke,
                    );
                }
            }
        }

        // Edge emphasis: hovered table (related colour), and the selection
        // when small (accent).
        let mut emph: HashSet<usize> = HashSet::new();
        let mut related: HashSet<usize> = HashSet::new();
        if let Some(h) = hovered {
            related.insert(h);
            for &ei in geom.edges_of(h) {
                emph.insert(ei);
                let e = &geom.edges[ei];
                related.insert(e.source_table);
                related.insert(e.target_table);
            }
        }
        let marks_key = (self.selection_version, self.geom_build);
        if self
            .selection_marks
            .as_ref()
            .is_none_or(|m| m.key != marks_key)
        {
            let tables: HashSet<usize> = self
                .selection
                .iter()
                .filter_map(|q| geom.table_index(q))
                .collect();
            let mut edges = HashSet::new();
            if tables.len() <= MAX_EMPHASIS_SELECTION {
                for &i in &tables {
                    edges.extend(geom.edges_of(i).iter().copied());
                }
            }
            self.selection_marks = Some(SelectionMarks {
                key: marks_key,
                tables,
                edges,
            });
        }
        let no_marks = HashSet::new();
        let (selected_idx, selection_emph) = self
            .selection_marks
            .as_ref()
            .map_or((&no_marks, &no_marks), |m| (&m.tables, &m.edges));

        let marker = geom.style().marker_size;
        let review_edges = self.review_looks.as_ref().map(|l| &l.edges);
        for &ei in &cull.edges {
            let e = &geom.edges[ei];
            let state = review_edges
                .and_then(|edges| edges.get(ei))
                .map(|(state, _)| *state);
            let dim = (dimmed(input.highlight, &e.source) && dimmed(input.highlight, &e.target))
                || state == Some(EdgeState::Unchanged);
            let emphasis = if selection_emph.contains(&ei) {
                EdgeEmphasis::Selected
            } else if emph.contains(&ei) {
                EdgeEmphasis::Hovered
            } else {
                EdgeEmphasis::None
            };
            let mut look = render::edge_look(e, palette, emphasis, dim, zoom);
            if let Some(state) = state.filter(|s| *s != EdgeState::Unchanged) {
                if emphasis == EdgeEmphasis::None {
                    look.stroke.color = review::marker_color(palette, state.marker());
                }
                look.dashed |= state == EdgeState::Removed;
            }
            let brackets = match self.edge_columns.get(ei).and_then(Option::as_deref) {
                Some((src, tgt)) if lod == Lod::Full => [
                    render::bracket_rect(&geom.tables[e.source_table], &e.source_anchor, src),
                    render::bracket_rect(&geom.tables[e.target_table], &e.target_anchor, tgt),
                ],
                _ => [None, None],
            };
            painter.extend(render::edge_shapes(
                e, look, palette, lod, zoom, marker, brackets,
            ));
            if lod != Lod::Minimal
                && let Some(state) = state.filter(|s| *s != EdgeState::Unchanged)
                && let Some(r) = render::edge_glyph_rect(e)
            {
                let marker = state.marker();
                let fill = review::marker_color(palette, marker);
                render::paint_glyph(&painter, r, marker.glyph(), fill, palette, dim);
            }
        }

        // Tables; dragged ones last (on top). Texts are measured once per
        // table and geometry, not every frame.
        if lod != Lod::Minimal {
            for &idx in &cull.tables {
                if let Some(text) = self.table_text.get_mut(idx) {
                    text.ensure(&geom.tables[idx], lod, input.metrics);
                }
            }
        }
        let dragged: HashSet<usize> = match &self.gesture {
            Some(Gesture::Tables { tables, .. }) => tables.iter().map(|t| t.index).collect(),
            _ => HashSet::new(),
        };
        let (table_text, table_colors) = (&self.table_text, &self.table_colors);
        let review_tables = self.review_looks.as_ref().map(|l| &l.tables);
        let draw = |idx: usize| {
            let t = &geom.tables[idx];
            let review_look = review_tables.and_then(|r| r.get(idx));
            let look = TableLook {
                dim: dimmed(input.highlight, &t.name) || review_look.is_some_and(|r| r.dim),
                selected: selected_idx.contains(&idx),
                related: related.contains(&idx),
                marker: if lod == Lod::Minimal {
                    None
                } else {
                    input.markers.and_then(|m| m.get(&t.name)).map(|f| f.marker)
                },
                marked: input.marked.is_some_and(|m| m.contains(&t.name)),
                outside: input.outside.and_then(|o| o.get(&t.name)).copied(),
                ghost: review_look.is_some_and(|r| r.ghost),
            };
            let colors = table_colors.get(idx).copied().unwrap_or_else(|| {
                let c = render::table_color(t.color.as_deref(), &t.name.schema);
                TableColors::new(c, palette)
            });
            let measured;
            let text = match table_text.get(idx) {
                Some(text) => text,
                None => {
                    measured = TableText::new(t, lod, input.metrics);
                    &measured
                }
            };
            render::paint_table(&painter, t, palette, look, lod, zoom, colors, text);
            if let Some(changes) = input.changes.filter(|_| lod != Lod::Minimal) {
                let card = to_egui(t.rect);
                if let Some(mark) = changes.table(&t.name) {
                    render::paint_change_badge(&painter, card, mark, palette, look.dim);
                }
                if lod == Lod::Full && changes.has_columns(&t.name) {
                    for row in &t.rows {
                        if let Some(mark) = changes.column(&t.name, &row.name) {
                            let row = to_egui(row.rect);
                            render::paint_column_change(
                                &painter, card, row, mark, palette, look.dim,
                            );
                        }
                    }
                }
            }
            if let Some(r) = review_look.filter(|_| lod != Lod::Minimal) {
                paint_review_marks(&painter, t, r, palette, look.dim, lod);
            }
        };
        for &idx in &cull.tables {
            if !dragged.contains(&idx) {
                draw(idx);
            }
        }
        for &idx in &cull.tables {
            if dragged.contains(&idx) {
                draw(idx);
            }
        }

        // Notes (and dashed connectors to attached tables).
        for (id, n) in &doc.notes {
            let rect = gesture_note_rect(self.gesture.as_ref(), id, n);
            if !rect.intersects(viewport.expand(render::CULL_MARGIN)) {
                continue;
            }
            let selected = self.selected_note.as_deref() == Some(id.as_str());
            if lod == Lod::Full {
                for q in &n.tables {
                    if let Some(t) = geom.table(q) {
                        painter.extend(egui::Shape::dashed_line(
                            &[rect.center(), to_egui(t.rect).center()],
                            Stroke::new(1.0, palette.note_border),
                            4.0,
                            4.0,
                        ));
                    }
                }
            }
            let blocks = if lod == Lod::Minimal {
                &[][..]
            } else {
                note_layouts.get(
                    &mut self.note_blocks,
                    &ctx,
                    id,
                    &n.text,
                    note_inner(rect).width(),
                    &note_colors,
                )
            };
            paint_note(&painter, rect, n, palette, selected, lod, zoom, blocks);
        }

        // Arrangement ghosts.
        if let Some(preview) = input.preview {
            for (q, (x, y)) in preview {
                let Some(t) = geom.table(q) else { continue };
                let r =
                    Rect::from_min_size(Pos2::new(*x as f32, *y as f32), to_egui(t.rect).size());
                if r.intersects(viewport) {
                    render::paint_ghost(&painter, r, &t.title, palette, lod, zoom, input.metrics);
                }
            }
        }

        // Box selection.
        if let Some(Gesture::BoxSelect { start, current }) = &self.gesture {
            let r = Rect::from_two_pos(*start, *current);
            painter.rect_filled(r, 0.0, palette.box_fill);
            painter.rect_stroke(
                r,
                0.0,
                Stroke::new(render::stroke_width(1.0, zoom, 1.0), palette.box_stroke),
                egui::StrokeKind::Inside,
            );
        }
    }

    /// Screen-space overlays: area rename field, selected-area toolbar,
    /// note editor.
    fn overlays(
        &mut self,
        ctx: &egui::Context,
        outer: Rect,
        input: &CanvasInput<'_>,
        out: &mut CanvasOutput,
    ) {
        let doc = input.doc;
        let to_screen =
            |r: Rect| Rect::from_min_max(self.to_global * r.min, self.to_global * r.max);

        // Selected area toolbar: color swatches + delete.
        if !input.read_only
            && self.editor.is_none()
            && let Some(id) = self.selected_area.clone()
            && let Some(a) = doc.areas.get(&id)
        {
            let r = to_screen(area_rect(a));
            let bar = to_screen(label_rect(area_rect(a)));
            // Above the area when there is room, else just under its label
            // bar (never over the bar: it is the drag/rename handle).
            let y = if r.top() - 36.0 >= outer.top() {
                r.top() - 36.0
            } else {
                bar.bottom() + 4.0
            };
            egui::Area::new(egui::Id::unique("sh-area-toolbar"))
                .fixed_pos(Pos2::new(r.left().max(outer.left()), y))
                .order(egui::Order::Middle)
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (name, hex) in areas::SWATCHES {
                                let c = render::parse_color(hex).unwrap_or_default();
                                let (rect, resp) =
                                    ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                                ui.painter().rect_filled(rect, 3.0, c);
                                if a.color.as_deref() == Some(hex) {
                                    ui.painter().rect_stroke(
                                        rect.expand(1.5),
                                        3.0,
                                        Stroke::new(1.5, ui.visuals().strong_text_color()),
                                        egui::StrokeKind::Outside,
                                    );
                                }
                                if resp.on_hover_text(name).clicked() {
                                    out.commands.push(DocCommand::UpdateArea {
                                        id: id.clone(),
                                        area: Area {
                                            color: Some(hex.to_string()),
                                            ..a.clone()
                                        },
                                    });
                                }
                            }
                            if ui.small_button("Rename").clicked() {
                                self.editor = Some(Editor::AreaLabel {
                                    id: id.clone(),
                                    text: a.label.clone(),
                                    fresh: true,
                                });
                            }
                            if ui.small_button("Arrange").clicked() {
                                out.actions.push(CanvasAction::ArrangeArea(id.clone()));
                            }
                            if ui.small_button("Delete").clicked() {
                                out.commands.push(DocCommand::DeleteArea { id: id.clone() });
                                self.selected_area = None;
                            }
                        });
                    });
                });
        }

        match &mut self.editor {
            Some(Editor::AreaLabel { id, text, fresh }) => {
                let Some(a) = doc.areas.get(id.as_str()) else {
                    self.editor = None;
                    return;
                };
                let r = to_screen(label_rect(area_rect(a)));
                let mut commit = false;
                let mut cancel = false;
                egui::Area::new(egui::Id::unique("sh-area-rename"))
                    .fixed_pos(r.left_top())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            let resp = ui.add(
                                egui::TextEdit::singleline(text)
                                    .desired_width(r.width().clamp(140.0, 360.0))
                                    .char_limit(200),
                            );
                            if *fresh {
                                resp.request_focus();
                                *fresh = false;
                            }
                            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                                cancel = true;
                            } else if resp.lost_focus() {
                                commit = true;
                            }
                        });
                    });
                if cancel {
                    self.editor = None;
                } else if commit {
                    commit_editor(&mut self.editor, doc, out);
                }
            }
            Some(Editor::NoteText { id, text }) => {
                let Some(n) = doc
                    .notes
                    .get(id.as_str())
                    .cloned()
                    .or_else(|| queued_note(&out.commands, id).cloned())
                else {
                    self.editor = None;
                    return;
                };
                let r = to_screen(note_rect(&n));
                let mut done = false;
                let mut cancel = false;
                egui::Area::new(egui::Id::unique("sh-note-editor"))
                    .fixed_pos(r.left_top())
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_width(r.width().clamp(280.0, 520.0));
                            ui.label(
                                egui::RichText::new("Markdown note")
                                    .color(ui.visuals().weak_text_color()),
                            );
                            ui.add(
                                egui::TextEdit::multiline(text)
                                    .code_editor()
                                    .desired_rows(8)
                                    .desired_width(f32::INFINITY)
                                    .char_limit(sh_model::limits::MAX_TEXT_BYTES),
                            );
                            ui.horizontal(|ui| {
                                if ui.button("Done").clicked() {
                                    done = true;
                                }
                                if ui.button("Cancel").clicked() {
                                    cancel = true;
                                }
                            });
                        });
                    });
                if cancel {
                    self.editor = None;
                } else if done {
                    commit_editor(&mut self.editor, doc, out);
                }
            }
            None => {}
        }
    }
}

/// The command a finished (released) gesture produces.
fn finish_gesture(
    g: Gesture,
    doc: &DiagramDoc,
    geom: &DiagramGeometry,
    grid: Option<f32>,
    mode: CanvasMode,
) -> Option<DocCommand> {
    match g {
        // Only the whole diagram has areas to join (KTD11).
        Gesture::Tables {
            tables, applied, ..
        } if mode == CanvasMode::Whole => interact::drop_command(doc, geom, &tables, applied),
        Gesture::Tables {
            tables, applied, ..
        } => interact::move_command(&tables, applied),
        Gesture::MoveArea {
            id,
            origin,
            members,
            applied,
            ..
        } => interact::area_move_command(&id, &origin, &members, applied),
        Gesture::ResizeArea { id, origin, total } => {
            let r = resize_snapped(area_rect(&origin), total, MIN_AREA_SIZE, grid);
            interact::area_resize_command(doc, geom, &id, &origin, r)
        }
        Gesture::MoveNote { id, origin, total } => {
            let r0 = note_rect(&origin);
            let off = interact::snapped_offset(r0.min, total, grid);
            interact::note_command(&id, &origin, r0.translate(off))
        }
        Gesture::ResizeNote { id, origin, total } => {
            let r = resize_snapped(note_rect(&origin), total, MIN_NOTE_SIZE, grid);
            interact::note_command(&id, &origin, r)
        }
        Gesture::BoxSelect { .. } => None,
    }
}

/// Emits the command for the open editor (if its text changed) and closes it.
/// The note of a `CreateNote` queued this frame (it is not in the doc yet).
fn queued_note<'a>(commands: &'a [DocCommand], id: &str) -> Option<&'a Note> {
    commands.iter().find_map(|c| match c {
        DocCommand::CreateNote { id: cid, note } if cid == id => Some(note),
        _ => None,
    })
}

fn commit_editor(editor: &mut Option<Editor>, doc: &DiagramDoc, out: &mut CanvasOutput) {
    match editor.take() {
        Some(Editor::AreaLabel { id, text, .. }) => {
            if let Some(a) = doc.areas.get(&id)
                && a.label != text.trim()
            {
                out.commands.push(DocCommand::UpdateArea {
                    id,
                    area: Area {
                        label: text.trim().to_string(),
                        ..a.clone()
                    },
                });
            }
        }
        Some(Editor::NoteText { id, text }) => {
            if let Some(n) = doc.notes.get(&id)
                && n.text != text
            {
                out.commands.push(DocCommand::UpdateNote {
                    id,
                    note: Note { text, ..n.clone() },
                });
            } else if !doc.notes.contains_key(&id) {
                // Created this frame: patch the pending CreateNote.
                for c in &mut out.commands {
                    if let DocCommand::CreateNote { id: cid, note } = c
                        && *cid == id
                    {
                        note.text = text.clone();
                    }
                }
            }
        }
        None => {}
    }
}

/// `(source, target)` columns of a composite foreign key.
type CompositeColumns = (Vec<String>, Vec<String>);

/// The `(source, target)` columns of `e`'s foreign key when it has more
/// than one column; the target columns default to the referenced table's
/// primary key, as in `sh_geometry`'s routing. An extra edge's key is
/// its entry in `extra`.
fn composite_columns(
    schema: &SchemaModel,
    extra: &[sh_geometry::ExtraEdge],
    e: &sh_geometry::EdgeGeometry,
) -> Option<Box<CompositeColumns>> {
    let fk = match e.kind {
        sh_geometry::EdgeKind::Schema => {
            schema.tables.get(&e.source)?.foreign_keys.get(e.fk_index)?
        }
        sh_geometry::EdgeKind::Extra => &extra.get(e.fk_index)?.fk,
    };
    if fk.columns.len() < 2 {
        return None;
    }
    let target = if fk.referenced_columns.is_empty() {
        schema
            .tables
            .get(&e.target)?
            .primary_key
            .as_ref()?
            .columns
            .clone()
    } else {
        fk.referenced_columns.clone()
    };
    Some(Box::new((fk.columns.clone(), target)))
}

/// A review's badges, removed-columns pill and column glyphs on table `t`
/// (over [`render::paint_table`]).
fn paint_review_marks(
    painter: &egui::Painter,
    t: &sh_geometry::TableGeometry,
    look: &ReviewLook,
    palette: &Palette,
    dim: bool,
    lod: Lod,
) {
    let card = to_egui(t.rect);
    for b in &look.badges {
        let fill = review::marker_color(palette, b.marker);
        render::paint_badge(painter, b.rect(card), &b.text, fill, palette, dim);
    }
    if let Some((text, _)) = &look.removed_columns {
        let header = to_egui(t.header_rect);
        render::paint_header_pill(painter, header, text, palette.review_removed, palette, dim);
    }
    if lod != Lod::Full {
        return;
    }
    for c in &look.columns {
        if let Some(row) = t.rows.get(c.row) {
            let r = render::change_glyph_rect(card, to_egui(row.rect));
            let fill = review::marker_color(palette, c.marker);
            render::paint_glyph(painter, r, c.mark.glyph(), fill, palette, dim);
        }
    }
}

fn dimmed(highlight: Option<&BTreeSet<QualifiedName>>, q: &QualifiedName) -> bool {
    highlight.is_some_and(|h| !h.contains(q))
}

/// An area's rect, following an in-progress move/resize gesture.
fn gesture_area_rect(g: Option<&Gesture>, id: &str, a: &Area) -> Rect {
    let r = area_rect(a);
    match g {
        Some(Gesture::MoveArea {
            id: gid, applied, ..
        }) if gid == id => r.translate(*applied),
        Some(Gesture::ResizeArea { id: gid, total, .. }) if gid == id => {
            resized(r, *total, MIN_AREA_SIZE)
        }
        _ => r,
    }
}

/// A note's rect, following an in-progress move/resize gesture.
fn gesture_note_rect(g: Option<&Gesture>, id: &str, n: &Note) -> Rect {
    let r = note_rect(n);
    match g {
        Some(Gesture::MoveNote { id: gid, total, .. }) if gid == id => r.translate(*total),
        Some(Gesture::ResizeNote { id: gid, total, .. }) if gid == id => {
            resized(r, *total, MIN_NOTE_SIZE)
        }
        _ => r,
    }
}

fn resize_snapped(r: Rect, total: Vec2, min: Vec2, grid: Option<f32>) -> Rect {
    let r = resized(r, total, min);
    let max = Pos2::new(interact::snap(r.max.x, grid), interact::snap(r.max.y, grid));
    let size = (max - r.min).max(min);
    Rect::from_min_size(r.min, size)
}

/// A note's text column.
fn note_inner(rect: Rect) -> Rect {
    rect.shrink2(Vec2::new(10.0, 8.0))
}

/// Note text laid out for the current frame, shared by link hit-testing
/// and painting. Parsed markdown is cached across frames (per note id and
/// text, in the canvas); galleys are not, because they point into egui's
/// font atlas, which egui may rebuild between frames (egui's own galley
/// cache already makes an unchanged layout cheap).
struct NoteLayouts {
    /// Note id → (text column width, layout).
    laid: HashMap<String, (f32, Vec<notes::LaidBlock>)>,
}

impl NoteLayouts {
    fn new() -> Self {
        NoteLayouts {
            laid: HashMap::new(),
        }
    }

    fn get(
        &mut self,
        parsed: &mut HashMap<String, (String, Vec<notes::Block>)>,
        ctx: &egui::Context,
        id: &str,
        text: &str,
        width: f32,
        colors: &notes::NoteColors,
    ) -> &[notes::LaidBlock] {
        if parsed.get(id).is_none_or(|(t, _)| t != text) {
            parsed.insert(id.to_string(), (text.to_string(), notes::parse(text)));
            self.laid.remove(id);
        }
        if self.laid.get(id).is_none_or(|(w, _)| *w != width) {
            let blocks = notes::layout(ctx, &parsed[id].1, width, colors);
            self.laid.insert(id.to_string(), (width, blocks));
        }
        &self.laid[id].1
    }
}

/// Draws a note; `blocks` is its text laid out for `note_inner(rect)`
/// (unused at [`Lod::Minimal`]).
#[allow(clippy::too_many_arguments)]
fn paint_note(
    painter: &egui::Painter,
    rect: Rect,
    n: &Note,
    palette: &Palette,
    selected: bool,
    lod: Lod,
    zoom: f32,
    blocks: &[notes::LaidBlock],
) {
    let fill = n
        .color
        .as_deref()
        .and_then(render::parse_color)
        .map(|c| c.gamma_multiply(if palette.dark { 0.45 } else { 0.35 }))
        .unwrap_or(palette.note_fill);
    painter.rect_filled(rect, CornerRadius::same(4), fill);
    let stroke = if selected {
        Stroke::new(render::stroke_width(2.0, zoom, 1.5), palette.selected)
    } else {
        Stroke::new(render::stroke_width(1.0, zoom, 0.75), palette.note_border)
    };
    painter.rect_stroke(
        rect,
        CornerRadius::same(4),
        stroke,
        egui::StrokeKind::Inside,
    );
    if lod == Lod::Minimal {
        return;
    }
    let inner = note_inner(rect);
    let colors = palette.note_colors();
    let clip = inner.intersect(painter.clip_rect());
    if clip.is_positive() {
        notes::paint(&painter.with_clip_rect(clip), inner.min, blocks, &colors);
    }
    if notes::content_height(blocks) > inner.height() {
        painter.text(
            rect.right_bottom() - Vec2::new(RESIZE_HANDLE + 4.0, 4.0),
            egui::Align2::RIGHT_BOTTOM,
            "…",
            egui::FontId::new(13.0, egui_metrics::diagram_family()),
            palette.note_text,
        );
    }
    if selected {
        render::paint_resize_handle(painter, rect, palette.selected, zoom);
    }
}
