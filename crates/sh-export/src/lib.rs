//! Diagram and schema export (U16, R19, KTD14).
//!
//! - [`export_svg`]: the diagram as SVG, from `sh-geometry` measured with the bundled
//!   fonts ([`ResvgMetrics`]: Ubuntu Light, and Hack for column types).
//! - [`export_svg_decorated`]: the same with [`Decorations`] (marks, ghosts, a
//!   legend) drawn over it; table geometry unchanged.
//! - [`export_png`]: that SVG rasterized with resvg at 1x/2x/4x, transparent or on a
//!   background.
//! - [`export_sql`]: deterministic DDL for the schema in one dialect.
//! - [`create_index_sql`], [`drop_index_sql`]: copy-only index fix statements for
//!   schema-lint findings.
//!
//! - [`export_html`]: the single-file HTML viewer, built from the visible-only
//!   projection ([`viewer`]).
//!
//! No egui dependency; the app's export dialog builds on these functions.

pub mod color;
pub mod decor;
pub mod error;
pub mod font_metrics;
pub mod png;
pub mod sql;
pub mod svg;
pub mod viewer;
mod xml;

pub use color::{Palette, Rgba, Role, Theme};
pub use decor::{
    ColumnDecoration, Decorations, EdgeDecoration, EdgeKey, LegendRow, Swatch, TableBadge,
    TableDecoration, Tone,
};
pub use error::ExportError;
pub use font_metrics::{
    DiagramFace, FONT_DATA, FONT_FAMILY, FONT_WEIGHT, MONO_FONT_DATA, MONO_FONT_FAMILY,
    MONO_FONT_WEIGHT, ResvgMetrics, font_database,
};
pub use png::{MAX_PNG_DIMENSION, PngOptions, PngScale, export_png, png_dimensions};
pub use sql::{create_index_sql, drop_index_sql, export_sql};
pub use svg::{
    SvgOptions, export_svg, export_svg_decorated, export_svg_decorated_with_metrics,
    export_svg_with_metrics,
};
pub use viewer::{BuildInfo, ViewerMeta, export_html, export_html_with_metrics};
