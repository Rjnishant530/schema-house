//! Ghost-table placement (migration-review KTD11): where a table that exists only in
//! the base schema (removed, or the old side of a rename) is drawn over the head
//! diagram. The canvas, the review image and a later CLI share it, so callers pass
//! the canonical layout metric (`sh_pipeline::canonical_ghosts`).

use std::collections::{BTreeMap, BTreeSet};

use sh_geometry::{GeometryStyle, Point, Rect, Size, SpatialIndex, TextMetrics};
use sh_model::{DiagramDoc, Placer, QualifiedName, SchemaModel};

use crate::place::rect_xywh;
use crate::{LayoutConfig, LayoutPlacer, LayoutResult, table_block_size};

/// The two sides of a comparison and the tables to place as ghosts.
#[derive(Debug, Clone, Copy)]
pub struct GhostInput<'a> {
    pub head_schema: &'a SchemaModel,
    pub head_doc: &'a DiagramDoc,
    pub base_schema: &'a SchemaModel,
    /// The base layout, when the base commit has one.
    pub base_doc: Option<&'a DiagramDoc>,
    /// Candidate ghosts (removed tables plus every rename's `from` table). Order and
    /// duplicates do not matter; names missing from the base schema or present in the
    /// head schema are skipped.
    pub ghosts: &'a [QualifiedName],
}

/// A top-left position for every ghost, independent of which renames are accepted.
///
/// - Obstacles: every head-doc table that exists in the head schema (hidden ones too),
///   every area and every note.
/// - Pass 1, ghosts in name order: a ghost keeps its base-doc position when that
///   rectangle (sized from the base table and the base doc's `collapsed`) intersects
///   no obstacle and no ghost kept before it. A kept ghost becomes an obstacle.
/// - Pass 2: the others go through [`LayoutPlacer`] over a scene of the head schema
///   plus every ghost with its base foreign keys, and the head doc plus the kept
///   ghosts, so each lands near its former neighbours (ghost or head table). The
///   placer sizes them expanded, which is never smaller than collapsed.
///
/// Pure and deterministic; neither doc is changed.
pub fn place_ghosts(
    input: &GhostInput<'_>,
    metrics: &dyn TextMetrics,
    style: &GeometryStyle,
    config: &LayoutConfig,
) -> LayoutResult {
    let ghosts: BTreeSet<&QualifiedName> = input
        .ghosts
        .iter()
        .filter(|n| input.base_schema.table(n).is_some() && input.head_schema.table(n).is_none())
        .collect();
    if ghosts.is_empty() {
        return LayoutResult::default();
    }

    // A table's block as `doc` draws it (collapsed or not).
    let block = |schema: &SchemaModel, doc: &DiagramDoc, name: &QualifiedName| {
        let (w, h) = table_block_size(schema, doc, name, metrics, style);
        Size::new(w as f32, h as f32)
    };
    let mut index = SpatialIndex::new(style.spatial_cell.max(1.0));
    let head = input.head_doc;
    for (name, l) in &head.tables {
        if input.head_schema.table(name).is_some() {
            add(
                &mut index,
                rect_at(l.x, l.y, block(input.head_schema, head, name)),
            );
        }
    }
    for a in head.areas.values() {
        add(&mut index, rect_xywh(a.x, a.y, a.w, a.h));
    }
    for n in head.notes.values() {
        add(&mut index, rect_xywh(n.x, n.y, n.w, n.h));
    }

    let mut scene_doc = head.clone();
    scene_doc.tables.retain(|n, _| !ghosts.contains(n));
    let mut positions = BTreeMap::new();
    let mut displaced = Vec::new();
    for &name in &ghosts {
        let base = input.base_doc.and_then(|d| d.table(name).map(|l| (d, l)));
        let Some((base_doc, l)) = base else {
            displaced.push(name.clone());
            continue;
        };
        let r = rect_at(l.x, l.y, block(input.base_schema, base_doc, name));
        if index.intersects_any(r) {
            displaced.push(name.clone());
            continue;
        }
        add(&mut index, r);
        scene_doc.tables.insert(name.clone(), l.clone());
        positions.insert(name.clone(), (l.x, l.y));
    }

    if !displaced.is_empty() {
        let mut scene = input.head_schema.clone();
        for &name in &ghosts {
            scene.insert_table(
                input
                    .base_schema
                    .table(name)
                    .expect("filtered above")
                    .clone(),
            );
        }
        let placer = LayoutPlacer::with(metrics, style.clone(), config.clone());
        positions.extend(placer.place(&displaced, &scene_doc, &scene));
    }
    LayoutResult { positions }
}

/// Inserts `r` under the next dense id.
fn add(index: &mut SpatialIndex, r: Rect) {
    index.insert(index.len(), r);
}

fn rect_at(x: i32, y: i32, size: Size) -> Rect {
    Rect::from_min_size(Point::new(x as f32, y as f32), size)
}
