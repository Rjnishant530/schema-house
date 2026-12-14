//! The viewpoint name prompt (focus-views U9, R13, KTD5): a name for a new
//! viewpoint (saved from a focus or a path, or made from the selection) or
//! a new name for one. Save sends the name to
//! [`crate::app::state::AppState`], which checks it and either closes the
//! prompt or shows the reason here.

use std::collections::BTreeMap;

use eframe::egui;
use sh_model::{QualifiedName, ViewpointTable};

use super::modal;
use crate::app::actions::UiAction;
use crate::app::viewpoints::{CANCEL, NAME_LABEL, NEW_TITLE, RENAME_TITLE, SAVE};

/// What the name is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamePurpose {
    /// A new viewpoint with these members at these positions (R14).
    Create {
        tables: BTreeMap<QualifiedName, ViewpointTable>,
    },
    /// Renaming the viewpoint with this id (the id never changes, KTD5).
    Rename { id: String },
}

/// The prompt's state (in `Dialog::ViewpointName`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewpointNameState {
    pub purpose: NamePurpose,
    /// The name being typed, prefilled.
    pub name: String,
    /// Why the last Save was refused.
    pub error: Option<String>,
    /// Focus the field on the first frame.
    focus: bool,
}

impl ViewpointNameState {
    pub fn new(purpose: NamePurpose, name: String) -> Self {
        ViewpointNameState {
            purpose,
            name,
            error: None,
            focus: true,
        }
    }
}

pub(super) fn show(ctx: &egui::Context, p: &mut ViewpointNameState) -> (Option<UiAction>, bool) {
    let title = match p.purpose {
        NamePurpose::Create { .. } => NEW_TITLE,
        NamePurpose::Rename { .. } => RENAME_TITLE,
    };
    modal(ctx, "viewpoint-name", title, 420.0, |ui| {
        let mut out = None;
        let l = ui.label(NAME_LABEL);
        let field = ui
            .add(egui::TextEdit::singleline(&mut p.name).desired_width(f32::INFINITY))
            .labelled_by(l.id);
        if std::mem::take(&mut p.focus) {
            field.request_focus();
        }
        if field.changed() {
            p.error = None;
        }
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if let Some(e) = &p.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(SAVE).clicked() || enter {
                out = Some(UiAction::SubmitViewpointName(p.name.clone()));
            }
            if ui.button(CANCEL).clicked() {
                out = Some(UiAction::CloseDialog);
            }
        });
        out
    })
}
