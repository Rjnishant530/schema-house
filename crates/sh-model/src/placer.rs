//! Placement of newly added tables (KTD11).
//!
//! [`Placer`] is the seam between reconcile (here, in sh-model) and the real
//! auto-layout (sh-layout, which knows table sizes through sh-geometry). The
//! app injects an implementation into [`crate::reconcile::reconcile`], so
//! nothing that calls reconcile depends on sh-layout.
//!
//! [`GridPlacer`] is a simple deterministic fallback: it stacks new tables in
//! columns to the right of everything already on the canvas. Reconcile also
//! uses it for any table a placer forgets to place.

use std::collections::BTreeMap;

use crate::diagram::DiagramDoc;
use crate::ident::QualifiedName;
use crate::limits::clamp_coord;
use crate::schema::SchemaModel;

/// Chooses positions for tables that have no layout entry yet.
pub trait Placer {
    /// Returns a top-left position (canvas units) for each of `new_tables`.
    ///
    /// - `new_tables`: sorted, none of them has an entry in `doc`.
    /// - `doc`: the document after drops and renames were applied; every
    ///   table in it stays where it is.
    /// - `schema`: the **new** schema model, so the placer can find each new
    ///   table's foreign-key neighbors and size tables by their columns.
    ///
    /// Positions returned for other tables are ignored; tables left out are
    /// placed by [`GridPlacer`]; coordinates are clamped to the document
    /// limits.
    fn place(
        &self,
        new_tables: &[QualifiedName],
        doc: &DiagramDoc,
        schema: &SchemaModel,
    ) -> BTreeMap<QualifiedName, (i32, i32)>;
}

/// Stacks new tables in columns right of the bounding box of all tables,
/// areas and notes, top-aligned with it (or from `(0, 0)` on an empty
/// canvas). Table sizes are estimates, since sh-model has no text metrics:
/// `table_width` wide and `header_height + row_height × columns` tall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridPlacer {
    /// Assumed width of every table.
    pub table_width: i32,
    pub header_height: i32,
    pub row_height: i32,
    /// Space between the existing content and new tables, and between new
    /// tables.
    pub gap: i32,
    /// Tables per column before starting the next column (at least 1).
    pub max_per_column: usize,
}

impl Default for GridPlacer {
    fn default() -> Self {
        GridPlacer {
            table_width: 280,
            header_height: 36,
            row_height: 24,
            gap: 80,
            max_per_column: 6,
        }
    }
}

impl GridPlacer {
    fn estimated_height(&self, schema: &SchemaModel, name: &QualifiedName) -> i64 {
        let rows = schema.table(name).map_or(0, |t| t.columns.len()) as i64;
        i64::from(self.header_height) + i64::from(self.row_height) * rows
    }
}

impl Placer for GridPlacer {
    fn place(
        &self,
        new_tables: &[QualifiedName],
        doc: &DiagramDoc,
        schema: &SchemaModel,
    ) -> BTreeMap<QualifiedName, (i32, i32)> {
        // Bounding box of existing content; i64 so nothing overflows.
        let mut right: Option<i64> = None;
        let mut top: Option<i64> = None;
        let mut extend = |x: i64, y: i64, w: i64| {
            right = Some(right.map_or(x + w, |r| r.max(x + w)));
            top = Some(top.map_or(y, |t| t.min(y)));
        };
        for t in doc.tables.values() {
            extend(i64::from(t.x), i64::from(t.y), i64::from(self.table_width));
        }
        for a in doc.areas.values() {
            extend(i64::from(a.x), i64::from(a.y), i64::from(a.w));
        }
        for n in doc.notes.values() {
            extend(i64::from(n.x), i64::from(n.y), i64::from(n.w));
        }
        let gap = i64::from(self.gap.max(0));
        let start_x = right.map_or(0, |r| r + gap);
        let start_y = top.unwrap_or(0);
        let per_column = self.max_per_column.max(1);
        let column_step = i64::from(self.table_width.max(0)) + gap;

        let mut out = BTreeMap::new();
        let mut x = start_x;
        let mut y = start_y;
        for (i, name) in new_tables.iter().enumerate() {
            if i > 0 && i % per_column == 0 {
                x += column_step;
                y = start_y;
            }
            out.insert(name.clone(), (clamp_coord(x), clamp_coord(y)));
            y += self.estimated_height(schema, name) + gap;
        }
        out
    }
}
