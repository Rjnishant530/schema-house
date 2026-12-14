//! Throwaway values for placeholders (R10, KTD7): asked once per project
//! when a build needs them, stored in local preferences (never the repo),
//! and editable later with "Placeholder values…".

use eframe::egui;

use super::{PlaceholderValuesState, modal, weak};
use crate::app::actions::UiAction;

pub(super) fn show(
    ctx: &egui::Context,
    s: &mut PlaceholderValuesState,
) -> (Option<UiAction>, bool) {
    modal(
        ctx,
        "placeholder-values",
        "Values for this project",
        460.0,
        |ui| {
            ui.label(
                "The migrations use placeholders that the project does not define. \
                 Enter a throwaway value for each one.",
            );
            ui.add_space(4.0);
            ui.label(weak(
                ui,
                "Values stay in this computer's SchemaHouse preferences, never in the repository. \
                 They are written into the SQL that runs, so they can appear in the saved \
                 diagram and in error messages. Never enter real credentials.",
            ));
            ui.add_space(8.0);
            egui::Grid::new("placeholder-values-grid")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    for (name, value) in &mut s.fields {
                        let l = ui.label(name.as_str());
                        ui.add(egui::TextEdit::singleline(value).desired_width(260.0))
                            .labelled_by(l.id);
                        ui.end_row();
                    }
                });
            ui.add_space(8.0);
            let mut out = None;
            ui.horizontal(|ui| {
                if ui.button("Save and build").clicked() {
                    out = Some(UiAction::SavePlaceholderValues(s.fields.clone()));
                }
                if ui.button("Cancel").clicked() {
                    out = Some(UiAction::CloseDialog);
                }
            });
            out
        },
    )
}
