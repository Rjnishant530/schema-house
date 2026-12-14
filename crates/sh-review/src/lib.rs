//! Migration review (migration-review plan KTD10): the review model, its
//! Markdown and its image mapping. Egui-free and free of git and file I/O,
//! so the app and a later headless command produce identical output from
//! the same plain-data inputs (R25).
//!
//! - [`model`]: [`Review`], the one model the canvas, the change panel, the
//!   Markdown and the image read (U5).
//! - [`markdown`]: the pull-request Markdown (U6).
//! - [`image`]: the highlighted SVG / PNG (U12).
//! - [`escape`]: the KTD12 escaper every surface shares.

pub mod escape;
pub mod image;
pub mod markdown;
pub mod model;

pub use escape::{EMPTY_VALUE, code_span, display_value, escape_controls, escape_value};
pub use image::{ImageScope, review_png, review_svg};
pub use markdown::{MARKDOWN_BUDGET, markdown};
pub use model::{
    Badge, BadgeKind, BaseLabel, BaseMode, ChangeEntry, EdgeRef, EdgeState, FkMark, HeadLabel,
    ItemState, Marker, NO_SCHEMA_CHANGES, Notice, Review, ReviewHeader, ReviewInput, SHORT_ID_LEN,
    Scene, Segment, TableMark, TableState, plain_text, short_id,
};
