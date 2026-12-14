//! Incremental placement of new tables for reconcile (KTD11: adding a table never moves
//! existing tables).

use std::collections::{BTreeMap, BTreeSet};

use sh_geometry::{GeometryStyle, Point, Rect, Size, SpatialIndex, TextMetrics};
use sh_model::limits::clamp_coord;
use sh_model::{DiagramDoc, Placer, QualifiedName, SchemaModel};

use crate::{Graph, LayoutConfig, layered, table_block_size};

/// sh-model's [`Placer`] backed by real table sizes.
///
/// - Obstacles: every table in `doc` that exists in the schema (hidden ones too, so they
///   don't end up overlapped when shown again), plus every area and note.
/// - Order: repeatedly the first new table (by name) that has an already-positioned
///   foreign-key neighbor (either direction); if none has, the first remaining by name.
///   So a chain of new tables grows outward from the existing table it hangs off.
/// - Spot: [`SpatialIndex::free_slot_near`] at the centroid of the positioned neighbors'
///   centers, keeping `placement_margin` free around the table. A table without
///   positioned neighbors is searched for just right of the original content's bounding
///   box, top-aligned. Each placed table becomes an obstacle for the next.
/// - Empty canvas (no positioned tables in `doc`): the new tables get a full
///   [`LayeredLayout`](crate::LayeredLayout)-style layout instead, placed right of any
///   areas/notes (or at `(0, 0)`), since one-by-one placement of a whole schema would be
///   an unstructured blob.
///
/// Tables not in the schema, or that already have an entry in `doc`, are skipped.
pub struct LayoutPlacer<M> {
    pub metrics: M,
    pub style: GeometryStyle,
    pub config: LayoutConfig,
}

impl<M> LayoutPlacer<M> {
    /// Default style and config.
    pub fn new(metrics: M) -> Self {
        LayoutPlacer {
            metrics,
            style: GeometryStyle::default(),
            config: LayoutConfig::default(),
        }
    }

    pub fn with(metrics: M, style: GeometryStyle, config: LayoutConfig) -> Self {
        LayoutPlacer {
            metrics,
            style,
            config,
        }
    }
}

impl<M: TextMetrics> Placer for LayoutPlacer<M> {
    fn place(
        &self,
        new_tables: &[QualifiedName],
        doc: &DiagramDoc,
        schema: &SchemaModel,
    ) -> BTreeMap<QualifiedName, (i32, i32)> {
        let new: BTreeSet<&QualifiedName> = new_tables
            .iter()
            .filter(|n| schema.table(n).is_some() && doc.table(n).is_none())
            .collect();
        if new.is_empty() {
            return BTreeMap::new();
        }
        let metrics: &dyn TextMetrics = &self.metrics;
        let size_of = |n: &QualifiedName| -> Size {
            let (w, h) = table_block_size(schema, doc, n, metrics, &self.style);
            Size::new(w as f32, h as f32)
        };

        // Existing tables (the only things placement may never move) plus areas and notes.
        let mut index = SpatialIndex::new(self.style.spatial_cell.max(1.0));
        let mut placed: BTreeMap<&QualifiedName, Rect> = BTreeMap::new();
        let mut next_id = 0usize;
        for (name, l) in &doc.tables {
            if schema.table(name).is_none() {
                continue;
            }
            let r = Rect::from_min_size(Point::new(l.x as f32, l.y as f32), size_of(name));
            index.insert(next_id, r);
            next_id += 1;
            placed.insert(name, r);
        }
        let tables_exist = !placed.is_empty();
        for a in doc.areas.values() {
            index.insert(next_id, rect_xywh(a.x, a.y, a.w, a.h));
            next_id += 1;
        }
        for note in doc.notes.values() {
            index.insert(next_id, rect_xywh(note.x, note.y, note.w, note.h));
            next_id += 1;
        }
        let bounds = index.bounds();
        let margin = self.config.placement_margin.max(0) as f32;

        if !tables_exist {
            return self.layout_block(&new, doc, schema, bounds);
        }

        // Undirected FK adjacency restricted to pairs involving a new table.
        let mut adj: BTreeMap<&QualifiedName, BTreeSet<&QualifiedName>> = BTreeMap::new();
        for (name, table) in &schema.tables {
            for fk in &table.foreign_keys {
                let other = &fk.referenced_table;
                if other == name || schema.table(other).is_none() {
                    continue;
                }
                if new.contains(name) {
                    adj.entry(name).or_default().insert(other);
                }
                if new.contains(other) {
                    adj.entry(other).or_default().insert(name);
                }
            }
        }
        let neighbors = |n: &QualifiedName| adj.get(n).into_iter().flatten().copied();

        let bounds = bounds.expect("at least one table indexed");
        let mut remaining: BTreeSet<&QualifiedName> = new.clone();
        let mut ready: BTreeSet<&QualifiedName> = remaining
            .iter()
            .copied()
            .filter(|n| neighbors(n).any(|m| placed.contains_key(m)))
            .collect();
        let mut out = BTreeMap::new();
        while let Some(name) = ready.pop_first().or_else(|| remaining.first().copied()) {
            remaining.remove(name);
            let size = size_of(name);
            let centers: Vec<Point> = neighbors(name)
                .filter_map(|m| placed.get(m).map(|r| r.center()))
                .collect();
            let center = if centers.is_empty() {
                Point::new(
                    bounds.max.x + margin + size.w / 2.0,
                    bounds.min.y + size.h / 2.0,
                )
            } else {
                let k = centers.len() as f32;
                Point::new(
                    centers.iter().map(|p| p.x).sum::<f32>() / k,
                    centers.iter().map(|p| p.y).sum::<f32>() / k,
                )
            };
            let rect = index.free_slot_near(center, size, margin);
            index.insert(next_id, rect);
            next_id += 1;
            placed.insert(name, rect);
            out.insert(
                name.clone(),
                (
                    clamp_coord(rect.min.x as i64),
                    clamp_coord(rect.min.y as i64),
                ),
            );
            for m in neighbors(name) {
                if remaining.contains(m) {
                    ready.insert(m);
                }
            }
        }
        out
    }
}

impl<M: TextMetrics> LayoutPlacer<M> {
    /// Empty-canvas case: lay the new tables out as one block right of `obstacles`.
    fn layout_block(
        &self,
        new: &BTreeSet<&QualifiedName>,
        doc: &DiagramDoc,
        schema: &SchemaModel,
        obstacles: Option<Rect>,
    ) -> BTreeMap<QualifiedName, (i32, i32)> {
        let names: Vec<QualifiedName> = new.iter().map(|n| (*n).clone()).collect();
        let g = Graph::from_names(names, schema, doc, &self.metrics, &self.style);
        let block = layered::layout_graph(&g.sizes, &g.edges, &self.config, None);
        let origin = obstacles.map_or((0, 0), |b| {
            (
                b.max.x.ceil() as i64 + self.config.component_gap as i64,
                b.min.y.floor() as i64,
            )
        });
        g.result(&block.positions, origin).positions
    }
}

pub(crate) fn rect_xywh(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::from_min_size(
        Point::new(x as f32, y as f32),
        Size::new(w.max(0) as f32, h.max(0) as f32),
    )
}
