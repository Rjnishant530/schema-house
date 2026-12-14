//! The canonical layout metric (KTD1): every operation that writes or
//! places table coordinates measures text with [`sh_export::ResvgMetrics`],
//! the export's font metrics. That covers placing new tables (Apply, first
//! build, missing tables shown or exported, DBML-document apply), Arrange,
//! AI or DBML group layout, a path's chain, and a review's ghost tables
//! (not stored, but shared by the review canvas, image and CLI). The app's
//! canvas measures with egui fonts for drawing only.
//!
//! Why not the canvas' egui metrics, which agree with the export within a
//! fraction of a pixel:
//!
//! - **harfrust version split.** epaint shapes with harfrust 0.12 and
//!   sh-export with 0.15, so the two can disagree by a sub-pixel amount.
//!   Table widths are `ceil`ed to whole units, so a 0.02 px difference can
//!   move a width, and with it a placed coordinate, by one unit.
//! - **DPI rounding.** egui rounds glyph advances to 1/32 pt at the display's
//!   scale, so the same text can measure differently on two monitors.
//!   `ResvgMetrics` sums integer font-unit advances and scales them with
//!   plain f32 operations, so it gives the same widths on every OS and
//!   display.
//! - **First-frame fallback.** egui has no fonts before the first frame, so
//!   the app used approximate metrics until then: a build that finished
//!   early placed tables with approximate widths.
//!
//! With one metric, the app and `schemahouse-cli` place tables identically.
//! Placement never moves existing tables, so committed layouts keep their
//! coordinates. A drawn card can be up to one unit wider or narrower than
//! the size placement reserved for it; `LayoutConfig::placement_margin`
//! absorbs that.

use std::sync::LazyLock;

use sh_export::ResvgMetrics;
use sh_geometry::GeometryStyle;
use sh_layout::{
    GhostInput, LayeredLayout, LayoutConfig, LayoutEngine, LayoutError, LayoutPlacer, LayoutResult,
    LayoutScope, chain_layout, place_ghosts,
};
use sh_model::{DiagramDoc, QualifiedName, SchemaModel};

/// One instance for the process: its fonts are parsed once and its width
/// caches are shared by every clone.
static METRICS: LazyLock<ResvgMetrics> = LazyLock::new(ResvgMetrics::new);

/// The metric every stored coordinate is computed with. Also what sizes
/// tables when a caller lays out groups (`sh_layout::apply_groupings`) or
/// checks the space they take.
pub fn layout_metrics() -> &'static ResvgMetrics {
    &METRICS
}

/// The placer for new tables: `sh_layout::LayoutPlacer` with the canonical
/// metric and the default style and config. Pass it to `reconcile`,
/// `first_build_doc`, `layout_missing`, `save_update` and the scratch
/// sessions' apply calls.
pub fn canonical_placer() -> LayoutPlacer<ResvgMetrics> {
    LayoutPlacer::new(METRICS.clone())
}

/// Arrange: the default `sh_layout::LayeredLayout` over `scope`, measured
/// with the canonical metric and the default style.
pub fn canonical_layout(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    scope: &LayoutScope,
) -> Result<LayoutResult, LayoutError> {
    LayeredLayout::default().layout(
        schema,
        doc,
        scope,
        layout_metrics(),
        &GeometryStyle::default(),
    )
}

/// A path's chain (`sh_layout::chain_layout`) measured with the canonical
/// metric and the default style and config.
pub fn canonical_chain(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    path: &[QualifiedName],
) -> LayoutResult {
    chain_layout(
        schema,
        doc,
        path,
        layout_metrics(),
        &GeometryStyle::default(),
        &LayoutConfig::default(),
    )
}

/// A review's ghost tables (`sh_layout::place_ghosts`) measured with the
/// canonical metric and the default style and config, so the review canvas,
/// the review image and a CLI draw them at the same positions.
pub fn canonical_ghosts(input: &GhostInput<'_>) -> LayoutResult {
    place_ghosts(
        input,
        layout_metrics(),
        &GeometryStyle::default(),
        &LayoutConfig::default(),
    )
}
