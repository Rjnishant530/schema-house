//! The review image (migration-review plan U12).

use std::path::PathBuf;

use resvg::tiny_skia::Pixmap;
use resvg::usvg::roxmltree;
use sh_export::{PngOptions, PngScale, SvgOptions, Theme};
use sh_geometry::{DiagramGeometry, GeometryStyle, Rect};
use sh_model::{DiagramDoc, Dialect, TableLayout};
use sh_review::{ImageScope, Notice, Review, review_png, review_svg};

mod common;

use common::*;

fn golden(file: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/svg")
        .join(file);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).expect("write golden");
    }
    let expected = std::fs::read_to_string(&path)
        .expect("golden file (run with UPDATE_GOLDEN=1 to create)")
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "golden mismatch for {file}");
}

fn svg(review: &Review, scope: ImageScope) -> String {
    review_svg(review, scope, &SvgOptions::default())
}

fn parse(svg: &str) -> roxmltree::Document<'_> {
    roxmltree::Document::parse(svg).unwrap_or_else(|e| panic!("invalid XML: {e}\n{svg}"))
}

fn classes<'a>(n: &roxmltree::Node<'a, 'a>) -> Vec<&'a str> {
    n.attribute("class")
        .map(|c| c.split(' ').collect())
        .unwrap_or_default()
}

/// The text of every `<text>` under `n`.
fn texts_in(n: &roxmltree::Node<'_, '_>) -> Vec<String> {
    n.descendants()
        .filter(|d| d.has_tag_name("text"))
        .map(|d| d.text().unwrap_or_default().to_owned())
        .collect()
}

/// The group of the table titled `title`.
fn table_group<'a>(xml: &'a roxmltree::Document<'a>, title: &str) -> roxmltree::Node<'a, 'a> {
    xml.descendants()
        .find(|n| {
            n.has_tag_name("g")
                && classes(n).iter().any(|c| *c == "table" || *c == "view")
                && n.children()
                    .find(|c| c.has_tag_name("text"))
                    .and_then(|t| t.text())
                    == Some(title)
        })
        .unwrap_or_else(|| panic!("no table {title}"))
}

fn has_table(xml: &roxmltree::Document<'_>, title: &str) -> bool {
    xml.descendants().any(|n| {
        n.has_tag_name("text") && n.text() == Some(title) && {
            let g = n.parent().unwrap();
            classes(&g).contains(&"table")
        }
    })
}

fn legend_texts(xml: &roxmltree::Document<'_>) -> Vec<String> {
    let legend = xml
        .descendants()
        .find(|n| classes(n).contains(&"legend"))
        .expect("legend");
    texts_in(&legend)
}

// ---------- AE2 ----------

/// Covers AE2.
#[test]
fn ae2_image_marks_the_added_table_the_ghost_and_the_rename() {
    let review = ae2().review();
    let svg = svg(&review, ImageScope::default());
    let xml = parse(&svg);

    let audit = table_group(&xml, "public.audit_log");
    assert!(
        classes(&audit).contains(&"positive"),
        "{:?}",
        classes(&audit)
    );
    assert!(texts_in(&audit).contains(&"+ added".to_owned()));

    let ghost = table_group(&xml, "public.legacy_sessions");
    assert!(classes(&ghost).contains(&"ghost"), "{:?}", classes(&ghost));
    assert!(texts_in(&ghost).contains(&"- removed".to_owned()));

    let accounts = table_group(&xml, "public.accounts");
    assert!(classes(&accounts).contains(&"accent"));
    assert!(
        texts_in(&accounts)
            .iter()
            .any(|t| t.contains("renamed from public.users")),
        "{:?}",
        texts_in(&accounts)
    );
    // The accepted rename's ghost is not drawn.
    assert!(!has_table(&xml, "public.users"));

    // audit_log → accounts is an added line; legacy_sessions → accounts a ghost line.
    let edges: Vec<Vec<&str>> = xml
        .descendants()
        .filter(|n| classes(n).contains(&"relationship"))
        .map(|n| classes(&n))
        .collect();
    assert_eq!(edges.len(), 2, "{edges:?}");
    assert!(
        edges.contains(&vec!["relationship", "positive"]),
        "{edges:?}"
    );
    assert!(
        edges.contains(&vec!["relationship", "negative", "ghost"]),
        "{edges:?}"
    );

    // The legend names both sides and the states present.
    let legend = legend_texts(&xml);
    for t in [
        "Base: main (merge-base a1b2c3d4e5f6)",
        "Head: working copy of feature/audit",
        "+ added",
        "- removed",
        " renamed",
        "× removed relationship",
    ] {
        assert!(legend.iter().any(|l| l == t), "missing {t:?} in {legend:?}");
    }
    assert!(!legend.iter().any(|l| l.contains("changed")), "{legend:?}");
    golden("ae2.svg", &svg);
}

/// Covers AE2: unticking the rename shows `users` as a ghost and `accounts` as
/// added.
#[test]
fn ae2_unticked_rename_draws_a_ghost_and_an_added_table() {
    let mut review = ae2().review();
    assert!(review.set_rename(&qn("users"), &qn("accounts"), false));
    let xml_text = svg(&review, ImageScope::default());
    let xml = parse(&xml_text);
    assert!(classes(&table_group(&xml, "public.users")).contains(&"ghost"));
    assert!(classes(&table_group(&xml, "public.accounts")).contains(&"positive"));
}

// ---------- AE3 ----------

/// Covers AE3.
#[test]
fn ae3_legend_carries_the_stale_warning() {
    let mut case = ae2();
    case.notices = vec![Notice::Stale {
        missing: 2,
        differing: 0,
        settings_differ: false,
    }];
    let review = case.review();
    let xml_text = svg(&review, ImageScope::default());
    let legend = legend_texts(&parse(&xml_text));
    let stale = "Base snapshot is stale: 2 migrations at this commit are not in it";
    let at = legend
        .iter()
        .position(|l| l == stale)
        .expect("stale warning");
    // Right after the header rows.
    assert_eq!(at, 2, "{legend:?}");
}

#[test]
fn legend_values_use_the_review_escaper() {
    let mut case = ae2();
    case.header.head.branch = Some("feat\u{202e}<b>&".into());
    let review = case.review();
    let xml_text = svg(&review, ImageScope::default());
    assert!(!xml_text.contains('\u{202e}'));
    let legend = legend_texts(&parse(&xml_text));
    assert!(
        legend.contains(&"Head: working copy of feat\\u{202E}<b>&".to_owned()),
        "{legend:?}"
    );
}

// ---------- scope ----------

/// `x` (changed) → `n1` → `far`.
fn chain_case() -> Case {
    let base = schema_of(vec![
        table("x", &[], &[("n1_id", "n1")]),
        table("n1", &[], &[("far_id", "far")]),
        table("far", &[], &[]),
    ]);
    let head = schema_of(vec![
        table("x", &["new_col"], &[("n1_id", "n1")]),
        table("n1", &[], &[("far_id", "far")]),
        table("far", &[], &[]),
    ]);
    Case::new(base, head)
}

#[test]
fn default_scope_is_changed_tables_plus_neighbours_and_whole_has_everything() {
    let mut review = chain_case().review();
    let changed = svg(&review, ImageScope::ChangedAndNeighbours);
    let xml = parse(&changed);
    assert!(has_table(&xml, "public.x"));
    assert!(has_table(&xml, "public.n1"));
    assert!(!has_table(&xml, "public.far"), "two hops away");

    let whole = svg(&review, ImageScope::Whole);
    let xml = parse(&whole);
    assert!(has_table(&xml, "public.far"));
    // Unchanged tables are dimmed; the changed one is marked with its column.
    assert!(classes(&table_group(&xml, "public.far")).contains(&"dimmed"));
    let x = table_group(&xml, "public.x");
    assert!(classes(&x).contains(&"warning"));
    assert!(texts_in(&x).contains(&"+".to_owned()), "{:?}", texts_in(&x));
    assert!(legend_texts(&xml).contains(&"= unchanged".to_owned()));

    // The "changed only" view filter does not change the export (KTD17).
    review.set_changed_only(true);
    assert_eq!(svg(&review, ImageScope::Whole), whole);
    assert_eq!(svg(&review, ImageScope::ChangedAndNeighbours), changed);
}

#[test]
fn removed_columns_are_counted_and_badges_listed() {
    let base = schema_of(vec![table("t", &["a", "b"], &[])]);
    let mut head_t = table("t", &["a"], &[]);
    head_t.columns[1].data_type = "integer".into();
    head_t.indexes.push(sh_model::Index {
        name: "t_a".into(),
        columns: vec!["a".into()],
        unique: false,
        method: None,
        predicate: None,
    });
    let review = Case::new(base, schema_of(vec![head_t])).review();
    let xml_text = svg(&review, ImageScope::default());
    let xml = parse(&xml_text);
    let t = table_group(&xml, "public.t");
    let texts = texts_in(&t);
    for want in ["-1 column", "index +", "~"] {
        assert!(texts.contains(&want.to_owned()), "{want:?} in {texts:?}");
    }
}

// ---------- empty ----------

#[test]
fn no_changes_give_a_legend_only_image_at_every_scale() {
    let s = schema_of(vec![table("a", &[], &[])]);
    let review = Case::new(s.clone(), s).review();
    assert!(review.is_empty());
    let xml_text = svg(&review, ImageScope::default());
    let xml = parse(&xml_text);
    assert!(!has_table(&xml, "public.a"));
    assert!(legend_texts(&xml).contains(&"No schema changes".to_owned()));

    let png = |scale| {
        let bytes = review_png(
            &review,
            ImageScope::default(),
            &SvgOptions::default(),
            &PngOptions {
                scale,
                background: Some(Theme::Light.background()),
            },
        )
        .expect("PNG");
        Pixmap::decode_png(&bytes).expect("valid PNG")
    };
    let (one, two) = (png(PngScale::X1), png(PngScale::X2));
    assert!(one.width() > 0 && one.height() > 0);
    assert_eq!(
        (two.width(), two.height()),
        (2 * one.width(), 2 * one.height())
    );
}

// ---------- ghost placement ----------

/// Two removed tables whose base positions are taken by head tables.
fn crowded_case() -> Case {
    let base = schema_of(vec![
        table("keep", &[], &[]),
        table("gone_a", &["x"], &[("keep_id", "keep")]),
        table("gone_b", &["y"], &[]),
    ]);
    let head = schema_of(vec![
        table("keep", &[], &[]),
        table("new_a", &["p", "q"], &[]),
        table("new_b", &[], &[]),
    ]);
    let mut c = Case::new(base, head);
    let mut base_doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    base_doc.tables.insert(qn("keep"), TableLayout::at(0, 0));
    base_doc
        .tables
        .insert(qn("gone_a"), TableLayout::at(400, 0));
    base_doc
        .tables
        .insert(qn("gone_b"), TableLayout::at(400, 200));
    c.base_doc = Some(base_doc);
    let mut head_doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    head_doc.tables.insert(qn("keep"), TableLayout::at(0, 0));
    head_doc
        .tables
        .insert(qn("new_a"), TableLayout::at(380, 10));
    head_doc
        .tables
        .insert(qn("new_b"), TableLayout::at(420, 190));
    c.head_doc = head_doc;
    c
}

#[test]
fn ghost_rectangles_overlap_no_other_table_with_canonical_metrics() {
    let review = crowded_case().review();
    // Both are ghosts (no rename: the columns differ too much).
    assert!(review.is_ghost(&qn("gone_a")) && review.is_ghost(&qn("gone_b")));
    let scene = review.scene();
    let geo = DiagramGeometry::build_with_extra_edges(
        &scene.schema,
        &review.export_doc(),
        sh_pipeline::layout_metrics(),
        &GeometryStyle::default(),
        &scene.extra_edges,
    );
    let overlaps = |a: &Rect, b: &Rect| {
        a.min.x < b.max.x && b.min.x < a.max.x && a.min.y < b.max.y && b.min.y < a.max.y
    };
    for g in geo.tables.iter().filter(|t| review.is_ghost(&t.name)) {
        for other in geo.tables.iter().filter(|t| t.name != g.name) {
            assert!(
                !overlaps(&g.rect, &other.rect),
                "{} {:?} overlaps {} {:?}",
                g.name,
                g.rect,
                other.name,
                other.rect
            );
        }
    }
    // The rendered SVG draws the same rectangles.
    let xml_text = svg(&review, ImageScope::Whole);
    let xml = parse(&xml_text);
    for t in &geo.tables {
        let g = table_group(&xml, &t.name.to_string());
        let body = g.children().find(|n| n.has_tag_name("rect")).unwrap();
        let x: f32 = body.attribute("x").unwrap().parse().unwrap();
        let y: f32 = body.attribute("y").unwrap().parse().unwrap();
        assert!((x - t.rect.min.x).abs() < 0.01 && (y - t.rect.min.y).abs() < 0.01);
    }
}

// ---------- determinism ----------

#[test]
fn renders_are_deterministic() {
    let review = ae2().review();
    let again = ae2().review();
    let opts = SvgOptions {
        theme: Theme::Dark,
        background: Some(Theme::Dark.background()),
        ..SvgOptions::default()
    };
    let a = review_svg(&review, ImageScope::default(), &opts);
    assert_eq!(a, review_svg(&again, ImageScope::default(), &opts));
    let png = |r: &Review| {
        review_png(
            r,
            ImageScope::default(),
            &opts,
            &PngOptions {
                scale: PngScale::X2,
                background: None,
            },
        )
        .unwrap()
    };
    assert_eq!(png(&review), png(&again));
}
