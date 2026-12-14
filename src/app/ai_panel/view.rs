//! The Ask AI panel (R18-R22, `AiPanel.dc.html`): header with New, close,
//! the provider select and the experimental opt-in; the body for the
//! current [`Phase`]; the extra-instructions box with its counter and Send
//! at the bottom. Drawing only: every change goes through
//! [`super::Intent`]s (as `UiAction::AiPanel`) or registry actions.

use eframe::egui::{
    self, Align, Color32, Frame, Layout, Margin, Response, RichText, Sense, Stroke, StrokeKind, Ui,
    WidgetInfo, accesskit::Role, vec2,
};
use sh_ai::{Availability, ExtraInstructions, ProviderId, ProviderStatus};
use sh_model::Dialect;

use super::state::{self as panel, AiTask, ArrangeSummary, DdlView, Intent, Phase};
use super::{availability_label, menu_state};
use crate::app::actions::UiAction;
use crate::app::command_registry::{AI_PROBING, CommandId, command};
use crate::app::fonts;
use crate::app::state::AppState;
use crate::app::theme::{Tokens, WIDGET_RADIUS, muted};
use crate::app::toolbar::{FrameButton, Icon, Look, paint_dot, paint_icon, tokens};

/// Default width of the panel.
pub const WIDTH: f32 = 372.0;
/// Narrowest the panel gets (the inspector's width).
pub const MIN_WIDTH: f32 = crate::app::inspector::WIDTH;
/// Widest the panel can be dragged.
pub const MAX_WIDTH: f32 = 560.0;
/// Canvas width the panel leaves at least (the floating toolbar fits).
pub const MIN_CANVAS_WIDTH: f32 = 400.0;
/// Accessible label of the close button.
pub const CLOSE_LABEL: &str = "Close Ask AI";
/// The extra-instructions box (accessible label).
pub const INSTRUCTIONS_LABEL: &str = "Extra instructions for the next request";
/// The Arrange task card.
pub const ARRANGE_TITLE: &str = "Arrange into areas";
/// The Convert task card.
pub const CONVERT_TITLE: &str = "Convert the SQL to another dialect";
/// The line under the provider select.
pub const SANDBOX_NOTE: &str =
    "Runs your own CLI from an empty temporary folder with its tools turned off.";

const PANEL_CARD_RADIUS: u8 = 10;

/// Draws the panel into the right-hand `Panel`'s `ui`. Returns the actions
/// to dispatch; instruction edits are applied directly.
pub fn show(ui: &mut Ui, state: &mut AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let t = tokens(ui, state);
    if state.ai_providers.is_none() && !state.ai_panel.probing {
        out.push(UiAction::ProbeAi);
    }
    if state.ai_panel.is_running() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
    }

    Frame::new()
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| header(ui, state, t, &mut out));
    hline(ui, t);

    let mut text = state.ai_panel.instructions.clone();
    egui::Panel::bottom("sh-ai-footer")
        .resizable(false)
        .frame(Frame::new().inner_margin(Margin::symmetric(14, 12)))
        .show(ui, |ui| footer(ui, state, t, &mut text, &mut out));

    egui::ScrollArea::vertical()
        .id_salt("sh-ai-body")
        .auto_shrink(false)
        .show(ui, |ui| {
            Frame::new().inner_margin(Margin::same(14)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                body(ui, state, t, &mut out);
            });
        });

    if text != state.ai_panel.instructions {
        state.ai_intent(Intent::EditInstructions(text));
    }
    out
}

fn intent(i: Intent) -> UiAction {
    UiAction::AiPanel(i)
}

fn hline(ui: &mut Ui, t: &Tokens) {
    let r = ui.available_rect_before_wrap();
    ui.painter()
        .hline(r.x_range(), r.top(), Stroke::new(1.0, t.lines));
}

fn small(text: impl Into<String>, color: Color32) -> RichText {
    RichText::new(text.into())
        .font(fonts::regular(12.0))
        .color(color)
}

/// A frame button whose accessible label differs from its text (the
/// message bar and status bar have their own "Apply", "Cancel"…).
fn button<'a>(label: &'a str, text: &'a str, look: Look) -> FrameButton<'a> {
    FrameButton {
        label,
        text: Some(text),
        ..FrameButton::text(text, None, look)
    }
    .height(32.0)
}

fn add_button(ui: &mut Ui, t: &Tokens, enabled: bool, b: FrameButton<'_>) -> Response {
    ui.add_enabled_ui(enabled, |ui| b.show(ui, t)).inner
}

// ------------------------------------------------------------------ header

fn header(ui: &mut Ui, state: &AppState, t: &Tokens, out: &mut Vec<UiAction>) {
    ui.spacing_mut().item_spacing.y = 8.0;
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(17.0, 17.0), Sense::hover());
        paint_icon(ui.painter(), Icon::Chat, r, t.accent);
        // Painted: the top bar's "Ask AI" button keeps the accessible name.
        let g = ui.painter().layout_no_wrap(
            "Ask AI".into(),
            fonts::semibold(fonts::HEADING_SIZE),
            t.text,
        );
        let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
        ui.painter().galley(r.min, g, t.text);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let close = FrameButton::icon(CLOSE_LABEL, Icon::Close, 28.0).show(ui, t);
            if close.on_hover_text("Close").clicked() {
                out.push(UiAction::ToggleAiPanel);
            }
            let running = state.ai_panel.is_running();
            let new = add_button(
                ui,
                t,
                !running,
                FrameButton::text("New", None, Look::Ghost).height(28.0),
            );
            let new = if running {
                new.on_disabled_hover_text(crate::app::command_registry::AI_RUNNING)
            } else {
                new.on_hover_text("Back to the tasks")
            };
            if new.clicked() {
                out.push(intent(Intent::New));
            }
        });
    });
    provider_row(ui, state, t, out);
    ui.label(small(SANDBOX_NOTE, t.muted));
}

/// "claude (Claude Code), experimental" / "codex, not installed".
pub fn provider_option(p: ProviderId, status: Option<&ProviderStatus>) -> String {
    match status.filter(|s| s.is_found()) {
        Some(s) => format!(
            "{} ({}), {}",
            p.id(),
            p.display_name(),
            availability_label(s)
        ),
        None => format!("{}, not installed", p.id()),
    }
}

/// The provider the select shows: the preferred one when installed, else
/// the one requests go to, else the first installed one.
pub fn selected_provider(state: &AppState) -> Option<ProviderId> {
    let list = state.ai_providers.as_deref()?;
    let found = |p: ProviderId| list.iter().any(|s| s.provider == p && s.is_found());
    state
        .prefs
        .ai
        .default_provider
        .filter(|p| found(*p))
        .or_else(|| menu_state(state).and_then(|m| m.active))
        .or_else(|| list.iter().find(|s| s.is_found()).map(|s| s.provider))
}

fn provider_row(ui: &mut Ui, state: &AppState, t: &Tokens, out: &mut Vec<UiAction>) {
    let Some(list) = state.ai_providers.as_deref() else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(muted(AI_PROBING, t));
        });
        return;
    };
    let selected = selected_provider(state);
    let busy = state.ai_panel.is_running() || state.ai_panel.consent().is_some();
    ui.horizontal(|ui| {
        let label = ui.label(muted("Provider", t));
        let text = match selected {
            Some(p) => provider_option(p, list.iter().find(|s| s.provider == p)),
            None => "No AI CLI found".into(),
        };
        let resp = ui
            .add_enabled_ui(!busy, |ui| {
                egui::ComboBox::from_id_salt("sh-ai-provider")
                    .width(ui.available_width())
                    .selected_text(text)
                    .show_ui(ui, |ui| {
                        for p in ProviderId::ALL {
                            let status = list.iter().find(|s| s.provider == p);
                            let found = status.is_some_and(ProviderStatus::is_found);
                            let item = egui::Button::selectable(
                                selected == Some(p),
                                provider_option(p, status),
                            );
                            if ui.add_enabled(found, item).clicked() {
                                out.push(UiAction::SetAiProvider(p));
                            }
                        }
                    })
                    .response
                    .labelled_by(label.id)
            })
            .inner;
        if busy {
            resp.on_disabled_hover_text("The provider can't change while a request is open.");
        }
    });
    let Some(p) = selected else {
        return;
    };
    let Some(status) = list.iter().find(|s| s.provider == p) else {
        return;
    };
    if let Availability::Experimental { reason } = &status.availability {
        let mut on = state.prefs.ai.experimental_opt_in.contains(&p);
        let resp = ui
            .add_enabled_ui(!busy, |ui| {
                ui.checkbox(&mut on, "Enable experimental provider")
            })
            .inner
            .on_hover_text(format!(
                "{reason}. Tool-free behavior is unverified for this version: SchemaHouse \
                 disables tools by flags but cannot guarantee it will not run tools or read \
                 files."
            ));
        if resp.changed() {
            out.push(UiAction::SetAiExperimental(p, on));
        }
    }
    if let Some(m) = menu_state(state)
        && let Some(active) = m.active.filter(|a| m.enabled && *a != p)
    {
        ui.label(small(
            format!(
                "Requests go to {} until {} is enabled.",
                active.id(),
                p.id()
            ),
            t.muted,
        ));
    }
}

// ------------------------------------------------------------------ body

fn body(ui: &mut Ui, state: &AppState, t: &Tokens, out: &mut Vec<UiAction>) {
    let p = &state.ai_panel;
    match &p.phase {
        Phase::Probing { waiting } => {
            if let Some(task) = waiting {
                bubble(ui, t, &task.request_text());
            }
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(muted(AI_PROBING, t));
            });
        }
        Phase::Idle => idle(ui, state, t, out),
        Phase::NeedsConsent(c) => {
            bubble(ui, t, &c.task.request_text());
            consent_card(ui, t, c, out);
        }
        Phase::Running(r) => {
            bubble(ui, t, &r.task.request_text());
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::Spinner::new().size(14.0).color(t.accent));
                ui.label(format!(
                    "{} ({} s)",
                    r.task.running_text(r.provider),
                    r.started.elapsed().as_secs()
                ));
            });
            let cancel = add_button(
                ui,
                t,
                true,
                button("Cancel AI request", "Cancel", Look::Outline),
            );
            if cancel.clicked() {
                out.push(intent(Intent::Cancel));
            }
            ui.label(small(
                "You can close this panel; the request keeps running.",
                t.muted,
            ));
        }
        Phase::Preview(s) => {
            bubble(ui, t, &AiTask::Arrange.request_text());
            preview_card(ui, t, s, p.can_try_again(), out);
        }
        Phase::Failed { task, message } => {
            bubble(ui, t, &task.request_text());
            failure_card(ui, t, *task, message, p.can_try_again(), out);
        }
        Phase::ConversionResult(v) => {
            bubble(ui, t, &AiTask::Ddl { target: v.target }.request_text());
            chips(ui, state, t, Some(v.target), true, out);
            conversion_card(ui, t, v, out);
        }
    }
}

/// The developer's request, right-aligned like a chat message.
fn bubble(ui: &mut Ui, t: &Tokens, text: &str) {
    ui.with_layout(Layout::top_down(Align::Max), |ui| {
        Frame::new()
            .fill(t.soft)
            .corner_radius(egui::CornerRadius {
                nw: 12,
                ne: 12,
                sw: 12,
                se: 4,
            })
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width() * 0.85);
                ui.label(RichText::new(text).color(t.text));
            });
    });
}

fn card(ui: &mut Ui, t: &Tokens, fill: Color32, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, t.lines))
        .corner_radius(PANEL_CARD_RADIUS)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.0;
            add(ui);
        });
}

fn idle(ui: &mut Ui, state: &AppState, t: &Tokens, out: &mut Vec<UiAction>) {
    let p = &state.ai_panel;
    if let Some(s) = &p.status {
        ui.label(muted(s, t));
    }
    let menu = menu_state(state);
    if let Some(m) = menu.as_ref().filter(|m| !m.enabled) {
        if let Some(e) = &m.explanation {
            ui.label(RichText::new(e).color(t.warning));
        }
        if add_button(
            ui,
            t,
            true,
            FrameButton::text("Open Settings", None, Look::Outline),
        )
        .clicked()
        {
            out.push(UiAction::OpenSettings);
        }
    }
    let instructions_ok = p.instructions_check().error.is_none();
    if let Some(target) = p.convert_target {
        bubble(ui, t, &AiTask::Ddl { target }.request_text());
        chips(ui, state, t, Some(target), true, out);
        ui.label(small(
            "Press Send to convert. Extra instructions below go with it.",
            t.muted,
        ));
        return;
    }
    ui.label(RichText::new("What should AI do with this schema?").font(fonts::regular(14.0)));
    let arrange_reason = command(CommandId::AiArrange).disabled_reason(state);
    let resp = task_card(
        ui,
        t,
        ARRANGE_TITLE,
        "Groups related tables into named areas. You see a preview first.",
        arrange_reason.is_none() && instructions_ok,
    );
    let resp = match &arrange_reason {
        Some(r) => resp.on_disabled_hover_text(r.as_str()),
        None => resp,
    };
    if resp.clicked() {
        out.push(intent(Intent::Start(AiTask::Arrange)));
    }
    let convert_reason = command(CommandId::AiConvert).disabled_reason(state);
    let resp = task_card(
        ui,
        t,
        CONVERT_TITLE,
        "Rewrites this schema for MySQL, SQL Server, Oracle and others. Never run or saved \
         without you.",
        convert_reason.is_none(),
    );
    let resp = match &convert_reason {
        Some(r) => resp.on_disabled_hover_text(r.as_str()),
        None => resp,
    };
    if resp.clicked() {
        out.push(intent(Intent::ChooseConvert));
    }
    if convert_reason.as_deref() == Some(panel::NO_DIALECT) {
        ui.label(small(panel::NO_DIALECT, t.muted));
    }
}

/// A clickable card with a title and a description (painted, so the
/// accessible name is just the title).
fn task_card(ui: &mut Ui, t: &Tokens, title: &str, desc: &str, enabled: bool) -> Response {
    ui.add_enabled_ui(enabled, |ui| {
        let width = ui.available_width();
        let ink = if enabled { t.text } else { t.muted };
        let title_g =
            ui.painter()
                .layout(title.to_string(), fonts::semibold(13.5), ink, width - 28.0);
        let desc_g = ui.painter().layout(
            desc.to_string(),
            fonts::regular(13.0),
            t.muted,
            width - 28.0,
        );
        let height = 12.0 + title_g.size().y + 4.0 + desc_g.size().y + 12.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
        let label = title.to_string();
        resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, &label));
        if ui.is_rect_visible(rect) {
            let hot = enabled && (resp.hovered() || resp.has_focus());
            let p = ui.painter();
            p.rect(
                rect,
                PANEL_CARD_RADIUS,
                if hot {
                    t.cards.lerp_to_gamma(t.text, 0.04)
                } else {
                    t.cards
                },
                Stroke::new(1.0, if hot { t.accent } else { t.lines }),
                StrokeKind::Inside,
            );
            let mut pos = rect.min + vec2(14.0, 12.0);
            let h = title_g.size().y;
            p.galley(pos, title_g, ink);
            pos.y += h + 4.0;
            p.galley(pos, desc_g, t.muted);
        }
        resp
    })
    .inner
}

/// The target-dialect chips (the project's own dialect left out).
fn chips(
    ui: &mut Ui,
    state: &AppState,
    t: &Tokens,
    current: Option<Dialect>,
    enabled: bool,
    out: &mut Vec<UiAction>,
) {
    let own = state
        .workspace
        .as_ref()
        .and_then(|w| w.doc.as_ref())
        .and_then(|d| d.source.dialect);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for d in panel::convert_targets(own) {
            let on = current == Some(d);
            let b = FrameButton::text(d.display_name(), None, Look::Outline)
                .pressed(on)
                .height(28.0);
            if add_button(ui, t, enabled, b).clicked() && !on {
                out.push(intent(Intent::PickTarget(d)));
            }
        }
    });
}

fn consent_card(ui: &mut Ui, t: &Tokens, c: &panel::PendingConsent, out: &mut Vec<UiAction>) {
    card(ui, t, t.panels, |ui| {
        ui.label(RichText::new("Send to AI?").font(fonts::semibold(14.0)));
        ui.label(c.request.heading());
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for f in c.request.fields {
                ui.label(format!("• {f}"));
            }
        });
        ui.label(muted(
            "Only these fields are sent. The CLI runs from an empty temporary folder with its \
             tools disabled. You're asked once per provider and project.",
            t,
        ));
        ui.label(small("Your extra instructions", t.muted));
        match c.payload.extra_instructions() {
            Some(text) => {
                Frame::new()
                    .fill(t.cards)
                    .stroke(Stroke::new(1.0, t.lines))
                    .corner_radius(WIDGET_RADIUS)
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(text.as_str());
                    });
            }
            None => {
                ui.label(muted("None", t));
            }
        }
        ui.collapsing("Show the exact text that is sent", |ui| {
            egui::ScrollArea::vertical()
                .id_salt("sh-ai-consent-preview")
                .max_height(220.0)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(&c.request.preview).font(fonts::mono(fonts::MONO_SIZE - 0.5)),
                    );
                });
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let allow = FrameButton::text("Allow and continue", None, Look::Primary).height(32.0);
            if allow.show(ui, t).clicked() {
                out.push(intent(Intent::Allow));
            }
            let deny = FrameButton::text("Don't send", None, Look::Outline).height(32.0);
            if deny.show(ui, t).clicked() {
                out.push(intent(Intent::Deny));
            }
        });
    });
}

fn preview_card(
    ui: &mut Ui,
    t: &Tokens,
    s: &ArrangeSummary,
    can_retry: bool,
    out: &mut Vec<UiAction>,
) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(6.0, 12.0), Sense::hover());
        paint_dot(ui.painter(), r.center(), t.good);
        ui.label(small(
            format!(
                "{} answered. Checked: every table it named exists.",
                s.provider.id()
            ),
            t.muted,
        ));
    });
    card(ui, t, t.cards, |ui| {
        ui.label(RichText::new(s.title()).font(fonts::semibold(14.0)));
        for a in &s.areas {
            Frame::new()
                .fill(t.panels)
                .corner_radius(8)
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(&a.name).font(fonts::semibold(13.0)));
                    ui.label(muted(a.tables.join(", "), t));
                });
        }
        ui.label(muted(
            "The dashed boxes on the canvas are the proposal. SchemaHouse places the tables \
             itself, so nothing can overlap. Applying it is one undo step.",
            t,
        ));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if button("Apply AI arrangement", "Apply", Look::Primary)
                .show(ui, t)
                .clicked()
            {
                out.push(intent(Intent::Apply));
            }
            if button("Discard AI arrangement", "Discard", Look::Outline)
                .show(ui, t)
                .clicked()
            {
                out.push(intent(Intent::Discard));
            }
            if add_button(
                ui,
                t,
                can_retry,
                button("Try again", "Try again", Look::Ghost),
            )
            .clicked()
            {
                out.push(intent(Intent::TryAgain));
            }
        });
    });
}

fn failure_card(
    ui: &mut Ui,
    t: &Tokens,
    task: AiTask,
    message: &str,
    can_retry: bool,
    out: &mut Vec<UiAction>,
) {
    card(ui, t, t.cards, |ui| {
        let what = match task {
            AiTask::Arrange => "AI arrange failed",
            AiTask::Ddl { .. } => "AI conversion failed",
        };
        ui.label(
            RichText::new(what)
                .font(fonts::semibold(14.0))
                .color(t.error),
        );
        ui.label(message);
        ui.label(muted("Nothing changed.", t));
        if add_button(
            ui,
            t,
            can_retry,
            button("Try again", "Try again", Look::Outline),
        )
        .clicked()
        {
            out.push(intent(Intent::TryAgain));
        }
    });
}

fn conversion_card(ui: &mut Ui, t: &Tokens, v: &DdlView, out: &mut Vec<UiAction>) {
    card(ui, t, t.cards, |ui| {
        ui.label(muted(
            format!(
                "Converted by {}. Review it before use: it is never run or saved automatically.",
                v.provider.display_name()
            ),
            t,
        ));
        if v.result.has_warnings() {
            Frame::new()
                .fill(t.related_soft)
                .corner_radius(8)
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(
                        RichText::new(format!(
                            "Warning: {} statement(s) are not schema DDL",
                            v.result.flagged.len()
                        ))
                        .font(fonts::semibold(13.0))
                        .color(t.related_ink),
                    );
                    for f in &v.result.flagged {
                        ui.label(
                            RichText::new(format!(
                                "#{} {}: {} — {}",
                                f.index + 1,
                                f.keyword,
                                f.excerpt,
                                f.reason
                            ))
                            .color(t.related_ink),
                        );
                    }
                });
        }
        Frame::new()
            .fill(t.panels)
            .corner_radius(8)
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::both()
                    .id_salt("sh-ai-ddl")
                    .max_height(300.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&v.result.ddl)
                                    .font(fonts::mono(fonts::MONO_SIZE - 0.5))
                                    .color(t.text),
                            )
                            .wrap_mode(egui::TextWrapMode::Extend)
                            .selectable(true),
                        );
                    });
            });
        if v.result.has_warnings() {
            let mut reviewed = v.reviewed;
            if ui
                .checkbox(&mut reviewed, "I reviewed the flagged statements")
                .changed()
            {
                out.push(intent(Intent::ToggleReviewed));
            }
        }
        let ok = v.can_copy_or_save();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let copy = add_button(ui, t, ok, button("Copy", "Copy", Look::Outline));
            let save = add_button(ui, t, ok, button("Save as…", "Save as…", Look::Primary));
            if !ok {
                copy.clone()
                    .on_disabled_hover_text(panel::REVIEW_FLAGGED_FIRST);
                save.clone()
                    .on_disabled_hover_text(panel::REVIEW_FLAGGED_FIRST);
            }
            if copy.clicked() {
                ui.ctx().copy_text(v.result.ddl.clone());
            }
            if save.clicked() {
                out.push(UiAction::SaveAiDdl);
            }
        });
    });
}

// ------------------------------------------------------------------ footer

fn footer(ui: &mut Ui, state: &AppState, t: &Tokens, text: &mut String, out: &mut Vec<UiAction>) {
    ui.spacing_mut().item_spacing.y = 6.0;
    let label = ui.label(small(INSTRUCTIONS_LABEL, t.muted));
    ui.add(
        egui::TextEdit::multiline(text)
            .desired_rows(2)
            .desired_width(f32::INFINITY)
            .font(fonts::regular(fonts::BODY_SIZE))
            .hint_text("For example: keep audit tables apart"),
    )
    .labelled_by(label.id);
    let check = panel::check_instructions(text);
    let over = check.error.is_some();
    ui.horizontal(|ui| {
        ui.label(small(
            format!("{} / {}", check.chars, ExtraInstructions::MAX_CHARS),
            if over { t.error } else { t.muted },
        ));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let p = &state.ai_panel;
            let reason = if over {
                Some("Shorten the extra instructions first.".to_string())
            } else if p.is_running() {
                Some(crate::app::command_registry::AI_RUNNING.to_string())
            } else if p.consent().is_some() {
                Some("Answer the question above first.".to_string())
            } else if matches!(p.phase, Phase::Probing { .. }) {
                Some(AI_PROBING.to_string())
            } else if matches!(p.phase, Phase::Preview(_)) {
                Some("Apply or discard the arrangement first.".to_string())
            } else if p.convert_target.is_none() {
                Some("Pick a task above.".to_string())
            } else {
                command(CommandId::AiConvert).disabled_reason(state)
            };
            let send = add_button(
                ui,
                t,
                reason.is_none(),
                FrameButton::text("Send", None, Look::Primary).height(30.0),
            );
            let send = match &reason {
                Some(r) => send.on_disabled_hover_text(r.as_str()),
                None => send.on_hover_text("Convert the SQL to the chosen dialect"),
            };
            if send.clicked() {
                out.push(intent(Intent::Send));
            }
        });
    });
    if let Some(e) = &check.error {
        ui.label(small(e.to_string(), t.error));
    }
}
