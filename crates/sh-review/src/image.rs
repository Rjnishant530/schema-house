//! The review image (migration-review plan U12, R23): the review's marks
//! mapped to `sh-export` decorations over the scene, with a legend.
//!
//! - The image starts from [`Review::export_doc`] (KTD17), so the "changed
//!   only" view filter never changes it; [`ImageScope`] alone decides what is
//!   drawn, applied as the `SvgOptions` selection.
//! - Tables and lines carry the marker set's glyph and word (KTD13), so no
//!   state relies on colour alone (R13). Unchanged tables and lines are dimmed.
//! - The legend names both sides, every notice and the states drawn; values go
//!   through [`display_value`](crate::display_value) via [`plain_text`]. With no
//!   changes it says "No schema changes", so export never fails (R19).
//! - Text is measured with the canonical `sh_pipeline::layout_metrics`, the
//!   metric ghost placement used, so the output is deterministic (R23, R25).

use std::collections::BTreeSet;

use sh_export::{
    ColumnDecoration, Decorations, EdgeDecoration, EdgeKey, ExportError, LegendRow, PngOptions,
    SvgOptions, Swatch, TableBadge, TableDecoration, Tone, export_png,
    export_svg_decorated_with_metrics,
};
use sh_geometry::DiagramGeometry;
use sh_model::QualifiedName;

use crate::model::{EdgeState, Marker, NO_SCHEMA_CHANGES, Review, TableMark};

/// What the review image shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageScope {
    /// The changed tables (ghosts included) plus their direct foreign-key
    /// neighbours ([`Review::changed_only_subset`], KTD16).
    #[default]
    ChangedAndNeighbours,
    /// Every table the scene draws.
    Whole,
}

/// The highlighted SVG. `options.selection` is replaced by `scope`; theme,
/// background, padding, embedded font and style are used as given.
pub fn review_svg(review: &Review, scope: ImageScope, options: &SvgOptions) -> String {
    let scene = review.scene();
    let doc = review.export_doc();
    let selection = match scope {
        ImageScope::ChangedAndNeighbours => Some(review.changed_only_subset()),
        ImageScope::Whole => None,
    };
    let metrics = sh_pipeline::layout_metrics();
    let geometry = DiagramGeometry::build_with_extra_edges(
        &scene.schema,
        &doc,
        metrics,
        &options.style,
        &scene.extra_edges,
    );
    let in_scope = |n: &QualifiedName| selection.as_ref().is_none_or(|s| s.contains(n));

    let mut decorations = Decorations {
        extra_edges: scene.extra_edges.clone(),
        dim_undecorated: true,
        ..Decorations::default()
    };
    // The states drawn, for the legend (as `Review::markers_drawn`).
    let mut present = BTreeSet::new();
    for t in geometry.tables.iter().filter(|t| in_scope(&t.name)) {
        match review.mark(&t.name) {
            Some(mark) => {
                present.insert(mark.state.marker());
                decorations
                    .tables
                    .insert(t.name.clone(), table_decoration(mark));
            }
            None => {
                present.insert(Marker::Unchanged);
            }
        }
    }
    for e in geometry
        .edges
        .iter()
        .filter(|e| in_scope(&e.source) && in_scope(&e.target))
    {
        let state = review.edge_state(e);
        if state == EdgeState::Unchanged {
            continue;
        }
        let marker = state.marker();
        present.insert(marker);
        decorations.edges.insert(
            EdgeKey::of(e),
            EdgeDecoration {
                tone: tone(marker),
                ghost: state == EdgeState::Removed,
                label: marker.glyph().to_owned(),
            },
        );
    }
    decorations.legend = legend(review, &present);

    let options = SvgOptions {
        selection,
        ..options.clone()
    };
    export_svg_decorated_with_metrics(&scene.schema, &doc, &options, &decorations, metrics)
}

/// [`review_svg`] rasterized by the unchanged `sh_export::export_png`.
pub fn review_png(
    review: &Review,
    scope: ImageScope,
    svg: &SvgOptions,
    png: &PngOptions,
) -> Result<Vec<u8>, ExportError> {
    export_png(&review_svg(review, scope, svg), png)
}

fn tone(marker: Marker) -> Tone {
    match marker {
        Marker::Added => Tone::Positive,
        Marker::Removed | Marker::GhostEdge => Tone::Negative,
        Marker::Renamed => Tone::Accent,
        Marker::Changed => Tone::Warning,
        Marker::Unchanged => Tone::Neutral,
    }
}

fn table_decoration(mark: &TableMark) -> TableDecoration {
    let marker = mark.state.marker();
    let badges = mark
        .badges
        .iter()
        .map(|b| TableBadge {
            tone: tone(b.change.marker()),
            text: b.text(),
        })
        .collect();
    let columns = mark
        .columns
        .iter()
        .map(|(name, change)| {
            let m = change.marker();
            let decoration = ColumnDecoration {
                tone: tone(m),
                glyph: m.glyph().to_owned(),
            };
            (name.clone(), decoration)
        })
        .collect();
    TableDecoration {
        tone: tone(marker),
        ghost: mark.is_ghost(),
        caption: mark.caption(),
        header_count: mark.removed_columns_text(),
        badges,
        columns,
    }
}

/// Base and head, every notice, "No schema changes" when the compared
/// tables are identical, then a row per marker drawn, in marker order.
fn legend(review: &Review, present: &BTreeSet<Marker>) -> Vec<LegendRow> {
    let text_row = |text: String| LegendRow { swatch: None, text };
    let header = review.header();
    let mut rows = vec![
        text_row(format!("Base: {}", header.base_line())),
        text_row(format!("Head: {}", header.head_line())),
    ];
    rows.extend(review.notices().iter().map(|n| text_row(n.to_string())));
    if review.is_empty() {
        rows.push(text_row(NO_SCHEMA_CHANGES.to_owned()));
    }
    // `Marker` orders in declaration order, which is `Marker::ALL`'s.
    for &marker in present {
        let tone = tone(marker);
        let swatch = match marker {
            Marker::GhostEdge => Swatch::Edge { tone, ghost: true },
            _ => Swatch::Table {
                tone,
                ghost: marker == Marker::Removed,
            },
        };
        rows.push(LegendRow {
            swatch: Some(swatch),
            text: marker.label(),
        });
    }
    rows
}
