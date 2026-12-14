//! The single-file HTML viewer (viewer/CLI plan, KTD8-KTD11).
//!
//! - [`projection`]: the visible-only projection every viewer stage is built
//!   from (KTD11, R19), so hidden tables never reach the file.
//! - [`export_html`]: the viewer itself (KTD9, KTD10). One file that
//!   needs no network: a Content-Security-Policy `<meta>` first in `<head>`,
//!   one hashed stylesheet (the bundled fonts, the dark-theme role rules and
//!   `assets/viewer.css`), the header, the diagram as inline SVG drawn with
//!   the light palette and [`crate::SvgOptions::hooks`], an empty details
//!   panel, the footer with the "Made with SchemaHouse" label and the font
//!   licences, the schema index as JSON and one hashed script
//!   (`assets/viewer.js`).
//!
//! Escaping, by context: HTML text and attribute values escape `& < > " '`;
//! SVG text goes through the SVG writer's XML escaping; the JSON block writes
//! `<`, `>`, `&`, U+2028 and U+2029 as `\u` escapes, so nothing in it can end
//! the `<script>` element. Element ids are generated (`t<n>`), never derived
//! from names.

mod index;
pub mod projection;

use serde::Serialize;
use sh_geometry::DiagramGeometry;
use sh_model::{DiagramDoc, Dialect, SchemaModel};
use sha2::{Digest, Sha256};

use crate::color::{Role, Theme};
use crate::font_metrics::ResvgMetrics;
use crate::svg::{SvgOptions, base64, font_face_css, render_geometry};

pub use projection::{HIDDEN, HIDDEN_DEFINITION, Visible, project_visible};

/// The viewer's script, emitted verbatim and allowed by its hash.
const VIEWER_JS: &str = include_str!("assets/viewer.js");
/// The viewer's layout and highlight styles (fonts and theme colours are
/// generated in front of them).
const VIEWER_CSS: &str = include_str!("assets/viewer.css");
/// Ubuntu Font Licence 1.0 (Ubuntu Light).
const UBUNTU_LICENCE: &str = include_str!("assets/UFL.txt");
/// Hack's licence (MIT, with the Bitstream Vera licence).
const HACK_LICENCE: &str = include_str!("assets/Hack-LICENSE.txt");

/// What the viewer's header and footer say about the export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ViewerMeta {
    /// The project name.
    pub title: String,
    #[serde(serialize_with = "dialect_name")]
    pub dialect: Option<Dialect>,
    /// The SchemaHouse version that wrote the file (footer label).
    pub version: String,
    /// Where the snapshot came from; `None` for a source without migrations
    /// (a DBML document or pasted SQL), whose header shows only the title
    /// and dialect.
    pub build: Option<BuildInfo>,
}

/// The snapshot's provenance and staleness, for the header.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BuildInfo {
    /// The last migration the snapshot includes.
    pub last_unit: Option<String>,
    /// The migrations were run (otherwise the snapshot is parse-only).
    pub executed: bool,
    /// A build would change the diagram.
    pub stale: bool,
    /// Migrations on disk that the snapshot does not include.
    pub stale_count: usize,
    /// A migration the snapshot includes was edited or removed.
    pub history_rewritten: bool,
}

fn dialect_name<S: serde::Serializer>(d: &Option<Dialect>, s: S) -> Result<S::Ok, S::Error> {
    d.map(Dialect::display_name).serialize(s)
}

#[derive(Serialize)]
struct Data<'a> {
    meta: &'a ViewerMeta,
    tables: Vec<index::TableEntry<'a>>,
}

/// The viewer for the visible part of `schema` and `doc`. Deterministic: the
/// same inputs give the same bytes.
pub fn export_html(schema: &SchemaModel, doc: &DiagramDoc, meta: &ViewerMeta) -> String {
    export_html_with_metrics(schema, doc, meta, &ResvgMetrics::new())
}

/// [`export_html`] with a caller's metrics instance (reuse one).
pub fn export_html_with_metrics(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    meta: &ViewerMeta,
    metrics: &ResvgMetrics,
) -> String {
    let visible = project_visible(schema, doc);
    let (schema, doc) = (&visible.schema, &visible.doc);
    let options = SvgOptions {
        hooks: true,
        ..SvgOptions::default()
    };
    let geometry = DiagramGeometry::build(schema, doc, metrics, &options.style);
    let svg = render_geometry(&geometry, doc, &options, None, metrics);
    let data = Data {
        meta,
        tables: index::tables(schema, doc, &geometry),
    };
    let json = script_json(&serde_json::to_string(&data).expect("the index serializes"));
    let style = stylesheet();
    let csp = format!(
        "default-src 'none'; script-src {}; style-src {}; img-src data:; font-src data:; \
         connect-src 'none'; form-action 'none'; base-uri 'none'",
        csp_hash(VIEWER_JS),
        csp_hash(&style)
    );

    let mut out = String::with_capacity(style.len() + svg.len() + json.len() + 16 * 1024);
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\"><head>");
    out.push_str(&format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">"
    ));
    out.push_str("<meta charset=\"utf-8\">");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">");
    out.push_str("<meta name=\"referrer\" content=\"no-referrer\">");
    out.push_str(&format!("<title>{}</title>\n", html(&meta.title)));
    out.push_str(&format!("<style>{style}</style>\n</head>\n<body>\n"));
    header(&mut out, meta);
    out.push_str("<main><div id=\"canvas\">");
    out.push_str(svg.trim_end());
    if data.tables.is_empty() {
        out.push_str("<p id=\"empty\">No visible tables in this export</p>");
    }
    out.push_str("</div><aside id=\"details\" aria-live=\"polite\" hidden></aside></main>\n");
    footer(&mut out, meta);
    out.push_str(&format!(
        "<script type=\"application/json\" id=\"sh-data\">{json}</script>\n"
    ));
    out.push_str(&format!("<script>{VIEWER_JS}</script>\n</body>\n</html>\n"));
    out
}

/// Project name, dialect, provenance, the stale warning, search and tools.
fn header(out: &mut String, meta: &ViewerMeta) {
    out.push_str("<header id=\"bar\"><div class=\"info\">");
    out.push_str(&format!("<h1>{}</h1>", html(&meta.title)));
    if let Some(d) = meta.dialect {
        out.push_str(&format!("<span class=\"meta\">{}</span>", d.display_name()));
    }
    if let Some(b) = &meta.build {
        if let Some(unit) = &b.last_unit {
            out.push_str(&format!(
                "<span class=\"meta\">Last migration: {}</span>",
                html(unit)
            ));
        }
        out.push_str(if b.executed {
            "<span class=\"meta\">from executed migrations</span>"
        } else {
            "<span class=\"meta\">parse-only (migrations not run)</span>"
        });
        let mut warnings = Vec::new();
        if b.history_rewritten {
            warnings.push("Migration history was rewritten since this snapshot".to_owned());
        }
        if b.stale_count > 0 {
            let s = if b.stale_count == 1 { "" } else { "s" };
            warnings.push(format!("{} migration{s} not included", b.stale_count));
        }
        if b.stale && warnings.is_empty() {
            warnings.push("The diagram may be out of date".to_owned());
        }
        if !warnings.is_empty() {
            out.push_str(&format!(
                "<span class=\"stale\" role=\"status\">{}</span>",
                warnings.join("; ")
            ));
        }
    }
    out.push_str(
        "</div><div class=\"search\"><input id=\"search\" type=\"search\" \
         placeholder=\"Search tables and columns\" aria-label=\"Search tables and columns\" \
         autocomplete=\"off\" spellcheck=\"false\"><ul id=\"results\" role=\"listbox\" hidden></ul></div>\
         <div class=\"tools\"><button id=\"zoom-out\" type=\"button\" title=\"Zoom out\">\u{2212}</button>\
         <button id=\"zoom-in\" type=\"button\" title=\"Zoom in\">+</button>\
         <button id=\"fit\" type=\"button\" title=\"Fit to view\">Fit</button>\
         <button id=\"theme\" type=\"button\" title=\"Switch light or dark theme\">Theme</button></div>\
         </header>\n",
    );
}

/// The label with the version, and the font licences in a disclosure.
fn footer(out: &mut String, meta: &ViewerMeta) {
    out.push_str(&format!(
        "<footer><span>Made with SchemaHouse {}</span><details><summary>Licences</summary>\
         <p>Ubuntu Light (Ubuntu Font Licence 1.0)</p><pre>{}</pre>\
         <p>Hack (MIT License, Bitstream Vera License)</p><pre>{}</pre></details></footer>\n",
        html(&meta.version),
        html(UBUNTU_LICENCE),
        html(HACK_LICENCE)
    ));
}

/// The fonts, theme colours and `viewer.css`. The SVG carries light colours
/// as attributes; the dark rules override them by role class (KTD8).
fn stylesheet() -> String {
    let light = Theme::Light.palette();
    let dark = Theme::Dark.palette();
    let mut css = font_face_css();
    css.push('\n');
    css.push_str(&format!(
        ":root{{--canvas:{}}}\n:root[data-theme=\"dark\"]{{--canvas:{}}}\n",
        light.color(Role::Background).to_hex(),
        dark.color(Role::Background).to_hex()
    ));
    css.push_str(VIEWER_CSS);
    for role in Role::ALL {
        let hex = dark.color(role).to_hex();
        for attr in ["fill", "stroke"] {
            css.push_str(&format!(
                ":root[data-theme=\"dark\"] .{attr}-{}{{{attr}:{hex}}}\n",
                role.name()
            ));
        }
    }
    css
}

/// A CSP source expression for an inline element's exact text.
fn csp_hash(text: &str) -> String {
    format!("'sha256-{}'", base64(&Sha256::digest(text.as_bytes())))
}

/// Escapes text for HTML element content and double-quoted attribute values;
/// drops control characters other than tab and newline.
fn html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\t' | '\n' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Makes serialized JSON safe inside `<script type="application/json">`:
/// `<`, `>` and `&` can only occur inside JSON strings, where their `\u`
/// escapes decode to the same text, and U+2028/U+2029 are escaped too.
fn script_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_json_escapes_markup_and_line_separators() {
        let json = serde_json::to_string("</script><!--\u{2028}\u{2029}&").unwrap();
        let safe = script_json(&json);
        assert_eq!(
            safe,
            "\"\\u003c/script\\u003e\\u003c!--\\u2028\\u2029\\u0026\""
        );
        let back: String = serde_json::from_str(&safe).unwrap();
        assert_eq!(back, "</script><!--\u{2028}\u{2029}&");
    }

    #[test]
    fn html_escapes_specials_and_drops_controls() {
        assert_eq!(
            html("<a href=\"x\">'&'</a>\u{0}\u{1b}\t\n"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;\t\n"
        );
    }

    #[test]
    fn csp_hash_is_base64_sha256() {
        // SHA-256("") from FIPS 180-2.
        assert_eq!(
            csp_hash(""),
            "'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='"
        );
    }
}
