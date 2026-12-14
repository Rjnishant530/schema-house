//! Schema review marks on the canvas (migration-review U9; R12-R16, KTD13).
//!
//! The canvas draws a review's scene (`sh_review::Review::scene`: the head
//! plus ghost tables, with the removed keys of head tables as extra edges)
//! like any diagram, read-only, and lays the review's marks over it:
//!
//! - every marked table carries a badge with its glyph and word (`+ added`,
//!   `→ renamed from public.users`), key/constraint/index badges after it,
//!   and a `-N columns` pill in its header for removed columns (R15); added
//!   and altered columns get the history marks' `+` / `~` discs;
//! - removed tables are ghosts: faded, with a dotted outline distinct from
//!   the dashed border of views (R13, R14);
//! - marked lines take their state's colour and glyph; ghost lines are
//!   dashed (R16);
//! - unchanged tables and lines are dimmed;
//! - a collapsible legend lists the states drawn.
//!
//! Words and glyphs come from `sh-review`'s one marker set, so they match
//! the change panel, the Markdown and the image legend. [`ReviewLooks`]
//! maps the marks onto geometry indexes once per geometry build, texts and
//! accessible labels included, so a frame only looks them up.

use std::collections::BTreeSet;

use eframe::egui::{self, Color32};
use sh_geometry::{DiagramGeometry, EdgeGeometry};
use sh_model::QualifiedName;
use sh_review::{Badge, EdgeState, ItemState, Marker, Review, TableMark};

use super::render::{CHANGE_BADGE_HEIGHT, ColumnChangeMark, Palette, badge_rect};
use crate::app::state::plural;

/// The accessible label (and title) of the canvas legend.
pub const REVIEW_LEGEND: &str = "Review legend";

/// Gap between two badges on a card's top edge.
const BADGE_GAP: f32 = 4.0;
/// Where the first badge starts, from the card's left side.
const FIRST_BADGE: f32 = 10.0;

/// The accessible label of a table's review badge: the table and its
/// caption, e.g. "public.audit_log: + added" or "public.accounts: →
/// renamed from public.users".
pub fn review_table_label(table: &QualifiedName, mark: &TableMark) -> String {
    format!("{table}: {}", mark.caption())
}

/// The accessible label of a table's removed-columns pill: "public.orders:
/// 2 columns removed".
pub fn review_removed_columns_label(table: &QualifiedName, count: usize) -> String {
    format!("{table}: {} removed", plural(count, "column", "columns"))
}

/// The accessible label of a key, constraint or index badge:
/// "public.orders: PK changed".
pub fn review_badge_label(table: &QualifiedName, badge: &Badge) -> String {
    format!(
        "{table}: {} {}",
        badge.kind.word(),
        badge.change.marker().word()
    )
}

/// The accessible label of a column's review glyph: "email: added" /
/// "email: changed".
pub fn review_column_label(column: &str, change: ItemState) -> String {
    format!("{column}: {}", change.marker().word())
}

/// The accessible label of a marked relationship line's glyph:
/// "public.orders → public.customers: × removed relationship".
pub fn review_edge_label(e: &EdgeGeometry, state: EdgeState) -> String {
    format!("{} → {}: {}", e.source, e.target, state.marker().label())
}

/// The colour of a marker (the image's tones).
pub fn marker_color(palette: &Palette, marker: Marker) -> Color32 {
    match marker {
        Marker::Added => palette.review_added,
        Marker::Removed | Marker::GhostEdge => palette.review_removed,
        Marker::Renamed => palette.review_renamed,
        Marker::Changed => palette.review_changed,
        Marker::Unchanged => palette.edge,
    }
}

/// A text badge: what it says, where it starts on the card's top edge, its
/// colour's marker and its accessible label.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewBadge {
    pub text: String,
    /// Offset of its left side from the card's left side.
    pub left: f32,
    pub marker: Marker,
    pub label: String,
}

impl ReviewBadge {
    /// Its rect on a card at `card`.
    pub fn rect(&self, card: egui::Rect) -> egui::Rect {
        badge_rect(card, self.left, &self.text)
    }
}

/// A marked column row.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewColumn {
    /// Index into the table geometry's `rows`.
    pub row: usize,
    pub mark: ColumnChangeMark,
    pub marker: Marker,
    pub label: String,
}

/// How the review draws one table.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewLook {
    pub marker: Marker,
    /// Unchanged: drawn dimmed, with no badge.
    pub dim: bool,
    /// A removed table drawn from the base.
    pub ghost: bool,
    /// The state badge's text (`+ added`); empty when unchanged.
    pub caption: String,
    /// The state badge first, then the key, constraint and index badges.
    pub badges: Vec<ReviewBadge>,
    /// The removed-columns pill: its text (`-2 columns`) and label.
    pub removed_columns: Option<(String, String)>,
    pub columns: Vec<ReviewColumn>,
}

impl ReviewLook {
    fn unchanged() -> ReviewLook {
        ReviewLook {
            marker: Marker::Unchanged,
            dim: true,
            ghost: false,
            caption: String::new(),
            badges: Vec::new(),
            removed_columns: None,
            columns: Vec::new(),
        }
    }

    fn marked(t: &sh_geometry::TableGeometry, mark: &TableMark) -> ReviewLook {
        let marker = mark.state.marker();
        let caption = mark.caption();
        let mut badges = Vec::with_capacity(1 + mark.badges.len());
        let mut left = FIRST_BADGE;
        let mut push = |text: String, marker: Marker, label: String| {
            let width = badge_rect(egui::Rect::ZERO, 0.0, &text).width();
            badges.push(ReviewBadge {
                text,
                left,
                marker,
                label,
            });
            left += width + BADGE_GAP;
        };
        push(caption.clone(), marker, review_table_label(&t.name, mark));
        for b in &mark.badges {
            push(b.text(), b.change.marker(), review_badge_label(&t.name, b));
        }
        let removed_columns = mark.removed_columns_text().map(|text| {
            (
                text,
                review_removed_columns_label(&t.name, mark.removed_columns),
            )
        });
        let columns = t
            .rows
            .iter()
            .enumerate()
            .filter_map(|(row, r)| {
                let change = *mark.columns.get(&r.name)?;
                let column_mark = match change {
                    ItemState::Added => ColumnChangeMark::Added,
                    ItemState::Altered | ItemState::Removed => ColumnChangeMark::Changed,
                };
                Some(ReviewColumn {
                    row,
                    mark: column_mark,
                    marker: change.marker(),
                    label: review_column_label(&r.name, change),
                })
            })
            .collect();
        ReviewLook {
            marker,
            dim: false,
            ghost: marker == Marker::Removed,
            caption,
            badges,
            removed_columns,
            columns,
        }
    }
}

/// A review's marks mapped onto one geometry's indexes.
#[derive(Debug, Clone)]
pub(crate) struct ReviewLooks {
    /// Per geometry table.
    pub tables: Vec<ReviewLook>,
    /// Per geometry edge: its state and, when marked, its glyph's label.
    pub edges: Vec<(EdgeState, Option<String>)>,
    /// The states drawn, in marker order: the legend's rows.
    pub legend: Vec<Marker>,
}

impl ReviewLooks {
    /// Maps `review`'s marks onto `geom`, built from its scene.
    pub fn new(review: &Review, geom: &DiagramGeometry) -> ReviewLooks {
        let tables: Vec<ReviewLook> = geom
            .tables
            .iter()
            .map(|t| match review.mark(&t.name) {
                Some(mark) => ReviewLook::marked(t, mark),
                None => ReviewLook::unchanged(),
            })
            .collect();
        let edges: Vec<(EdgeState, Option<String>)> = geom
            .edges
            .iter()
            .map(|e| {
                let state = review.edge_state(e);
                let label = (state != EdgeState::Unchanged).then(|| review_edge_label(e, state));
                (state, label)
            })
            .collect();
        // The legend: the states drawn (as `Review::markers_drawn`), in
        // `Marker`'s order, which is `Marker::ALL`'s.
        let present: BTreeSet<Marker> = tables
            .iter()
            .map(|t: &ReviewLook| t.marker)
            .chain(
                edges
                    .iter()
                    .filter(|(state, _)| *state != EdgeState::Unchanged)
                    .map(|(state, _)| state.marker()),
            )
            .collect();
        ReviewLooks {
            tables,
            edges,
            legend: present.into_iter().collect(),
        }
    }
}

/// The collapsible legend over the canvas's top-left corner: one row per
/// state drawn, a colour sample and the marker's `glyph word`.
pub(crate) fn show_legend(
    ctx: &egui::Context,
    outer: egui::Rect,
    legend: &[Marker],
    palette: &Palette,
) {
    egui::Area::new(egui::Id::unique("sh-review-legend"))
        .fixed_pos(outer.left_top() + egui::vec2(12.0, 12.0))
        .order(egui::Order::Foreground)
        .constrain_to(outer)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                egui::CollapsingHeader::new(REVIEW_LEGEND)
                    .default_open(true)
                    .show(ui, |ui| {
                        for &m in legend {
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(
                                    egui::vec2(CHANGE_BADGE_HEIGHT, CHANGE_BADGE_HEIGHT * 0.75),
                                    egui::Sense::hover(),
                                );
                                swatch(ui.painter(), r, m, palette);
                                ui.label(m.label());
                            });
                        }
                    });
            });
        });
}

/// A legend row's sample: a card outline in the marker's colour (dotted for
/// a ghost, dimmed for unchanged) or a line (dashed for a ghost line).
fn swatch(painter: &egui::Painter, r: egui::Rect, m: Marker, palette: &Palette) {
    let color = marker_color(palette, m);
    let stroke = egui::Stroke::new(1.5, color);
    match m {
        Marker::GhostEdge => {
            let y = r.center().y;
            painter.extend(egui::Shape::dashed_line(
                &[egui::pos2(r.left(), y), egui::pos2(r.right(), y)],
                stroke,
                3.0,
                2.0,
            ));
        }
        Marker::Removed => super::render::dotted_rect(painter, r, stroke, 1.0),
        Marker::Unchanged => {
            painter.rect_stroke(
                r,
                2.0,
                egui::Stroke::new(1.0, palette.border.gamma_multiply(0.3)),
                egui::StrokeKind::Inside,
            );
        }
        _ => {
            painter.rect_filled(r, 2.0, color);
        }
    }
}
