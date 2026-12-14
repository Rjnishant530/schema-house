//! Dialect picker (R6): asked once, stored in `schemahouse.toml`.

use eframe::egui;
use sh_model::Dialect;

use super::{modal, weak};
use crate::app::actions::UiAction;

pub(super) fn show(ctx: &egui::Context, candidates: &[Dialect]) -> (Option<UiAction>, bool) {
    modal(
        ctx,
        "dialect",
        "Which database does this project use?",
        420.0,
        |ui| {
            ui.label(weak(
            ui,
            "SchemaHouse could not tell from the project files. The answer is saved in schemahouse.toml.",
        ));
            ui.add_space(8.0);
            let list: Vec<Dialect> = if candidates.is_empty() {
                Dialect::ALL.to_vec()
            } else {
                candidates.to_vec()
            };
            let mut out = None;
            ui.horizontal_wrapped(|ui| {
                for d in list {
                    let mut label = d.display_name().to_string();
                    if sh_engine::drivers::is_emulated_here(d) {
                        label.push_str(" (slow / emulated)");
                    }
                    if ui.button(label).clicked() {
                        out = Some(UiAction::SetDialect(d));
                    }
                }
            });
            ui.add_space(8.0);
            if ui.button("Cancel").clicked() {
                out = Some(UiAction::CloseDialog);
            }
            out
        },
    )
}
