//! SVG export of the diagram (KTD14), drawn from `sh-geometry` with [`ResvgMetrics`].
//!
//! Draw order: background, areas, relationship lines (with cardinality markers),
//! tables, notes. All user text (table/column names, types, area labels, note text)
//! is sanitized and XML-escaped through [`XmlText`]; it never appears in attributes.
//! Note text is plain text: markdown is not rendered, so no links or images are
//! emitted. Column types are drawn in the bundled monospace face (Hack, KTD3): their
//! `<text>` elements carry `font-family="Hack, monospace"` and `font-weight="400"`;
//! everything else inherits the root's Ubuntu Light. Output is deterministic: sorted
//! attributes (by the `svg` crate), numbers with at most two decimals, iteration in
//! model order.
//!
//! [`export_svg_decorated`] adds [`Decorations`] (migration-review U7): marked and
//! ghost tables, marked and extra (ghost) edges, edge labels and a legend below the
//! content. Table geometry is unchanged; with no decorations the output is the same
//! bytes as [`export_svg`].
//!
//! [`SvgOptions::hooks`] (viewer/CLI plan, KTD8) adds what the HTML viewer styles and
//! links to: every attribute painted with a palette colour gets the class
//! `<attr>-<role>` ([`Role::name`]), and table groups get the ids `t0`, `t1`, ... in
//! geometry order. User colours, decoration tones and an explicit background stay
//! unclassed. Off by default, so the output is unchanged for every other caller.

use std::collections::BTreeSet;

use ::svg::Document;
use ::svg::Node;
use ::svg::node::element::{Circle, Element, Group, Path, Rectangle, Style};
use sh_geometry::{
    Anchor, Cardinality, ColumnRow, DiagramGeometry, ELLIPSIS, EdgeGeometry, GeometryStyle, Point,
    Rect, Size, TableGeometry, TextMetrics, TextStyle, elide, elide_type,
};
use sh_model::{Area, DiagramDoc, Note, QualifiedName, SchemaModel};

use crate::color::{Palette, Rgba, Role, Theme};
use crate::decor::{
    ColumnDecoration, Decorations, EdgeDecoration, EdgeKey, LegendRow, Swatch, TableBadge,
    TableDecoration,
};
use crate::font_metrics::{DiagramFace, FONT_WEIGHT, MONO_FONT_WEIGHT, ResvgMetrics};
use crate::xml::{XmlText, num};

/// Corner radius of table boxes.
const TABLE_RADIUS: f32 = 6.0;
/// Corner radius of areas.
const AREA_RADIUS: f32 = 8.0;
/// Corner radius of notes.
const NOTE_RADIUS: f32 = 4.0;
/// Inner padding of areas (label) and notes (text).
const BOX_PADDING: f32 = 10.0;
/// Fill opacity applied to an area's color.
const AREA_FILL_OPACITY: f32 = 0.10;
const EDGE_WIDTH: f32 = 1.5;
/// Stroke width of decorated table borders and relationship lines.
const DECOR_STROKE: f32 = 2.5;
/// Ghost table border: dotted, distinct from views' `6 4` dash.
const GHOST_DASH: &str = "2 3";
/// Ghost relationship line.
const GHOST_EDGE_DASH: &str = "5 4";
const GHOST_OPACITY: f32 = 0.7;
const DIM_OPACITY: f32 = 0.35;
/// Alpha of a marked column row's tint.
const ROW_TINT_ALPHA: u8 = 0x33;
/// Gap between a table's top and its caption line, and between a table's left
/// edge and its column glyphs.
const CAPTION_GAP: f32 = 4.0;
/// Gap between caption items, and between the header count and the title.
const ITEM_GAP: f32 = 6.0;
/// Horizontal padding inside a caption badge.
const BADGE_PADDING: f32 = 4.0;
const BADGE_RADIUS: f32 = 3.0;
/// Gap between the content and the legend box.
const LEGEND_GAP: f32 = 16.0;
/// Extra space between legend rows.
const LEGEND_ROW_GAP: f32 = 6.0;
/// Width of a legend swatch, and the gap after it.
const SWATCH_WIDTH: f32 = 24.0;
const SWATCH_GAP: f32 = 8.0;
/// Family list written on the root element: the bundled family first.
const FONT_STACK: &str = "Ubuntu, sans-serif";
/// Family list of column type text: the bundled monospace family first.
const MONO_FONT_STACK: &str = "Hack, monospace";

/// What to export and how.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgOptions {
    /// `None`: the whole diagram. `Some(set)`: only these tables, the relationship
    /// lines between them, notes attached to any of them, and areas that overlap them
    /// or that they are assigned to.
    pub selection: Option<BTreeSet<QualifiedName>>,
    pub theme: Theme,
    /// Background fill; `None` leaves the SVG transparent.
    pub background: Option<Rgba>,
    /// Margin around the content, in diagram units.
    pub padding: f32,
    /// Embed the bundled fonts (Ubuntu Light and Hack) as base64 `@font-face` rules
    /// (about 900 KB) so browsers render the exact faces the layout was measured
    /// with. resvg ignores them (it uses the bundled fonts directly).
    pub embed_font: bool,
    /// Geometry style; must match the canvas' style for identical sizes.
    pub style: GeometryStyle,
    /// Theme hooks for the HTML viewer: a role class (`fill-table-fill`,
    /// `stroke-edge`, ...) on every palette-painted attribute and ids `t<n>` on
    /// table groups in geometry order. See the module docs.
    pub hooks: bool,
}

impl Default for SvgOptions {
    fn default() -> Self {
        SvgOptions {
            selection: None,
            theme: Theme::Light,
            background: None,
            padding: 24.0,
            embed_font: false,
            style: GeometryStyle::default(),
            hooks: false,
        }
    }
}

/// Renders `doc` over `schema` as an SVG document (UTF-8 text, LF line endings).
pub fn export_svg(schema: &SchemaModel, doc: &DiagramDoc, options: &SvgOptions) -> String {
    export_svg_with_metrics(schema, doc, options, &ResvgMetrics::new())
}

/// [`export_svg`] with a caller-owned metrics instance (reuse it across exports).
pub fn export_svg_with_metrics(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    options: &SvgOptions,
    metrics: &ResvgMetrics,
) -> String {
    render(schema, doc, options, None, metrics)
}

/// [`export_svg`] with `decorations` drawn over the diagram (marks, ghost styling,
/// extra edges and a legend). Table geometry is the same as without them.
pub fn export_svg_decorated(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    options: &SvgOptions,
    decorations: &Decorations,
) -> String {
    export_svg_decorated_with_metrics(schema, doc, options, decorations, &ResvgMetrics::new())
}

/// [`export_svg_decorated`] with a caller-owned metrics instance.
pub fn export_svg_decorated_with_metrics(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    options: &SvgOptions,
    decorations: &Decorations,
    metrics: &ResvgMetrics,
) -> String {
    render(schema, doc, options, Some(decorations), metrics)
}

fn render(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    options: &SvgOptions,
    decor: Option<&Decorations>,
    metrics: &ResvgMetrics,
) -> String {
    let extra = decor.map_or(&[][..], |d| &d.extra_edges[..]);
    let geometry =
        DiagramGeometry::build_with_extra_edges(schema, doc, metrics, &options.style, extra);
    render_geometry(&geometry, doc, options, decor, metrics)
}

/// Draws an already built `geometry` of `doc` (the HTML viewer shares one
/// geometry between the SVG and its schema index).
pub(crate) fn render_geometry(
    geometry: &DiagramGeometry,
    doc: &DiagramDoc,
    options: &SvgOptions,
    decor: Option<&Decorations>,
    metrics: &ResvgMetrics,
) -> String {
    let palette = options.theme.palette();
    let selected = |name: &QualifiedName| {
        options
            .selection
            .as_ref()
            .is_none_or(|set| set.contains(name))
    };

    let tables: Vec<&TableGeometry> = geometry
        .tables
        .iter()
        .filter(|t| selected(&t.name))
        .collect();
    let edges: Vec<&EdgeGeometry> = geometry
        .edges
        .iter()
        .filter(|e| selected(&e.source) && selected(&e.target))
        .collect();
    let areas: Vec<(&String, &Area)> = doc
        .areas
        .iter()
        .filter(|(id, area)| match &options.selection {
            None => true,
            Some(_) => tables.iter().any(|t| {
                let assigned = doc
                    .table(&t.name)
                    .and_then(|l| l.area.as_ref())
                    .is_some_and(|a| a == *id);
                assigned || overlaps(&t.rect, &area_rect(area))
            }),
        })
        .collect();
    let notes: Vec<&Note> = doc
        .notes
        .values()
        .filter(|note| match &options.selection {
            None => true,
            Some(set) => note.tables.iter().any(|t| set.contains(t)),
        })
        .collect();

    let painter = Painter {
        metrics,
        palette: &palette,
        style: &options.style,
        theme: options.theme,
        decor,
        hooks: options.hooks,
    };

    let content = tables
        .iter()
        .map(|t| t.rect)
        .chain(edges.iter().map(|e| e.bounds))
        .chain(areas.iter().map(|(_, a)| area_rect(a)))
        .chain(notes.iter().map(|n| note_rect(n)))
        .chain(tables.iter().filter_map(|t| painter.decor_bounds(t)))
        .reduce(|a, b| a.union(&b));
    let legend = decor
        .filter(|d| !d.legend.is_empty())
        .map(|d| painter.legend_layout(&d.legend, content));
    let content = content
        .into_iter()
        .chain(legend.as_ref().map(|l| l.rect))
        .reduce(|a, b| a.union(&b))
        .unwrap_or(Rect::new(Point::ZERO, Point::ZERO));
    let pad = if options.padding.is_finite() {
        options.padding.max(0.0)
    } else {
        0.0
    };
    let view = Rect::new(
        Point::new((content.min.x - pad).floor(), (content.min.y - pad).floor()),
        Point::new((content.max.x + pad).ceil(), (content.max.y + pad).ceil()),
    );
    let (w, h) = (view.width().max(1.0), view.height().max(1.0));

    let mut document = Document::new()
        .set("width", num(w))
        .set("height", num(h))
        .set(
            "viewBox",
            format!(
                "{} {} {} {}",
                num(view.min.x),
                num(view.min.y),
                num(w),
                num(h)
            ),
        )
        .set("font-family", FONT_STACK)
        .set("font-weight", FONT_WEIGHT.to_string())
        .set("xml:space", "preserve");

    if options.embed_font {
        document.append(Style::new(font_face_css()));
    }

    if let Some(bg) = options.background {
        let mut rect = rect_el(view.min.x, view.min.y, w, h);
        paint(&mut rect, "fill", bg);
        document.append(rect);
    }

    let mut areas_group = Group::new().set("class", "areas");
    for (_, area) in &areas {
        areas_group.append(painter.area(area));
    }
    document.append(areas_group);

    let mut edges_group = Group::new().set("class", "relationships");
    for edge in &edges {
        edges_group.append(painter.edge(edge));
    }
    document.append(edges_group);

    let mut tables_group = Group::new().set("class", "tables");
    for (i, table) in tables.iter().enumerate() {
        tables_group.append(painter.table(table, i));
    }
    document.append(tables_group);

    let labels: Vec<Group> = edges.iter().filter_map(|e| painter.edge_label(e)).collect();
    if !labels.is_empty() {
        let mut group = Group::new().set("class", "edge-labels");
        for label in labels {
            group.append(label);
        }
        document.append(group);
    }

    let mut notes_group = Group::new().set("class", "notes");
    for note in &notes {
        notes_group.append(painter.note(note));
    }
    document.append(notes_group);

    if let (Some(legend), Some(d)) = (&legend, decor) {
        document.append(painter.legend(legend, &d.legend));
    }

    let mut out = document.to_string();
    out.push('\n');
    out
}

/// The id of the `index`-th drawn table's group with hooks on; the viewer's
/// index links to it.
pub(crate) fn table_id(index: usize) -> String {
    format!("t{index}")
}

fn area_rect(a: &Area) -> Rect {
    Rect::from_min_size(
        Point::new(a.x as f32, a.y as f32),
        Size::new(a.w.max(0) as f32, a.h.max(0) as f32),
    )
}

fn note_rect(n: &Note) -> Rect {
    Rect::from_min_size(
        Point::new(n.x as f32, n.y as f32),
        Size::new(n.w.max(0) as f32, n.h.max(0) as f32),
    )
}

/// Closed-rectangle overlap (touching counts).
fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.min.x <= b.max.x && b.min.x <= a.max.x && a.min.y <= b.max.y && b.min.y <= a.max.y
}

/// An empty `<text>` element at `(x, y)` in `style` and `color`.
fn text_el(x: f32, y: f32, style: TextStyle, color: impl Into<Ink>) -> Element {
    let mut el = Element::new("text");
    el.assign("x", num(x));
    el.assign("y", num(y));
    el.assign("font-size", num(style.font_size()));
    if DiagramFace::of(style) == DiagramFace::Mono {
        el.assign("font-family", MONO_FONT_STACK);
        el.assign("font-weight", MONO_FONT_WEIGHT.to_string());
    }
    paint(&mut el, "fill", color);
    el
}

fn rect_el(x: f32, y: f32, w: f32, h: f32) -> Rectangle {
    Rectangle::new()
        .set("x", num(x))
        .set("y", num(y))
        .set("width", num(w.max(0.0)))
        .set("height", num(h.max(0.0)))
}

/// A colour to paint with, and its palette role when hooks are on.
#[derive(Clone, Copy)]
struct Ink {
    color: Rgba,
    role: Option<Role>,
}

impl Ink {
    fn with_alpha(self, a: u8) -> Ink {
        Ink {
            color: self.color.with_alpha(a),
            ..self
        }
    }
}

impl From<Rgba> for Ink {
    fn from(color: Rgba) -> Ink {
        Ink { color, role: None }
    }
}

/// Sets `attr` (e.g. `fill`, `stroke`) to the colour, plus `attr-opacity` when it
/// is not opaque, and appends the role class `<attr>-<role>` when it has a role.
fn paint<N: Node>(node: &mut N, attr: &str, ink: impl Into<Ink>) {
    let Ink { color, role } = ink.into();
    node.assign(attr, color.to_hex());
    if color.a != 0xff {
        node.assign(format!("{attr}-opacity"), num(color.opacity()));
    }
    if let Some(role) = role {
        let class = format!("{attr}-{}", role.name());
        let class = match node.get_attributes().and_then(|a| a.get("class")) {
            Some(existing) => format!("{existing} {class}"),
            None => class,
        };
        node.assign("class", class);
    }
}

/// Parses a user color from the diagram file; invalid values fall back to `None`
/// (they never reach an attribute verbatim).
fn user_color(color: Option<&String>) -> Option<Rgba> {
    color.and_then(|c| Rgba::parse_hex(c))
}

struct Painter<'a> {
    metrics: &'a ResvgMetrics,
    palette: &'a Palette,
    style: &'a GeometryStyle,
    theme: Theme,
    decor: Option<&'a Decorations>,
    hooks: bool,
}

impl Painter<'_> {
    /// The palette colour of `role`, carrying the role when hooks are on.
    fn ink(&self, role: Role) -> Ink {
        Ink {
            color: self.palette.color(role),
            role: self.hooks.then_some(role),
        }
    }

    /// A single-line `<text>`; `content` is sanitized and escaped by [`XmlText`].
    fn text(&self, x: f32, y: f32, style: TextStyle, color: Ink, content: &str) -> Element {
        let mut el = text_el(x, y, style, color);
        el.append(XmlText::new(content));
        el
    }

    /// Decoration text in a sans style, anchored at `x` like `text-anchor`. Runs of
    /// characters only Hack has are separate `<text>` elements set in Hack (resvg
    /// would draw the whole element in the fallback face), placed by their measured
    /// widths, so the text is drawn as [`Painter::width`] measures it.
    #[allow(clippy::too_many_arguments)]
    fn decor_text(
        &self,
        g: &mut Group,
        x: f32,
        y: f32,
        style: TextStyle,
        color: impl Into<Ink>,
        content: &str,
        anchor: TextAnchor,
    ) {
        let color = color.into();
        let line = crate::xml::sanitize_line(content);
        let runs = self.metrics.sans_runs(&line);
        if runs.iter().all(|(face, _)| *face == DiagramFace::Sans) {
            let mut el = self.text(x, y, style, color, content);
            if let Some(a) = anchor.attr() {
                el.assign("text-anchor", a);
            }
            g.append(el);
            return;
        }
        let mut at = x - anchor.share() * self.width(content, style);
        for (face, run) in runs {
            let mut el = text_el(at, y, style, color);
            if face == DiagramFace::Mono {
                el.assign("font-family", MONO_FONT_STACK);
                el.assign("font-weight", MONO_FONT_WEIGHT.to_string());
            }
            el.append(XmlText::new(run));
            g.append(el);
            at += self.metrics.advance_in(face, run, style.font_size());
        }
    }

    /// Baseline for text vertically centered in `rect`.
    fn baseline(&self, rect: &Rect, style: TextStyle) -> f32 {
        rect.center().y + self.metrics.baseline_offset(style)
    }

    /// Table `t`, the `index`-th drawn (its id with hooks).
    fn table(&self, t: &TableGeometry, index: usize) -> Group {
        let header_color = user_color(t.color.as_ref());
        let header_fill = header_color.map_or(self.ink(Role::HeaderFill), Ink::from);
        let title_color = match header_color {
            Some(c) => c.contrasting_text().into(),
            None => self.ink(Role::TitleText),
        };
        let r = TABLE_RADIUS
            .min(t.rect.width() / 2.0)
            .min(t.rect.height() / 2.0);

        let dec = self.decor.and_then(|d| d.tables.get(&t.name));
        let mut class = String::from(if t.is_view { "view" } else { "table" });
        let mut opacity = None;
        match dec {
            Some(d) => {
                if d.ghost {
                    class.push_str(" ghost");
                    opacity = Some(GHOST_OPACITY);
                }
                class.push(' ');
                class.push_str(d.tone.class());
            }
            None if self.dims() => {
                class.push_str(" dimmed");
                opacity = Some(DIM_OPACITY);
            }
            None => {}
        }
        let mut g = Group::new().set("class", class);
        if self.hooks {
            g.assign("id", table_id(index));
        }
        if let Some(o) = opacity {
            g.assign("opacity", num(o));
        }

        // Body.
        let mut body =
            rect_el(t.rect.min.x, t.rect.min.y, t.rect.width(), t.rect.height()).set("rx", num(r));
        paint(&mut body, "fill", self.ink(Role::TableFill));
        g.append(body);

        // Tints of marked column rows, under their text.
        for (row, c) in self.marked_rows(t, dec) {
            let mut el = rect_el(
                row.rect.min.x,
                row.rect.min.y,
                row.rect.width(),
                row.rect.height(),
            );
            paint(
                &mut el,
                "fill",
                c.tone.color(self.theme).with_alpha(ROW_TINT_ALPHA),
            );
            g.append(el);
        }

        // Header: rounded top corners; fully rounded when collapsed.
        let hr = t.header_rect;
        let mut header = if t.collapsed || t.rows.is_empty() {
            Path::new().set("d", rounded_rect_path(&hr, r))
        } else {
            Path::new().set("d", top_rounded_path(&hr, r))
        };
        paint(&mut header, "fill", header_fill);
        g.append(header);

        let count = dec.and_then(|d| d.header_count.as_deref());
        let count_w = count.map_or(0.0, |c| self.width(c, TextStyle::Small) + ITEM_GAP);
        let title = elide(
            &t.title,
            (t.title_rect.width() - count_w).max(0.0),
            TextStyle::Title,
            self.metrics,
        );
        g.append(self.text(
            t.title_rect.min.x,
            self.baseline(&t.header_rect, TextStyle::Title),
            TextStyle::Title,
            title_color,
            &title,
        ));
        if let Some(count) = count {
            self.decor_text(
                &mut g,
                t.title_rect.max.x,
                self.baseline(&t.header_rect, TextStyle::Small),
                TextStyle::Small,
                title_color,
                count,
                TextAnchor::End,
            );
        }

        if !t.rows.is_empty() {
            let mut sep = Path::new().set(
                "d",
                format!("M{} {}H{}", num(hr.min.x), num(hr.max.y), num(hr.max.x)),
            );
            paint(&mut sep, "stroke", self.ink(Role::TableBorder));
            g.append(sep);
        }

        let mut separators = String::new();
        for (i, row) in t.rows.iter().enumerate() {
            if i > 0 {
                separators.push_str(&format!(
                    "M{} {}H{}",
                    num(row.rect.min.x + 1.0),
                    num(row.rect.min.y),
                    num(row.rect.max.x - 1.0)
                ));
            }
            let badge = if row.is_pk {
                Some(("PK", self.ink(Role::PkBadge)))
            } else if row.is_fk {
                Some(("FK", self.ink(Role::FkBadge)))
            } else {
                None
            };
            if let Some((label, color)) = badge {
                let mut el = self.text(
                    row.badge_rect.center().x,
                    self.baseline(&row.badge_rect, TextStyle::Small),
                    TextStyle::Small,
                    color,
                    label,
                );
                el.assign("text-anchor", "middle");
                g.append(el);
            }
            let name = elide(
                &row.name,
                row.name_rect.width(),
                TextStyle::Column,
                self.metrics,
            );
            g.append(self.text(
                row.name_rect.min.x,
                self.baseline(&row.rect, TextStyle::Column),
                TextStyle::Column,
                self.ink(Role::Text),
                &name,
            ));
            // `type?` for nullable columns, as on the canvas (same width).
            let data_type = elide_type(
                &row.data_type,
                row.nullable,
                row.type_rect.width(),
                self.metrics,
            );
            if !data_type.is_empty() {
                let mut el = self.text(
                    row.type_rect.max.x,
                    self.baseline(&row.rect, TextStyle::ColumnType),
                    TextStyle::ColumnType,
                    self.ink(Role::TypeText),
                    &data_type,
                );
                el.assign("text-anchor", "end");
                g.append(el);
            }
        }
        if !separators.is_empty() {
            let mut el = Path::new().set("d", separators);
            paint(&mut el, "stroke", self.ink(Role::RowSeparator));
            g.append(el);
        }

        // Border last, over the header's edges.
        let mut border = rect_el(t.rect.min.x, t.rect.min.y, t.rect.width(), t.rect.height())
            .set("rx", num(r))
            .set("fill", "none");
        match dec {
            Some(d) => {
                paint(&mut border, "stroke", d.tone.color(self.theme));
                border.assign("stroke-width", num(DECOR_STROKE));
            }
            None => paint(&mut border, "stroke", self.ink(Role::TableBorder)),
        }
        if dec.is_some_and(|d| d.ghost) {
            border.assign("stroke-dasharray", GHOST_DASH);
        } else if t.is_view {
            border.assign("stroke-dasharray", "6 4");
        }
        g.append(border);

        if let Some(d) = dec {
            self.table_marks(&mut g, t, d);
        }
        g
    }

    fn dims(&self) -> bool {
        self.decor.is_some_and(|d| d.dim_undecorated)
    }

    /// Width of decoration text in a sans style as [`Painter::decor_text`] draws it.
    fn width(&self, text: &str, style: TextStyle) -> f32 {
        let line = crate::xml::sanitize_line(text);
        self.metrics
            .sans_runs(&line)
            .into_iter()
            .map(|(face, run)| self.metrics.advance_in(face, run, style.font_size()))
            .sum()
    }

    /// The drawn rows of `t` that `dec` marks.
    fn marked_rows<'t>(
        &self,
        t: &'t TableGeometry,
        dec: Option<&'t TableDecoration>,
    ) -> impl Iterator<Item = (&'t ColumnRow, &'t ColumnDecoration)> {
        t.rows
            .iter()
            .filter_map(move |row| Some((row, dec?.columns.get(&row.name)?)))
    }

    /// The caption line above `t`: the caption's left edge and each badge's box.
    fn caption_line<'d>(
        &self,
        t: &TableGeometry,
        d: &'d TableDecoration,
    ) -> Option<CaptionLine<'d>> {
        if d.caption.is_empty() && d.badges.is_empty() {
            return None;
        }
        let line_h = self.metrics.line_height(TextStyle::Small);
        let top = t.rect.min.y - CAPTION_GAP - line_h;
        let mut x = t.rect.min.x;
        let caption = (!d.caption.is_empty()).then(|| {
            let at = x;
            x += self.width(&d.caption, TextStyle::Small) + ITEM_GAP;
            at
        });
        let badges = d
            .badges
            .iter()
            .map(|b| {
                let w = self.width(&b.text, TextStyle::Small) + 2.0 * BADGE_PADDING;
                let rect = Rect::from_min_size(Point::new(x, top), Size::new(w, line_h));
                x += w + ITEM_GAP;
                (rect, b)
            })
            .collect();
        Some(CaptionLine {
            rect: Rect::new(
                Point::new(t.rect.min.x, top),
                Point::new(x - ITEM_GAP, top + line_h),
            ),
            caption,
            badges,
        })
    }

    /// Glyph boxes of the marked rows, just left of `t`.
    fn glyph_boxes<'t>(
        &'t self,
        t: &'t TableGeometry,
        dec: &'t TableDecoration,
    ) -> impl Iterator<Item = (Rect, &'t ColumnDecoration)> + 't {
        self.marked_rows(t, Some(dec))
            .filter(|(_, c)| !c.glyph.is_empty())
            .map(move |(row, c)| {
                let right = t.rect.min.x - CAPTION_GAP;
                let w = self.width(&c.glyph, TextStyle::Small);
                let rect = Rect::new(
                    Point::new(right - w, row.rect.min.y),
                    Point::new(right, row.rect.max.y),
                );
                (rect, c)
            })
    }

    /// What a table's decoration draws outside its box (caption line, glyphs).
    fn decor_bounds(&self, t: &TableGeometry) -> Option<Rect> {
        let d = self.decor?.tables.get(&t.name)?;
        self.caption_line(t, d)
            .map(|c| c.rect)
            .into_iter()
            .chain(self.glyph_boxes(t, d).map(|(r, _)| r))
            .reduce(|a, b| a.union(&b))
    }

    /// Caption, badges and column glyphs of a decorated table.
    fn table_marks(&self, g: &mut Group, t: &TableGeometry, d: &TableDecoration) {
        if let Some(line) = self.caption_line(t, d) {
            if let Some(x) = line.caption {
                self.decor_text(
                    g,
                    x,
                    self.baseline(&line.rect, TextStyle::Small),
                    TextStyle::Small,
                    d.tone.color(self.theme),
                    &d.caption,
                    TextAnchor::Start,
                );
            }
            for (rect, b) in &line.badges {
                let color = b.tone.color(self.theme);
                let mut el = rect_el(rect.min.x, rect.min.y, rect.width(), rect.height())
                    .set("rx", num(BADGE_RADIUS))
                    .set("fill", "none");
                paint(&mut el, "stroke", color);
                g.append(el);
                self.decor_text(
                    g,
                    rect.center().x,
                    self.baseline(rect, TextStyle::Small),
                    TextStyle::Small,
                    color,
                    &b.text,
                    TextAnchor::Middle,
                );
            }
        }
        for (rect, c) in self.glyph_boxes(t, d) {
            self.decor_text(
                g,
                rect.max.x,
                self.baseline(&rect, TextStyle::Small),
                TextStyle::Small,
                c.tone.color(self.theme),
                &c.glyph,
                TextAnchor::End,
            );
        }
    }

    fn edge_decor(&self, e: &EdgeGeometry) -> Option<&EdgeDecoration> {
        self.decor?.edges.get(&EdgeKey::of(e))
    }

    fn edge(&self, e: &EdgeGeometry) -> Group {
        let dec = self.edge_decor(e);
        let (class, stroke, width) = match dec {
            Some(d) => (
                format!(
                    "relationship {}{}",
                    d.tone.class(),
                    if d.ghost { " ghost" } else { "" }
                ),
                d.tone.color(self.theme).into(),
                DECOR_STROKE,
            ),
            None if self.dims() => (
                "relationship dimmed".to_owned(),
                self.ink(Role::Edge),
                EDGE_WIDTH,
            ),
            None => ("relationship".to_owned(), self.ink(Role::Edge), EDGE_WIDTH),
        };
        let mut g = Group::new()
            .set("class", class)
            .set("fill", "none")
            .set("stroke-width", num(width))
            .set("stroke-linejoin", "round")
            .set("stroke-linecap", "round");
        paint(&mut g, "stroke", stroke);
        if dec.is_none() && self.dims() {
            g.assign("opacity", num(DIM_OPACITY));
        }
        let mut d = String::new();
        for (i, pt) in e.points.iter().enumerate() {
            d.push_str(if i == 0 { "M" } else { "L" });
            d.push_str(&format!("{} {}", num(pt.x), num(pt.y)));
        }
        if !d.is_empty() {
            let mut line = Path::new().set("class", "line").set("d", d);
            if dec.is_some_and(|d| d.ghost) {
                line.assign("stroke-dasharray", GHOST_EDGE_DASH);
            }
            g.append(line);
        }
        for (anchor, card) in [
            (&e.source_anchor, e.source_marker),
            (&e.target_anchor, e.target_marker),
        ] {
            let (d, circle) = marker_shape(anchor, card, self.style.marker_size);
            g.append(Path::new().set("class", "marker").set("d", d));
            if let Some((c, radius)) = circle {
                let mut el = Circle::new()
                    .set("cx", num(c.x))
                    .set("cy", num(c.y))
                    .set("r", num(radius));
                paint(&mut el, "fill", self.ink(Role::Background));
                g.append(el);
            }
        }
        g
    }

    /// A decorated edge's label at the middle of its line, on a background patch.
    fn edge_label(&self, e: &EdgeGeometry) -> Option<Group> {
        let d = self.edge_decor(e).filter(|d| !d.label.is_empty())?;
        let mid = polyline_midpoint(&e.points)?;
        let style = TextStyle::Small;
        let (w, h) = (
            self.width(&d.label, style) + 2.0 * BADGE_PADDING,
            self.metrics.line_height(style),
        );
        let rect = Rect::from_min_size(
            Point::new(mid.x - w / 2.0, mid.y - h / 2.0),
            Size::new(w, h),
        );
        let mut g = Group::new().set("class", "edge-label");
        let mut patch = rect_el(rect.min.x, rect.min.y, w, h).set("rx", num(BADGE_RADIUS));
        paint(&mut patch, "fill", self.ink(Role::Background));
        g.append(patch);
        self.decor_text(
            &mut g,
            mid.x,
            self.baseline(&rect, style),
            style,
            d.tone.color(self.theme),
            &d.label,
            TextAnchor::Middle,
        );
        Some(g)
    }

    /// Where the legend goes: below `content` (or at the origin when empty).
    fn legend_layout(&self, rows: &[LegendRow], content: Option<Rect>) -> LegendLayout {
        let origin = content.map_or(Point::ZERO, |c| Point::new(c.min.x, c.max.y + LEGEND_GAP));
        let row_h = self.metrics.line_height(TextStyle::Column) + LEGEND_ROW_GAP;
        let w = rows
            .iter()
            .map(|r| legend_indent(r) + self.width(&r.text, TextStyle::Column))
            .fold(0.0, f32::max);
        LegendLayout {
            rect: Rect::from_min_size(
                origin,
                Size::new(
                    w + 2.0 * BOX_PADDING,
                    rows.len() as f32 * row_h + 2.0 * BOX_PADDING,
                ),
            ),
            row_h,
        }
    }

    fn legend(&self, layout: &LegendLayout, rows: &[LegendRow]) -> Group {
        let rect = layout.rect;
        let mut g = Group::new().set("class", "legend");
        let mut el = rect_el(rect.min.x, rect.min.y, rect.width(), rect.height())
            .set("rx", num(NOTE_RADIUS));
        paint(&mut el, "fill", self.ink(Role::TableFill));
        paint(&mut el, "stroke", self.ink(Role::TableBorder));
        g.append(el);
        for (i, row) in rows.iter().enumerate() {
            let x = rect.min.x + BOX_PADDING;
            let slot = Rect::from_min_size(
                Point::new(x, rect.min.y + BOX_PADDING + i as f32 * layout.row_h),
                Size::new(rect.width() - 2.0 * BOX_PADDING, layout.row_h),
            );
            let cy = slot.center().y;
            match row.swatch {
                Some(Swatch::Table { tone, ghost }) => {
                    let h = SWATCH_WIDTH / 2.0;
                    let mut el = rect_el(x, cy - h / 2.0, SWATCH_WIDTH, h).set("rx", "2");
                    paint(&mut el, "fill", self.ink(Role::TableFill));
                    paint(&mut el, "stroke", tone.color(self.theme));
                    el.assign("stroke-width", num(DECOR_STROKE));
                    if ghost {
                        el.assign("stroke-dasharray", GHOST_DASH);
                    }
                    g.append(el);
                }
                Some(Swatch::Edge { tone, ghost }) => {
                    let mut el = Path::new()
                        .set(
                            "d",
                            format!("M{} {}H{}", num(x), num(cy), num(x + SWATCH_WIDTH)),
                        )
                        .set("stroke-width", num(DECOR_STROKE));
                    paint(&mut el, "stroke", tone.color(self.theme));
                    if ghost {
                        el.assign("stroke-dasharray", GHOST_EDGE_DASH);
                    }
                    g.append(el);
                }
                None => {}
            }
            self.decor_text(
                &mut g,
                x + legend_indent(row),
                self.baseline(&slot, TextStyle::Column),
                TextStyle::Column,
                self.ink(Role::Text),
                &row.text,
                TextAnchor::Start,
            );
        }
        g
    }

    fn area(&self, a: &Area) -> Group {
        let color = user_color(a.color.as_ref()).map_or(self.ink(Role::Area), Ink::from);
        let rect = area_rect(a);
        let r = AREA_RADIUS.min(rect.width() / 2.0).min(rect.height() / 2.0);
        let mut g = Group::new().set("class", "area");
        let mut el = rect_el(rect.min.x, rect.min.y, rect.width(), rect.height()).set("rx", num(r));
        let fill_alpha = (f32::from(color.color.a) * AREA_FILL_OPACITY).round() as u8;
        paint(&mut el, "fill", color.with_alpha(fill_alpha));
        paint(&mut el, "stroke", color);
        g.append(el);
        let max_w = (rect.width() - 2.0 * BOX_PADDING).max(0.0);
        let label = elide(&a.label, max_w, TextStyle::Column, self.metrics);
        if !label.is_empty() {
            let line = Rect::from_min_size(
                Point::new(rect.min.x, rect.min.y + BOX_PADDING / 2.0),
                Size::new(rect.width(), self.style.header_height),
            );
            g.append(self.text(
                rect.min.x + BOX_PADDING,
                self.baseline(&line, TextStyle::Column),
                TextStyle::Column,
                self.ink(Role::AreaText),
                &label,
            ));
        }
        g
    }

    fn note(&self, n: &Note) -> Group {
        let user = user_color(n.color.as_ref());
        let fill = user.map_or(self.ink(Role::NoteFill), Ink::from);
        let rect = note_rect(n);
        let r = NOTE_RADIUS.min(rect.width() / 2.0).min(rect.height() / 2.0);
        let mut g = Group::new().set("class", "note");
        let mut el = rect_el(rect.min.x, rect.min.y, rect.width(), rect.height()).set("rx", num(r));
        paint(&mut el, "fill", fill);
        paint(&mut el, "stroke", self.ink(Role::NoteBorder));
        g.append(el);

        let style = TextStyle::Column;
        let text_color = match user {
            Some(c) => c.contrasting_text().into(),
            None => self.ink(Role::NoteText),
        };
        let max_w = (rect.width() - 2.0 * BOX_PADDING).max(0.0);
        let line_h = self.metrics.line_height(style);
        let room = rect.height() - 2.0 * BOX_PADDING;
        let max_lines = if room >= line_h {
            (room / line_h).floor() as usize
        } else {
            0
        };
        let lines = wrap_text(&n.text, max_w, style, self.metrics, max_lines);
        for (i, line) in lines.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            let slot = Rect::from_min_size(
                Point::new(rect.min.x, rect.min.y + BOX_PADDING + i as f32 * line_h),
                Size::new(rect.width(), line_h),
            );
            g.append(self.text(
                rect.min.x + BOX_PADDING,
                self.baseline(&slot, style),
                style,
                text_color,
                line,
            ));
        }
        g
    }
}

/// Horizontal alignment of decoration text, as SVG `text-anchor`.
#[derive(Clone, Copy)]
enum TextAnchor {
    Start,
    Middle,
    End,
}

impl TextAnchor {
    /// The attribute value; `None` for the default (`start`).
    fn attr(self) -> Option<&'static str> {
        match self {
            TextAnchor::Start => None,
            TextAnchor::Middle => Some("middle"),
            TextAnchor::End => Some("end"),
        }
    }

    /// The share of the text's width that lies before the anchor point.
    fn share(self) -> f32 {
        match self {
            TextAnchor::Start => 0.0,
            TextAnchor::Middle => 0.5,
            TextAnchor::End => 1.0,
        }
    }
}

/// A decorated table's caption line: its extent, the caption's left edge (when
/// there is a caption) and each badge's box.
struct CaptionLine<'d> {
    rect: Rect,
    caption: Option<f32>,
    badges: Vec<(Rect, &'d TableBadge)>,
}

/// The legend box and its row height.
struct LegendLayout {
    rect: Rect,
    row_h: f32,
}

/// Text offset of a legend row: rows with a swatch leave room for it.
fn legend_indent(row: &LegendRow) -> f32 {
    if row.swatch.is_some() {
        SWATCH_WIDTH + SWATCH_GAP
    } else {
        0.0
    }
}

/// The point halfway along `points` (by length).
fn polyline_midpoint(points: &[Point]) -> Option<Point> {
    let first = *points.first()?;
    let seg_len = |a: &Point, b: &Point| ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
    let total: f32 = points.windows(2).map(|w| seg_len(&w[0], &w[1])).sum();
    let mut left = total / 2.0;
    for w in points.windows(2) {
        let len = seg_len(&w[0], &w[1]);
        if len > 0.0 && left <= len {
            let t = left / len;
            return Some(Point::new(
                w[0].x + (w[1].x - w[0].x) * t,
                w[0].y + (w[1].y - w[0].y) * t,
            ));
        }
        left -= len;
    }
    Some(first)
}

/// Greedy word wrap of plain text (markdown is not interpreted). Hard line breaks are
/// kept; words wider than a line are elided. At most `max_lines` lines; when text is
/// cut, the last line ends with an ellipsis.
fn wrap_text(
    text: &str,
    max_w: f32,
    style: TextStyle,
    metrics: &dyn TextMetrics,
    max_lines: usize,
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = false;
    'outer: for source in text.split('\n') {
        let source = crate::xml::sanitize_line(source);
        let mut current = String::new();
        for word in source.split(' ').filter(|w| !w.is_empty()) {
            let candidate = if current.is_empty() {
                word.to_owned()
            } else {
                format!("{current} {word}")
            };
            if metrics.measure(&candidate, style).w <= max_w {
                current = candidate;
                continue;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                if lines.len() > max_lines {
                    truncated = true;
                    break 'outer;
                }
            }
            if metrics.measure(word, style).w <= max_w {
                current = word.to_owned();
            } else {
                lines.push(elide(word, max_w, style, metrics).into_owned());
                if lines.len() > max_lines {
                    truncated = true;
                    break 'outer;
                }
            }
        }
        lines.push(current);
        if lines.len() > max_lines {
            truncated = true;
            break;
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.len() > max_lines {
        truncated = true;
        lines.truncate(max_lines);
    }
    if truncated && let Some(last) = lines.last_mut() {
        let with_ellipsis = format!("{}{ELLIPSIS}", last.trim_end_matches(ELLIPSIS));
        *last = elide(&with_ellipsis, max_w, style, metrics).into_owned();
    }
    lines
}

/// Rectangle path with all corners rounded by `r` (quadratic corners).
fn rounded_rect_path(rect: &Rect, r: f32) -> String {
    let (x0, y0, x1, y1) = (rect.min.x, rect.min.y, rect.max.x, rect.max.y);
    format!(
        "M{} {}H{}Q{} {} {} {}V{}Q{} {} {} {}H{}Q{} {} {} {}V{}Q{} {} {} {}Z",
        num(x0 + r),
        num(y0),
        num(x1 - r),
        num(x1),
        num(y0),
        num(x1),
        num(y0 + r),
        num(y1 - r),
        num(x1),
        num(y1),
        num(x1 - r),
        num(y1),
        num(x0 + r),
        num(x0),
        num(y1),
        num(x0),
        num(y1 - r),
        num(y0 + r),
        num(x0),
        num(y0),
        num(x0 + r),
        num(y0),
    )
}

/// Rectangle path with only the top corners rounded.
fn top_rounded_path(rect: &Rect, r: f32) -> String {
    let (x0, y0, x1, y1) = (rect.min.x, rect.min.y, rect.max.x, rect.max.y);
    format!(
        "M{} {}V{}Q{} {} {} {}H{}Q{} {} {} {}V{}Z",
        num(x0),
        num(y1),
        num(y0 + r),
        num(x0),
        num(y0),
        num(x0 + r),
        num(y0),
        num(x1 - r),
        num(x1),
        num(y0),
        num(x1),
        num(y0 + r),
        num(y1),
    )
}

/// Crow's-foot marker at `anchor`, extending `size` outward (`anchor.side.dir()`).
/// Returns the stroke path and an optional hollow circle (center, radius) for the
/// "zero" (optional) symbol.
///
/// - `ExactlyOne`: two bars. `ZeroOrOne`: a bar next to the table, a circle beyond.
/// - `Many`: a crow's foot whose toes touch the table. `ZeroOrMany`: crow's foot plus
///   a circle beyond it.
fn marker_shape(anchor: &Anchor, card: Cardinality, size: f32) -> (String, Option<(Point, f32)>) {
    let d = anchor.side.dir();
    let Point { x, y } = anchor.point;
    let half = size / 2.0;
    let radius = size * 0.22;
    let bar = |offset: f32| {
        let bx = x + d * offset;
        format!(
            "M{} {}V{}",
            num(bx),
            num(y - half * 0.8),
            num(y + half * 0.8)
        )
    };
    let crow = || {
        let tip = x + d * size;
        format!(
            "M{} {}L{} {}M{} {}L{} {}",
            num(x),
            num(y - half),
            num(tip),
            num(y),
            num(x),
            num(y + half),
            num(tip),
            num(y)
        )
    };
    match card {
        Cardinality::ExactlyOne => (format!("{}{}", bar(size * 0.35), bar(size * 0.7)), None),
        Cardinality::ZeroOrOne => (
            bar(size * 0.3),
            Some((Point::new(x + d * (size * 0.72), y), radius)),
        ),
        Cardinality::Many => (crow(), None),
        Cardinality::ZeroOrMany => (
            crow(),
            Some((Point::new(x + d * (size + radius + 1.0), y), radius)),
        ),
    }
}

/// One base64 `@font-face` rule per bundled face (`'Ubuntu'` 300, `'Hack'` 400),
/// so browsers render the faces the diagram was measured with.
pub(crate) fn font_face_css() -> String {
    DiagramFace::ALL
        .iter()
        .map(|face| {
            format!(
                "@font-face{{font-family:'{}';font-weight:{};src:url(data:font/ttf;base64,{})format('truetype');}}",
                face.family(),
                face.weight(),
                base64(face.data())
            )
        })
        .collect()
}

/// Standard base64 (RFC 4648, with padding).
pub(crate) fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_stacks_name_the_bundled_families_first() {
        use crate::font_metrics::{FONT_FAMILY, MONO_FONT_FAMILY};
        assert_eq!(FONT_STACK.split(',').next(), Some(FONT_FAMILY));
        assert_eq!(MONO_FONT_STACK.split(',').next(), Some(MONO_FONT_FAMILY));
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn wraps_and_truncates_note_text() {
        let m = ResvgMetrics::new();
        let lines = wrap_text("alpha beta gamma delta", 80.0, TextStyle::Column, &m, 10);
        assert!(lines.len() >= 2, "{lines:?}");
        for l in &lines {
            assert!(m.measure(l, TextStyle::Column).w <= 80.0, "{l}");
        }
        let cut = wrap_text("a\nb\nc\nd", 80.0, TextStyle::Column, &m, 2);
        assert_eq!(cut.len(), 2);
        assert!(cut[1].ends_with(ELLIPSIS), "{cut:?}");
        assert!(wrap_text("x", 80.0, TextStyle::Column, &m, 0).is_empty());
    }
}
