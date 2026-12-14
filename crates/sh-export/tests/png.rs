//! PNG export: scale, transparency, background, size cap, bundled-font rendering (U16),
//! Hack for column types (U4).

use resvg::tiny_skia::Pixmap;
use sh_ddl::parse_ddl;
use sh_export::{
    ExportError, MAX_PNG_DIMENSION, PngOptions, PngScale, Rgba, SvgOptions, Theme, export_png,
    export_svg, png_dimensions,
};
use sh_model::{DiagramDoc, Dialect, QualifiedName, TableLayout};

fn diagram_svg() -> String {
    let r = parse_ddl(
        "CREATE TABLE users (id bigint PRIMARY KEY, email text NOT NULL);
         CREATE TABLE orders (id bigint PRIMARY KEY,
                              user_id bigint NOT NULL REFERENCES users (id));",
        Dialect::PostgreSql,
    );
    let mut doc = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    doc.tables
        .insert(QualifiedName::new("public", "users"), TableLayout::at(0, 0));
    doc.tables.insert(
        QualifiedName::new("public", "orders"),
        TableLayout::at(320, 40),
    );
    export_svg(&r.schema, &doc, &SvgOptions::default())
}

fn decode(png: &[u8]) -> Pixmap {
    Pixmap::decode_png(png).expect("valid PNG")
}

#[test]
fn two_x_is_twice_the_width_of_one_x() {
    let svg = diagram_svg();
    let one = decode(&export_png(&svg, &PngOptions::default()).unwrap());
    let two = decode(
        &export_png(
            &svg,
            &PngOptions {
                scale: PngScale::X2,
                background: None,
            },
        )
        .unwrap(),
    );
    let four = decode(
        &export_png(
            &svg,
            &PngOptions {
                scale: PngScale::X4,
                background: None,
            },
        )
        .unwrap(),
    );
    assert_eq!(two.width(), 2 * one.width());
    assert_eq!(two.height(), 2 * one.height());
    assert_eq!(four.width(), 4 * one.width());
    assert_eq!((one.width(), one.height()), (528, 168));
    assert_eq!(
        png_dimensions(&svg, PngScale::X2).unwrap(),
        (two.width(), two.height())
    );
}

#[test]
fn transparent_option_keeps_an_alpha_channel() {
    let svg = diagram_svg();
    let png = export_png(&svg, &PngOptions::default()).unwrap();
    // IHDR color type 6 = RGBA.
    assert_eq!(png[25], 6);
    let px = decode(&png);
    assert_eq!(px.pixel(0, 0).unwrap().alpha(), 0, "corner is transparent");
}

#[test]
fn background_option_is_opaque() {
    let svg = diagram_svg();
    let bg = Theme::Dark.background();
    let px = decode(
        &export_png(
            &svg,
            &PngOptions {
                scale: PngScale::X1,
                background: Some(bg),
            },
        )
        .unwrap(),
    );
    let corner = px.pixel(0, 0).unwrap().demultiply();
    assert_eq!(
        (corner.red(), corner.green(), corner.blue(), corner.alpha()),
        (bg.r, bg.g, bg.b, 255)
    );
    assert!(px.pixels().iter().all(|p| p.alpha() == 255));
}

#[test]
fn text_is_rendered_with_the_bundled_font() {
    let svg = diagram_svg();
    let px = decode(
        &export_png(
            &svg,
            &PngOptions {
                scale: PngScale::X1,
                background: Some(Rgba::WHITE),
            },
        )
        .unwrap(),
    );
    // Title "public.users" sits at diagram (10..100, 8..26); the viewBox starts at
    // (-24, -24). Without a usable font, resvg would drop the text entirely.
    let dark = (34..124)
        .flat_map(|x| (32..50).map(move |y| (x, y)))
        .filter(|&(x, y)| {
            let p = px.pixel(x, y).unwrap();
            u16::from(p.red()) + u16::from(p.green()) + u16::from(p.blue()) < 300
        })
        .count();
    assert!(dark > 30, "only {dark} dark pixels in the title area");
}

/// Families of the fonts resvg lays each `<text>` out with, keyed by its text.
fn rendered_families(svg: &str) -> Vec<(String, Vec<String>)> {
    use resvg::usvg::{Group, Node, Options, Tree};
    fn walk(g: &Group, tree: &Tree, out: &mut Vec<(String, Vec<String>)>) {
        for node in g.children() {
            match node {
                Node::Group(g) => walk(g, tree, out),
                Node::Text(t) => {
                    let text: String = t.chunks().iter().map(|c| c.text()).collect();
                    let mut families: Vec<String> = t
                        .layouted()
                        .iter()
                        .flat_map(|s| &s.positioned_glyphs)
                        .filter_map(|g| tree.fontdb().face(g.font))
                        .map(|f| f.families[0].0.clone())
                        .collect();
                    families.dedup();
                    out.push((text, families));
                }
                _ => {}
            }
        }
    }
    let options = Options {
        fontdb: std::sync::Arc::new(sh_export::font_database()),
        ..Options::default()
    };
    let tree = Tree::from_str(svg, &options).unwrap();
    let mut out = Vec::new();
    walk(tree.root(), &tree, &mut out);
    out
}

#[test]
fn column_types_are_rendered_with_hack_and_names_with_ubuntu() {
    let rendered = rendered_families(&diagram_svg());
    let family_of = |text: &str| {
        rendered
            .iter()
            .find(|(t, _)| t == text)
            .map(|(_, f)| f.clone())
            .unwrap_or_else(|| panic!("{text} not rendered: {rendered:?}"))
    };
    assert_eq!(family_of("BIGINT"), ["Hack"]);
    assert_eq!(family_of("TEXT"), ["Hack"]);
    assert_eq!(family_of("user_id"), ["Ubuntu"]);
    assert_eq!(family_of("public.users"), ["Ubuntu"]);
}

#[test]
fn oversized_images_are_rejected_before_allocating() {
    let side = MAX_PNG_DIMENSION / 2 + 1;
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{side}" height="10"><rect width="5" height="5"/></svg>"#
    );
    assert!(export_png(&svg, &PngOptions::default()).is_ok());
    let err = export_png(
        &svg,
        &PngOptions {
            scale: PngScale::X2,
            background: None,
        },
    )
    .unwrap_err();
    assert!(matches!(err, ExportError::TooLarge { .. }), "{err}");
    assert!(err.to_string().contains("smaller scale"), "{err}");
}

#[test]
fn invalid_svg_is_an_error() {
    let err = export_png("<svg", &PngOptions::default()).unwrap_err();
    assert!(matches!(err, ExportError::InvalidSvg(_)), "{err}");
}

#[test]
fn external_images_are_never_loaded() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="20" height="20"><image width="20" height="20" xlink:href="Cargo.toml"/><image width="20" height="20" href="data:image/png;base64,iVBORw0KGgo="/></svg>"#;
    let px = decode(&export_png(svg, &PngOptions::default()).unwrap());
    assert!(px.pixels().iter().all(|p| p.alpha() == 0));
}
