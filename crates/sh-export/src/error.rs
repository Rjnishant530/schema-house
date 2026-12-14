//! Export errors.

/// Errors from [`crate::export_png`]. SVG and SQL export cannot fail.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// The SVG text could not be parsed (only possible for SVG not made by
    /// [`crate::export_svg`]).
    #[error("the SVG could not be read: {0}")]
    InvalidSvg(String),
    /// The rasterized image would exceed [`crate::MAX_PNG_DIMENSION`] on a side.
    #[error(
        "the image would be {width} x {height} pixels, over the {max} pixel limit per side; export a selection or use a smaller scale"
    )]
    TooLarge { width: u64, height: u64, max: u32 },
    /// The image would have no pixels.
    #[error("the image is empty")]
    Empty,
    #[error("PNG encoding failed: {0}")]
    Encode(String),
}
