//! Open DBML (R5 of the DBML plan): a `.dbml` file whose `Project` names no
//! supported `database_type` asks for the database before its document is
//! created.

use eframe::egui;
use sh_model::Dialect;

use super::{ImportDbmlState, modal, weak};
use crate::app::actions::UiAction;

/// The confirm button's label.
pub const OPEN_LABEL: &str = "Open diagram";

pub(super) fn show(ctx: &egui::Context, s: &mut ImportDbmlState) -> (Option<UiAction>, bool) {
    modal(ctx, "import-dbml", "Open DBML", 460.0, |ui| {
        let name = s
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        ui.label(format!("{name} does not say which database it is for."));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let label = ui.label("Database");
            egui::ComboBox::from_id_salt("import-dbml-dialect")
                .selected_text(s.dialect.display_name())
                .show_ui(ui, |ui| {
                    for d in Dialect::ALL {
                        ui.selectable_value(&mut s.dialect, d, d.display_name());
                    }
                })
                .response
                .labelled_by(label.id);
        });
        if let Some(e) = &s.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.label(weak(
            ui,
            "A layout file is created next to the .dbml file. The .dbml file is only read, never changed.",
        ));
        ui.add_space(8.0);
        let mut out = None;
        ui.horizontal(|ui| {
            if ui.button(OPEN_LABEL).clicked() {
                out = Some(UiAction::CreateDbml {
                    path: s.path.clone(),
                    dialect: s.dialect,
                });
            }
            if ui.button("Cancel").clicked() {
                out = Some(UiAction::CloseDialog);
            }
        });
        out
    })
}
