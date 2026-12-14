//! Table boxes: title bar, column rows and their sub-rectangles.

use std::borrow::Cow;

use sh_model::{QualifiedName, Table, TableLayout};

use crate::geom::{Point, Rect, Size};
use crate::metrics::{TextMetrics, TextStyle, elide};
use crate::style::GeometryStyle;

/// Appended to the type label of a nullable column (`text?`).
pub const NULLABLE_MARK: &str = "?";

/// The type text a row shows and is measured with: `data_type`, plus
/// [`NULLABLE_MARK`] when the column is nullable. Canvas and export both draw
/// this label, so they reserve the same width.
pub fn type_label(data_type: &str, nullable: bool) -> Cow<'_, str> {
    if nullable {
        Cow::Owned(format!("{data_type}{NULLABLE_MARK}"))
    } else {
        Cow::Borrowed(data_type)
    }
}

/// [`type_label`] shortened to `max_width` ([`TextStyle::ColumnType`]). Unlike
/// a plain [`elide`] of the label, the nullable mark is never cut: the type
/// is elided into the room left of it (`timest…?`). Empty when not even the
/// mark fits. Canvas and export both call this so they truncate identically.
pub fn elide_type(
    data_type: &str,
    nullable: bool,
    max_width: f32,
    metrics: &dyn TextMetrics,
) -> String {
    let style = TextStyle::ColumnType;
    if !nullable {
        return elide(data_type, max_width, style, metrics).into_owned();
    }
    let label = type_label(data_type, true);
    if metrics.measure(&label, style).w <= max_width {
        return label.into_owned();
    }
    let mark = metrics.measure(NULLABLE_MARK, style).w;
    if mark > max_width {
        return String::new();
    }
    let head = elide(data_type, max_width - mark, style, metrics);
    format!("{head}{NULLABLE_MARK}")
}

/// One column row of an expanded table.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnRow {
    /// Ordinal position in `Table::columns`.
    pub index: usize,
    pub name: String,
    /// The model's data type, as written.
    pub data_type: String,
    /// What the row shows and is sized for: [`type_label`] (`data_type`, plus
    /// [`NULLABLE_MARK`] when nullable). Elide with [`elide_type`].
    pub type_label: String,
    pub nullable: bool,
    /// A generated (computed) column: `Column::generated` is set.
    pub generated: bool,
    pub is_pk: bool,
    /// Part of any foreign key of this table.
    pub is_fk: bool,
    /// Full-width row rectangle; edges anchor at its vertical center.
    pub rect: Rect,
    /// Left slot for the PK/FK badge.
    pub badge_rect: Rect,
    /// Where the (possibly elided) column name is drawn, left-aligned.
    pub name_rect: Rect,
    /// Where the data type is drawn, right-aligned.
    pub type_rect: Rect,
}

/// What part of a table a point hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableHit {
    Header,
    /// Row index into [`TableGeometry::rows`] (== column ordinal).
    Column(usize),
    /// Inside the table but outside header and rows (not produced by the default
    /// geometry, which has no footer; kept for forward compatibility).
    Body,
}

/// The computed box of one table.
#[derive(Debug, Clone, PartialEq)]
pub struct TableGeometry {
    pub name: QualifiedName,
    /// Text drawn in the header (see [`GeometryStyle::qualified_titles`]).
    pub title: String,
    /// Views and materialized views (drawn with a dashed border).
    pub is_view: bool,
    /// `TableLayout::color`, passed through.
    pub color: Option<String>,
    pub collapsed: bool,
    /// Number of columns in the model, also when collapsed (rows are then empty).
    pub column_count: usize,
    /// Whole table; equals `header_rect` when collapsed.
    pub rect: Rect,
    pub header_rect: Rect,
    /// Header inset by the horizontal padding: where the title is drawn.
    pub title_rect: Rect,
    /// Empty when collapsed.
    pub rows: Vec<ColumnRow>,
}

/// Header title text for `name`.
pub fn table_title(name: &QualifiedName, style: &GeometryStyle) -> String {
    if style.qualified_titles && !name.schema.is_empty() {
        format!("{}.{}", name.schema, name.name)
    } else {
        name.name.clone()
    }
}

/// Size of `table`'s box without computing rows; what the layout engine and placer use.
/// Width does not depend on `collapsed`, so collapsing never changes the width.
pub fn table_size(
    table: &Table,
    collapsed: bool,
    metrics: &dyn TextMetrics,
    style: &GeometryStyle,
) -> Size {
    let title = table_title(&table.name, style);
    let w = table_width(table, &title, metrics, style, None);
    let h = if collapsed {
        style.header_height
    } else {
        style.header_height + table.columns.len() as f32 * style.row_height
    };
    Size::new(w, h)
}

/// Width from the title and every `badge + name + gap + type label` row, clamped to the
/// style bounds. Optionally records each column's natural (name, type) widths.
fn table_width(
    table: &Table,
    title: &str,
    metrics: &dyn TextMetrics,
    style: &GeometryStyle,
    mut natural: Option<&mut Vec<(f32, f32)>>,
) -> f32 {
    let mut content = metrics.measure(title, TextStyle::Title).w + 2.0 * style.padding_x;
    for c in &table.columns {
        let nw = metrics.measure(&c.name, TextStyle::Column).w;
        let tw = metrics
            .measure(&type_label(&c.data_type, c.nullable), TextStyle::ColumnType)
            .w;
        if let Some(v) = natural.as_deref_mut() {
            v.push((nw, tw));
        }
        // Rows lay out the rounded-up widths, so reserve those (else the
        // widest row would overflow by the rounding and get its type cut).
        let row =
            2.0 * style.padding_x + style.badge_width + nw.ceil() + style.column_gap + tw.ceil();
        content = content.max(row);
    }
    let w = content.ceil();
    // `max` first so a misconfigured min > max still yields min_width deterministically.
    w.min(style.max_width).max(style.min_width)
}

impl TableGeometry {
    /// Computes the box of `table` placed at `layout.x, layout.y` (top-left).
    pub fn compute(
        table: &Table,
        layout: &TableLayout,
        metrics: &dyn TextMetrics,
        style: &GeometryStyle,
    ) -> TableGeometry {
        let origin = Point::new(layout.x as f32, layout.y as f32);
        let collapsed = layout.collapsed;
        let mut natural = Vec::with_capacity(table.columns.len());
        let title = table_title(&table.name, style);
        let width = table_width(table, &title, metrics, style, Some(&mut natural));

        let header_rect = Rect::from_min_size(origin, Size::new(width, style.header_height));
        let title_rect = Rect::new(
            Point::new(header_rect.min.x + style.padding_x, header_rect.min.y),
            Point::new(
                (header_rect.max.x - style.padding_x).max(header_rect.min.x + style.padding_x),
                header_rect.max.y,
            ),
        );

        let mut rows = Vec::new();
        if !collapsed {
            rows.reserve(table.columns.len());
            let left = origin.x;
            let right = origin.x + width;
            let content_w = (width - 2.0 * style.padding_x - style.badge_width).max(0.0);
            for (i, (c, &(nw, tw))) in table.columns.iter().zip(&natural).enumerate() {
                let y = header_rect.max.y + i as f32 * style.row_height;
                let rect = Rect::new(Point::new(left, y), Point::new(right, y + style.row_height));
                let badge_min_x = left + style.padding_x;
                let badge_rect = Rect::new(
                    Point::new(badge_min_x, y),
                    Point::new(badge_min_x + style.badge_width, rect.max.y),
                );
                // When name + type overflow, the type keeps at most 40% of the content
                // width and the name is elided into the rest.
                // Widths are rounded to whole units so translating a table is exact.
                let (nw, tw) = (nw.ceil(), tw.ceil());
                let type_w = if nw + style.column_gap + tw > content_w {
                    tw.min((content_w * 0.4).floor())
                } else {
                    tw
                };
                let type_max_x = right - style.padding_x;
                let type_min_x = (type_max_x - type_w).max(badge_rect.max.x);
                let type_rect = Rect::new(
                    Point::new(type_min_x, y),
                    Point::new(type_max_x, rect.max.y),
                );
                let name_max_x = (type_min_x - style.column_gap).max(badge_rect.max.x);
                let name_rect = Rect::new(
                    Point::new(badge_rect.max.x, y),
                    Point::new(name_max_x, rect.max.y),
                );
                rows.push(ColumnRow {
                    index: i,
                    name: c.name.clone(),
                    data_type: c.data_type.clone(),
                    type_label: type_label(&c.data_type, c.nullable).into_owned(),
                    nullable: c.nullable,
                    generated: c.generated.is_some(),
                    is_pk: table.is_primary_key_column(&c.name),
                    is_fk: table
                        .foreign_keys
                        .iter()
                        .any(|fk| fk.columns.contains(&c.name)),
                    rect,
                    badge_rect,
                    name_rect,
                    type_rect,
                });
            }
        }

        let rect = match rows.last() {
            Some(last) => Rect::new(origin, Point::new(origin.x + width, last.rect.max.y)),
            None => header_rect,
        };

        TableGeometry {
            name: table.name.clone(),
            title,
            is_view: table.is_view(),
            color: layout.color.clone(),
            collapsed,
            column_count: table.columns.len(),
            rect,
            header_rect,
            title_rect,
            rows,
        }
    }

    /// Row of the column named `column` (exact spelling); `None` when collapsed.
    pub fn row(&self, column: &str) -> Option<&ColumnRow> {
        self.rows.iter().find(|r| r.name == column)
    }

    /// Which part of this table `p` hits, if any (closed rectangles).
    pub fn hit(&self, p: Point) -> Option<TableHit> {
        if !self.rect.contains(p) {
            return None;
        }
        if self.header_rect.contains(p) {
            return Some(TableHit::Header);
        }
        let Some(first) = self.rows.first() else {
            return Some(TableHit::Body);
        };
        let row_h = first.rect.height();
        if row_h > 0.0 {
            let i = ((p.y - first.rect.min.y) / row_h).floor();
            if i >= 0.0 && (i as usize) < self.rows.len() {
                return Some(TableHit::Column(i as usize));
            }
        }
        Some(TableHit::Body)
    }

    /// Moves every rectangle by `(dx, dy)`.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.rect = self.rect.translate(dx, dy);
        self.header_rect = self.header_rect.translate(dx, dy);
        self.title_rect = self.title_rect.translate(dx, dy);
        for r in &mut self.rows {
            r.rect = r.rect.translate(dx, dy);
            r.badge_rect = r.badge_rect.translate(dx, dy);
            r.name_rect = r.name_rect.translate(dx, dy);
            r.type_rect = r.type_rect.translate(dx, dy);
        }
    }
}
