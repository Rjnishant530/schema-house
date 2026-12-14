//! Drawing `sh-geometry` output with the egui painter (KTD10).
//!
//! [`cull`] is the per-frame visibility pass (spatial-index query plus the
//! level-of-detail choice); it is pure so `tests/canvas_perf.rs` can time
//! it. The `paint_*` functions draw in diagram coordinates inside the
//! `egui::Scene` layer, so one diagram unit is one point at zoom 1.0.

use eframe::egui;
use egui::text::{LayoutJob, TextFormat};
use egui::{Align2, Color32, CornerRadius, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2};
use sh_geometry::{
    Anchor, Cardinality, ColumnRow, DiagramGeometry, EdgeGeometry, NULLABLE_MARK, TableGeometry,
    TextMetrics, TextStyle, elide, elide_type,
};

use super::areas::{handle_rect, label_rect, schema_swatch};
use super::egui_metrics::{EguiMetrics, diagram_family};
use crate::app::theme::{ColorTheme, Tokens, tokens};
use sh_lint::Severity;

/// Below this zoom, tables are drawn as header + title only.
pub const LOD_SIMPLE_ZOOM: f32 = 0.45;
/// Below this zoom, tables are plain rectangles with no text at all.
pub const LOD_MINIMAL_ZOOM: f32 = 0.2;
/// Diagram-space margin added around the viewport before culling, so
/// markers and strokes at the edge are not cut.
pub const CULL_MARGIN: f32 = 48.0;

/// Level of detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lod {
    /// Plain rectangles, no text, no markers.
    Minimal,
    /// Header with title; body as a plain rectangle; edges without markers.
    Simple,
    /// Everything.
    Full,
}

impl Lod {
    pub fn for_zoom(zoom: f32) -> Lod {
        if zoom < LOD_MINIMAL_ZOOM {
            Lod::Minimal
        } else if zoom < LOD_SIMPLE_ZOOM {
            Lod::Simple
        } else {
            Lod::Full
        }
    }
}

/// What one frame draws.
#[derive(Debug, Clone, PartialEq)]
pub struct Cull {
    /// Table indexes intersecting the (expanded) viewport, ascending = draw order.
    pub tables: Vec<usize>,
    /// Edge indexes whose bounds intersect the (expanded) viewport.
    pub edges: Vec<usize>,
    pub lod: Lod,
}

/// The visibility pass for `viewport` (diagram coordinates) at `zoom`
/// (screen points per diagram unit).
pub fn cull(geom: &DiagramGeometry, viewport: Rect, zoom: f32) -> Cull {
    let r = to_geo(viewport.expand(CULL_MARGIN));
    Cull {
        tables: geom.visible_tables(r),
        edges: geom.visible_edges(r),
        lod: Lod::for_zoom(zoom),
    }
}

/// Corner radius of table cards.
pub const CARD_RADIUS: u8 = 6;
/// Height of the colour stripe along a table header's top edge.
pub const STRIPE_HEIGHT: f32 = 3.0;
/// How much of the table colour tints the header over the card fill.
pub const HEADER_TINT: f32 = 0.10;
/// Width of the bar spanning a composite foreign key's rows.
pub const BRACKET_WIDTH: f32 = 4.0;

/// Canvas colors for one colour theme in light or dark mode, built from
/// the app's theme tokens (KTD1) with [`Palette::from_tokens`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// `ColorTheme::id()` of the tokens; caches key on it with `dark`.
    pub theme_id: &'static str,
    pub dark: bool,
    pub background: Color32,
    /// Card fill (table bodies).
    pub table_fill: Color32,
    /// Card ring, hairlines.
    pub border: Color32,
    /// Selected tables, areas and notes.
    pub selected: Color32,
    /// Edges linked to the selection.
    pub accent: Color32,
    /// Hovered table neighbours and the edges between them.
    pub related: Color32,
    /// Table names and column names (theme ink).
    pub text: Color32,
    /// Schema prefix of titles and column types (theme muted).
    pub type_text: Color32,
    pub row_separator: Color32,
    pub edge: Color32,
    /// Primary-key icon.
    pub pk_icon: Color32,
    /// Foreign-key icon.
    pub fk_icon: Color32,
    /// The `?` after a nullable column's type.
    pub nullable: Color32,
    pub card_shadow: egui::Shadow,
    pub ghost_fill: Color32,
    pub ghost_stroke: Color32,
    pub watermark: Color32,
    /// Base colour of an area without its own colour.
    pub area_default: Color32,
    /// Label text of an area without its own colour.
    pub area_ink: Color32,
    pub note_fill: Color32,
    pub note_border: Color32,
    pub note_text: Color32,
    pub note_strong: Color32,
    pub note_link: Color32,
    pub note_code_bg: Color32,
    pub box_fill: Color32,
    pub box_stroke: Color32,
    pub minimap_fill: Color32,
    pub minimap_table: Color32,
    pub minimap_view: Color32,
    /// Finding markers (schema-lint R9): the fill for warnings and for
    /// info findings, and the count on them.
    pub finding_warning: Color32,
    pub finding_info: Color32,
    pub finding_ink: Color32,
    /// Schema review marks (migration-review KTD13), the image's tones:
    /// added (positive), removed and ghost lines (negative), renamed
    /// (accent), changed (warning).
    pub review_added: Color32,
    pub review_removed: Color32,
    pub review_renamed: Color32,
    pub review_changed: Color32,
}

impl Palette {
    /// The canvas colours for one token set; `theme_id` is the theme's
    /// `ColorTheme::id()` (cache key).
    pub fn from_tokens(t: &Tokens, theme_id: &'static str) -> Self {
        let opaque = |c: Color32| {
            let [r, g, b, _] = c.to_srgba_unmultiplied();
            Color32::from_rgb(r, g, b)
        };
        Palette {
            theme_id,
            dark: t.dark,
            background: t.canvas,
            table_fill: t.cards,
            border: t.lines,
            selected: t.accent,
            accent: t.accent,
            related: t.related,
            text: t.text,
            type_text: t.muted,
            row_separator: t.lines,
            edge: t.edge,
            pk_icon: t.pk,
            fk_icon: t.accent,
            nullable: t.related,
            card_shadow: t.card_shadow,
            ghost_fill: t.soft,
            ghost_stroke: t.accent,
            watermark: t.related.gamma_multiply(0.63),
            area_default: opaque(t.area_line),
            area_ink: t.area_ink,
            note_fill: t.note_fill,
            note_border: t.note_border,
            note_text: t.note_ink,
            note_strong: t.text,
            note_link: t.accent,
            note_code_bg: Color32::from_black_alpha(if t.dark { 70 } else { 22 }),
            box_fill: t.soft,
            box_stroke: t.accent,
            minimap_fill: t.cards.gamma_multiply(0.92),
            minimap_table: t.edge,
            minimap_view: t.accent,
            finding_warning: t.warning,
            finding_info: t.accent,
            finding_ink: t.accent_ink,
            review_added: t.good,
            review_removed: t.error,
            review_renamed: t.accent,
            review_changed: t.warning,
        }
    }

    /// [`Palette::from_tokens`] for `theme` in light or dark mode.
    pub fn for_theme(theme: ColorTheme, dark: bool) -> Self {
        Palette::from_tokens(tokens(theme, dark), theme.id())
    }

    /// What caches of theme-dependent colours and texts key on.
    pub fn key(&self) -> (&'static str, bool) {
        (self.theme_id, self.dark)
    }

    pub fn note_colors(&self) -> super::notes::NoteColors {
        super::notes::NoteColors {
            text: self.note_text,
            strong: self.note_strong,
            link: self.note_link,
            code_bg: self.note_code_bg,
            weak: self.type_text,
        }
    }
}

/// Parses a stored `#rgb[a]`/`#rrggbb[aa]` color (alpha ignored).
pub fn parse_color(hex: &str) -> Option<Color32> {
    let c = sh_export::Rgba::parse_hex(hex)?;
    Some(Color32::from_rgb(c.r, c.g, c.b))
}

/// The colour a table is drawn in: its own (valid) `TableLayout::color`,
/// else its schema's swatch ([`schema_swatch`], KTD9).
pub fn table_color(explicit: Option<&str>, schema: &str) -> Color32 {
    explicit
        .and_then(parse_color)
        .or_else(|| parse_color(schema_swatch(schema)))
        .unwrap_or(Color32::GRAY)
}

/// The header colours of one table in one theme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TableColors {
    /// The table colour: the header's top stripe.
    pub stripe: Color32,
    /// [`HEADER_TINT`] of the table colour over the card fill.
    pub tint: Color32,
}

impl TableColors {
    pub fn new(color: Color32, palette: &Palette) -> Self {
        TableColors {
            stripe: color,
            tint: palette.table_fill.lerp_to_gamma(color, HEADER_TINT),
        }
    }
}

/// Stroke width in diagram units that stays at least `min_px` screen
/// points wide at `zoom`.
pub fn stroke_width(base: f32, zoom: f32, min_px: f32) -> f32 {
    base.max(min_px / zoom.max(1e-3))
}

/// Per-table drawing state.
#[derive(Debug, Clone, Copy, Default)]
pub struct TableLook {
    pub dim: bool,
    pub selected: bool,
    /// Hovered, or connected to the hovered table.
    pub related: bool,
    /// The table's open findings (schema-lint R9), `None` for none or
    /// while markers are hidden.
    pub marker: Option<FindingMarker>,
    /// The focus table or a path end: an accent outline around the card
    /// (focus-views R1).
    pub marked: bool,
    /// Relationships to tables not on the canvas (KTD12); a "+N" pill at
    /// the header's right edge when above zero.
    pub outside: Option<usize>,
    /// A schema review's removed table (migration-review R13): faded, with
    /// a dotted outline in [`Palette::review_removed`], distinct from the
    /// dashed border of views.
    pub ghost: bool,
}

/// A table's open findings as its header marker shows them: how many, in
/// the colour of the highest severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindingMarker {
    pub count: usize,
    pub severity: Severity,
}

/// Height of a finding marker (a pill).
pub const MARKER_HEIGHT: f32 = 16.0;

/// The count a marker shows ("99+" above 99).
pub fn marker_text(count: usize) -> String {
    if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    }
}

/// Where the marker of a card at `card` with `count` findings goes: a pill
/// on the card's top-right corner, clear of the title. Its width depends
/// only on the count's digits, so hit-testing needs no text layout.
pub fn marker_rect(card: Rect, count: usize) -> Rect {
    let chars = marker_text(count).chars().count() as f32;
    let size = Vec2::new((6.0 * chars + 8.0).max(MARKER_HEIGHT), MARKER_HEIGHT);
    Rect::from_center_size(
        card.right_top() + Vec2::new(-MARKER_HEIGHT / 2.0, 0.0),
        size,
    )
}

fn paint_marker(
    painter: &egui::Painter,
    card: Rect,
    m: FindingMarker,
    palette: &Palette,
    dim: bool,
) {
    let r = marker_rect(card, m.count);
    let fill = match m.severity {
        Severity::Warning => palette.finding_warning,
        Severity::Info => palette.finding_info,
    };
    painter.rect_filled(r, MARKER_HEIGHT / 2.0, fade(fill, dim));
    painter.text(
        r.center(),
        Align2::CENTER_CENTER,
        marker_text(m.count),
        egui::FontId::proportional(10.0),
        fade(palette.finding_ink, dim),
    );
}

/// A schema history badge on a table (history R8). Not colour-only: the
/// badge carries its word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableChangeMark {
    Created,
    Altered,
}

impl TableChangeMark {
    /// The badge's word.
    pub fn text(self) -> &'static str {
        match self {
            TableChangeMark::Created => "created",
            TableChangeMark::Altered => "altered",
        }
    }
}

/// A schema history glyph on a column row (history R8): "+" for added,
/// "~" for renamed or changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnChangeMark {
    Added,
    Changed,
}

impl ColumnChangeMark {
    pub fn glyph(self) -> &'static str {
        match self {
            ColumnChangeMark::Added => "+",
            ColumnChangeMark::Changed => "~",
        }
    }

    /// The glyph's word: "added" or "changed".
    pub fn word(self) -> &'static str {
        match self {
            ColumnChangeMark::Added => "added",
            ColumnChangeMark::Changed => "changed",
        }
    }
}

/// Height of a change badge (a pill).
pub const CHANGE_BADGE_HEIGHT: f32 = 16.0;
/// Diameter of a column's change glyph.
pub const CHANGE_GLYPH_SIZE: f32 = 12.0;

/// Where the change badge of a card at `card` goes: a pill on the card's
/// top edge near the left corner (the finding marker takes the right).
pub fn change_badge_rect(card: Rect, mark: TableChangeMark) -> Rect {
    badge_rect(card, 10.0, mark.text())
}

/// A badge pill holding `text` on the top edge of a card at `card`,
/// starting `left` units from its left side. Its width depends only on
/// the character count, so hit-testing needs no text layout.
pub fn badge_rect(card: Rect, left: f32, text: &str) -> Rect {
    let chars = text.chars().count() as f32;
    Rect::from_min_size(
        card.left_top() + Vec2::new(left, -CHANGE_BADGE_HEIGHT / 2.0),
        Vec2::new(5.5 * chars + 12.0, CHANGE_BADGE_HEIGHT),
    )
}

/// Paints a badge pill at `r` holding `text` on `fill`.
pub fn paint_badge(
    painter: &egui::Painter,
    r: Rect,
    text: &str,
    fill: Color32,
    palette: &Palette,
    dim: bool,
) {
    painter.rect_filled(r, CHANGE_BADGE_HEIGHT / 2.0, fade(fill, dim));
    painter.text(
        r.center(),
        Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(10.0),
        fade(palette.finding_ink, dim),
    );
}

/// Where the change glyph of the column row `row` of a card at `card`
/// goes: a disc on the card's left edge, centred on the row.
pub fn change_glyph_rect(card: Rect, row: Rect) -> Rect {
    Rect::from_center_size(
        Pos2::new(card.left(), row.center().y),
        Vec2::splat(CHANGE_GLYPH_SIZE),
    )
}

/// New things in the accent colour, changed ones in the warning colour.
fn change_fill(palette: &Palette, new: bool) -> Color32 {
    if new {
        palette.accent
    } else {
        palette.finding_warning
    }
}

/// Paints the change badge of a card at `card`.
pub fn paint_change_badge(
    painter: &egui::Painter,
    card: Rect,
    mark: TableChangeMark,
    palette: &Palette,
    dim: bool,
) {
    let r = change_badge_rect(card, mark);
    let fill = change_fill(palette, mark == TableChangeMark::Created);
    paint_badge(painter, r, mark.text(), fill, palette, dim);
}

/// Paints the change glyph of the column row `row` of a card at `card`.
pub fn paint_column_change(
    painter: &egui::Painter,
    card: Rect,
    row: Rect,
    mark: ColumnChangeMark,
    palette: &Palette,
    dim: bool,
) {
    let fill = change_fill(palette, mark == ColumnChangeMark::Added);
    paint_glyph(
        painter,
        change_glyph_rect(card, row),
        mark.glyph(),
        fill,
        palette,
        dim,
    );
}

/// Paints a glyph disc at `r` (a column's change glyph, a relationship
/// line's review glyph).
pub fn paint_glyph(
    painter: &egui::Painter,
    r: Rect,
    glyph: &str,
    fill: Color32,
    palette: &Palette,
    dim: bool,
) {
    painter.circle_filled(r.center(), CHANGE_GLYPH_SIZE / 2.0, fade(fill, dim));
    painter.text(
        r.center(),
        Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(11.0),
        fade(palette.finding_ink, dim),
    );
}

/// Where a relationship line's review glyph goes: a disc on the middle of
/// the polyline (by length). `None` for a line with fewer than two points.
pub fn edge_glyph_rect(e: &EdgeGeometry) -> Option<Rect> {
    let pts: Vec<Pos2> = e.points.iter().map(|p| Pos2::new(p.x, p.y)).collect();
    let segments = || pts.windows(2).map(|w| (w[0], w[1]));
    let total: f32 = segments().map(|(a, b)| a.distance(b)).sum();
    let mut left = total / 2.0;
    for (a, b) in segments() {
        let l = a.distance(b);
        if left <= l {
            let t = if l > 0.0 { left / l } else { 0.0 };
            return Some(Rect::from_center_size(
                a + (b - a) * t,
                Vec2::splat(CHANGE_GLYPH_SIZE),
            ));
        }
        left -= l;
    }
    None
}

/// Gap between a marked card and its accent outline.
const MARK_GAP: f32 = 4.0;

/// The accent outline of a marked card at `card`.
pub fn marked_outline(card: Rect) -> Rect {
    card.expand(MARK_GAP)
}

/// The text of an off-canvas pill ("+3", "+99+" above 99).
pub fn outside_text(count: usize) -> String {
    format!("+{}", marker_text(count))
}

/// Where the off-canvas pill of a card with header `header` goes: inside
/// the header at its right edge, vertically centred. Like
/// [`marker_rect`], its width depends only on the digits.
pub fn outside_pill_rect(header: Rect, count: usize) -> Rect {
    header_pill_rect(header, &outside_text(count))
}

/// A pill holding `text` inside the header `header` at its right edge,
/// vertically centred (off-canvas counts, a review's removed columns).
pub fn header_pill_rect(header: Rect, text: &str) -> Rect {
    let chars = text.chars().count() as f32;
    let height = MARKER_HEIGHT.min(header.height());
    let size = Vec2::new((6.0 * chars + 8.0).max(height), height);
    let center = Pos2::new(header.right() - 4.0 - size.x / 2.0, header.center().y);
    Rect::from_center_size(center, size)
}

/// Paints an outlined pill holding `text` in `color` inside `header`
/// ([`header_pill_rect`]).
pub fn paint_header_pill(
    painter: &egui::Painter,
    header: Rect,
    text: &str,
    color: Color32,
    palette: &Palette,
    dim: bool,
) {
    let r = header_pill_rect(header, text);
    painter.rect_filled(r, r.height() / 2.0, fade(palette.table_fill, dim));
    painter.rect_stroke(
        r,
        r.height() / 2.0,
        Stroke::new(1.0, fade(color, dim)),
        StrokeKind::Inside,
    );
    painter.text(
        r.center(),
        Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(10.0),
        fade(color, dim),
    );
}

fn fade(c: Color32, dim: bool) -> Color32 {
    if dim { c.gamma_multiply(0.3) } else { c }
}

/// How opaque a review ghost's card fill is.
const GHOST_FILL: f32 = 0.55;

/// Draws a rectangle outline as dots (a review ghost), distinct from the
/// dashes of views. Dots grow when zoomed out so the shape count stays
/// bounded.
pub fn dotted_rect(painter: &egui::Painter, r: Rect, stroke: Stroke, zoom: f32) {
    let pts = [
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
    ];
    let dot = 1.5_f32.max(1.0 / zoom.max(1e-3));
    painter.extend(Shape::dashed_line(&pts, stroke, dot, dot * 2.5));
}

/// Draws a rectangle outline as dashes.
pub fn dashed_rect(painter: &egui::Painter, r: Rect, stroke: Stroke, dash: f32) {
    let pts = [
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
    ];
    painter.extend(Shape::dashed_line(&pts, stroke, dash, dash * 0.7));
}

/// A table's elided header and column texts, measured once and reused
/// every frame. Text slots are in diagram units, so the result does not
/// depend on the zoom; the canvas drops it with the geometry (new
/// generation or metrics) and when the theme changes. Filled lazily: the
/// title for [`Lod::Simple`], the column texts only for [`Lod::Full`].
#[derive(Debug, Clone, Default)]
pub struct TableText {
    title: Option<String>,
    /// Bytes of `title` drawn muted: the `schema.` prefix, when it survived
    /// elision.
    title_prefix: usize,
    /// `(name, type label)` per row; the label is [`elide_type`]'s (it keeps
    /// the nullable `?`).
    rows: Option<Vec<(String, String)>>,
}

/// Length of the `schema.` prefix of `t.title`, or 0 for unqualified titles.
fn schema_prefix_len(t: &TableGeometry) -> usize {
    let schema = &t.name.schema;
    let n = schema.len() + 1;
    let qualified = !schema.is_empty()
        && t.title.len() == n + t.name.name.len()
        && t.title.starts_with(schema.as_str())
        && t.title.as_bytes()[n - 1] == b'.';
    if qualified { n } else { 0 }
}

impl TableText {
    /// Measures what `lod` draws and is not cached yet.
    pub fn ensure(&mut self, t: &TableGeometry, lod: Lod, metrics: &dyn TextMetrics) {
        if lod == Lod::Minimal {
            return;
        }
        if self.title.is_none() {
            let width = to_egui(t.title_rect).width();
            let title = elide(&t.title, width, TextStyle::Title, metrics).into_owned();
            let prefix = schema_prefix_len(t);
            self.title_prefix = if prefix > 0 && title.starts_with(&t.title[..prefix]) {
                prefix
            } else {
                0
            };
            self.title = Some(title);
        }
        if lod == Lod::Full && self.rows.is_none() {
            self.rows = Some(
                t.rows
                    .iter()
                    .map(|row| {
                        let name = elide(
                            &row.name,
                            to_egui(row.name_rect).width(),
                            TextStyle::Column,
                            metrics,
                        );
                        let ty = elide_type(
                            &row.data_type,
                            row.nullable,
                            to_egui(row.type_rect).width(),
                            metrics,
                        );
                        (name.into_owned(), ty)
                    })
                    .collect(),
            );
        }
    }

    /// Measured texts for `t` at `lod`.
    pub fn new(t: &TableGeometry, lod: Lod, metrics: &dyn TextMetrics) -> Self {
        let mut text = TableText::default();
        text.ensure(t, lod, metrics);
        text
    }

    /// The elided title and the length of its muted `schema.` prefix.
    pub fn title(&self) -> Option<(&str, usize)> {
        self.title.as_deref().map(|t| (t, self.title_prefix))
    }

    /// The elided `(name, type label)` of row `i`.
    pub fn row(&self, i: usize) -> Option<(&str, &str)> {
        self.rows
            .as_ref()
            .and_then(|r| r.get(i))
            .map(|(n, t)| (n.as_str(), t.as_str()))
    }
}

fn top_radius(r: CornerRadius) -> CornerRadius {
    CornerRadius {
        nw: r.nw,
        ne: r.ne,
        sw: 0,
        se: 0,
    }
}

/// Draws one table card: shadow (full detail), card fill, header tinted
/// with the table colour under a [`STRIPE_HEIGHT`] stripe of it, the title
/// (`schema.` muted, name in ink), key / link icons, column names and type
/// labels (muted; italic for generated columns; the nullable `?` in the
/// related colour). `colors` comes from [`table_color`] and
/// [`TableColors::new`]; `text` holds the elided texts for `lod`
/// ([`TableText::ensure`]).
#[allow(clippy::too_many_arguments)]
pub fn paint_table(
    painter: &egui::Painter,
    t: &TableGeometry,
    palette: &Palette,
    look: TableLook,
    lod: Lod,
    zoom: f32,
    colors: TableColors,
    text: &TableText,
) {
    let dim = look.dim;
    let rect = to_egui(t.rect);
    let header = to_egui(t.header_rect);
    let radius = if lod == Lod::Minimal {
        CornerRadius::ZERO
    } else {
        CornerRadius::same(CARD_RADIUS)
    };
    if lod == Lod::Full && !dim && !look.ghost {
        painter.add(palette.card_shadow.as_shape(rect, radius));
    }
    let fill = if look.ghost {
        palette.table_fill.gamma_multiply(GHOST_FILL)
    } else {
        fade(palette.table_fill, dim)
    };
    painter.rect_filled(rect, radius, fill);
    let header_radius = if t.collapsed {
        radius
    } else {
        top_radius(radius)
    };
    painter.rect_filled(header, header_radius, fade(colors.tint, dim));
    let stripe = Rect::from_min_max(
        header.min,
        Pos2::new(
            header.max.x,
            header.min.y + STRIPE_HEIGHT.min(header.height()),
        ),
    );
    painter.rect_filled(stripe, top_radius(radius), fade(colors.stripe, dim));
    if lod != Lod::Minimal && !t.rows.is_empty() {
        painter.line_segment(
            [header.left_bottom(), header.right_bottom()],
            Stroke::new(1.0, fade(palette.row_separator, dim)),
        );
    }

    let border = if look.selected {
        Stroke::new(stroke_width(2.0, zoom, 1.5), palette.selected)
    } else if look.related {
        Stroke::new(stroke_width(1.5, zoom, 1.0), palette.related)
    } else {
        Stroke::new(stroke_width(1.0, zoom, 0.75), fade(palette.border, dim))
    };
    if look.ghost {
        let stroke = if look.selected || look.related {
            border
        } else {
            Stroke::new(stroke_width(1.5, zoom, 1.0), palette.review_removed)
        };
        dotted_rect(painter, rect, stroke, zoom);
    } else if t.is_view {
        dashed_rect(painter, rect, border, 6.0_f32.max(4.0 / zoom));
    } else {
        painter.rect_stroke(rect, radius, border, StrokeKind::Inside);
    }
    if look.marked {
        let outline = marked_outline(rect);
        let r = if lod == Lod::Minimal {
            CornerRadius::ZERO
        } else {
            CornerRadius::same(CARD_RADIUS + MARK_GAP as u8)
        };
        painter.rect_stroke(
            outline,
            r,
            Stroke::new(stroke_width(2.0, zoom, 1.5), palette.accent),
            StrokeKind::Inside,
        );
    }
    if lod == Lod::Minimal {
        return;
    }
    if let Some(m) = look.marker {
        paint_marker(painter, rect, m, palette, dim);
    }

    // Title, centred in the header below the stripe.
    let title_rect = to_egui(t.title_rect);
    let (title, prefix) = match text.title() {
        Some((title, prefix)) => (title, prefix.min(title.len())),
        None => (t.title.as_str(), 0),
    };
    let font = EguiMetrics::font_id(TextStyle::Title);
    let mut job = LayoutJob::default();
    if prefix > 0 {
        job.append(
            &title[..prefix],
            0.0,
            TextFormat::simple(font.clone(), fade(palette.type_text, dim)),
        );
    }
    job.append(
        &title[prefix..],
        0.0,
        TextFormat::simple(font, fade(palette.text, dim)),
    );
    let galley = painter.layout_job(job);
    let y = title_rect.center().y + STRIPE_HEIGHT / 2.0 - galley.size().y / 2.0;
    painter.galley(
        Pos2::new(title_rect.left(), y),
        galley,
        fade(palette.text, dim),
    );
    // Over the title, which can run under it.
    if let Some(n) = look.outside.filter(|n| *n > 0) {
        paint_header_pill(
            painter,
            header,
            &outside_text(n),
            palette.related,
            palette,
            dim,
        );
    }
    if lod == Lod::Simple {
        return;
    }

    let clip = painter.clip_rect();
    let icon_width = 1.5;
    for (i, row) in t.rows.iter().enumerate() {
        let row_rect = to_egui(row.rect);
        if !row_rect.intersects(clip) {
            continue;
        }
        if i > 0 {
            painter.line_segment(
                [row_rect.left_top(), row_rect.right_top()],
                Stroke::new(1.0, fade(palette.row_separator, dim)),
            );
        }
        let badge = to_egui(row.badge_rect).center();
        if row.is_pk {
            painter.extend(key_icon(
                badge,
                Stroke::new(icon_width, fade(palette.pk_icon, dim)),
            ));
        } else if row.is_fk {
            painter.extend(link_icon(
                badge,
                Stroke::new(icon_width, fade(palette.fk_icon, dim)),
            ));
        }
        let texts = text.row(i);
        let name_rect = to_egui(row.name_rect);
        let name = texts.map_or(row.name.as_str(), |(n, _)| n);
        painter.text(
            name_rect.left_center(),
            Align2::LEFT_CENTER,
            name,
            EguiMetrics::font_id(TextStyle::Column),
            fade(palette.text, dim),
        );
        let label = texts.map_or(row.type_label.as_str(), |(_, ty)| ty);
        paint_type_label(painter, to_egui(row.type_rect), row, label, palette, dim);
    }
}

/// A row's type label, right-aligned in `rect`: muted (italic for a
/// generated column), the nullable mark in [`Palette::nullable`].
fn paint_type_label(
    painter: &egui::Painter,
    rect: Rect,
    row: &ColumnRow,
    label: &str,
    palette: &Palette,
    dim: bool,
) {
    if label.is_empty() {
        return;
    }
    let font = EguiMetrics::font_id(TextStyle::ColumnType);
    let muted = fade(palette.type_text, dim);
    let (head, mark) = match label.strip_suffix(NULLABLE_MARK) {
        Some(head) if row.nullable => (head, true),
        _ => (label, false),
    };
    if !mark && !row.generated {
        painter.text(rect.right_center(), Align2::RIGHT_CENTER, head, font, muted);
        return;
    }
    let mut job = LayoutJob::default();
    if !head.is_empty() {
        let mut format = TextFormat::simple(font.clone(), muted);
        format.italics = row.generated;
        job.append(head, 0.0, format);
    }
    if mark {
        job.append(
            NULLABLE_MARK,
            0.0,
            TextFormat::simple(font, fade(palette.nullable, dim)),
        );
    }
    let galley = painter.layout_job(job);
    let pos = rect.right_center() - Vec2::new(galley.size().x, galley.size().y / 2.0);
    painter.galley(pos, galley, muted);
}

/// A key (primary key) icon, 12 units square, centred on `c`: a ring and a
/// shaft with two teeth.
pub fn key_icon(c: Pos2, stroke: Stroke) -> Vec<Shape> {
    let p = |x: f32, y: f32| c + Vec2::new(x - 6.0, y - 6.0);
    vec![
        Shape::circle_stroke(p(4.0, 6.0), 2.4, stroke),
        Shape::line_segment([p(6.4, 6.0), p(11.0, 6.0)], stroke),
        Shape::line_segment([p(9.4, 6.0), p(9.4, 8.0)], stroke),
        Shape::line_segment([p(11.0, 6.0), p(11.0, 7.6)], stroke),
    ]
}

/// A chain-link (foreign key) icon, 12 units square, centred on `c`: two
/// rounded half-links joined by a short bar.
pub fn link_icon(c: Pos2, stroke: Stroke) -> Vec<Shape> {
    // One half-link in a 12-unit box: (4.2, 5.2) to (3, 6.4), an arc of
    // radius ~1.9 bulging down-left to (5.6, 9), then (6.8, 7.8). The other
    // half is the same turned 180 degrees about the box centre.
    const STEPS: usize = 8;
    let center = Pos2::new(4.64, 7.36);
    let start = Pos2::new(3.0, 6.4);
    let end = Pos2::new(5.6, 9.0);
    let r = (start - center).length();
    let a0 = (start.y - center.y).atan2(start.x - center.x);
    let a1 = (end.y - center.y).atan2(end.x - center.x) - std::f32::consts::TAU;
    let mut half = vec![Pos2::new(4.2, 5.2)];
    for i in 0..=STEPS {
        let a = a0 + (a1 - a0) * i as f32 / STEPS as f32;
        half.push(center + Vec2::new(a.cos(), a.sin()) * r);
    }
    half.push(Pos2::new(6.8, 7.8));
    let mid = Pos2::new(6.0, 6.0);
    let place = |p: &Pos2| c + (*p - mid);
    let turn = |p: &Pos2| c + (mid - *p);
    vec![
        Shape::line_segment(
            [place(&Pos2::new(5.0, 7.0)), place(&Pos2::new(7.0, 5.0))],
            stroke,
        ),
        Shape::line(half.iter().map(place).collect(), stroke),
        Shape::line(half.iter().map(turn).collect(), stroke),
    ]
}

/// Why an edge is drawn emphasized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EdgeEmphasis {
    #[default]
    None,
    /// Touches the hovered table: related colour.
    Hovered,
    /// Touches a selected table: accent colour, 2 units wide.
    Selected,
}

/// How one relationship line is stroked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeLook {
    pub stroke: Stroke,
    /// Nullable foreign key ([`is_nullable_fk`]): dashed.
    pub dashed: bool,
}

/// A nullable foreign key: some FK column may be NULL, so the referenced
/// ("one") end is zero-or-one (`sh_geometry::fk_cardinality`; primary-key
/// columns count as NOT NULL). Drawn dashed, with the open circle marker.
pub fn is_nullable_fk(e: &EdgeGeometry) -> bool {
    e.target_marker.is_optional()
}

/// The stroke and dash style of `e`.
pub fn edge_look(
    e: &EdgeGeometry,
    palette: &Palette,
    emphasis: EdgeEmphasis,
    dim: bool,
    zoom: f32,
) -> EdgeLook {
    let (color, width) = match emphasis {
        EdgeEmphasis::Selected => (palette.accent, stroke_width(2.0, zoom, 1.5)),
        EdgeEmphasis::Hovered => (palette.related, stroke_width(2.0, zoom, 1.5)),
        EdgeEmphasis::None => (fade(palette.edge, dim), stroke_width(1.5, zoom, 0.75)),
    };
    EdgeLook {
        stroke: Stroke::new(width, color),
        dashed: is_nullable_fk(e),
    }
}

/// The bar spanning a composite foreign key's rows on `t` at `anchor`:
/// [`BRACKET_WIDTH`] wide, just outside the border on the anchor's side,
/// from the first to the last of `columns`' rows. `None` unless at least two
/// of the columns have rows (collapsed tables have none).
pub fn bracket_rect(t: &TableGeometry, anchor: &Anchor, columns: &[String]) -> Option<Rect> {
    if anchor.on_border {
        return None;
    }
    let mut found = 0;
    let (mut top, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY);
    for c in columns {
        if let Some(row) = t.row(c) {
            found += 1;
            top = top.min(row.rect.min.y);
            bottom = bottom.max(row.rect.max.y);
        }
    }
    if found < 2 {
        return None;
    }
    let x = anchor.point.x;
    let x2 = x + anchor.side.dir() * BRACKET_WIDTH;
    Some(Rect::from_min_max(
        Pos2::new(x.min(x2), top + 2.0),
        Pos2::new(x.max(x2), bottom - 2.0),
    ))
}

/// The shapes of one relationship line: the polyline (dashed for nullable
/// foreign keys), and at [`Lod::Full`] its cardinality markers and the
/// composite-key `brackets` (source end, target end).
#[allow(clippy::too_many_arguments)]
pub fn edge_shapes(
    e: &EdgeGeometry,
    look: EdgeLook,
    palette: &Palette,
    lod: Lod,
    zoom: f32,
    marker_size: f32,
    brackets: [Option<Rect>; 2],
) -> Vec<Shape> {
    let stroke = look.stroke;
    let mut shapes = Vec::new();
    let pts: Vec<Pos2> = e.points.iter().map(|p| Pos2::new(p.x, p.y)).collect();
    if pts.len() >= 2 {
        if look.dashed {
            // Dashes grow when zoomed out so the shape count stays bounded.
            let dash = 5.0_f32.max(3.0 / zoom.max(1e-3));
            let gap = 4.0_f32.max(2.4 / zoom.max(1e-3));
            shapes.extend(Shape::dashed_line(&pts, stroke, dash, gap));
        } else {
            shapes.push(Shape::line(pts, stroke));
        }
    }
    if lod == Lod::Full {
        let bg = palette.background;
        marker_shapes(
            &mut shapes,
            &e.source_anchor,
            e.source_marker,
            marker_size,
            stroke,
            bg,
        );
        marker_shapes(
            &mut shapes,
            &e.target_anchor,
            e.target_marker,
            marker_size,
            stroke,
            bg,
        );
        for r in brackets.into_iter().flatten() {
            shapes.push(Shape::rect_filled(r, CornerRadius::same(1), stroke.color));
        }
    }
    shapes
}

/// Crow's-foot notation at `anchor`, extending `size` outward (same shapes
/// as the SVG export; hollow circles are filled with `background`): `ExactlyOne` two bars, `ZeroOrOne` bar + circle,
/// `Many` crow's foot, `ZeroOrMany` crow's foot + circle.
fn marker_shapes(
    out: &mut Vec<Shape>,
    anchor: &Anchor,
    card: Cardinality,
    size: f32,
    stroke: Stroke,
    background: Color32,
) {
    let d = anchor.side.dir();
    let (x, y) = (anchor.point.x, anchor.point.y);
    let half = size / 2.0;
    let radius = size * 0.22;
    let bar = |out: &mut Vec<Shape>, offset: f32| {
        let bx = x + d * offset;
        out.push(Shape::line_segment(
            [Pos2::new(bx, y - half * 0.8), Pos2::new(bx, y + half * 0.8)],
            stroke,
        ));
    };
    let crow = |out: &mut Vec<Shape>| {
        let tip = Pos2::new(x + d * size, y);
        out.push(Shape::line_segment([Pos2::new(x, y - half), tip], stroke));
        out.push(Shape::line_segment([Pos2::new(x, y + half), tip], stroke));
    };
    let circle = |out: &mut Vec<Shape>, cx: f32| {
        out.push(Shape::Circle(egui::epaint::CircleShape {
            center: Pos2::new(cx, y),
            radius,
            fill: background,
            stroke,
        }));
    };
    match card {
        Cardinality::ExactlyOne => {
            bar(out, size * 0.35);
            bar(out, size * 0.7);
        }
        Cardinality::ZeroOrOne => {
            bar(out, size * 0.3);
            circle(out, x + d * (size * 0.72));
        }
        Cardinality::Many => crow(out),
        Cardinality::ZeroOrMany => {
            crow(out);
            circle(out, x + d * (size + radius + 1.0));
        }
    }
}

/// Font size of area labels (diagram family).
pub const AREA_LABEL_SIZE: f32 = 15.0;

/// Draws an area (behind tables): translucent fill, border, label bar.
/// `color` is the area's stored color, parsed ([`parse_color`]).
#[allow(clippy::too_many_arguments)]
pub fn paint_area(
    painter: &egui::Painter,
    rect: Rect,
    label: &str,
    color: Option<Color32>,
    palette: &Palette,
    selected: bool,
    lod: Lod,
    zoom: f32,
) {
    let base = color.unwrap_or(palette.area_default);
    let fill_alpha = if palette.dark { 0.16 } else { 0.10 };
    painter.rect_filled(rect, CornerRadius::same(8), base.gamma_multiply(fill_alpha));
    let stroke = if selected {
        Stroke::new(stroke_width(2.0, zoom, 1.5), palette.selected)
    } else {
        Stroke::new(stroke_width(1.25, zoom, 0.75), base.gamma_multiply(0.7))
    };
    painter.rect_stroke(rect, CornerRadius::same(8), stroke, StrokeKind::Inside);
    let bar = label_rect(rect);
    painter.rect_filled(
        bar,
        CornerRadius {
            nw: 8,
            ne: 8,
            sw: 0,
            se: 0,
        },
        base.gamma_multiply(fill_alpha * 1.8),
    );
    if lod != Lod::Minimal && !label.is_empty() {
        let text_color = if color.is_none() {
            palette.area_ink
        } else if palette.dark {
            base.lerp_to_gamma(Color32::WHITE, 0.55)
        } else {
            base.lerp_to_gamma(Color32::BLACK, 0.45)
        };
        let clipped = painter.with_clip_rect(bar.intersect(painter.clip_rect()));
        clipped.text(
            bar.left_center() + Vec2::new(10.0, 0.0),
            Align2::LEFT_CENTER,
            label,
            egui::FontId::new(AREA_LABEL_SIZE, diagram_family()),
            text_color,
        );
    }
    if selected {
        paint_resize_handle(painter, rect, palette.selected, zoom);
    }
}

/// Three diagonal strokes in the bottom-right corner.
pub fn paint_resize_handle(painter: &egui::Painter, rect: Rect, color: Color32, zoom: f32) {
    let h = handle_rect(rect);
    let stroke = Stroke::new(stroke_width(1.25, zoom, 1.0), color);
    for f in [0.25, 0.55, 0.85] {
        let off = h.width() * f;
        painter.line_segment(
            [
                Pos2::new(h.max.x - off, h.max.y - 2.0),
                Pos2::new(h.max.x - 2.0, h.max.y - off),
            ],
            stroke,
        );
    }
}

/// Draws a ghost (arrangement preview) for one table.
pub fn paint_ghost(
    painter: &egui::Painter,
    rect: Rect,
    title: &str,
    palette: &Palette,
    lod: Lod,
    zoom: f32,
    metrics: &dyn TextMetrics,
) {
    painter.rect_filled(rect, CornerRadius::same(4), palette.ghost_fill);
    dashed_rect(
        painter,
        rect,
        Stroke::new(stroke_width(1.5, zoom, 1.0), palette.ghost_stroke),
        6.0_f32.max(4.0 / zoom),
    );
    if lod != Lod::Minimal {
        let w = rect.width() - 20.0;
        let t = elide(title, w, TextStyle::Title, metrics);
        painter.text(
            rect.left_top() + Vec2::new(10.0, 16.0),
            Align2::LEFT_CENTER,
            t,
            EguiMetrics::font_id(TextStyle::Title),
            palette.ghost_stroke,
        );
    }
}

pub fn to_egui(r: sh_geometry::Rect) -> Rect {
    Rect::from_min_max(Pos2::new(r.min.x, r.min.y), Pos2::new(r.max.x, r.max.y))
}

pub fn to_geo(r: Rect) -> sh_geometry::Rect {
    sh_geometry::Rect::new(
        sh_geometry::Point::new(r.min.x, r.min.y),
        sh_geometry::Point::new(r.max.x, r.max.y),
    )
}
