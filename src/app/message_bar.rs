//! The message bar under the top bar (R9): one message at a time, the most
//! important first, with "+N more" opening the rest.
//!
//! Priority: save error (Reload from disk) > arrangement preview (Apply,
//! Discard) > failed build (Details) > new migrations (Run, Later, Always
//! run for this project) > notice > not executed (Save parse-only diagram)
//! > build warnings.
//!
//! The schema history bar ([`super::history::bar`]) is a separate panel
//! stacked under this one (history A11): both stay visible, so the
//! new-migrations Run button keeps working while history is open (R5).

use eframe::egui::{self, Frame, Margin, PopupCloseBehavior, RichText, Stroke, Ui};
use sh_project::NewMigrations;

use super::actions::UiAction;
use super::command_registry::CommandId;
use super::dialogs::clean_paths;
use super::fonts;
use super::state::{AppState, plural};
use super::theme::{self, Tokens};
use super::toolbar::{FrameButton, Look, registry_button, tokens};

/// Text next to the new-migrations count.
pub const NEW_MIGRATIONS_TEXT: &str = "in the migrations folder since the last build.";
pub const NOT_EXECUTED_TEXT: &str =
    "This diagram was parsed from SQL without running it in a database.";

/// "1 new migration" / "N new migrations".
pub fn new_migrations_title(n: &NewMigrations) -> String {
    plural(n.added.len(), "new migration", "new migrations")
}

/// One message of the bar (borrowing the workspace's text where it can,
/// so the bar doesn't copy it every frame).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message<'a> {
    /// The layout could not be saved; `reload` when the file must be fixed
    /// and reloaded first.
    SaveError {
        text: String,
        reload: bool,
    },
    ArrangePreview {
        label: &'a str,
        tables: usize,
    },
    /// The last build failed (the dialog's title).
    BuildFailed {
        title: &'a str,
    },
    /// "1 new migration" / "N new migrations".
    NewMigrations {
        title: String,
        files: Vec<String>,
        out_of_order: bool,
    },
    Notice(&'a str),
    NotExecuted {
        can_save: bool,
    },
    Warnings(&'a [String]),
}

/// Every message to show, most important first.
pub fn messages(state: &AppState) -> Vec<Message<'_>> {
    let mut out = Vec::new();
    let Some(ws) = state.workspace.as_ref() else {
        return out;
    };
    if let Some(e) = &ws.save_error {
        out.push(Message::SaveError {
            text: clean_paths(&e.message),
            reload: e.blocked,
        });
    }
    if let Some(p) = &state.arrange {
        out.push(Message::ArrangePreview {
            label: &p.label,
            tables: p.positions.len(),
        });
    }
    if let Some(f) = &ws.build_failure {
        out.push(Message::BuildFailed { title: &f.title });
    }
    if let Some(n) = ws.new_migrations_bar() {
        out.push(Message::NewMigrations {
            title: new_migrations_title(n),
            files: n.added.iter().map(|u| u.file_name()).collect(),
            out_of_order: n.is_out_of_order(),
        });
    }
    if let Some(n) = &ws.notice {
        out.push(Message::Notice(n));
    }
    if ws.not_executed && ws.schema.is_some() {
        out.push(Message::NotExecuted {
            can_save: ws.unsaved_parse_only.is_some(),
        });
    }
    if !ws.warnings.is_empty() {
        out.push(Message::Warnings(&ws.warnings));
    }
    out
}

/// "+2 more".
pub fn more_label(n: usize) -> String {
    format!("+{n} more")
}

pub fn show(ui: &mut Ui, state: &AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let list = messages(state);
    let Some((first, rest)) = list.split_first() else {
        return out;
    };
    let t = tokens(ui, state);
    egui::Panel::top("sh-message-bar")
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
                message_ui(ui, state, t, first, &mut out);
                if !rest.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let more = more_label(rest.len());
                        let resp = FrameButton::text(&more, None, Look::Ghost)
                            .height(28.0)
                            .show(ui, t);
                        egui::Popup::from_toggle_button_response(&resp)
                            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                ui.set_max_width(640.0);
                                for (i, m) in rest.iter().enumerate() {
                                    if i > 0 {
                                        ui.separator();
                                    }
                                    ui.horizontal_wrapped(|ui| {
                                        message_ui(ui, state, t, m, &mut out);
                                    });
                                }
                            });
                    });
                }
            });
        });
    out
}

fn strong(text: impl Into<String>, color: egui::Color32) -> RichText {
    RichText::new(text.into())
        .font(fonts::semibold(fonts::BODY_SIZE))
        .color(color)
}

fn button(ui: &mut Ui, t: &Tokens, label: &str, look: Look) -> bool {
    FrameButton::text(label, None, look)
        .height(28.0)
        .show(ui, t)
        .clicked()
}

fn message_ui(ui: &mut Ui, state: &AppState, t: &Tokens, m: &Message, out: &mut Vec<UiAction>) {
    match m {
        Message::SaveError { text, reload } => {
            ui.label(RichText::new(text).color(t.error));
            if *reload && button(ui, t, "Reload from disk", Look::Primary) {
                out.push(UiAction::ReloadDiagram);
            }
        }
        Message::ArrangePreview { label, tables } => {
            ui.label(format!("Preview: {label} ({tables} tables)"));
            if button(ui, t, "Apply", Look::Primary) {
                out.push(UiAction::ApplyArrangement);
            }
            if button(ui, t, "Discard", Look::Ghost) {
                out.push(UiAction::DiscardArrangement);
            }
        }
        Message::BuildFailed { title } => {
            ui.label(strong("The last build failed:", t.error));
            ui.label(format!("{title}."));
            if button(ui, t, "Details", Look::Ghost) {
                out.push(UiAction::ShowBuildError);
            }
        }
        Message::NewMigrations {
            title,
            files,
            out_of_order,
        } => {
            let resp = ui.label(strong(title.as_str(), t.text));
            let mut hover = files.join("\n");
            if *out_of_order {
                hover.push_str(
                    "\n\nSome of them sort before migrations that already ran. \
                     The rebuild applies everything in order.",
                );
            }
            resp.on_hover_text(hover);
            ui.label(NEW_MIGRATIONS_TEXT);
            out.extend(registry_button(
                ui,
                state,
                t,
                CommandId::RunNewMigrations,
                |_| FrameButton::text("Run", None, Look::Primary).height(28.0),
            ));
            if button(ui, t, "Later", Look::Ghost) {
                out.push(UiAction::LaterNewMigrations);
            }
            if button(ui, t, "Always run for this project", Look::Ghost) {
                out.push(UiAction::AlwaysRunNewMigrations);
            }
        }
        Message::Notice(text) => {
            ui.label(*text);
        }
        Message::NotExecuted { can_save } => {
            ui.label(strong("Not executed", t.warning));
            ui.label(NOT_EXECUTED_TEXT);
            if *can_save && button(ui, t, "Save parse-only diagram", Look::Outline) {
                out.push(UiAction::SaveParseOnly);
            }
        }
        Message::Warnings(list) => {
            let n = list.len();
            ui.label(plural(n, "build warning", "build warnings"));
            let resp = FrameButton::text("Show", None, Look::Ghost)
                .height(28.0)
                .show(ui, t);
            egui::Popup::from_toggle_button_response(&resp)
                .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_max_width(560.0);
                    egui::ScrollArea::vertical()
                        .max_height(200.0)
                        .show(ui, |ui| {
                            for w in list.iter() {
                                ui.label(w);
                            }
                        });
                });
        }
    }
}
