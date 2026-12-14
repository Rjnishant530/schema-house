//! PNG export: rasterizes an SVG (normally from [`crate::export_svg`]) with resvg,
//! using only the bundled fonts (Ubuntu Light, Hack for column types), at 1x, 2x or 4x.

use std::sync::{Arc, OnceLock};

use resvg::tiny_skia::{Color, Pixmap, Transform};
use resvg::usvg::{self, ImageHrefResolver, fontdb};

use crate::color::Rgba;
use crate::error::ExportError;
use crate::font_metrics::{FONT_FAMILY, font_database};

/// Largest allowed width or height of a PNG, in pixels (a 16k x 16k RGBA image is
/// already 1 GiB in memory).
pub const MAX_PNG_DIMENSION: u32 = 16_384;

/// Raster scale relative to diagram units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PngScale {
    #[default]
    X1,
    X2,
    X4,
}

impl PngScale {
    pub const ALL: [PngScale; 3] = [PngScale::X1, PngScale::X2, PngScale::X4];

    pub fn factor(self) -> u32 {
        match self {
            PngScale::X1 => 1,
            PngScale::X2 => 2,
            PngScale::X4 => 4,
        }
    }
}

/// PNG rasterization options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PngOptions {
    pub scale: PngScale,
    /// `None`: transparent background (alpha channel kept). `Some(color)`: the image
    /// is filled with `color` first (use an opaque color for an opaque PNG, e.g.
    /// `Theme::background()`).
    pub background: Option<Rgba>,
}

/// The bundled-fonts database, built once and shared by every parse.
fn shared_font_database() -> Arc<fontdb::Database> {
    static DB: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    Arc::clone(DB.get_or_init(|| Arc::new(font_database())))
}

fn usvg_options() -> usvg::Options<'static> {
    usvg::Options {
        font_family: FONT_FAMILY.to_owned(),
        // Never read files or decode embedded images: exported diagrams contain none.
        image_href_resolver: ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        fontdb: shared_font_database(),
        ..usvg::Options::default()
    }
}

/// Parses `svg` with the export settings (bundled font only, no external resources).
fn parse(svg: &str) -> Result<usvg::Tree, ExportError> {
    usvg::Tree::from_str(svg, &usvg_options()).map_err(|e| ExportError::InvalidSvg(e.to_string()))
}

fn checked_size(tree: &usvg::Tree, scale: PngScale) -> Result<(u32, u32), ExportError> {
    let size = tree.size();
    let f = f64::from(scale.factor());
    let w = (f64::from(size.width()) * f).ceil();
    let h = (f64::from(size.height()) * f).ceil();
    if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 {
        return Err(ExportError::Empty);
    }
    let max = f64::from(MAX_PNG_DIMENSION);
    if w > max || h > max {
        return Err(ExportError::TooLarge {
            width: w as u64,
            height: h as u64,
            max: MAX_PNG_DIMENSION,
        });
    }
    Ok((w as u32, h as u32))
}

/// Pixel size the PNG of `svg` would have at `scale`, or the error
/// [`export_png`] would return for size reasons (for the export dialog).
pub fn png_dimensions(svg: &str, scale: PngScale) -> Result<(u32, u32), ExportError> {
    checked_size(&parse(svg)?, scale)
}

/// Rasterizes `svg` to PNG bytes.
pub fn export_png(svg: &str, options: &PngOptions) -> Result<Vec<u8>, ExportError> {
    let tree = parse(svg)?;
    let (w, h) = checked_size(&tree, options.scale)?;
    let mut pixmap = Pixmap::new(w, h).ok_or(ExportError::Empty)?;
    if let Some(bg) = options.background {
        pixmap.fill(Color::from_rgba8(bg.r, bg.g, bg.b, bg.a));
    }
    let f = options.scale.factor() as f32;
    resvg::render(&tree, Transform::from_scale(f, f), &mut pixmap.as_mut());
    pixmap
        .encode_png()
        .map_err(|e| ExportError::Encode(e.to_string()))
}
