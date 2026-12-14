//! U3 canvas restyle: table cards and relationship lines drawn from the
//! theme tokens (R15, R16, KTD1, KTD9).

use std::collections::{BTreeMap, BTreeSet};

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Vec2, epaint};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use sh_geometry::{ApproxMetrics, DiagramGeometry, GeometryStyle};
use sh_lint::{Finding, Rule, Severity};
use sh_model::{
    Column, DiagramDoc, Dialect, ForeignKey, PrimaryKey, QualifiedName, SchemaModel,
    SuppressionObject, Table, TableLayout,
};

use super::areas::{SWATCHES, schema_swatch};
use super::render::{
    self, EdgeEmphasis, FindingMarker, Lod, Palette, TableColors, TableLook, TableText, edge_look,
    edge_shapes,
};
use super::{Canvas, CanvasInput, TableFindings, marker_label, table_findings};
use crate::app::theme::ColorTheme;

// ------------------------------------------------------------------ fixtures

fn q(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

fn table(name: QualifiedName, cols: &[(&str, &str, bool)]) -> Table {
    let mut t = Table::new(name);
    for (c, ty, nullable) in cols {
        let mut col = Column::new(*c, *ty);
        col.nullable = *nullable;
        t.columns.push(col);
    }
    t.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    t
}

fn fk(cols: &[&str], target: QualifiedName, ref_cols: &[&str]) -> ForeignKey {
    ForeignKey {
        name: None,
        columns: cols.iter().map(|c| c.to_string()).collect(),
        referenced_table: target,
        referenced_columns: ref_cols.iter().map(|c| c.to_string()).collect(),
        on_delete: Default::default(),
        on_update: Default::default(),
    }
}

/// `public.users`, `public.orders` (FK `user_id`, nullable as given),
/// `public.products` and `public.reviews` (FK `product_id`, NOT NULL).
fn shop(user_id_nullable: bool) -> (SchemaModel, DiagramDoc) {
    let p = |n: &str| q("public", n);
    let mut s = SchemaModel::new();
    s.insert_table(table(
        p("users"),
        &[("id", "bigint", false), ("email", "text", false)],
    ));
    let mut orders = table(
        p("orders"),
        &[
            ("id", "bigint", false),
            ("user_id", "bigint", user_id_nullable),
        ],
    );
    orders
        .foreign_keys
        .push(fk(&["user_id"], p("users"), &["id"]));
    s.insert_table(orders);
    s.insert_table(table(p("products"), &[("id", "bigint", false)]));
    let mut reviews = table(
        p("reviews"),
        &[("id", "bigint", false), ("product_id", "bigint", false)],
    );
    reviews
        .foreign_keys
        .push(fk(&["product_id"], p("products"), &["id"]));
    s.insert_table(reviews);
    let mut d = DiagramDoc::new("plain-sql", None);
    d.tables.insert(p("users"), TableLayout::at(0, 0));
    d.tables.insert(p("orders"), TableLayout::at(400, 0));
    d.tables.insert(p("products"), TableLayout::at(0, 300));
    d.tables.insert(p("reviews"), TableLayout::at(400, 300));
    (s, d)
}

fn blueprint() -> Palette {
    Palette::for_theme(ColorTheme::Blueprint, false)
}

fn copper() -> Palette {
    Palette::for_theme(ColorTheme::Copper, false)
}

fn hex(c: &str) -> Color32 {
    render::parse_color(c).unwrap()
}

/// A context with the app fonts, after one pass (fonts exist).
fn font_context() -> egui::Context {
    let ctx = egui::Context::default();
    crate::app::fonts::install(&ctx);
    let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
    out.textures_delta.clear();
    ctx
}

/// The shapes `paint` draws through a full-screen painter.
fn painted(ctx: &egui::Context, paint: impl FnOnce(&egui::Painter)) -> Vec<Shape> {
    let mut paint = Some(paint);
    let raw = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 900.0))),
        ..Default::default()
    };
    let mut out = ctx.run_ui(raw, |ui| {
        if let Some(p) = paint.take() {
            p(ui.painter());
        }
    });
    out.textures_delta.clear();
    out.shapes.into_iter().map(|c| c.shape).collect()
}

/// Every text shape, flattened (shapes inside `Shape::Vec` included).
fn texts(shapes: &[Shape]) -> Vec<epaint::TextShape> {
    let mut out = Vec::new();
    for s in shapes {
        match s {
            Shape::Text(t) => out.push(t.clone()),
            Shape::Vec(v) => out.extend(texts(v)),
            _ => {}
        }
    }
    out
}

/// `(section text, colour, italics)` of the text shape showing `text`.
fn sections(shapes: &[Shape], text: &str) -> Vec<(String, Color32, bool)> {
    let t = texts(shapes)
        .into_iter()
        .find(|t| t.galley.job.text == text)
        .unwrap_or_else(|| {
            let all: Vec<_> = texts(shapes)
                .iter()
                .map(|t| t.galley.job.text.clone())
                .collect();
            panic!("no text {text:?} in {all:?}")
        });
    let job = &t.galley.job;
    job.sections
        .iter()
        .map(|s| {
            (
                job.text[s.byte_range.start.0..s.byte_range.end.0].to_string(),
                s.format.color,
                s.format.italics,
            )
        })
        .collect()
}

fn stroke_color(s: &Shape) -> Option<Color32> {
    match s {
        Shape::Path(p) => match p.stroke.color {
            epaint::ColorMode::Solid(c) => Some(c),
            _ => None,
        },
        Shape::LineSegment { stroke, .. } => Some(stroke.color),
        _ => None,
    }
}

// ------------------------------------------------------- table colour (KTD9)

#[test]
fn schema_swatch_is_stable_and_one_of_the_swatches() {
    let s = schema_swatch("sales");
    assert_eq!(s, schema_swatch("sales"));
    assert!(SWATCHES.iter().any(|(_, h)| *h == s));
    assert_eq!(render::table_color(None, "sales"), hex(s));
    // Not every schema lands on the same swatch.
    let distinct: BTreeSet<_> = ["public", "sales", "audit", "billing", "crm", "hr"]
        .iter()
        .map(|n| schema_swatch(n))
        .collect();
    assert!(distinct.len() >= 3, "{distinct:?}");
}

#[test]
fn explicit_colour_wins_over_the_schema_default() {
    assert_eq!(
        render::table_color(Some("#D64545"), "sales"),
        Color32::from_rgb(0xD6, 0x45, 0x45)
    );
    // An invalid stored colour falls back to the schema default.
    assert_eq!(
        render::table_color(Some("nope"), "sales"),
        hex(schema_swatch("sales"))
    );
}

/// What the harness drives: a bare canvas.
struct State {
    canvas: Canvas,
    schema: SchemaModel,
    doc: DiagramDoc,
    generation: u64,
    palette: Palette,
    minimap: bool,
    markers: Option<BTreeMap<QualifiedName, TableFindings>>,
}

impl State {
    fn new(schema: SchemaModel, doc: DiagramDoc) -> Self {
        State {
            canvas: Canvas::default(),
            schema,
            doc,
            generation: 1,
            palette: blueprint(),
            minimap: false,
            markers: None,
        }
    }
}

fn harness(state: State) -> Harness<'static, State> {
    let mut h = Harness::builder()
        .with_size(egui::vec2(1000.0, 700.0))
        .with_context_setup(crate::app::fonts::install)
        .build_ui_state(
            |ui, s: &mut State| {
                s.canvas.ui(
                    ui,
                    CanvasInput {
                        schema: &s.schema,
                        doc: &s.doc,
                        generation: s.generation,
                        metrics: &ApproxMetrics,
                        palette: s.palette,
                        highlight: None,
                        preview: None,
                        not_executed: false,
                        read_only: false,
                        scroll_zooms: false,
                        minimap: s.minimap,
                        markers: s.markers.as_ref(),
                        mode: super::CanvasMode::Whole,
                        marked: None,
                        outside: None,
                        avoidable: None,
                        changes: None,
                        review: None,
                    },
                );
            },
            state,
        );
    h.run_steps(3);
    h
}

fn stripe_of(h: &Harness<'_, State>, name: &QualifiedName) -> Color32 {
    let c = &h.state().canvas;
    let i = c.geometry().unwrap().table_index(name).unwrap();
    c.table_colors[i].stripe
}

#[test]
fn a_schema_keeps_its_colour_every_frame_and_when_another_schema_is_added() {
    let orders = q("sales", "orders");
    let mut schema = SchemaModel::new();
    schema.insert_table(table(orders.clone(), &[("id", "bigint", false)]));
    let mut doc = DiagramDoc::new("plain-sql", None);
    doc.tables.insert(orders.clone(), TableLayout::at(0, 0));
    let mut h = harness(State::new(schema, doc));
    let first = stripe_of(&h, &orders);
    assert_eq!(first, hex(schema_swatch("sales")));
    h.run_steps(2);
    assert_eq!(stripe_of(&h, &orders), first);

    let log = q("audit", "log");
    {
        let s = h.state_mut();
        s.schema
            .insert_table(table(log.clone(), &[("id", "bigint", false)]));
        s.doc.tables.insert(log.clone(), TableLayout::at(400, 0));
        s.generation += 1;
    }
    h.run_steps(2);
    assert_eq!(stripe_of(&h, &orders), first);
    assert_eq!(stripe_of(&h, &log), hex(schema_swatch("audit")));
}

#[test]
fn a_table_with_its_own_colour_uses_it() {
    let (schema, mut doc) = shop(false);
    let users = q("public", "users");
    doc.tables.get_mut(&users).unwrap().color = Some("#D64545".into());
    let h = harness(State::new(schema, doc));
    let red = Color32::from_rgb(0xD6, 0x45, 0x45);
    assert_eq!(stripe_of(&h, &users), red);
    let c = &h.state().canvas;
    let i = c.geometry().unwrap().table_index(&users).unwrap();
    assert_eq!(c.table_colors[i], TableColors::new(red, &blueprint()));
    assert_eq!(
        stripe_of(&h, &q("public", "orders")),
        hex(schema_swatch("public"))
    );
}

// ------------------------------------------------------------- table cards

fn items_geometry() -> (SchemaModel, sh_geometry::TableGeometry) {
    let name = q("sales", "order_items");
    let mut t = table(
        name.clone(),
        &[
            ("id", "bigint", false),
            ("order_id", "bigint", false),
            ("price", "numeric(12, 2)", true),
            ("line_total", "numeric(12, 2)", false),
        ],
    );
    t.columns[3].generated = Some("quantity * unit_price".into());
    t.foreign_keys
        .push(fk(&["order_id"], q("sales", "orders"), &["id"]));
    let mut s = SchemaModel::new();
    s.insert_table(t.clone());
    let g = sh_geometry::TableGeometry::compute(
        &t,
        &TableLayout::at(20, 20),
        &ApproxMetrics,
        &GeometryStyle::default(),
    );
    (s, g)
}

fn paint_card(ctx: &egui::Context, palette: &Palette, lod: Lod) -> Vec<Shape> {
    paint_card_with(ctx, palette, lod, TableLook::default())
}

fn paint_card_with(
    ctx: &egui::Context,
    palette: &Palette,
    lod: Lod,
    look: TableLook,
) -> Vec<Shape> {
    let (_, g) = items_geometry();
    let text = TableText::new(&g, lod, &ApproxMetrics);
    let colors = TableColors::new(render::table_color(None, "sales"), palette);
    painted(ctx, |p| {
        render::paint_table(p, &g, palette, look, lod, 1.0, colors, &text)
    })
}

#[test]
fn card_text_uses_theme_ink_and_muted_with_the_nullable_mark_in_the_related_colour() {
    let ctx = font_context();
    for palette in [
        blueprint(),
        copper(),
        Palette::for_theme(ColorTheme::Graphite, true),
    ] {
        let shapes = paint_card(&ctx, &palette, Lod::Full);
        assert_eq!(
            sections(&shapes, "sales.order_items"),
            vec![
                ("sales.".into(), palette.type_text, false),
                ("order_items".into(), palette.text, false),
            ]
        );
        assert_eq!(
            sections(&shapes, "order_id"),
            vec![("order_id".into(), palette.text, false)]
        );
        assert_eq!(
            sections(&shapes, "numeric(12, 2)?"),
            vec![
                ("numeric(12, 2)".into(), palette.type_text, false),
                ("?".into(), palette.nullable, false),
            ]
        );
        assert_eq!(palette.nullable, palette.related);
        // Generated column: italic type.
        assert_eq!(
            sections(&shapes, "numeric(12, 2)"),
            vec![("numeric(12, 2)".into(), palette.type_text, true)]
        );
        assert_eq!(
            sections(&shapes, "bigint"),
            vec![("bigint".into(), palette.type_text, false)]
        );
    }
}

#[test]
fn header_is_a_stripe_and_a_tint_and_keys_are_icons() {
    let ctx = font_context();
    let palette = blueprint();
    let shapes = paint_card(&ctx, &palette, Lod::Full);
    let sales = render::table_color(None, "sales");
    let tint = palette.table_fill.lerp_to_gamma(sales, render::HEADER_TINT);
    let (_, g) = items_geometry();
    let header = render::to_egui(g.header_rect);
    let rects: Vec<_> = shapes
        .iter()
        .filter_map(|s| match s {
            Shape::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    assert!(
        rects.iter().any(|r| r.rect == header && r.fill == tint),
        "tinted header"
    );
    assert!(
        rects.iter().any(|r| r.fill == sales
            && r.rect.min == header.min
            && r.rect.height() == render::STRIPE_HEIGHT
            && r.rect.width() == header.width()),
        "stripe"
    );
    // No PK/FK text badges: a key icon (ring) in the pk colour and a link
    // icon in the accent.
    let all = texts(&shapes);
    assert!(
        !all.iter()
            .any(|t| t.galley.job.text == "PK" || t.galley.job.text == "FK")
    );
    assert!(shapes.iter().any(|s| matches!(s,
        Shape::Circle(c) if c.stroke.color == palette.pk_icon && c.fill == Color32::TRANSPARENT)));
    assert!(
        shapes
            .iter()
            .any(|s| matches!(s, Shape::Path(_)) && stroke_color(s) == Some(palette.fk_icon))
    );
}

#[test]
fn low_zoom_lod_draws_header_only_and_block_only_cards() {
    let ctx = font_context();
    let palette = blueprint();
    let simple = paint_card(&ctx, &palette, Lod::Simple);
    let titles: Vec<_> = texts(&simple)
        .iter()
        .map(|t| t.galley.job.text.clone())
        .collect();
    assert_eq!(titles, vec!["sales.order_items".to_string()]);
    let minimal = paint_card(&ctx, &palette, Lod::Minimal);
    assert!(texts(&minimal).is_empty());
    assert!(
        minimal.iter().any(|s| matches!(s, Shape::Rect(_))),
        "the card is still drawn as a block"
    );
    assert_eq!(Lod::for_zoom(0.3), Lod::Simple);
    assert_eq!(Lod::for_zoom(0.1), Lod::Minimal);
}

// ------------------------------------------- finding markers (lint U7, R9)

fn finding(rule: Rule, table: &QualifiedName, message: &str) -> Finding {
    Finding {
        rule,
        table: table.clone(),
        object: SuppressionObject::Table,
        message: message.into(),
        subject: None,
        fix: None,
    }
}

/// Filled rects of `fill`, shapes inside `Shape::Vec` included.
fn filled(shapes: &[Shape], fill: Color32) -> usize {
    shapes
        .iter()
        .map(|s| match s {
            Shape::Rect(r) if r.fill == fill => 1,
            Shape::Vec(v) => filled(v, fill),
            _ => 0,
        })
        .sum()
}

fn marked(severity: Severity, count: usize) -> TableLook {
    TableLook {
        marker: Some(FindingMarker { count, severity }),
        ..TableLook::default()
    }
}

#[test]
fn markers_count_a_tables_open_findings_in_the_highest_severity() {
    let orders = q("public", "orders");
    let users = q("public", "users");
    let open = vec![
        finding(Rule::IsolatedTable, &users, "Has no relationship."),
        finding(
            Rule::FkWithoutIndex,
            &orders,
            "Foreign key (user_id) has no index.",
        ),
        finding(
            Rule::RedundantIndex,
            &orders,
            "Index idx_a duplicates idx_b.",
        ),
    ];
    let marks = table_findings(&open);
    assert_eq!(marks.len(), 2);
    let o = &marks[&orders];
    assert_eq!(
        o.marker,
        FindingMarker {
            count: 2,
            severity: Severity::Warning
        }
    );
    assert!(
        o.hover.contains("Foreign key (user_id) has no index."),
        "{}",
        o.hover
    );
    assert!(
        o.hover.contains("Index idx_a duplicates idx_b."),
        "{}",
        o.hover
    );
    assert_eq!(marks[&users].marker.severity, Severity::Info);
    assert!(!marks.contains_key(&q("public", "products")));
    assert_eq!(marker_label(&orders, 2), "public.orders: 2 findings");
    assert_eq!(marker_label(&users, 1), "public.users: 1 finding");
}

#[test]
fn a_marker_shows_the_count_in_the_severity_colour_except_at_minimal_lod() {
    let ctx = font_context();
    let palette = blueprint();
    assert_ne!(palette.finding_warning, palette.finding_info);
    for lod in [Lod::Full, Lod::Simple] {
        let shapes = paint_card_with(&ctx, &palette, lod, marked(Severity::Warning, 2));
        assert_eq!(filled(&shapes, palette.finding_warning), 1, "{lod:?}");
        assert_eq!(
            sections(&shapes, "2"),
            vec![("2".into(), palette.finding_ink, false)],
            "{lod:?}"
        );
        let info = paint_card_with(&ctx, &palette, lod, marked(Severity::Info, 1));
        assert_eq!(filled(&info, palette.finding_info), 1, "{lod:?}");
        assert_eq!(filled(&info, palette.finding_warning), 0, "{lod:?}");
    }
    let many = paint_card_with(&ctx, &palette, Lod::Full, marked(Severity::Info, 120));
    assert!(texts(&many).iter().any(|t| t.galley.job.text == "99+"));

    let minimal = paint_card_with(&ctx, &palette, Lod::Minimal, marked(Severity::Warning, 2));
    assert_eq!(filled(&minimal, palette.finding_warning), 0);
    assert!(texts(&minimal).is_empty());
    let none = paint_card(&ctx, &palette, Lod::Full);
    assert_eq!(filled(&none, palette.finding_warning), 0);
    assert!(!texts(&none).iter().any(|t| t.galley.job.text == "2"));
}

// --------------------------------------------- subset mode (focus-views U5)

/// Stroked rects in `shapes` whose stroke is `color`.
fn stroked_rects(shapes: &[Shape], color: Color32) -> Vec<Rect> {
    let mut out = Vec::new();
    for s in shapes {
        match s {
            Shape::Rect(r) if r.stroke.color == color && r.stroke.width > 0.0 => out.push(r.rect),
            Shape::Vec(v) => out.extend(stroked_rects(v, color)),
            _ => {}
        }
    }
    out
}

#[test]
fn a_marked_table_gets_an_accent_outline_around_the_card() {
    let ctx = font_context();
    let palette = blueprint();
    let (_, g) = items_geometry();
    let card = render::to_egui(g.rect);
    let look = TableLook {
        marked: true,
        ..TableLook::default()
    };
    for lod in [Lod::Full, Lod::Simple, Lod::Minimal] {
        let shapes = paint_card_with(&ctx, &palette, lod, look);
        let outline = render::marked_outline(card);
        assert!(
            stroked_rects(&shapes, palette.accent).contains(&outline),
            "{lod:?}"
        );
        assert!(outline.contains_rect(card) && outline != card);
    }
    let plain = paint_card(&ctx, &palette, Lod::Full);
    assert!(stroked_rects(&plain, palette.accent).is_empty());
}

#[test]
fn the_off_canvas_pill_shows_plus_n_except_at_minimal_lod() {
    let ctx = font_context();
    let palette = blueprint();
    let look = |n| TableLook {
        outside: Some(n),
        ..TableLook::default()
    };
    for lod in [Lod::Full, Lod::Simple] {
        let shapes = paint_card_with(&ctx, &palette, lod, look(3));
        assert!(
            texts(&shapes).iter().any(|t| t.galley.job.text == "+3"),
            "{lod:?}"
        );
    }
    let minimal = paint_card_with(&ctx, &palette, Lod::Minimal, look(3));
    assert!(texts(&minimal).is_empty());
    let zero = paint_card_with(&ctx, &palette, Lod::Full, look(0));
    assert!(
        !texts(&zero)
            .iter()
            .any(|t| t.galley.job.text.starts_with('+'))
    );
    assert_eq!(render::outside_text(120), "+99+");
    // The pill sits inside the header, at its right edge.
    let (_, g) = items_geometry();
    let header = render::to_egui(g.header_rect);
    let pill = render::outside_pill_rect(header, 3);
    assert!(header.contains_rect(pill), "{pill:?} in {header:?}");
    assert!(header.right() - pill.right() < 8.0);
}

#[test]
fn the_canvas_labels_markers_only_for_tables_in_the_marker_map() {
    let (schema, doc) = shop(false);
    let orders = q("public", "orders");
    let open = vec![
        finding(
            Rule::FkWithoutIndex,
            &orders,
            "Foreign key (user_id) has no index.",
        ),
        finding(
            Rule::RedundantIndex,
            &orders,
            "Index idx_a duplicates idx_b.",
        ),
    ];
    let mut state = State::new(schema, doc);
    state.markers = Some(table_findings(&open));
    let mut h = harness(state);
    h.get_by_label(&marker_label(&orders, 2));
    assert!(
        h.query_by_label(&marker_label(&q("public", "users"), 1))
            .is_none()
    );
    h.state_mut().markers = None;
    h.run_steps(2);
    assert!(h.query_by_label(&marker_label(&orders, 2)).is_none());
}

// ------------------------------------------------------------------ edges

fn only_edge(schema: &SchemaModel, doc: &DiagramDoc, from: &str) -> sh_geometry::EdgeGeometry {
    let g = DiagramGeometry::build(schema, doc, &ApproxMetrics, &GeometryStyle::default());
    g.edges
        .iter()
        .find(|e| e.source.name == from)
        .unwrap()
        .clone()
}

#[test]
fn nullable_fk_is_dashed_and_not_null_fk_is_solid() {
    let palette = blueprint();
    let (schema, doc) = shop(true);
    let e = only_edge(&schema, &doc, "orders");
    let look = edge_look(&e, &palette, EdgeEmphasis::None, false, 1.0);
    assert!(look.dashed);
    let shapes = edge_shapes(&e, look, &palette, Lod::Full, 1.0, 12.0, [None, None]);
    assert!(
        !shapes.iter().any(|s| matches!(s, Shape::Path(_))),
        "no solid polyline"
    );
    let dashes = shapes
        .iter()
        .filter(|s| matches!(s, Shape::LineSegment { .. }))
        .count();
    assert!(dashes > 4, "{dashes} dashes");
    // The "one" end has the open circle (zero or one).
    assert!(shapes.iter().any(|s| matches!(s,
        Shape::Circle(c) if c.fill == palette.background && c.stroke.color == palette.edge)));

    let (schema, doc) = shop(false);
    let e = only_edge(&schema, &doc, "orders");
    let look = edge_look(&e, &palette, EdgeEmphasis::None, false, 1.0);
    assert!(!look.dashed);
    let shapes = edge_shapes(&e, look, &palette, Lod::Full, 1.0, 12.0, [None, None]);
    assert_eq!(
        shapes
            .iter()
            .filter(|s| matches!(s, Shape::Path(_)))
            .count(),
        1,
        "one solid polyline"
    );
    assert!(!shapes.iter().any(|s| matches!(s, Shape::Circle(_))));
}

#[test]
fn edges_touching_the_selection_use_the_accent_and_the_rest_the_relationship_colour() {
    let (schema, doc) = shop(false);
    let mut h = harness(State::new(schema, doc));
    h.state_mut().canvas.select(&q("public", "orders"));
    h.run_steps(2);
    let palette = blueprint();
    let shapes: Vec<Shape> = h.output().shapes.iter().map(|c| c.shape.clone()).collect();
    let canvas = &h.state().canvas;
    let geom = canvas.geometry().unwrap();
    let colour_of = |from: &str| {
        let e = geom.edges.iter().find(|e| e.source.name == from).unwrap();
        let pts: Vec<Pos2> = e
            .points
            .iter()
            .map(|p| canvas.to_screen(Pos2::new(p.x, p.y)))
            .collect();
        let line = shapes
            .iter()
            .find(|s| match s {
                Shape::Path(p) => {
                    p.points.len() == pts.len()
                        && p.points
                            .iter()
                            .zip(&pts)
                            .all(|(a, b)| a.distance(*b) < 0.05)
                }
                _ => false,
            })
            .unwrap_or_else(|| panic!("no line for {from}"));
        let width = match line {
            Shape::Path(p) => p.stroke.width / canvas.to_global.scaling,
            _ => unreachable!(),
        };
        (stroke_color(line).unwrap(), width)
    };
    let (c, w) = colour_of("orders");
    assert_eq!(c, palette.accent);
    assert!(w >= 2.0 - 1e-3, "{w}");
    let (c, w) = colour_of("reviews");
    assert_eq!(c, palette.edge);
    assert!(w < 2.0, "{w}");
}

/// The up-migrations of `fixtures/dbmate-postgres`, parsed (no Docker).
fn postgres_fixture() -> SchemaModel {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/dbmate-postgres/db/migrations");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "sql"))
        .collect();
    files.sort();
    let sql: String = files
        .iter()
        .map(|p| {
            let t = std::fs::read_to_string(p).unwrap();
            let up = t.split("-- migrate:down").next().unwrap().to_string();
            up + "\n"
        })
        .collect();
    sh_ddl::parse_ddl(&sql, Dialect::PostgreSql).schema
}

#[test]
fn composite_fk_paints_a_bracket_over_both_key_rows_at_each_end() {
    let schema = postgres_fixture();
    let shipments = q("sales", "shipments");
    let items = q("sales", "order_items");
    assert!(schema.tables.contains_key(&shipments) && schema.tables.contains_key(&items));
    let mut doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    doc.tables.insert(items.clone(), TableLayout::at(0, 0));
    doc.tables
        .insert(shipments.clone(), TableLayout::at(500, 40));
    let g = DiagramGeometry::build(&schema, &doc, &ApproxMetrics, &GeometryStyle::default());
    let e = g
        .edges
        .iter()
        .find(|e| e.source == shipments && e.target == items)
        .expect("shipments -> order_items edge");
    let (src_cols, tgt_cols) = *super::composite_columns(&schema, &[], e).expect("composite");
    assert_eq!(src_cols, ["order_id", "line_no"]);
    assert_eq!(tgt_cols, ["order_id", "line_no"]);

    for (t, anchor, cols) in [
        (&g.tables[e.source_table], &e.source_anchor, &src_cols),
        (&g.tables[e.target_table], &e.target_anchor, &tgt_cols),
    ] {
        let r = render::bracket_rect(t, anchor, cols).expect("bracket");
        let first = render::to_egui(t.row("order_id").unwrap().rect);
        let second = render::to_egui(t.row("line_no").unwrap().rect);
        assert!(r.top() <= first.center().y && r.bottom() >= second.center().y);
        assert!(r.top() >= first.top() && r.bottom() <= second.bottom());
        assert_eq!(r.width(), render::BRACKET_WIDTH);
        // Flush with the border on the anchor's side, outside the card.
        let border = anchor.point.x;
        if anchor.side.dir() > 0.0 {
            assert_eq!(r.left(), border);
        } else {
            assert_eq!(r.right(), border);
        }
    }

    // The single-column FK has no bracket.
    let orders_fk = g
        .edges
        .iter()
        .find(|e| e.source == items)
        .map(|e| super::composite_columns(&schema, &[], e));
    assert!(matches!(orders_fk, None | Some(None)));

    // Painted at full detail, not when zoomed out.
    let palette = blueprint();
    let brackets = [
        render::bracket_rect(&g.tables[e.source_table], &e.source_anchor, &src_cols),
        render::bracket_rect(&g.tables[e.target_table], &e.target_anchor, &tgt_cols),
    ];
    let look = edge_look(e, &palette, EdgeEmphasis::None, false, 1.0);
    let bars = |lod| {
        edge_shapes(e, look, &palette, lod, 1.0, 12.0, brackets)
            .iter()
            .filter(|s| matches!(s, Shape::Rect(r) if r.fill == palette.edge))
            .count()
    };
    assert_eq!(bars(Lod::Full), 2);
    assert_eq!(bars(Lod::Simple), 0);
}

// ------------------------------------------------------------ theme switch

#[test]
fn switching_theme_rekeys_the_minimap_and_redraws_text_in_the_new_colours() {
    let (schema, doc) = shop(true);
    let mut state = State::new(schema, doc);
    state.minimap = true;
    let mut h = harness(state);
    let key = h.state().canvas.minimap.shape_theme();
    assert_eq!(key, Some(("blueprint", false)));
    let title_colours = |h: &Harness<'_, State>| {
        let shapes: Vec<Shape> = h.output().shapes.iter().map(|c| c.shape.clone()).collect();
        sections(&shapes, "public.users")
            .into_iter()
            .map(|(_, c, _)| c)
            .collect::<Vec<_>>()
    };
    let before = blueprint();
    assert_eq!(title_colours(&h), vec![before.type_text, before.text]);

    h.state_mut().palette = Palette::for_theme(ColorTheme::Copper, true);
    h.run_steps(2);
    assert_eq!(
        h.state().canvas.minimap.shape_theme(),
        Some(("copper", true))
    );
    let after = Palette::for_theme(ColorTheme::Copper, true);
    assert_eq!(title_colours(&h), vec![after.type_text, after.text]);
    // Header tints follow the theme's card colour.
    let users = q("public", "users");
    let c = &h.state().canvas;
    let i = c.geometry().unwrap().table_index(&users).unwrap();
    assert_eq!(
        c.table_colors[i],
        TableColors::new(hex(schema_swatch("public")), &after)
    );
    assert_ne!(
        c.table_colors[i],
        TableColors::new(hex(schema_swatch("public")), &before)
    );
}

#[test]
fn palette_comes_from_the_theme_tokens() {
    for theme in ColorTheme::ALL {
        for dark in [false, true] {
            let t = crate::app::theme::tokens(theme, dark);
            let p = Palette::for_theme(theme, dark);
            assert_eq!(p.key(), (theme.id(), dark));
            assert_eq!(p.background, t.canvas);
            assert_eq!(p.table_fill, t.cards);
            assert_eq!(p.text, t.text);
            assert_eq!(p.type_text, t.muted);
            assert_eq!(p.accent, t.accent);
            assert_eq!(p.related, t.related);
            assert_eq!(p.edge, t.edge);
            assert_eq!(p.pk_icon, t.pk);
            assert_eq!(p.note_fill, t.note_fill);
        }
    }
}
