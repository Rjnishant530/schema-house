//! U18 metrics parity: the canvas (`EguiMetrics`, the `diagram` family the
//! app installs with its fonts: Ubuntu Light, while the frame uses IBM Plex;
//! and `diagram-mono`, Hack, for column types) and the export
//! (`sh_export::ResvgMetrics`, the same Ubuntu Light and Hack faces through
//! harfrust) measure names within tolerance, so table sizes agree between
//! canvas and SVG/PNG.

use eframe::egui;
use schemahouse::canvas::EguiMetrics;
use sh_export::ResvgMetrics;
use sh_geometry::{DiagramGeometry, GeometryStyle, TextMetrics, TextStyle};

/// Allowed width difference: 2 px or 2 %, whichever is larger.
fn tolerance(w: f32) -> f32 {
    (w * 0.02).max(2.0)
}

const NAMES: &[&str] = &[
    "id",
    "users",
    "public.orders",
    "created_at",
    "updated_at",
    "customer_email_address",
    "bigint",
    "timestamp with time zone",
    "character varying(255)",
    "PK",
    "FK",
    "WWWWWWWWWW",
    "iiiiiiiiii",
    "Ärger_über_Straße",
    "sales.order_line_items",
    "AVeryLongTableNameThatWillBeElidedSomewhere_v2",
    "numeric(12, 2)",
    "numeric(12, 2)?",
    "TIMESTAMP WITH TIME ZONE?",
];

fn egui_metrics() -> EguiMetrics {
    EguiMetrics::new(app_context())
}

/// A context with the app fonts installed and one pass run.
fn app_context() -> egui::Context {
    let ctx = egui::Context::default();
    // The app's fonts (Plex for the frame, `diagram` for the canvas), as
    // `SchemaHouseApp` installs them. Fonts exist after the first pass.
    schemahouse::app::fonts::install(&ctx);
    let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
    out.textures_delta.clear();
    ctx
}

#[test]
fn egui_and_resvg_measure_names_within_tolerance() {
    let e = egui_metrics();
    let r = ResvgMetrics::new();
    let mut worst = (0.0f32, String::new());
    for style in TextStyle::ALL {
        for name in NAMES {
            let a = e.measure(name, style).w;
            let b = r.measure(name, style).w;
            let d = (a - b).abs();
            if d > worst.0 {
                worst = (d, format!("{name:?} {style:?}: egui {a} resvg {b}"));
            }
            assert!(
                d <= tolerance(a.max(b)),
                "{name:?} {style:?}: egui {a} vs resvg {b} (diff {d})"
            );
        }
        assert_eq!(e.measure("", style).w, 0.0);
    }
    println!(
        "metrics_parity: worst difference {:.2} ({})",
        worst.0, worst.1
    );
}

#[test]
fn table_sizes_agree_between_canvas_and_export_for_the_golden_fixture() {
    // The SQLite fixture schema, parsed, laid out on a simple grid.
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/dbmate-sqlite/db/migrations");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    let sql: String = files
        .iter()
        .map(|p| {
            let t = std::fs::read_to_string(p).unwrap();
            t.split("-- migrate:down").next().unwrap().to_string()
        })
        .collect();
    let schema = sh_ddl::parse_ddl(&sql, sh_model::Dialect::Sqlite).schema;
    assert!(schema.tables.len() >= 4);
    let mut doc = sh_model::DiagramDoc::new("dbmate", Some(sh_model::Dialect::Sqlite));
    for (i, q) in schema.tables.keys().enumerate() {
        doc.tables
            .insert(q.clone(), sh_model::TableLayout::at(i as i32 * 500, 0));
    }
    let style = GeometryStyle::default();
    let ge = DiagramGeometry::build(&schema, &doc, &egui_metrics(), &style);
    let gr = DiagramGeometry::build(&schema, &doc, &ResvgMetrics::new(), &style);
    assert_eq!(ge.tables.len(), gr.tables.len());
    for (a, b) in ge.tables.iter().zip(&gr.tables) {
        assert_eq!(a.name, b.name);
        assert_eq!(a.rect.height(), b.rect.height(), "{}", a.name);
        let (wa, wb) = (a.rect.width(), b.rect.width());
        assert!(
            (wa - wb).abs() <= tolerance(wa.max(wb)),
            "{}: canvas width {wa} vs export width {wb}",
            a.name
        );
    }
}

#[test]
fn canvas_text_uses_the_diagram_family_not_the_plex_frame_font() {
    let ctx = app_context();
    let e = EguiMetrics::new(ctx.clone());
    let font = EguiMetrics::font_id(TextStyle::Column);
    assert_eq!(
        font.family,
        egui::FontFamily::Name(schemahouse::app::fonts::DIAGRAM_FAMILY.into())
    );
    // The frame's proportional font (Plex) measures differently, so the
    // parity above really depends on the diagram family.
    let r = ResvgMetrics::new();
    let text = "customer_email_address";
    let plex = ctx.fonts_mut(|f| {
        f.layout_no_wrap(
            text.to_owned(),
            egui::FontId::proportional(font.size),
            egui::Color32::WHITE,
        )
        .size()
        .x
    });
    let diagram = e.measure(text, TextStyle::Column).w;
    assert!(
        (plex - diagram).abs() > 2.0,
        "plex {plex} diagram {diagram}"
    );
    assert!((diagram - r.measure(text, TextStyle::Column).w).abs() <= 2.0);
}

#[test]
fn nullable_type_label_measures_the_same_and_keeps_its_mark_on_canvas_and_export() {
    // U3: a nullable column's type label is `data_type?` on both sides, the
    // slot is sized for it, and neither side elides the `?`.
    let mut t = sh_model::Table::new(sh_model::QualifiedName::new("sales", "order_items"));
    let mut id = sh_model::Column::new("id", "bigint");
    id.nullable = false;
    let price = sh_model::Column::new("unit_price", "numeric(12, 2)");
    assert!(price.nullable);
    t.columns = vec![id, price];
    let layout = sh_model::TableLayout::at(0, 0);
    let style = GeometryStyle::default();
    let e = egui_metrics();
    let r = ResvgMetrics::new();
    let ge = sh_geometry::TableGeometry::compute(&t, &layout, &e, &style);
    let gr = sh_geometry::TableGeometry::compute(&t, &layout, &r, &style);
    let (re, rr) = (ge.row("unit_price").unwrap(), gr.row("unit_price").unwrap());
    assert_eq!(re.type_label, "numeric(12, 2)?");
    assert_eq!(rr.type_label, "numeric(12, 2)?");
    let (we, wr) = (
        e.measure(&re.type_label, TextStyle::ColumnType).w,
        r.measure(&rr.type_label, TextStyle::ColumnType).w,
    );
    assert!(
        (we - wr).abs() <= tolerance(we.max(wr)),
        "egui {we} resvg {wr}"
    );
    let (se, sr) = (re.type_rect.width(), rr.type_rect.width());
    assert!(
        (se - sr).abs() <= tolerance(se.max(sr)),
        "slots {se} vs {sr}"
    );
    assert_eq!(
        sh_geometry::elide_type(&re.data_type, re.nullable, se, &e),
        "numeric(12, 2)?"
    );
    assert_eq!(
        sh_geometry::elide_type(&rr.data_type, rr.nullable, sr, &r),
        "numeric(12, 2)?"
    );
    // And the export draws exactly that label.
    let mut schema = sh_model::SchemaModel::new();
    schema.insert_table(t.clone());
    let mut doc = sh_model::DiagramDoc::new("plain-sql", None);
    doc.tables.insert(t.name.clone(), layout);
    let svg = sh_export::export_svg(&schema, &doc, &sh_export::SvgOptions::default());
    assert!(svg.contains(">numeric(12, 2)?</text>"), "{svg}");
}

/// A one-column table whose longest text is its type, `numeric(12, 2)`
/// (nullable or not), with no minimum width so the type sets the width.
fn type_dominant_table(nullable: bool) -> sh_model::Table {
    let mut t = sh_model::Table::new(sh_model::QualifiedName::new("", "t"));
    let mut c = sh_model::Column::new("p", "numeric(12, 2)");
    c.nullable = nullable;
    t.columns = vec![c];
    t
}

#[test]
fn column_types_use_the_monospace_diagram_family() {
    // U4 (R6): types are drawn and measured in `diagram-mono` (Hack), every
    // other diagram style in `diagram` (Ubuntu Light).
    let mono = egui::FontFamily::Name(schemahouse::app::fonts::DIAGRAM_MONO_FAMILY.into());
    let sans = egui::FontFamily::Name(schemahouse::app::fonts::DIAGRAM_FAMILY.into());
    for style in TextStyle::ALL {
        let expected = if style == TextStyle::ColumnType {
            &mono
        } else {
            &sans
        };
        assert_eq!(&EguiMetrics::font_id(style).family, expected, "{style:?}");
    }
    // Monospace on both sides: `i` and `W` have the same advance.
    let e = egui_metrics();
    let r = ResvgMetrics::new();
    for m in [&e as &dyn TextMetrics, &r] {
        let i = m.measure("iiii", TextStyle::ColumnType).w;
        let w = m.measure("WWWW", TextStyle::ColumnType).w;
        assert!((i - w).abs() < 0.01, "{i} {w}");
    }
}

#[test]
fn type_dominant_tables_have_the_same_width_on_canvas_and_export() {
    let style = GeometryStyle {
        min_width: 0.0,
        ..GeometryStyle::default()
    };
    let layout = sh_model::TableLayout::at(0, 0);
    let e = egui_metrics();
    let r = ResvgMetrics::new();
    for (nullable, label) in [(false, "numeric(12, 2)"), (true, "numeric(12, 2)?")] {
        let t = type_dominant_table(nullable);
        let ge = sh_geometry::TableGeometry::compute(&t, &layout, &e, &style);
        let gr = sh_geometry::TableGeometry::compute(&t, &layout, &r, &style);
        let (re, rr) = (&ge.rows[0], &gr.rows[0]);
        assert_eq!(re.type_label, label);
        assert_eq!(rr.type_label, label);
        // The type is the longest text, so it sets the width.
        let tw = r.measure(label, TextStyle::ColumnType).w;
        assert!(tw > r.measure("t", TextStyle::Title).w);
        assert!(tw > r.measure("p", TextStyle::Column).w);
        let (we, wr) = (ge.rect.width(), gr.rect.width());
        assert!(
            (we - wr).abs() <= tolerance(we.max(wr)),
            "{label}: canvas width {we} vs export width {wr}"
        );
        let (ae, ar) = (
            e.measure(label, TextStyle::ColumnType).w,
            r.measure(label, TextStyle::ColumnType).w,
        );
        assert!((ae - ar).abs() <= 0.5, "{label}: egui {ae} resvg {ar}");
        // Neither side elides the type.
        assert_eq!(
            sh_geometry::elide_type(&re.data_type, nullable, re.type_rect.width(), &e),
            label
        );
        assert_eq!(
            sh_geometry::elide_type(&rr.data_type, nullable, rr.type_rect.width(), &r),
            label
        );
    }
}
