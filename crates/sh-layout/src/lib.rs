//! Deterministic auto-layout for SchemaHouse diagrams (U14, KTD11).
//!
//! - [`LayoutEngine`] / [`LayeredLayout`]: full or scoped (schema, area) layout. Foreign
//!   keys form a petgraph graph; each connected component goes through rust-sugiyama's
//!   layered pass (layers run left to right, referenced tables first), then an in-house
//!   pass re-spaces every table by its real `sh-geometry` size so nothing overlaps.
//!   Components are packed into rows, largest first; isolated tables go in a grid below.
//! - [`LayoutPlacer`]: sh-model's [`Placer`](sh_model::Placer) for reconcile. It puts each
//!   new table in the nearest free slot around its foreign-key neighbors and never moves
//!   existing tables.
//! - [`chain_layout`]: a foreign-key path's tables left to right in path order (the
//!   app's path finder).
//! - [`place_ghosts`]: where tables that exist only in a review's base schema are drawn
//!   over the head diagram (migration review).
//! - [`apply_groupings`]: turns AI-proposed groups (names + membership, never coordinates)
//!   into positions plus one proposed area per group.
//!
//! Everything here is pure: it returns proposed positions and never mutates the document.
//! The app previews the result and applies it as one undoable step. Identical input gives
//! identical coordinates (everything is keyed and ordered by table name).
//!
//! Layout is synchronous and CPU-bound; the app runs it off the UI thread.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use sh_geometry::{GeometryStyle, TextMetrics, table_size};
use sh_model::limits::clamp_coord;
use sh_model::{DiagramDoc, QualifiedName, SchemaModel, TableLayout};

pub mod chain;
pub mod ghost;
pub mod grouping;
pub mod layered;
pub mod pack;
pub mod place;

pub use chain::chain_layout;
pub use ghost::{GhostInput, place_ghosts};
pub use grouping::{
    AiGroup, AiGroupings, GroupArea, GroupingError, GroupingResult, apply_groupings,
};
pub use place::LayoutPlacer;

/// Which tables an auto-layout run arranges.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LayoutScope {
    /// Every visible table.
    All,
    /// Visible tables of one schema (exact schema spelling; `""` for schema-less dialects).
    Schema(String),
    /// Visible tables whose layout entry names this area id (`TableLayout::area`).
    Area(String),
}

/// Proposed top-left positions, one per arranged table. Tables outside the scope are absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayoutResult {
    pub positions: BTreeMap<QualifiedName, (i32, i32)>,
}

impl LayoutResult {
    pub fn is_empty(&self) -> bool {
        self.positions.is_empty()
    }

    /// Writes the positions into `doc`, creating default entries for tables that had none.
    /// Only `x`/`y` change; every other field is kept.
    pub fn apply_to(&self, doc: &mut DiagramDoc) {
        apply_positions(&self.positions, doc);
    }
}

pub(crate) fn apply_positions(
    positions: &BTreeMap<QualifiedName, (i32, i32)>,
    doc: &mut DiagramDoc,
) {
    for (name, &(x, y)) in positions {
        let entry = doc.tables.entry(name.clone()).or_default();
        entry.x = x;
        entry.y = y;
    }
}

/// Why a scoped layout could not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutError {
    /// No such schema in the model.
    UnknownSchema(String),
    /// No such area id in the document.
    UnknownArea(String),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LayoutError::UnknownSchema(s) => write!(f, "unknown schema \"{}\"", truncate(s)),
            LayoutError::UnknownArea(s) => write!(f, "unknown area \"{}\"", truncate(s)),
        }
    }
}

impl std::error::Error for LayoutError {}

/// Shortens user/AI-provided text for error messages (like sh-model: 60 chars).
pub(crate) fn truncate(s: &str) -> String {
    sh_model::truncate_chars(s, 60)
}

/// Spacing knobs, all in diagram units. `Default` is what the app uses.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutConfig {
    /// Horizontal gap between layers of a component (room for relationship lines).
    pub layer_gap: i32,
    /// Vertical gap between tables in the same layer.
    pub node_gap: i32,
    /// Gap between packed components / group areas, and above the isolated-table grid.
    pub component_gap: i32,
    /// Gap between cells of the isolated-table grid.
    pub grid_gap: i32,
    /// Gap used when an area is too small for the regular layout and members are packed tightly.
    pub tight_gap: i32,
    /// Target width / height of packed output.
    pub aspect_ratio: f64,
    /// Inner padding between an area's border and its tables.
    pub area_padding: i32,
    /// Extra space at the top of an area for its label.
    pub area_label_height: i32,
    /// Minimum free space kept around a table placed by [`LayoutPlacer`].
    pub placement_margin: i32,
    /// Components with more tables than this skip rust-sugiyama's "transpose" crossing
    /// refinement, which is slow on very large components.
    pub transpose_limit: usize,
    /// Minimum column height before a layer that is too tall (e.g. the children of a hub
    /// table) is wrapped into several sub-columns.
    pub column_wrap_height: i32,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        LayoutConfig {
            layer_gap: 120,
            node_gap: 40,
            component_gap: 120,
            grid_gap: 40,
            tight_gap: 16,
            aspect_ratio: 1.6,
            area_padding: 24,
            area_label_height: 32,
            placement_margin: 40,
            transpose_limit: 150,
            column_wrap_height: 1200,
        }
    }
}

/// An auto-layout algorithm. Implementations must be deterministic and pure.
pub trait LayoutEngine {
    /// Proposes positions for the visible tables in `scope`. Hidden tables (or tables of a
    /// hidden schema) are never included. `doc` is only read: current positions anchor the
    /// result (so it doesn't jump), collapsed flags size tables, area entries define
    /// [`LayoutScope::Area`] membership.
    fn layout(
        &self,
        schema: &SchemaModel,
        doc: &DiagramDoc,
        scope: &LayoutScope,
        metrics: &dyn TextMetrics,
        style: &GeometryStyle,
    ) -> Result<LayoutResult, LayoutError>;
}

/// The default engine: layered (Sugiyama) per component + real-size correction + packing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LayeredLayout {
    pub config: LayoutConfig,
}

impl LayeredLayout {
    pub fn new(config: LayoutConfig) -> Self {
        LayeredLayout { config }
    }
}

/// [`LayeredLayout::default()`]`.layout(...)`.
pub fn layout(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    scope: &LayoutScope,
    metrics: &dyn TextMetrics,
    style: &GeometryStyle,
) -> Result<LayoutResult, LayoutError> {
    LayeredLayout::default().layout(schema, doc, scope, metrics, style)
}

impl LayoutEngine for LayeredLayout {
    fn layout(
        &self,
        schema: &SchemaModel,
        doc: &DiagramDoc,
        scope: &LayoutScope,
        metrics: &dyn TextMetrics,
        style: &GeometryStyle,
    ) -> Result<LayoutResult, LayoutError> {
        let cfg = &self.config;
        match scope {
            LayoutScope::All => {
                let g = Graph::build(schema, doc, metrics, style, |_| true);
                Ok(place_block_at_current(&g, doc, cfg))
            }
            LayoutScope::Schema(s) => {
                let known =
                    schema.schemas.contains(s) || schema.tables.keys().any(|n| n.schema == *s);
                if !known {
                    return Err(LayoutError::UnknownSchema(s.clone()));
                }
                let g = Graph::build(schema, doc, metrics, style, |n| n.schema == *s);
                Ok(place_block_at_current(&g, doc, cfg))
            }
            LayoutScope::Area(id) => {
                let area = doc
                    .areas
                    .get(id)
                    .ok_or_else(|| LayoutError::UnknownArea(id.clone()))?;
                let g = Graph::build(schema, doc, metrics, style, |n| {
                    doc.table(n).and_then(|l| l.area.as_deref()) == Some(id.as_str())
                });
                Ok(layered::layout_in_area(&g, area, cfg))
            }
        }
    }
}

/// Lays out `g` as one block whose top-left is the top-left of its tables' current
/// positions (or `(0, 0)` when none of them has a position yet).
fn place_block_at_current(g: &Graph, doc: &DiagramDoc, cfg: &LayoutConfig) -> LayoutResult {
    let block = layered::layout_graph(&g.sizes, &g.edges, cfg, None);
    let origin = current_top_left(g.names.iter(), doc).unwrap_or((0, 0));
    g.result(&block.positions, origin)
}

/// Top-left corner of the bounding box of the given tables' current positions.
pub(crate) fn current_top_left<'a>(
    names: impl Iterator<Item = &'a QualifiedName>,
    doc: &DiagramDoc,
) -> Option<(i64, i64)> {
    names
        .filter_map(|n| doc.table(n))
        .map(|l: &TableLayout| (l.x as i64, l.y as i64))
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1)))
}

/// The tables being arranged, sorted by name (index = rank in name order), with integer
/// sizes and deduplicated parent → child edges (referenced table → referencing table).
#[derive(Debug, Clone, Default)]
pub(crate) struct Graph {
    pub names: Vec<QualifiedName>,
    /// `(w, h)`, rounded up to whole units.
    pub sizes: Vec<(i64, i64)>,
    /// `(referenced, referencing)` index pairs, sorted, no self-loops or duplicates.
    pub edges: Vec<(usize, usize)>,
}

impl Graph {
    /// Visible tables of `schema` for which `include` holds.
    pub fn build(
        schema: &SchemaModel,
        doc: &DiagramDoc,
        metrics: &dyn TextMetrics,
        style: &GeometryStyle,
        include: impl Fn(&QualifiedName) -> bool,
    ) -> Graph {
        let names: Vec<QualifiedName> = schema
            .tables
            .keys()
            .filter(|n| !doc.is_hidden(n) && include(n))
            .cloned()
            .collect();
        Graph::from_names(names, schema, doc, metrics, style)
    }

    /// `names` must be sorted, unique and present in `schema`.
    pub fn from_names(
        names: Vec<QualifiedName>,
        schema: &SchemaModel,
        doc: &DiagramDoc,
        metrics: &dyn TextMetrics,
        style: &GeometryStyle,
    ) -> Graph {
        let index: BTreeMap<&QualifiedName, usize> =
            names.iter().enumerate().map(|(i, n)| (n, i)).collect();
        let mut sizes = Vec::with_capacity(names.len());
        let mut edges = BTreeSet::new();
        for (i, name) in names.iter().enumerate() {
            sizes.push(table_block_size(schema, doc, name, metrics, style));
            let Some(table) = schema.table(name) else {
                continue;
            };
            for fk in &table.foreign_keys {
                if let Some(&j) = index.get(&fk.referenced_table)
                    && j != i
                {
                    edges.insert((j, i));
                }
            }
        }
        Graph {
            names,
            sizes,
            edges: edges.into_iter().collect(),
        }
    }

    /// Positions relative to a block, shifted to `origin` and clamped to document limits.
    pub fn result(&self, rel: &[(i64, i64)], origin: (i64, i64)) -> LayoutResult {
        LayoutResult {
            positions: self
                .names
                .iter()
                .zip(rel)
                .map(|(n, &(x, y))| {
                    (
                        n.clone(),
                        (clamp_coord(origin.0 + x), clamp_coord(origin.1 + y)),
                    )
                })
                .collect(),
        }
    }
}

/// Rounds a measured size up to whole units (non-finite → 1), at least 1×1.
/// The size layout and placement give `name`: its card in whole units, or the
/// smallest card when the schema has no such table.
pub(crate) fn table_block_size(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    name: &QualifiedName,
    metrics: &dyn TextMetrics,
    style: &GeometryStyle,
) -> (i64, i64) {
    let Some(table) = schema.table(name) else {
        return whole_size(style.min_width, style.header_height);
    };
    let collapsed = doc.table(name).is_some_and(|l| l.collapsed);
    let s = table_size(table, collapsed, metrics, style);
    whole_size(s.w, s.h)
}

pub(crate) fn whole_size(w: f32, h: f32) -> (i64, i64) {
    let f = |v: f32| {
        if v.is_finite() {
            (v.ceil() as i64).clamp(1, i32::MAX as i64)
        } else {
            1
        }
    };
    (f(w), f(h))
}
