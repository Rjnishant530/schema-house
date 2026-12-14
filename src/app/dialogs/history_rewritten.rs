//! The "history rewritten" prompt offering a full rebuild.

use eframe::egui;
use sh_project::HistoryRewritten;

use super::{modal, weak};
use crate::app::actions::UiAction;

pub(super) fn show(ctx: &egui::Context, h: &HistoryRewritten) -> (Option<UiAction>, bool) {
    modal(
        ctx,
        "history-rewritten",
        "Migration history changed",
        460.0,
        |ui| {
            ui.label("Migrations that were already applied have been edited or removed:");
            egui::ScrollArea::vertical()
                .max_height(160.0)
                .show(ui, |ui| {
                    for u in &h.edited {
                        ui.label(format!("• edited: {}", u.file_name()));
                    }
                    for id in &h.removed {
                        ui.label(format!("• removed: {id}"));
                    }
                    for u in &h.added {
                        ui.label(format!("• new: {}", u.file_name()));
                    }
                });
            ui.label(weak(
                ui,
                "A full rebuild replays every migration from scratch.",
            ));
            ui.add_space(10.0);
            let mut out = None;
            ui.horizontal(|ui| {
                if ui.button("Rebuild").clicked() {
                    out = Some(UiAction::Rebuild);
                }
                if ui.button("Not now").clicked() {
                    out = Some(UiAction::CloseDialog);
                }
            });
            out
        },
    )
}
