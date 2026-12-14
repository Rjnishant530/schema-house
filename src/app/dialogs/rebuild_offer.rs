//! The rebuild offer when the diagram may be stale although no applied
//! migration changed: the folder now reads as another format (KTD9), a
//! tool config it was built with changed (KTD14), or a script the tool runs
//! again on every migrate was edited (Flyway repeatables, KTD8).

use eframe::egui;

use super::{modal, weak};
use crate::app::actions::UiAction;

/// Why a rebuild is offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebuildOffer {
    /// `schemahouse.toml` names format `from`; the folder is read as `to`
    /// now (display names).
    FormatChanged { from: String, to: String },
    /// A tool config file that changes what is applied was edited.
    ContextChanged,
    /// Scripts the tool re-runs on every migrate were edited (file names).
    RepeatablesEdited { files: Vec<String> },
}

impl RebuildOffer {
    pub(super) fn kind(&self) -> &'static str {
        match self {
            RebuildOffer::FormatChanged { .. } => "format_changed",
            RebuildOffer::ContextChanged => "needs_rebuild",
            RebuildOffer::RepeatablesEdited { .. } => "repeatables_edited",
        }
    }

    /// The persistent notice shown when the diagram is kept as built.
    pub fn stale_notice(&self) -> String {
        match self {
            RebuildOffer::FormatChanged { from, to } => format!(
                "The diagram was built from this folder as {from}; it now reads as {to}. \
                 Use Rebuild to update it."
            ),
            RebuildOffer::ContextChanged => {
                "A project config file changed since the last build; the diagram may be out \
                 of date. Use Rebuild to update it."
                    .to_string()
            }
            RebuildOffer::RepeatablesEdited { files } => format!(
                "{} changed since the last build; the diagram may be out of date. Use \
                 Rebuild to update it.",
                files.join(", ")
            ),
        }
    }
}

pub(super) fn show(ctx: &egui::Context, offer: &RebuildOffer) -> (Option<UiAction>, bool) {
    let (title, body) = match offer {
        RebuildOffer::FormatChanged { from, to } => (
            "Migration format changed",
            format!(
                "This diagram was built from the folder as {from}. SchemaHouse now reads \
                 it as {to}, so the saved diagram may not match what {to} applies."
            ),
        ),
        RebuildOffer::ContextChanged => (
            "Project config changed",
            "A project config file that changes how migrations are applied was edited \
             since the last build. No migration was edited."
                .to_string(),
        ),
        RebuildOffer::RepeatablesEdited { files } => (
            "Repeatable migrations changed",
            format!(
                "{} changed since the last build. The migration tool runs these again on \
                 every migrate, so this is not a history rewrite.",
                files.join(", ")
            ),
        ),
    };
    modal(ctx, offer.kind(), title, 460.0, |ui| {
        ui.label(body);
        ui.label(weak(
            ui,
            "A rebuild replays every migration from scratch. Nothing is written until \
             you save the result.",
        ));
        ui.add_space(10.0);
        let mut out = None;
        ui.horizontal(|ui| {
            if ui.button("Rebuild").clicked() {
                out = Some(UiAction::Rebuild);
            }
            if ui.button("Keep current diagram").clicked() {
                out = Some(UiAction::CloseDialog);
            }
        });
        out
    })
}
