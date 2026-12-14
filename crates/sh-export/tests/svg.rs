//! SVG export: golden file, escaping, selection and visual features (U16); the
//! decoration hook (migration-review U7).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use resvg::usvg::roxmltree;
use sh_ddl::parse_ddl;
use sh_export::{
    ColumnDecoration, Decorations, EdgeDecoration, EdgeKey, FONT_DATA, LegendRow, MONO_FONT_DATA,
    ResvgMetrics, SvgOptions, Swatch, TableBadge, TableDecoration, Theme, Tone, export_svg,
    export_svg_decorated,
};
use sh_geometry::{DiagramGeometry, EdgeKind, ExtraEdge, GeometryStyle, TextMetrics, TextStyle};
use sh_model::{
    Area, Column, DiagramDoc, Dialect, Note, QualifiedName, SchemaModel, Table, TableKind,
    TableLayout,
};

fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn two_tables() -> (SchemaModel, DiagramDoc) {
    let r = parse_ddl(
        "CREATE TABLE users (id bigint PRIMARY KEY, email text NOT NULL);
         CREATE TABLE orders (id bigint PRIMARY KEY,
                              user_id bigint NOT NULL REFERENCES users (id),
                              note text);",
        Dialect::PostgreSql,
    );
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let mut doc = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    doc.tables.insert(qn("users"), TableLayout::at(0, 0));
    doc.tables.insert(qn("orders"), TableLayout::at(320, 40));
    (r.schema, doc)
}

fn golden_path(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/svg")
        .join(file)
}

fn check_golden(file: &str, actual: &str) {
    let path = golden_path(file);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).expect("write golden");
    }
    let expected = std::fs::read_to_string(&path)
        .expect("golden file (run with UPDATE_GOLDEN=1 to create)")
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "golden mismatch for {file}");
}

/// Parses the SVG as XML (fails on malformed output).
fn parse(svg: &str) -> roxmltree::Document<'_> {
    roxmltree::Document::parse(svg).unwrap_or_else(|e| panic!("invalid XML: {e}\n{svg}"))
}

fn texts(doc: &roxmltree::Document<'_>) -> Vec<String> {
    doc.descendants()
        .filter(|n| n.has_tag_name("text"))
        .map(|n| n.text().unwrap_or_default().to_owned())
        .collect()
}

fn count_class(doc: &roxmltree::Document<'_>, class: &str) -> usize {
    doc.descendants()
        .filter(|n| n.attribute("class") == Some(class))
        .count()
}

#[test]
fn two_table_svg_has_both_tables_and_one_edge_and_matches_golden() {
    let (schema, doc) = two_tables();
    let svg = export_svg(&schema, &doc, &SvgOptions::default());
    let xml = parse(&svg);
    let texts = texts(&xml);
    assert!(texts.iter().any(|t| t == "public.users"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "public.orders"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "user_id"), "{texts:?}");
    assert_eq!(count_class(&xml, "line"), 1);
    assert_eq!(count_class(&xml, "relationship"), 1);
    assert_eq!(count_class(&xml, "table"), 2);
    check_golden("two_tables.svg", &svg);
}

#[test]
fn hostile_names_are_escaped() {
    let mut schema = SchemaModel::new();
    let name = QualifiedName::new("", "</text><script>alert(1)</script>");
    let mut t = Table::new(name.clone());
    t.columns.push(Column::new("a\"b'c&d", "x<y>\u{0}\u{1b}"));
    schema.insert_table(t);
    let mut doc = DiagramDoc::new("plain-sql", None);
    doc.tables.insert(
        name,
        TableLayout {
            color: Some("red\" onload=\"alert(1)".into()),
            ..TableLayout::at(0, 0)
        },
    );
    doc.areas.insert(
        "a".into(),
        Area {
            x: -50,
            y: -50,
            w: 600,
            h: 400,
            label: "<b>area</b>".into(),
            color: Some("#123".into()),
        },
    );
    let svg = export_svg(
        &schema,
        &doc,
        &SvgOptions {
            style: GeometryStyle {
                max_width: 1000.0,
                ..GeometryStyle::default()
            },
            ..SvgOptions::default()
        },
    );
    assert!(!svg.contains("<script"), "{svg}");
    assert!(!svg.contains("onload"), "{svg}");
    assert!(
        svg.contains("&lt;/text&gt;&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{svg}"
    );
    assert!(svg.contains("a&quot;b&apos;c&amp;d"), "{svg}");
    // The column is nullable: its type label carries the `?` mark.
    assert!(svg.contains("x&lt;y&gt;?<"), "control chars dropped: {svg}");
    assert!(svg.contains("&lt;b&gt;area&lt;/b&gt;"), "{svg}");
    let xml = parse(&svg);
    assert!(
        texts(&xml)
            .iter()
            .any(|t| t == "</text><script>alert(1)</script>")
    );
    assert_eq!(
        xml.descendants()
            .filter(|n| n.has_tag_name("script"))
            .count(),
        0
    );
}

#[test]
fn notes_are_plain_text_without_links_or_images() {
    let (schema, mut doc) = two_tables();
    doc.notes.insert(
        "n1".into(),
        Note {
            x: 0,
            y: 200,
            w: 260,
            h: 120,
            color: None,
            tables: BTreeSet::from([qn("users")]),
            text: "# Heading\nSee [docs](javascript:alert(1)) and ![img](file:///etc/passwd)"
                .into(),
        },
    );
    let svg = export_svg(&schema, &doc, &SvgOptions::default());
    let xml = parse(&svg);
    assert!(!svg.contains("<a"), "{svg}");
    assert!(!svg.contains("<image"), "{svg}");
    assert!(!svg.contains("href"), "{svg}");
    let all = texts(&xml).join(" ");
    assert!(all.contains("# Heading"), "{all}");
    assert!(all.contains("[docs](javascript:alert(1))"), "{all}");
    assert_eq!(count_class(&xml, "note"), 1);
}

#[test]
fn selection_limits_tables_edges_notes_and_areas() {
    let (mut schema, mut doc) = two_tables();
    let mut extra = Table::new(qn("zeta"));
    extra.columns.push(Column::new("id", "INT"));
    schema.insert_table(extra);
    doc.tables.insert(qn("zeta"), TableLayout::at(2000, 2000));
    doc.areas.insert(
        "far".into(),
        Area {
            x: 1900,
            y: 1900,
            w: 400,
            h: 300,
            label: "far".into(),
            color: None,
        },
    );
    doc.notes.insert(
        "zn".into(),
        Note {
            x: 2000,
            y: 2200,
            w: 100,
            h: 60,
            color: None,
            tables: BTreeSet::from([qn("zeta")]),
            text: "zeta note".into(),
        },
    );

    let only_users = SvgOptions {
        selection: Some(BTreeSet::from([qn("users")])),
        ..SvgOptions::default()
    };
    let svg = export_svg(&schema, &doc, &only_users);
    let xml = parse(&svg);
    assert_eq!(count_class(&xml, "table"), 1);
    assert_eq!(count_class(&xml, "relationship"), 0, "edge needs both ends");
    assert_eq!(count_class(&xml, "area"), 0);
    assert_eq!(count_class(&xml, "note"), 0);

    let both = SvgOptions {
        selection: Some(BTreeSet::from([qn("users"), qn("orders")])),
        ..SvgOptions::default()
    };
    let xml_svg = export_svg(&schema, &doc, &both);
    let xml = parse(&xml_svg);
    assert_eq!(count_class(&xml, "table"), 2);
    assert_eq!(count_class(&xml, "relationship"), 1);
    // The viewBox covers only the selection, not the far table.
    let root = xml.root_element();
    let w: f32 = root.attribute("width").unwrap().parse().unwrap();
    assert!(w < 1000.0, "width {w}");

    let all = export_svg(&schema, &doc, &SvgOptions::default());
    let xml = parse(&all);
    assert_eq!(count_class(&xml, "table"), 3);
    assert_eq!(count_class(&xml, "area"), 1);
    assert_eq!(count_class(&xml, "note"), 1);
}

#[test]
fn views_are_dashed_collapsed_tables_show_only_the_header_and_colors_apply() {
    let (mut schema, mut doc) = two_tables();
    let mut view = Table::new(qn("v"));
    view.kind = TableKind::View;
    view.columns.push(Column::new("id", "BIGINT"));
    schema.insert_table(view);
    doc.tables.insert(qn("v"), TableLayout::at(0, 300));
    doc.tables.get_mut(&qn("orders")).unwrap().collapsed = true;
    doc.tables.get_mut(&qn("users")).unwrap().color = Some("#ff8800".into());

    let svg = export_svg(&schema, &doc, &SvgOptions::default());
    let xml = parse(&svg);
    assert_eq!(count_class(&xml, "view"), 1);
    let view_group = xml
        .descendants()
        .find(|n| n.attribute("class") == Some("view"))
        .unwrap();
    assert!(
        view_group
            .descendants()
            .any(|n| n.attribute("stroke-dasharray").is_some())
    );
    let texts = texts(&xml);
    assert!(texts.iter().any(|t| t == "public.orders"));
    assert!(!texts.iter().any(|t| t == "note"), "collapsed rows hidden");
    assert!(svg.contains("fill=\"#ff8800\""), "{svg}");
    // The FK still draws, anchored at the collapsed header.
    assert_eq!(count_class(&xml, "relationship"), 1);
}

#[test]
fn background_theme_and_determinism() {
    let (schema, doc) = two_tables();
    let light = export_svg(&schema, &doc, &SvgOptions::default());
    assert_eq!(light, export_svg(&schema, &doc, &SvgOptions::default()));
    let first_child = |svg: &str| {
        let xml = parse(svg);
        let first = xml.root_element().first_element_child().unwrap();
        first.tag_name().name().to_owned()
    };
    assert_eq!(first_child(&light), "g", "no background rect");

    let dark = SvgOptions {
        theme: Theme::Dark,
        background: Some(Theme::Dark.background()),
        ..SvgOptions::default()
    };
    let dark_svg = export_svg(&schema, &doc, &dark);
    assert_ne!(light, dark_svg);
    let bg = Theme::Dark.background().to_hex();
    assert!(dark_svg.contains(&format!("fill=\"{bg}\"")), "{dark_svg}");
    assert_eq!(first_child(&dark_svg), "rect", "background rect first");
    // Numbers have at most two decimals.
    for attr in parse(&dark_svg).descendants().flat_map(|n| {
        n.attributes()
            .map(|a| a.value().to_owned())
            .collect::<Vec<_>>()
    }) {
        for token in attr.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
            if let Some((_, frac)) = token.split_once('.') {
                assert!(frac.len() <= 2, "{attr}");
            }
        }
    }
}

#[test]
fn embedded_font_is_optional() {
    let (schema, doc) = two_tables();
    let plain = export_svg(&schema, &doc, &SvgOptions::default());
    assert!(!plain.contains("@font-face"));
    let embedded = export_svg(
        &schema,
        &doc,
        &SvgOptions {
            embed_font: true,
            ..SvgOptions::default()
        },
    );
    assert!(embedded.contains("@font-face"));
    assert!(embedded.len() > plain.len() + 400_000);
    parse(&embedded);
}

#[test]
fn embedded_fonts_include_hack_and_type_text_references_it() {
    let (schema, doc) = two_tables();
    let svg = export_svg(
        &schema,
        &doc,
        &SvgOptions {
            embed_font: true,
            ..SvgOptions::default()
        },
    );
    // One @font-face per bundled face: Ubuntu Light (300) and Hack (400).
    assert!(
        svg.contains(
            "@font-face{font-family:'Ubuntu';font-weight:300;src:url(data:font/ttf;base64,"
        ),
        "no Ubuntu face"
    );
    assert!(
        svg.contains("@font-face{font-family:'Hack';font-weight:400;src:url(data:font/ttf;base64,"),
        "no Hack face"
    );
    assert!(svg.len() > MONO_FONT_DATA.len() + FONT_DATA.len());
    let xml = parse(&svg);
    let text_nodes: Vec<_> = xml
        .descendants()
        .filter(|n| n.has_tag_name("text"))
        .collect();
    let types: Vec<_> = text_nodes
        .iter()
        .filter(|n| n.attribute("font-family") == Some("Hack, monospace"))
        .map(|n| n.text().unwrap_or_default())
        .collect();
    assert_eq!(
        types,
        ["BIGINT", "BIGINT", "TEXT?", "BIGINT", "TEXT"],
        "every type, and only types, use Hack"
    );
    for n in &text_nodes {
        if n.attribute("font-family").is_some() {
            assert_eq!(n.attribute("font-weight"), Some("400"));
        }
    }
    // The root keeps Ubuntu Light for everything else.
    let root = xml.root_element();
    assert_eq!(root.attribute("font-family"), Some("Ubuntu, sans-serif"));
    assert_eq!(root.attribute("font-weight"), Some("300"));
}

#[test]
fn type_heavy_tables_are_sized_by_hack_advances() {
    // A table whose longest text is its type: the width follows the monospace
    // advances (every character of `numeric(12, 2)?` is one Hack advance).
    let mut t = Table::new(qn("t"));
    t.columns = vec![Column::new("p", "numeric(12, 2)")];
    let mut schema = SchemaModel::new();
    schema.insert_table(t);
    let mut doc = DiagramDoc::new("plain-sql", None);
    doc.tables.insert(qn("t"), TableLayout::at(0, 0));
    let metrics = ResvgMetrics::new();
    let style = GeometryStyle {
        min_width: 0.0,
        ..GeometryStyle::default()
    };
    let geo = DiagramGeometry::build(&schema, &doc, &metrics, &style);
    let row = &geo.tables[0].rows[0];
    assert_eq!(row.type_label, "numeric(12, 2)?");
    let one = metrics.measure("0", TextStyle::ColumnType).w;
    let w = metrics.measure(&row.type_label, TextStyle::ColumnType).w;
    assert!((w - 15.0 * one).abs() < 1e-3, "{w} vs 15 x {one}");
    assert!(
        row.type_rect.width() >= w,
        "{} < {w}",
        row.type_rect.width()
    );
}

#[test]
fn table_sizes_come_from_the_bundled_font_metrics() {
    let (schema, doc) = two_tables();
    let metrics = ResvgMetrics::new();
    let geo = DiagramGeometry::build(&schema, &doc, &metrics, &GeometryStyle::default());
    let svg = export_svg(&schema, &doc, &SvgOptions::default());
    let xml = parse(&svg);
    let first = xml
        .descendants()
        .find(|n| n.attribute("class") == Some("table"))
        .unwrap();
    let body = first.children().find(|n| n.has_tag_name("rect")).unwrap();
    let w: f32 = body.attribute("width").unwrap().parse().unwrap();
    assert_eq!(w, geo.tables[0].rect.width());
    // Sanity: the font is a real proportional face.
    let i = metrics.measure("iiii", TextStyle::Column).w;
    let m = metrics.measure("MMMM", TextStyle::Column).w;
    assert!(m > 2.0 * i, "{i} {m}");
}

#[test]
fn empty_diagram_is_a_valid_svg() {
    let svg = export_svg(
        &SchemaModel::new(),
        &DiagramDoc::new("plain-sql", None),
        &SvgOptions::default(),
    );
    let xml = parse(&svg);
    assert_eq!(xml.root_element().attribute("width"), Some("48"));
}

#[test]
fn nullable_types_carry_the_question_mark_and_fit_the_measured_slot() {
    let r = parse_ddl(
        "CREATE TABLE items (id bigint PRIMARY KEY, price numeric(12, 2), qty integer NOT NULL);",
        Dialect::PostgreSql,
    );
    let mut doc = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    doc.tables.insert(qn("items"), TableLayout::at(0, 0));
    let svg = export_svg(&r.schema, &doc, &SvgOptions::default());
    let texts = texts(&parse(&svg));
    assert!(texts.iter().any(|t| t == "NUMERIC(12,2)?"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "INTEGER"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "INTEGER?"), "{texts:?}");
    // (The parser spells types in upper case.) The slot is sized for the label, so nothing is elided.
    let metrics = ResvgMetrics::new();
    let geo = DiagramGeometry::build(&r.schema, &doc, &metrics, &GeometryStyle::default());
    let row = geo.tables[0].row("price").unwrap();
    assert_eq!(row.type_label, "NUMERIC(12,2)?");
    assert!(metrics.measure("NUMERIC(12,2)?", TextStyle::ColumnType).w <= row.type_rect.width());
}

// ---------- Decorations (migration-review U7) ----------

/// Five tables: `audit_log` added, `legacy` a ghost with an extra (ghost) edge to
/// `orders`, `users` renamed, `orders` changed (one column, one badge, one removed
/// column), `settings` undecorated and dimmed; a three-row legend.
fn decorated_case() -> (SchemaModel, DiagramDoc, Decorations) {
    let r = parse_ddl(
        "CREATE TABLE users (id bigint PRIMARY KEY, email text);
         CREATE TABLE orders (id bigint PRIMARY KEY,
                              user_id bigint REFERENCES users (id), total numeric);
         CREATE TABLE audit_log (id bigint PRIMARY KEY, user_id bigint REFERENCES users (id));
         CREATE TABLE legacy (id bigint PRIMARY KEY, order_id bigint);
         CREATE TABLE settings (id bigint PRIMARY KEY);",
        Dialect::PostgreSql,
    );
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let mut doc = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    doc.tables.insert(qn("users"), TableLayout::at(0, 0));
    doc.tables.insert(qn("orders"), TableLayout::at(320, 0));
    doc.tables.insert(qn("settings"), TableLayout::at(640, 0));
    doc.tables.insert(qn("audit_log"), TableLayout::at(0, 240));
    doc.tables.insert(qn("legacy"), TableLayout::at(320, 240));

    let mut d = Decorations {
        dim_undecorated: true,
        ..Decorations::default()
    };
    d.tables.insert(
        qn("audit_log"),
        TableDecoration {
            caption: "+ added".into(),
            ..TableDecoration::new(Tone::Positive)
        },
    );
    d.tables.insert(
        qn("legacy"),
        TableDecoration {
            ghost: true,
            caption: "- removed".into(),
            ..TableDecoration::new(Tone::Negative)
        },
    );
    d.tables.insert(
        qn("users"),
        TableDecoration {
            caption: "→ renamed from people".into(),
            ..TableDecoration::new(Tone::Accent)
        },
    );
    let mut orders = TableDecoration {
        caption: "~ changed".into(),
        header_count: Some("-1".into()),
        badges: vec![TableBadge {
            tone: Tone::Positive,
            text: "index +".into(),
        }],
        ..TableDecoration::new(Tone::Warning)
    };
    orders.columns.insert(
        "total".into(),
        ColumnDecoration {
            tone: Tone::Warning,
            glyph: "~".into(),
        },
    );
    d.tables.insert(qn("orders"), orders);

    let mut ghost_fk = r.schema.tables[&qn("orders")].foreign_keys[0].clone();
    ghost_fk.columns = vec!["order_id".into()];
    ghost_fk.referenced_table = qn("orders");
    ghost_fk.referenced_columns = vec!["id".into()];
    d.extra_edges.push(ExtraEdge {
        source: qn("legacy"),
        fk: ghost_fk,
    });
    d.edges.insert(
        EdgeKey {
            kind: EdgeKind::Extra,
            source: qn("legacy"),
            fk_index: 0,
        },
        EdgeDecoration {
            tone: Tone::Negative,
            ghost: true,
            label: "×".into(),
        },
    );
    d.edges.insert(
        EdgeKey {
            kind: EdgeKind::Schema,
            source: qn("audit_log"),
            fk_index: 0,
        },
        EdgeDecoration {
            tone: Tone::Positive,
            ghost: false,
            label: "+".into(),
        },
    );
    d.legend = vec![
        LegendRow {
            swatch: None,
            text: "Base main (merge-base a1b2c3d4e5f6) vs working copy".into(),
        },
        LegendRow {
            swatch: Some(Swatch::Table {
                tone: Tone::Positive,
                ghost: false,
            }),
            text: "+ added".into(),
        },
        LegendRow {
            swatch: Some(Swatch::Edge {
                tone: Tone::Negative,
                ghost: true,
            }),
            text: "× removed relationship".into(),
        },
    ];
    (r.schema, doc, d)
}

/// Title text → body rect `(x, y, width, height)` of every table group.
fn table_boxes(svg: &str) -> BTreeMap<String, [String; 4]> {
    let xml = parse(svg);
    xml.descendants()
        .filter(|n| {
            n.has_tag_name("g")
                && n.attribute("class")
                    .is_some_and(|c| c.split(' ').any(|w| w == "table" || w == "view"))
        })
        .map(|g| {
            let body = g.children().find(|n| n.has_tag_name("rect")).unwrap();
            let title = g.children().find(|n| n.has_tag_name("text")).unwrap();
            let a = |k: &str| body.attribute(k).unwrap().to_owned();
            (
                title.text().unwrap_or_default().to_owned(),
                [a("x"), a("y"), a("width"), a("height")],
            )
        })
        .collect()
}

fn group_with_class<'a>(
    xml: &'a roxmltree::Document<'a>,
    class: &str,
) -> Vec<roxmltree::Node<'a, 'a>> {
    xml.descendants()
        .filter(|n| {
            n.attribute("class")
                .is_some_and(|c| c.split(' ').any(|w| w == class))
        })
        .collect()
}

#[test]
fn default_decorations_leave_the_output_unchanged() {
    let (schema, doc) = two_tables();
    for options in [
        SvgOptions::default(),
        SvgOptions {
            theme: Theme::Dark,
            background: Some(Theme::Dark.background()),
            ..SvgOptions::default()
        },
    ] {
        assert_eq!(
            export_svg_decorated(&schema, &doc, &options, &Decorations::default()),
            export_svg(&schema, &doc, &options)
        );
    }
}

#[test]
fn decorated_svg_marks_every_state_and_matches_golden() {
    let (schema, doc, d) = decorated_case();
    let svg = export_svg_decorated(&schema, &doc, &SvgOptions::default(), &d);
    let xml = parse(&svg);
    let texts = texts(&xml);
    for t in [
        "+ added",
        "- removed",
        // Hack draws the arrow (Ubuntu Light lacks it) as its own element.
        "→",
        " renamed from people",
        "~ changed",
        "-1",
        "index +",
        "~",
        "×",
        "Base main (merge-base a1b2c3d4e5f6) vs working copy",
        "× removed relationship",
    ] {
        assert!(texts.iter().any(|x| x == t), "missing {t:?} in {texts:?}");
    }
    // Every state has its class; the ghost has a dotted border, not the views' dash.
    for class in [
        "positive", "negative", "accent", "warning", "ghost", "dimmed",
    ] {
        assert!(!group_with_class(&xml, class).is_empty(), "class {class}");
    }
    let ghost = &group_with_class(&xml, "ghost")[0];
    assert!(
        ghost
            .descendants()
            .any(|n| n.attribute("stroke-dasharray").is_some_and(|v| v != "6 4")),
        "ghost outline"
    );
    // The extra edge is drawn with a dashed line; there are two schema edges plus
    // it, and every edge carries a state class (the undecorated one is dimmed).
    assert_eq!(count_class(&xml, "relationship"), 0);
    assert_eq!(group_with_class(&xml, "relationship").len(), 3);
    let ghost_edges: Vec<_> = group_with_class(&xml, "relationship")
        .into_iter()
        .filter(|n| n.attribute("class").unwrap().contains("ghost"))
        .collect();
    assert_eq!(ghost_edges.len(), 1);
    assert!(ghost_edges[0].children().any(|n| {
        n.attribute("class") == Some("line") && n.attribute("stroke-dasharray").is_some()
    }));
    // Legend: one box, three rows.
    let legend = group_with_class(&xml, "legend");
    assert_eq!(legend.len(), 1);
    assert_eq!(
        legend[0]
            .descendants()
            .filter(|n| n.has_tag_name("text"))
            .count(),
        3
    );
    check_golden("decorated_states.svg", &svg);
}

#[test]
fn decorations_keep_table_geometry() {
    let (schema, doc, d) = decorated_case();
    let plain = export_svg(&schema, &doc, &SvgOptions::default());
    let decorated = export_svg_decorated(&schema, &doc, &SvgOptions::default(), &d);
    let before = table_boxes(&plain);
    assert_eq!(before.len(), 5);
    assert_eq!(table_boxes(&decorated), before);
    // The legend and captions widen the canvas; nothing is cut off.
    let size = |svg: &str| {
        let xml = parse(svg);
        let root = xml.root_element();
        let h: f32 = root.attribute("height").unwrap().parse().unwrap();
        h
    };
    assert!(size(&decorated) > size(&plain));
}

#[test]
fn legend_and_caption_text_is_escaped_in_text_nodes_only() {
    let (schema, doc, mut d) = decorated_case();
    let hostile = "<script>alert(1)</script> & \"x\"";
    d.legend.push(LegendRow {
        swatch: None,
        text: hostile.into(),
    });
    d.tables.get_mut(&qn("users")).unwrap().caption = hostile.into();
    let svg = export_svg_decorated(&schema, &doc, &SvgOptions::default(), &d);
    assert!(!svg.contains("<script>"), "{svg}");
    assert!(svg.contains("&lt;script&gt;alert(1)&lt;/script&gt; &amp; &quot;x&quot;"));
    let xml = parse(&svg);
    assert_eq!(texts(&xml).iter().filter(|t| *t == hostile).count(), 2);
    for n in xml.descendants() {
        for a in n.attributes() {
            assert!(!a.value().contains("script"), "{}={}", a.name(), a.value());
        }
    }
}

#[test]
fn legend_alone_renders_on_an_empty_diagram() {
    let d = Decorations {
        legend: vec![LegendRow {
            swatch: None,
            text: "No schema changes".into(),
        }],
        ..Decorations::default()
    };
    let svg = export_svg_decorated(
        &SchemaModel::new(),
        &DiagramDoc::new("plain-sql", None),
        &SvgOptions::default(),
        &d,
    );
    let xml = parse(&svg);
    assert!(texts(&xml).iter().any(|t| t == "No schema changes"));
    let w: f32 = xml
        .root_element()
        .attribute("width")
        .unwrap()
        .parse()
        .unwrap();
    assert!(w > 48.0, "{w}");
    sh_export::export_png(&svg, &sh_export::PngOptions::default()).expect("valid PNG");
}

#[test]
fn decorated_output_is_deterministic_as_svg_and_png() {
    let (schema, doc, d) = decorated_case();
    let a = export_svg_decorated(&schema, &doc, &SvgOptions::default(), &d);
    let b = export_svg_decorated(&schema, &doc, &SvgOptions::default(), &d.clone());
    assert_eq!(a, b);
    let opts = sh_export::PngOptions {
        scale: sh_export::PngScale::X2,
        background: Some(Theme::Light.background()),
    };
    let pa = sh_export::export_png(&a, &opts).unwrap();
    let pb = sh_export::export_png(&b, &opts).unwrap();
    assert_eq!(pa, pb);
}

// ---- Viewer theme hooks (viewer/CLI plan, KTD8) ----

/// Two tables (one with a user colour, one collapsed), a view, an FK, an
/// area and a note without colours, and a coloured area and note.
fn hooks_case() -> (SchemaModel, DiagramDoc) {
    let (mut schema, mut doc) = two_tables();
    let mut view = Table::new(qn("v"));
    view.kind = TableKind::View;
    view.columns.push(Column::new("id", "BIGINT"));
    schema.insert_table(view);
    doc.tables.insert(qn("v"), TableLayout::at(0, 300));
    doc.tables.get_mut(&qn("users")).unwrap().color = Some(USER_COLOR.into());
    for (id, color) in [("plain", None), ("coloured", Some(USER_AREA))] {
        doc.areas.insert(
            id.into(),
            Area {
                x: -40,
                y: -40,
                w: 700,
                h: 500,
                label: format!("{id} area"),
                color: color.map(str::to_string),
            },
        );
    }
    for (id, color) in [("n1", None), ("n2", Some(USER_NOTE))] {
        doc.notes.insert(
            id.into(),
            Note {
                x: 0,
                y: 500,
                w: 200,
                h: 80,
                color: color.map(str::to_string),
                tables: BTreeSet::new(),
                text: format!("note {id}"),
            },
        );
    }
    (schema, doc)
}

const USER_COLOR: &str = "#3498db";
const USER_AREA: &str = "#2ecc71";
const USER_NOTE: &str = "#9b59b6";

fn hooks() -> SvgOptions {
    SvgOptions {
        hooks: true,
        ..SvgOptions::default()
    }
}

fn classes<'a>(n: &roxmltree::Node<'a, 'a>) -> Vec<&'a str> {
    n.attribute("class")
        .map(|c| c.split(' ').collect())
        .unwrap_or_default()
}

#[test]
fn hooks_are_off_by_default_and_change_nothing_then() {
    assert!(!SvgOptions::default().hooks);
    let (schema, doc) = hooks_case();
    let svg = export_svg(&schema, &doc, &SvgOptions::default());
    let xml = parse(&svg);
    for n in xml.descendants() {
        assert!(
            !classes(&n)
                .iter()
                .any(|c| c.starts_with("fill-") || c.starts_with("stroke-")),
            "{:?}",
            classes(&n)
        );
        assert_eq!(n.attribute("id"), None, "no ids without hooks");
    }
}

#[test]
fn hooks_mark_every_palette_colour_with_one_role_class_per_attribute() {
    let (schema, doc) = hooks_case();
    let svg = export_svg(&schema, &doc, &hooks());
    let xml = parse(&svg);
    let palette = Theme::Light.palette();
    let user: Vec<String> = [USER_COLOR, USER_AREA, USER_NOTE]
        .iter()
        .map(|c| sh_export::Rgba::parse_hex(c).unwrap().to_hex())
        .collect();
    let mut marked = 0;
    for n in xml.descendants().filter(|n| n.is_element()) {
        let classes = classes(&n);
        for attr in ["fill", "stroke"] {
            let prefix = format!("{attr}-");
            let roles: Vec<&str> = classes
                .iter()
                .filter_map(|c| c.strip_prefix(prefix.as_str()))
                .collect();
            let Some(value) = n.attribute(attr) else {
                assert!(roles.is_empty(), "{attr} role without {attr}: {classes:?}");
                continue;
            };
            if value == "none" || user.iter().any(|u| u == value) {
                assert!(roles.is_empty(), "user colour {value} has {roles:?}");
                continue;
            }
            // A contrasting title on a user-coloured header is no palette role.
            if n.has_tag_name("text") && (value == "#111827" || value == "#ffffff") {
                let in_coloured = n.ancestors().any(|a| {
                    a.children().any(|c| {
                        c.attribute("fill")
                            .is_some_and(|f| user.iter().any(|u| u == f))
                    })
                });
                if in_coloured && roles.is_empty() {
                    continue;
                }
            }
            assert_eq!(
                roles.len(),
                1,
                "<{}> {attr}={value} {classes:?}",
                n.tag_name().name()
            );
            let role = sh_export::Role::ALL
                .into_iter()
                .find(|r| r.name() == roles[0])
                .unwrap_or_else(|| panic!("unknown role {}", roles[0]));
            assert_eq!(palette.color(role).to_hex(), value, "{role:?}");
            marked += 1;
        }
    }
    assert!(marked > 20, "{marked}");
    // The user-coloured header carries no role class.
    let header = xml
        .descendants()
        .find(|n| n.attribute("fill") == Some(user[0].as_str()))
        .unwrap();
    assert!(classes(&header).is_empty(), "{:?}", classes(&header));
    // Existing classes are kept, the role appended.
    assert!(
        xml.descendants()
            .any(|n| classes(&n) == ["relationship", "stroke-edge"])
    );
}

#[test]
fn hooks_give_table_groups_ids_in_geometry_order() {
    let (schema, doc) = hooks_case();
    let svg = export_svg(&schema, &doc, &hooks());
    let xml = parse(&svg);
    let geo = DiagramGeometry::build(
        &schema,
        &doc,
        &ResvgMetrics::new(),
        &GeometryStyle::default(),
    );
    let groups: Vec<_> = xml
        .descendants()
        .filter(|n| {
            let c = classes(n);
            c.first().is_some_and(|f| *f == "table" || *f == "view")
        })
        .collect();
    assert_eq!(groups.len(), geo.tables.len());
    for (i, (g, t)) in groups.iter().zip(&geo.tables).enumerate() {
        assert_eq!(g.attribute("id"), Some(format!("t{i}").as_str()));
        let title = g
            .descendants()
            .find(|n| n.has_tag_name("text"))
            .and_then(|n| n.text())
            .unwrap();
        assert_eq!(title, t.title);
    }
    let ids = xml.descendants().filter(|n| n.attribute("id").is_some());
    assert_eq!(ids.count(), geo.tables.len(), "only table groups get ids");
}

#[test]
fn hooked_output_is_deterministic_and_carries_no_style_links_or_foreign_objects() {
    let (mut schema, mut doc) = hooks_case();
    // Hostile text still lands in text nodes only.
    let mut t = Table::new(qn("x"));
    t.comment = Some("<a href=\"x\">".into());
    t.columns.push(Column::new("style=\"a\"", "href"));
    schema.insert_table(t);
    doc.tables.insert(qn("x"), TableLayout::at(900, 0));
    doc.notes.get_mut("n1").unwrap().text = "[link](http://x) <foreignObject>".into();
    let a = export_svg(&schema, &doc, &hooks());
    assert_eq!(a, export_svg(&schema, &doc, &hooks()));
    let xml = parse(&a);
    for n in xml.descendants().filter(|n| n.is_element()) {
        assert!(!n.has_tag_name("foreignObject") && !n.has_tag_name("use"));
        assert!(!n.has_tag_name("image") && !n.has_tag_name("script"));
        for attr in n.attributes() {
            assert!(!matches!(attr.name(), "style" | "href"), "{}", attr.name());
        }
    }
    assert!(!a.contains("<foreignObject"));
}

#[test]
fn hooks_leave_decoration_tones_unclassed() {
    let (schema, doc, d) = decorated_case();
    let svg = export_svg_decorated(&schema, &doc, &hooks(), &d);
    let xml = parse(&svg);
    let tones: Vec<String> = Tone::ALL
        .iter()
        .map(|t| t.color(Theme::Light).to_hex())
        .collect();
    let palette_hexes: Vec<String> = sh_export::Role::ALL
        .iter()
        .map(|r| Theme::Light.palette().color(*r).to_hex())
        .collect();
    let mut toned = 0;
    for n in xml.descendants().filter(|n| n.is_element()) {
        for attr in ["fill", "stroke"] {
            let Some(v) = n.attribute(attr) else { continue };
            if tones.iter().any(|t| t == v) && !palette_hexes.iter().any(|p| p == v) {
                toned += 1;
                let prefix = format!("{attr}-");
                assert!(
                    !classes(&n).iter().any(|c| c.starts_with(prefix.as_str())),
                    "{v} {:?}",
                    classes(&n)
                );
            }
        }
    }
    assert!(toned > 0);
}

#[test]
fn role_names_are_stable_and_distinct() {
    let names: Vec<_> = sh_export::Role::ALL.iter().map(|r| r.name()).collect();
    assert_eq!(
        names,
        [
            "background",
            "table-fill",
            "table-border",
            "header-fill",
            "title-text",
            "text",
            "type-text",
            "row-separator",
            "edge",
            "pk-badge",
            "fk-badge",
            "area",
            "area-text",
            "note-fill",
            "note-border",
            "note-text",
        ]
    );
    let p = Theme::Dark.palette();
    assert_eq!(p.color(sh_export::Role::Edge), p.edge);
    assert_eq!(p.color(sh_export::Role::NoteText), p.note_text);
}
