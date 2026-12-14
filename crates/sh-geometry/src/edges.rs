//! Relationship lines: column anchors, side choice and orthogonal routes.
//!
//! Rules:
//! - Anchors sit on a table's left or right border, at the vertical center of the FK's
//!   **first** column row (multi-column FKs anchor at `columns[0]` /
//!   `referenced_columns[0]`; an FK with no referenced columns uses the target's first
//!   primary-key column). A collapsed table, or a column that doesn't exist, anchors at
//!   the header's vertical center on the border (`Anchor::on_border`).
//! - Sides: when the tables are horizontally separated by at least `2 * edge_stub` the
//!   anchors face each other; when they are vertically separated (but too close
//!   horizontally) both anchors use the same side, whichever needs the shorter detour;
//!   otherwise (side by side with a small gap) they face each other with shorter stubs.
//! - Routes are axis-aligned polylines starting at the source anchor and ending at the
//!   target anchor; both end segments are horizontal and leave the table outward.
//!   Collinear points are removed. Routes avoid the two endpoint tables' bodies (unless
//!   the tables overlap) but do not avoid other tables.
//! - A self-referencing FK loops on the right side, `self_loop_offset` beyond the border;
//!   if both anchors share a y (same row, or a collapsed table) they are spread apart
//!   vertically so the loop stays visible.

use sh_model::{ForeignKey, QualifiedName, Table};

use crate::geom::{Point, Rect, Side};
use crate::markers::{Cardinality, fk_cardinality};
use crate::style::GeometryStyle;
use crate::table::TableGeometry;

/// Where an edge attaches to a table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// On the table's left or right border.
    pub point: Point,
    /// The border side; markers extend outward in `side.dir()`.
    pub side: Side,
    /// True when anchored to the header (collapsed table or unknown column) rather than
    /// a column row.
    pub on_border: bool,
}

/// Where an edge's foreign key comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeKind {
    /// A foreign key of the source table in the schema.
    Schema,
    /// A caller-supplied [`crate::ExtraEdge`] (for example a removed foreign key drawn
    /// as a ghost line); it never flags a column as a foreign key.
    Extra,
}

/// One foreign key drawn as a line.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeGeometry {
    pub kind: EdgeKind,
    /// Referencing (child) table.
    pub source: QualifiedName,
    /// Referenced (parent) table.
    pub target: QualifiedName,
    /// Indexes into [`crate::DiagramGeometry::tables`].
    pub source_table: usize,
    pub target_table: usize,
    /// Position of the FK in `Table::foreign_keys` of the source table; for an
    /// [`EdgeKind::Extra`] edge, its position in the extra-edge list.
    pub fk_index: usize,
    pub fk_name: Option<String>,
    /// The anchored columns, if they exist in the model.
    pub source_column: Option<String>,
    pub target_column: Option<String>,
    /// Row indexes of the anchored columns (`None` when collapsed or missing).
    pub source_row: Option<usize>,
    pub target_row: Option<usize>,
    pub source_anchor: Anchor,
    pub target_anchor: Anchor,
    /// Orthogonal polyline from `source_anchor.point` to `target_anchor.point`.
    pub points: Vec<Point>,
    /// Marker at the source end (`Many` or `ZeroOrOne`).
    pub source_marker: Cardinality,
    /// Marker at the target end (`ExactlyOne` or `ZeroOrOne`).
    pub target_marker: Cardinality,
    pub self_loop: bool,
    /// Bounding box of `points`, inflated by `marker_size`; used for culling.
    pub bounds: Rect,
}

impl EdgeGeometry {
    /// Builds the [`EdgeKind::Schema`] edge for `fk` (the `fk_index`-th FK of
    /// `source_model`).
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        source_model: &Table,
        fk_index: usize,
        fk: &ForeignKey,
        target_model: &Table,
        source_table: usize,
        source_geom: &TableGeometry,
        target_table: usize,
        target_geom: &TableGeometry,
        style: &GeometryStyle,
    ) -> EdgeGeometry {
        let source_column = fk
            .columns
            .first()
            .filter(|c| source_model.column(c).is_some())
            .cloned();
        let target_column = fk
            .referenced_columns
            .first()
            .or_else(|| {
                target_model
                    .primary_key
                    .as_ref()
                    .and_then(|pk| pk.columns.first())
            })
            .filter(|c| target_model.column(c).is_some())
            .cloned();
        let row_of = |geom: &TableGeometry, col: &Option<String>| {
            col.as_deref().and_then(|c| geom.row(c)).map(|r| r.index)
        };
        let source_row = row_of(source_geom, &source_column);
        let target_row = row_of(target_geom, &target_column);
        let markers = fk_cardinality(source_model, fk);
        let self_loop = source_table == target_table;
        let (source_anchor, target_anchor, points) = route(
            source_geom,
            source_row,
            target_geom,
            target_row,
            self_loop,
            style,
        );
        let bounds = edge_bounds(&points, style);
        EdgeGeometry {
            kind: EdgeKind::Schema,
            source: source_model.name.clone(),
            target: target_model.name.clone(),
            source_table,
            target_table,
            fk_index,
            fk_name: fk.name.clone(),
            source_column,
            target_column,
            source_row,
            target_row,
            source_anchor,
            target_anchor,
            points,
            source_marker: markers.source,
            target_marker: markers.target,
            self_loop,
            bounds,
        }
    }

    /// Recomputes anchors, route and bounds after either table moved.
    pub fn reroute(
        &mut self,
        source: &TableGeometry,
        target: &TableGeometry,
        style: &GeometryStyle,
    ) {
        let (a, b, points) = route(
            source,
            self.source_row,
            target,
            self.target_row,
            self.self_loop,
            style,
        );
        self.source_anchor = a;
        self.target_anchor = b;
        self.bounds = edge_bounds(&points, style);
        self.points = points;
    }

    /// Shortest distance from `p` to the polyline (for hover/click on lines).
    pub fn distance_to(&self, p: Point) -> f32 {
        self.points
            .windows(2)
            .map(|w| segment_distance(p, w[0], w[1]))
            .fold(f32::INFINITY, f32::min)
    }
}

fn edge_bounds(points: &[Point], style: &GeometryStyle) -> Rect {
    Rect::from_points(points).expand(style.marker_size)
}

fn segment_distance(p: Point, a: Point, b: Point) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    if len2 == 0.0 {
        return p.distance(a);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0);
    p.distance(Point::new(a.x + t * dx, a.y + t * dy))
}

/// Anchor y of `row` in `t`, or the header center when there is no row.
fn anchor_y(t: &TableGeometry, row: Option<usize>) -> (f32, bool) {
    match row.and_then(|r| t.rows.get(r)) {
        Some(r) => (r.rect.center().y, false),
        None => (t.header_rect.center().y, true),
    }
}

fn anchor(t: &TableGeometry, side: Side, y: f32, on_border: bool) -> Anchor {
    let x = match side {
        Side::Left => t.rect.min.x,
        Side::Right => t.rect.max.x,
    };
    Anchor {
        point: Point::new(x, y),
        side,
        on_border,
    }
}

/// Anchors and polyline for an edge between `s` and `t`.
pub fn route(
    s: &TableGeometry,
    s_row: Option<usize>,
    t: &TableGeometry,
    t_row: Option<usize>,
    self_loop: bool,
    style: &GeometryStyle,
) -> (Anchor, Anchor, Vec<Point>) {
    let (mut sy, s_border) = anchor_y(s, s_row);
    let (mut ty, t_border) = anchor_y(t, t_row);

    if self_loop {
        let r = &s.rect;
        let min_sep = style.row_height.min(style.header_height) / 2.0;
        if (sy - ty).abs() < min_sep {
            let mid = (sy + ty) / 2.0;
            let d = style.row_height.min(style.header_height) / 4.0;
            sy = (mid - d).max(r.min.y + 1.0);
            ty = (mid + d).min(r.max.y - 1.0);
        }
        let a = anchor(s, Side::Right, sy, s_border);
        let b = anchor(t, Side::Right, ty, t_border);
        let x_out = r.max.x + style.self_loop_offset.max(style.edge_stub);
        let pts = vec![
            a.point,
            Point::new(x_out, sy),
            Point::new(x_out, ty),
            b.point,
        ];
        return (a, b, simplify(pts));
    }

    let (sr, tr) = (&s.rect, &t.rect);
    let stub = style.edge_stub;
    let gap_right = tr.min.x - sr.max.x; // target is right of source
    let gap_left = sr.min.x - tr.max.x; // target is left of source
    let y_separated = tr.min.y >= sr.max.y || sr.min.y >= tr.max.y;

    let facing = if gap_right >= 2.0 * stub {
        Some((Side::Right, Side::Left))
    } else if gap_left >= 2.0 * stub {
        Some((Side::Left, Side::Right))
    } else if y_separated {
        None
    } else if gap_right > 0.0 {
        Some((Side::Right, Side::Left))
    } else if gap_left > 0.0 {
        Some((Side::Left, Side::Right))
    } else {
        None // overlapping tables: a detour around one side
    };

    match facing {
        Some((s_side, t_side)) => {
            let a = anchor(s, s_side, sy, s_border);
            let b = anchor(t, t_side, ty, t_border);
            let mx = (a.point.x + b.point.x) / 2.0;
            let pts = vec![a.point, Point::new(mx, sy), Point::new(mx, ty), b.point];
            (a, b, simplify(pts))
        }
        None => {
            let cost_right = 2.0 * sr.max.x.max(tr.max.x) - sr.max.x - tr.max.x;
            let cost_left = sr.min.x + tr.min.x - 2.0 * sr.min.x.min(tr.min.x);
            let side = if cost_left < cost_right {
                Side::Left
            } else {
                Side::Right
            };
            let x_out = match side {
                Side::Right => sr.max.x.max(tr.max.x) + stub,
                Side::Left => sr.min.x.min(tr.min.x) - stub,
            };
            let a = anchor(s, side, sy, s_border);
            let b = anchor(t, side, ty, t_border);
            let pts = vec![
                a.point,
                Point::new(x_out, sy),
                Point::new(x_out, ty),
                b.point,
            ];
            (a, b, simplify(pts))
        }
    }
}

/// Drops repeated points and middle points of collinear runs.
fn simplify(points: Vec<Point>) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::with_capacity(points.len());
    for p in points {
        if out.last() == Some(&p) {
            continue;
        }
        if out.len() >= 2 {
            let a = out[out.len() - 2];
            let b = out[out.len() - 1];
            if (a.x == b.x && b.x == p.x) || (a.y == b.y && b.y == p.y) {
                out.pop();
            }
        }
        out.push(p);
    }
    if out.len() == 1 {
        // Degenerate (anchors coincide): keep a 2-point polyline.
        out.push(out[0]);
    }
    out
}
