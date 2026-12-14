//! The review header (migration review U8, U13; R3, R10, R11, KTD12,
//! KTD15): a bar under the message bar, above the canvas.
//!
//! - The two sides (R3): `Base: main (merge-base a1b2c3d4e5f6)` and `Head:
//!   working copy of feature/audit`, from `sh-review`'s header segments, so
//!   the words and the 12-character ids (KTD6) are the Markdown's and the
//!   image legend's. Values go through `sh_review::display_value` (KTD12):
//!   a bidi control in a ref name shows as visible `\u{202E}`.
//! - The state: "Loading base", "Choose a base", "Checking base snapshot",
//!   or "Base moved" with Refresh.
//! - Every notice in `Review::notices` order: staleness (R8), drift with
//!   Rebuild (R10), provenance (R11), and the rest.
//! - "Copy Markdown", "Save Markdown…" and "Export image…" (U10; off with
//!   the reason until the review can be exported), then "Change base" and
//!   "Exit review" at the right end.

use eframe::egui::{self, Align, Frame, Layout, Margin, RichText, Stroke, Ui};
use sh_review::{Notice, Review};

use super::export::{COPY_MARKDOWN, EXPORT_IMAGE, SAVE_MARKDOWN};
use super::{
    BASE_MOVED, CHECKING_BASE, CHOOSE_BASE, Comparison, EXIT_REVIEW, LOADING_BASE, ReviewPhase,
};
use crate::app::actions::UiAction;
use crate::app::command_registry::CommandId;
use crate::app::fonts;
use crate::app::state::AppState;
use crate::app::theme;
use crate::app::toolbar::{FrameButton, Look, registry_button, tokens};

/// "Change base" (R2).
pub const CHANGE_BASE: &str = "Change base";
/// "Refresh" after the base moved (KTD15).
pub const REFRESH: &str = "Refresh";

/// A comparison's header lines, built when its review changes rather than
/// every frame.
#[derive(Debug, Clone)]
pub(super) struct Texts {
    base: String,
    head: String,
    /// Each notice's text, in `Review::notices` order.
    notices: Vec<String>,
}

impl Texts {
    pub(super) fn of(review: &Review) -> Texts {
        let header = review.header();
        Texts {
            base: format!("Base: {}", header.base_line()),
            head: format!("Head: {}", header.head_line()),
            notices: review.notices().iter().map(Notice::to_string).collect(),
        }
    }
}

/// The header's text for the base side: `Base: <segments>`.
pub fn base_text(c: &Comparison) -> &str {
    &c.texts.base
}

/// The header's text for the head side: `Head: <segments>`.
pub fn head_text(c: &Comparison) -> &str {
    &c.texts.head
}

/// The review bar; returns its actions.
pub fn bar(ui: &mut Ui, state: &AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let Some(r) = state.review_session() else {
        return out;
    };
    let t = tokens(ui, state);
    egui::Panel::top("sh-review-bar")
        .resizable(false)
        .frame(
            Frame::new()
                .fill(theme::over(t.panels, t.soft))
                .stroke(Stroke::new(1.0, t.lines))
                .inner_margin(Margin::symmetric(16, 6)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(28.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (id, text, look) in [
                        (CommandId::ExitReview, EXIT_REVIEW, Look::Outline),
                        (CommandId::ChangeReviewBase, CHANGE_BASE, Look::Ghost),
                        (CommandId::Export, EXPORT_IMAGE, Look::Ghost),
                        (CommandId::SaveReviewMarkdown, SAVE_MARKDOWN, Look::Ghost),
                        (CommandId::CopyReviewMarkdown, COPY_MARKDOWN, Look::Outline),
                    ] {
                        out.extend(registry_button(ui, state, t, id, |title| FrameButton {
                            text: Some(text),
                            ..FrameButton::text(title, None, look).height(28.0)
                        }));
                    }
                    if r.comparison().is_some_and(Comparison::moved) {
                        let b = FrameButton::text(REFRESH, None, Look::Primary)
                            .height(28.0)
                            .show(ui, t)
                            .on_hover_text("Compare again with where the base and head are now");
                        if b.clicked() {
                            out.push(UiAction::RefreshReview);
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.label(
                            RichText::new("Schema review")
                                .font(fonts::semibold(fonts::BODY_SIZE))
                                .color(t.text),
                        );
                        match &r.phase {
                            ReviewPhase::Shown(c) => {
                                ui.label(RichText::new(base_text(c)).color(t.text));
                                ui.label(RichText::new(head_text(c)).color(t.text));
                                if c.moved {
                                    ui.label(RichText::new(BASE_MOVED).color(t.warning));
                                } else if c.staleness.is_none() {
                                    ui.label(RichText::new(CHECKING_BASE).color(t.muted));
                                }
                            }
                            ReviewPhase::Loading => {
                                ui.label(RichText::new(LOADING_BASE).color(t.muted));
                            }
                            ReviewPhase::Picking => {
                                ui.label(RichText::new(CHOOSE_BASE).color(t.muted));
                            }
                            ReviewPhase::Failed(_) => {
                                ui.label(RichText::new("No comparison").color(t.muted));
                            }
                        }
                    });
                });
            });
            if let Some(c) = r.comparison() {
                for (n, text) in c.review.notices().iter().zip(&c.texts.notices) {
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(text).color(t.warning)).wrap());
                        if matches!(n, Notice::Drift { .. }) {
                            out.extend(registry_button(
                                ui,
                                state,
                                t,
                                CommandId::RunNewMigrations,
                                |title| FrameButton {
                                    text: Some("Rebuild"),
                                    ..FrameButton::text(title, None, Look::Outline).height(24.0)
                                },
                            ));
                        }
                    });
                }
            }
        });
    out
}
