//! The single-file HTML viewer (viewer/CLI plan): document structure, the CSP
//! and its hashes, escaping of schema-derived text in every context, the
//! visible-only projection, header metadata and size.

use std::collections::BTreeSet;
use std::path::PathBuf;

use resvg::usvg::roxmltree;
use serde_json::Value;
use sh_ddl::parse_ddl;
use sh_export::viewer::{BuildInfo, ViewerMeta, export_html};
use sh_export::{Role, Theme};
use sh_model::{
    Area, DiagramDoc, Dialect, Note, QualifiedName, SchemaLayout, SchemaModel, TableLayout,
};

const HOSTILE_TABLE: &str = "</script><script>alert(1)</script>";
const HOSTILE_COLUMN: &str = "<img src=x onerror=alert(1)>";
const HOSTILE_COMMENT: &str = "<img src=x onerror=alert(1)>";
const HOSTILE_NOTE: &str = "<script>alert(2)</script> and </script><!-- and \u{2028}\u{2029} end";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A dbmate fixture's migrations (up parts only), parsed in `dialect`, and
/// the migration file stems in order.
fn fixture(name: &str, dialect: Dialect) -> (SchemaModel, Vec<String>) {
    let dir = repo().join("fixtures").join(name).join("db/migrations");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    let sql: String = files
        .iter()
        .map(|p| {
            let text = std::fs::read_to_string(p).unwrap();
            text.split("-- migrate:down").next().unwrap().to_string()
        })
        .collect();
    let parsed = parse_ddl(&sql, dialect);
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    let units = files
        .iter()
        .map(|p| p.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    (parsed.schema, units)
}

fn grid_doc(schema: &SchemaModel, dialect: Dialect) -> DiagramDoc {
    let mut d = DiagramDoc::new("dbmate", Some(dialect));
    for (i, q) in schema.tables.keys().enumerate() {
        d.tables.insert(
            q.clone(),
            TableLayout::at((i % 40) as i32 * 320, (i / 40) as i32 * 260),
        );
    }
    d
}

fn meta() -> ViewerMeta {
    ViewerMeta {
        title: "shop".into(),
        dialect: Some(Dialect::Sqlite),
        version: "9.8.7".into(),
        build: Some(BuildInfo {
            last_unit: Some("20240101000100_orders".into()),
            executed: true,
            stale: false,
            stale_count: 0,
            history_rewritten: false,
        }),
    }
}

/// `fixtures/viewer-hostile` with a hostile table comment, column comment,
/// layout note and sticky note.
fn hostile() -> (SchemaModel, DiagramDoc, Vec<String>) {
    let (mut schema, units) = fixture("viewer-hostile", Dialect::Sqlite);
    let q = QualifiedName::new("", HOSTILE_TABLE);
    let t = schema.tables.get_mut(&q).expect("hostile table parsed");
    t.comment = Some(HOSTILE_COMMENT.into());
    t.columns[1].comment = Some(HOSTILE_NOTE.into());
    let mut doc = grid_doc(&schema, Dialect::Sqlite);
    doc.tables.get_mut(&q).unwrap().note = Some(HOSTILE_NOTE.into());
    doc.notes.insert(
        "n1".into(),
        Note {
            x: 0,
            y: 400,
            w: 240,
            h: 120,
            color: None,
            tables: BTreeSet::from([q]),
            text: HOSTILE_NOTE.into(),
        },
    );
    doc.areas.insert(
        "a1".into(),
        Area {
            x: -40,
            y: -40,
            w: 900,
            h: 600,
            label: "<b>area</b>".into(),
            color: None,
        },
    );
    (schema, doc, units)
}

/// The pieces of an exported viewer, found by their fixed markup.
struct Parts<'a> {
    csp: &'a str,
    style: &'a str,
    script: &'a str,
    json: &'a str,
    svg: &'a str,
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> &'a str {
    let start = s.find(open).unwrap_or_else(|| panic!("no {open}")) + open.len();
    let len = s[start..]
        .find(close)
        .unwrap_or_else(|| panic!("no {close} after {open}"));
    &s[start..start + len]
}

const CSP_OPEN: &str = "<meta http-equiv=\"Content-Security-Policy\" content=\"";
const JSON_OPEN: &str = "<script type=\"application/json\" id=\"sh-data\">";

fn parts(html: &str) -> Parts<'_> {
    let head = between(html, "<head>", "</head>");
    assert!(
        head.starts_with(CSP_OPEN),
        "CSP meta must be the first element in <head>: {}",
        &head[..head.len().min(200)]
    );
    let svg_start = html.find("<svg").expect("inline svg");
    let svg_end = html.find("</svg>").expect("svg end") + "</svg>".len();
    Parts {
        csp: between(head, CSP_OPEN, "\""),
        style: between(html, "<style>", "</style>"),
        script: between(html, "<script>", "</script>"),
        json: between(html, JSON_OPEN, "</script>"),
        svg: &html[svg_start..svg_end],
    }
}

fn data(html: &str) -> Value {
    serde_json::from_str(parts(html).json).expect("JSON block parses")
}

fn table<'v>(data: &'v Value, bare: &str) -> &'v Value {
    data["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["table"] == bare)
        .unwrap_or_else(|| panic!("no table {bare} in the index"))
}

/// Standard base64 with padding (RFC 4648), written here to check the
/// export's own encoding independently.
fn b64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("'sha256-{}'", b64(&Sha256::digest(text.as_bytes())))
}

/// Every start tag outside the script and style bodies: (name, attributes).
/// Schema text is escaped everywhere, so each raw `<` + letter is real markup.
fn tags(html: &str) -> Vec<(String, Vec<(String, String)>)> {
    let p = parts(html);
    let mut rest = html.to_owned();
    for body in [p.style, p.script, p.json] {
        rest = rest.replacen(body, "", 1);
    }
    let mut out = Vec::new();
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' && bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic()) {
            let end = i + rest[i..].find('>').unwrap();
            let inner = rest[i + 1..end].trim_end_matches('/');
            let name_len = inner
                .find(|c: char| c.is_whitespace())
                .unwrap_or(inner.len());
            let name = inner[..name_len].to_owned();
            let mut attrs = Vec::new();
            let mut a = inner[name_len..].trim_start();
            while !a.is_empty() {
                let eq = a.find(['=', ' ']).unwrap_or(a.len());
                let key = a[..eq].to_owned();
                a = &a[eq..];
                let mut value = String::new();
                if let Some(v) = a.strip_prefix("=\"") {
                    let close = v.find('"').expect("quoted attribute");
                    value = v[..close].to_owned();
                    a = &v[close + 1..];
                }
                attrs.push((key, value));
                a = a.trim_start();
            }
            out.push((name, attrs));
            i = end;
        }
        i += 1;
    }
    out
}

// ---- assembly ----

#[test]
fn csp_meta_comes_first_and_its_hashes_match_the_emitted_bytes() {
    let (schema, doc, _) = hostile();
    let html = export_html(&schema, &doc, &meta());
    assert!(html.starts_with("<!DOCTYPE html>\n"), "{}", &html[..60]);
    let p = parts(&html);
    let directives: Vec<&str> = p.csp.split(';').map(str::trim).collect();
    let script_src = format!("script-src {}", sha256(p.script));
    let style_src = format!("style-src {}", sha256(p.style));
    for expected in [
        "default-src 'none'",
        script_src.as_str(),
        style_src.as_str(),
        "img-src data:",
        "font-src data:",
        "connect-src 'none'",
        "form-action 'none'",
        "base-uri 'none'",
    ] {
        assert!(directives.contains(&expected), "{expected} in {:?}", p.csp);
    }
}

#[test]
fn one_script_one_style_one_json_block_and_nothing_external() {
    let (schema, doc, _) = hostile();
    let html = export_html(&schema, &doc, &meta());
    assert_eq!(
        html.matches("<script").count(),
        2,
        "one data block, one script"
    );
    assert_eq!(html.matches("<style").count(), 1);
    assert_eq!(html.matches(JSON_OPEN).count(), 1);
    assert_eq!(html.matches("<script>").count(), 1);

    let forbidden_tags = [
        "img",
        "image",
        "use",
        "foreignObject",
        "iframe",
        "object",
        "embed",
        "link",
        "base",
        "a",
        "form",
    ];
    for (name, attrs) in tags(&html) {
        assert!(
            !forbidden_tags.contains(&name.as_str()),
            "<{name}> in output"
        );
        for (key, value) in attrs {
            assert!(
                !matches!(key.as_str(), "src" | "href" | "xlink:href" | "style")
                    && !key.starts_with("on"),
                "<{name} {key}=…> in output"
            );
            let url = value.contains("http:") || value.contains("https:");
            assert!(
                !url || (key == "xmlns" && value == "http://www.w3.org/2000/svg"),
                "<{name} {key}=\"{value}\">"
            );
        }
    }
    let p = parts(&html);
    let style_urls = p.style.matches("url(").count();
    assert_eq!(
        style_urls,
        p.style.matches("url(data:font/ttf;base64,").count()
    );
    assert_eq!(style_urls, 2, "one @font-face per bundled face");
    let css: String = p
        .style
        .split("url(data:font/ttf;base64,")
        .enumerate()
        .map(|(i, part)| {
            if i == 0 {
                part
            } else {
                &part[part.find(')').unwrap()..]
            }
        })
        .collect();
    assert!(!css.contains("http"), "no URL in the stylesheet");
    assert!(!css.contains("@import"));
}

#[test]
fn hostile_schema_text_round_trips_as_inert_text() {
    // AE6.
    let (schema, doc, units) = hostile();
    let mut m = meta();
    m.title = "</title><script>alert(3)</script>".into();
    m.build.as_mut().unwrap().last_unit = Some(format!("{} <b>bold</b>", units[1]));
    let html = export_html(&schema, &doc, &m);
    let p = parts(&html);

    // The JSON block decodes to the original strings, and carries no raw
    // character that could end or confuse the script element.
    for c in ['<', '>', '&', '\u{2028}', '\u{2029}'] {
        assert!(!p.json.contains(c), "raw {c:?} in the JSON block");
    }
    let data = data(&html);
    let t = table(&data, HOSTILE_TABLE);
    assert_eq!(t["comment"], HOSTILE_COMMENT);
    assert_eq!(t["note"], HOSTILE_NOTE);
    let columns: Vec<&str> = t["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(columns, ["id", HOSTILE_COLUMN, "a&b \"q\" 's'"]);
    assert_eq!(t["columns"][1]["comment"], HOSTILE_NOTE);
    assert_eq!(t["columns"][1]["default"], "'</script><!--'");
    let orders = table(&data, "orders");
    assert!(
        orders["columns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "line\u{2028}sep")
    );
    assert_eq!(orders["outgoing"][0]["table"], t["name"]);
    assert_eq!(t["incoming"][0]["table"], orders["name"]);
    assert_eq!(data["meta"]["title"], m.title);
    assert_eq!(
        data["meta"]["build"]["last_unit"],
        m.build.as_ref().unwrap().last_unit.as_deref().unwrap()
    );

    // HTML text: the title and header escape markup.
    assert!(html.contains("<title>&lt;/title&gt;&lt;script&gt;alert(3)&lt;/script&gt;</title>"));
    assert!(html.contains("orders&amp;&#39;x&#39;;=1 &lt;b&gt;bold&lt;/b&gt;"));

    // SVG text: well-formed, names and the sticky note shown literally.
    let svg = roxmltree::Document::parse(p.svg).expect("inline SVG is well-formed XML");
    let texts: Vec<&str> = svg
        .descendants()
        .filter(|n| n.has_tag_name("text"))
        .filter_map(|n| n.text())
        .collect();
    assert!(texts.contains(&HOSTILE_TABLE), "{texts:?}");
    assert!(
        texts.iter().any(|t| t.contains("<script>alert(2)")),
        "{texts:?}"
    );

    for needle in ["<img", "<script>alert", "<b>", "onerror=alert(1)>"] {
        assert!(!html.contains(needle), "raw {needle} in the file");
    }
}

#[test]
fn index_ids_name_the_svg_table_groups() {
    let (schema, doc, _) = hostile();
    let html = export_html(&schema, &doc, &meta());
    let data = data(&html);
    let svg = roxmltree::Document::parse(parts(&html).svg).unwrap();
    let tables = data["tables"].as_array().unwrap();
    assert_eq!(tables.len(), schema.tables.len());
    let names: Vec<&str> = tables.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "tables in name order");
    for t in tables {
        let id = t["id"].as_str().expect("placed table has an id");
        let group = svg
            .descendants()
            .find(|n| n.attribute("id") == Some(id))
            .unwrap_or_else(|| panic!("no svg element #{id}"));
        let title = group
            .descendants()
            .find(|n| n.has_tag_name("text"))
            .and_then(|n| n.text())
            .unwrap();
        assert_eq!(title, t["table"].as_str().unwrap());
        let rect = t["rect"].as_array().unwrap();
        assert_eq!(rect.len(), 4);
        assert!(rect[2].as_f64().unwrap() > 0.0 && rect[3].as_f64().unwrap() > 0.0);
    }
}

#[test]
fn a_table_without_a_layout_entry_is_indexed_without_a_rect() {
    let (schema, mut doc, _) = hostile();
    doc.tables.remove(&QualifiedName::new("", "orders"));
    let data = data(&export_html(&schema, &doc, &meta()));
    let orders = table(&data, "orders");
    assert!(orders["id"].is_null());
    assert!(orders["rect"].is_null());
    assert_eq!(orders["columns"].as_array().unwrap().len(), 3);
}

/// A PostgreSQL schema with a hidden `internal` schema.
fn with_hidden_schema() -> (SchemaModel, DiagramDoc) {
    let r = parse_ddl(
        "CREATE SCHEMA internal;
         CREATE TABLE internal.payroll_secrets (id bigint PRIMARY KEY, amount int);
         CREATE TABLE public.users (id bigint PRIMARY KEY,
                                    payroll_id bigint REFERENCES internal.payroll_secrets (id));
         COMMENT ON TABLE public.users IS 'joined to internal.payroll_secrets nightly';
         CREATE VIEW public.pay AS SELECT * FROM internal.payroll_secrets;",
        Dialect::PostgreSql,
    );
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let mut doc = grid_doc(&r.schema, Dialect::PostgreSql);
    doc.schemas
        .insert("internal".into(), SchemaLayout { hidden: true });
    (r.schema, doc)
}

#[test]
fn hidden_schema_tables_never_reach_the_file() {
    // AE7.
    let (schema, doc) = with_hidden_schema();
    let html = export_html(&schema, &doc, &meta());
    assert!(!html.to_ascii_lowercase().contains("payroll_secrets"));
    let data = data(&html);
    let names: Vec<&str> = data["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["public.pay", "public.users"]);
    let users = table(&data, "users");
    assert_eq!(users["outgoing"].as_array().unwrap().len(), 0);
    assert_eq!(users["columns"][1]["fk"], false);
}

#[test]
fn header_reports_the_snapshot_provenance_and_staleness() {
    // AE8 (the header half; placing the table is the committed view's job).
    let (schema, doc, _) = hostile();
    let mut m = meta();
    {
        let b = m.build.as_mut().unwrap();
        b.stale = true;
        b.stale_count = 2;
    }
    let html = export_html(&schema, &doc, &m);
    assert!(html.contains("2 migrations not included"), "stale banner");
    assert!(html.contains("SQLite"));
    assert!(html.contains("20240101000100_orders"));
    assert!(html.contains("executed"));
    assert_eq!(data(&html)["meta"]["build"]["stale_count"], 2);

    m.build.as_mut().unwrap().stale_count = 1;
    assert!(export_html(&schema, &doc, &m).contains("1 migration not included"));

    let b = m.build.as_mut().unwrap();
    b.stale_count = 0;
    b.history_rewritten = true;
    assert!(export_html(&schema, &doc, &m).contains("history was rewritten"));

    let b = m.build.as_mut().unwrap();
    b.history_rewritten = false;
    b.stale = false;
    b.executed = false;
    let html = export_html(&schema, &doc, &m);
    assert!(html.contains("parse-only"));
    assert!(!html.contains("not included"));
    assert!(!html.contains("class=\"stale\""));
}

#[test]
fn without_build_info_the_header_shows_only_title_and_dialect() {
    let (schema, doc, _) = hostile();
    let m = ViewerMeta {
        build: None,
        ..meta()
    };
    let html = export_html(&schema, &doc, &m);
    assert!(html.contains("shop"));
    assert!(html.contains("SQLite"));
    for absent in ["executed", "parse-only", "Last migration", "not included"] {
        assert!(!html.contains(absent), "{absent}");
    }
    assert!(data(&html)["meta"]["build"].is_null());
}

#[test]
fn footer_carries_the_label_version_and_font_licences() {
    let (schema, doc, _) = hostile();
    let html = export_html(&schema, &doc, &meta());
    assert!(html.contains("Made with SchemaHouse 9.8.7"));
    assert!(html.contains("UBUNTU FONT LICENCE Version 1.0"));
    assert!(html.contains("Copyright 2018 Source Foundry Authors"));
    assert!(html.contains("BITSTREAM VERA LICENSE"));
}

fn golden(file: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/html")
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

/// The viewer for `fixtures/dbmate-postgres` matches its golden, with the
/// stylesheet and script bodies (static assets and fonts) left out; the
/// CSP line pins their hashes.
#[test]
fn dbmate_postgres_viewer_matches_golden() {
    let (schema, units) = fixture("dbmate-postgres", Dialect::PostgreSql);
    let doc = grid_doc(&schema, Dialect::PostgreSql);
    let m = ViewerMeta {
        title: "dbmate-postgres".into(),
        dialect: Some(Dialect::PostgreSql),
        version: "0.0.0-test".into(),
        build: Some(BuildInfo {
            last_unit: units.last().cloned(),
            executed: true,
            ..BuildInfo::default()
        }),
    };
    let html = export_html(&schema, &doc, &m);
    let p = parts(&html);
    let pinned = html
        .replacen(p.style, "/* viewer stylesheet */", 1)
        .replacen(p.script, "/* viewer.js */", 1);
    golden("dbmate_postgres.html", &pinned);
}

#[test]
fn exports_are_byte_identical() {
    let (schema, doc, _) = hostile();
    assert_eq!(
        export_html(&schema, &doc, &meta()),
        export_html(&schema, &doc, &meta())
    );
}

#[test]
fn an_export_with_every_table_hidden_is_still_a_valid_viewer() {
    let (schema, mut doc) = with_hidden_schema();
    doc.schemas
        .insert("public".into(), SchemaLayout { hidden: true });
    let html = export_html(&schema, &doc, &meta());
    let p = parts(&html);
    let svg = roxmltree::Document::parse(p.svg).unwrap();
    assert!(!svg.descendants().any(|n| n.has_tag_name("text")));
    assert_eq!(data(&html)["tables"].as_array().unwrap().len(), 0);
    assert!(!html.contains("public.users"));
}

/// Size budget for `fixtures/large-1000` (Risks: the 3-second open budget).
/// First measurement (2026-12-11): 4,717,465 bytes, about 0.9 MB of it fonts.
const LARGE_BUDGET_BYTES: usize = 6 * 1024 * 1024;

#[test]
fn large_1000_stays_under_the_size_budget() {
    let (schema, _) = fixture("large-1000", Dialect::Sqlite);
    assert_eq!(schema.tables.len(), 1000);
    let doc = grid_doc(&schema, Dialect::Sqlite);
    let html = export_html(&schema, &doc, &meta());
    eprintln!("large-1000 viewer: {} bytes", html.len());
    assert!(html.len() < LARGE_BUDGET_BYTES, "{} bytes", html.len());
    assert_eq!(data(&html)["tables"].as_array().unwrap().len(), 1000);
}

// ---- script and styles (static checks) ----

#[test]
fn dark_theme_rules_cover_every_role_with_the_dark_palette() {
    let (schema, doc, _) = hostile();
    let html = export_html(&schema, &doc, &meta());
    let style = parts(&html).style;
    let dark = Theme::Dark.palette();
    for role in Role::ALL {
        let hex = dark.color(role).to_hex();
        for attr in ["fill", "stroke"] {
            let rule = format!(
                ":root[data-theme=\"dark\"] .{attr}-{}{{{attr}:{hex}}}",
                role.name()
            );
            assert!(style.contains(&rule), "missing {rule}");
        }
    }
}

#[test]
fn the_script_uses_no_html_sinks_or_network_apis() {
    let (schema, doc, _) = hostile();
    let html = export_html(&schema, &doc, &meta());
    let script = parts(&html).script;
    for banned in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval",
        "Function(",
        "fetch",
        "XMLHttpRequest",
        "WebSocket",
        "import(",
        "setAttribute('style'",
        "setAttribute(\"style\"",
        "sendBeacon",
        "localStorage",
        "http",
    ] {
        assert!(!script.contains(banned), "{banned} in viewer.js");
    }
    assert!(script.contains("JSON.parse"));
    assert!(script.contains("textContent"));
}
