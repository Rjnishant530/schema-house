//! Paste SQL (R7): DDL becomes a standalone `<name>.schemahouse.toml`
//! holding the DDL. Parsing is the default (no Docker); "Verify in
//! database" runs it in a throwaway container.

use eframe::egui;
use sh_model::Dialect;

use super::{PasteSqlState, modal, weak};
use crate::app::actions::UiAction;

pub(super) fn show(ctx: &egui::Context, p: &mut PasteSqlState) -> (Option<UiAction>, bool) {
    modal(ctx, "paste-sql", "Paste SQL", 620.0, |ui| {
        ui.horizontal(|ui| {
            let l = ui.label("Name");
            ui.text_edit_singleline(&mut p.name).labelled_by(l.id);
            ui.label(".schemahouse.toml");
        });
        ui.horizontal(|ui| {
            ui.label("Dialect");
            egui::ComboBox::from_id_salt("paste-dialect")
                .selected_text(p.dialect.display_name())
                .show_ui(ui, |ui| {
                    for d in Dialect::ALL {
                        ui.selectable_value(&mut p.dialect, d, d.display_name());
                    }
                });
        });
        let l = ui.label("DDL");
        egui::ScrollArea::vertical()
            .max_height(300.0)
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut p.ddl)
                        .code_editor()
                        .desired_rows(14)
                        .desired_width(f32::INFINITY)
                        .hint_text("CREATE TABLE …"),
                )
                .labelled_by(l.id);
            });
        if let Some(e) = &p.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.label(weak(
            ui,
            "You choose a folder for the new file. The DDL is parsed, never executed, unless you pick Verify in database.",
        ));
        ui.add_space(8.0);
        let mut out = None;
        let ready = !p.ddl.trim().is_empty() && !p.name.trim().is_empty();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(ready, egui::Button::new("Create diagram"))
                .clicked()
            {
                out = Some(UiAction::CreateFromPaste {
                    name: p.name.trim().to_string(),
                    dialect: p.dialect,
                    ddl: p.ddl.clone(),
                    verify: false,
                });
            }
            if ui
                .add_enabled(ready, egui::Button::new("Verify in database"))
                .clicked()
            {
                out = Some(UiAction::CreateFromPaste {
                    name: p.name.trim().to_string(),
                    dialect: p.dialect,
                    ddl: p.ddl.clone(),
                    verify: true,
                });
            }
            if ui.button("Cancel").clicked() {
                out = Some(UiAction::CloseDialog);
            }
        });
        out
    })
}
