//! Whole-diagram geometry: every visible table box and relationship line, plus a
//! spatial index for culling and hit-testing.

use sh_model::{DiagramDoc, ForeignKey, QualifiedName, SchemaModel, Table};

use crate::edges::{EdgeGeometry, EdgeKind};
use crate::geom::{Point, Rect};
use crate::metrics::TextMetrics;
use crate::spatial::SpatialIndex;
use crate::style::GeometryStyle;
use crate::table::{TableGeometry, TableHit};

/// Result of [`DiagramGeometry::hit_test`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiagramHit {
    /// Index into [`DiagramGeometry::tables`].
    pub table: usize,
    pub part: TableHit,
}

/// A foreign key drawn as an [`EdgeKind::Extra`] edge although its source table does
/// not have it in the schema (for example a removed key shown as a ghost line).
#[derive(Debug, Clone, PartialEq)]
pub struct ExtraEdge {
    /// The referencing table; must be in the schema and drawn.
    pub source: QualifiedName,
    pub fk: ForeignKey,
}

/// Geometry of a [`DiagramDoc`] over a [`SchemaModel`].
///
/// - `tables` are sorted by [`QualifiedName`]; that is also the draw order (later = on
///   top), and table indexes are their positions here.
/// - Hidden tables and tables in hidden schemas are skipped entirely.
/// - Tables in the schema without a layout entry are not drawn; they are listed in
///   `unplaced` for the placer.
/// - Layout entries for tables that are not in the schema are ignored.
/// - FKs whose target table is missing, hidden or unplaced produce no edge.
#[derive(Debug, Clone)]
pub struct DiagramGeometry {
    pub tables: Vec<TableGeometry>,
    /// Schema edges in source-table order, then FK order; then extra edges in the
    /// order given to [`DiagramGeometry::build_with_extra_edges`].
    pub edges: Vec<EdgeGeometry>,
    pub unplaced: Vec<QualifiedName>,
    edges_of: Vec<Vec<usize>>,
    spatial: SpatialIndex,
    style: GeometryStyle,
}

impl DiagramGeometry {
    pub fn build(
        schema: &SchemaModel,
        doc: &DiagramDoc,
        metrics: &dyn TextMetrics,
        style: &GeometryStyle,
    ) -> DiagramGeometry {
        Self::build_with_extra_edges(schema, doc, metrics, style, &[])
    }

    /// [`DiagramGeometry::build`] plus `extra` edges, appended after the schema edges
    /// with [`EdgeKind::Extra`] and `fk_index` = position in `extra`. They are anchored
    /// and routed like schema edges, never set a row's `is_fk`, and are dropped when
    /// either end is absent, hidden or unplaced. Table geometry does not depend on them.
    pub fn build_with_extra_edges(
        schema: &SchemaModel,
        doc: &DiagramDoc,
        metrics: &dyn TextMetrics,
        style: &GeometryStyle,
        extra: &[ExtraEdge],
    ) -> DiagramGeometry {
        let mut tables = Vec::new();
        let mut models: Vec<&Table> = Vec::new();
        let mut unplaced = Vec::new();
        for (name, table) in &schema.tables {
            if doc.is_hidden(name) {
                continue;
            }
            match doc.table(name) {
                Some(layout) => {
                    tables.push(TableGeometry::compute(table, layout, metrics, style));
                    models.push(table);
                }
                None => unplaced.push(name.clone()),
            }
        }

        let mut edges = Vec::new();
        let mut edges_of = vec![Vec::new(); tables.len()];
        let index_of = |name: &QualifiedName| tables.binary_search_by(|t| t.name.cmp(name)).ok();
        let schema_fks = models.iter().enumerate().flat_map(|(si, model)| {
            model
                .foreign_keys
                .iter()
                .enumerate()
                .map(move |(i, fk)| (EdgeKind::Schema, si, i, fk))
        });
        let extra_fks = extra
            .iter()
            .enumerate()
            .filter_map(|(i, x)| index_of(&x.source).map(|si| (EdgeKind::Extra, si, i, &x.fk)));
        for (kind, si, fk_index, fk) in schema_fks.chain(extra_fks) {
            let Some(ti) = index_of(&fk.referenced_table) else {
                continue;
            };
            let mut e = EdgeGeometry::build(
                models[si],
                fk_index,
                fk,
                models[ti],
                si,
                &tables[si],
                ti,
                &tables[ti],
                style,
            );
            e.kind = kind;
            let id = edges.len();
            edges.push(e);
            edges_of[si].push(id);
            if ti != si {
                edges_of[ti].push(id);
            }
        }

        let mut spatial = SpatialIndex::new(style.spatial_cell);
        for (i, t) in tables.iter().enumerate() {
            spatial.insert(i, t.rect);
        }

        DiagramGeometry {
            tables,
            edges,
            unplaced,
            edges_of,
            spatial,
            style: style.clone(),
        }
    }

    pub fn style(&self) -> &GeometryStyle {
        &self.style
    }

    /// Index of `name` in `tables` (binary search).
    pub fn table_index(&self, name: &QualifiedName) -> Option<usize> {
        self.tables.binary_search_by(|t| t.name.cmp(name)).ok()
    }

    pub fn table(&self, name: &QualifiedName) -> Option<&TableGeometry> {
        self.table_index(name).map(|i| &self.tables[i])
    }

    /// Edge indexes touching table `index` (as source or target), ascending.
    pub fn edges_of(&self, index: usize) -> &[usize] {
        self.edges_of.get(index).map_or(&[], Vec::as_slice)
    }

    /// Tables intersecting `viewport`, ascending (= draw order).
    pub fn visible_tables(&self, viewport: Rect) -> Vec<usize> {
        self.spatial.query(viewport)
    }

    /// Edges whose bounds (route plus markers) intersect `viewport`, ascending.
    pub fn visible_edges(&self, viewport: Rect) -> Vec<usize> {
        self.edges
            .iter()
            .enumerate()
            .filter(|(_, e)| e.bounds.intersects(&viewport))
            .map(|(i, _)| i)
            .collect()
    }

    /// Top-most table at `p` and the part hit.
    pub fn hit_test(&self, p: Point) -> Option<DiagramHit> {
        let table = self.spatial.hit(p)?;
        let part = self.tables[table].hit(p)?;
        Some(DiagramHit { table, part })
    }

    /// Spatial index over table rects (ids = table indexes).
    pub fn spatial(&self) -> &SpatialIndex {
        &self.spatial
    }

    /// Bounding box of all tables and edges (markers included); `None` when empty.
    pub fn bounds(&self) -> Option<Rect> {
        let tables = self.tables.iter().map(|t| t.rect);
        let edges = self.edges.iter().map(|e| e.bounds);
        tables.chain(edges).reduce(|a, b| a.union(&b))
    }

    /// Moves table `index` by `(dx, dy)` and reroutes its edges, without a rebuild
    /// (for dragging). Out-of-range indexes are ignored.
    pub fn translate_table(&mut self, index: usize, dx: f32, dy: f32) {
        let Some(t) = self.tables.get_mut(index) else {
            return;
        };
        t.translate(dx, dy);
        self.spatial.insert(index, t.rect);
        for &ei in &self.edges_of[index] {
            let e = &mut self.edges[ei];
            let (s, t) = (&self.tables[e.source_table], &self.tables[e.target_table]);
            e.reroute(s, t, &self.style);
        }
    }
}
