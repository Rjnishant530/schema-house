//! Neighbourhood focus (focus-views U7, R1-R4, AE1): opening a focus from
//! the canvas menu, the inspector or the palette, the R4 prompt before a
//! focus grows past [`FOCUS_LIMIT`] tables, and the focus controls under
//! the canvas header (hops, direction, excluded tables).
//!
//! Every request goes through [`AppState::request_focus`], which counts the
//! focus first (the graph walk is cheap, KTD1) and either opens or updates
//! it ([`AppState::open_focus`], [`AppState::update_focus`]) or shows the
//! prompt ([`super::dialogs::Dialog::FocusLimit`]). The layered layout of a
//! new focus runs off the UI thread (KTD8, `canvas_surface`).

use eframe::egui;
use sh_model::{Dialect, Direction, QualifiedName};

use super::actions::UiAction;
use super::canvas_surface::{FocusSettings, SessionKind, Surface, session_members};
use super::command_registry::CommandId;
use super::dialogs::{CANCEL, Dialog, modal, weak};
use super::state::{AppState, plural, short_name};
use super::toolbar::{FrameButton, Look};

/// A focus with more tables than this asks first (R4).
pub const FOCUS_LIMIT: usize = 150;
/// How many of the largest contributors the R4 prompt names.
pub const TOP_CONTRIBUTORS: usize = 5;
/// Hops range from 1 to this (R2).
pub const MAX_HOPS: usize = 3;
/// Shown in the focus controls when the focus table is a view.
pub const VIEW_NO_KEYS: &str = "Views have no foreign keys.";
/// The canvas placeholder while a new focus is laid out.
pub const ARRANGING: &str = "Arranging the focus…";
/// The R4 prompt's title.
pub const PROMPT_TITLE: &str = "This focus is large";
/// The R4 prompt's way through without changes (Assumptions).
pub const OPEN_ANYWAY: &str = "Open anyway";
/// The R4 prompt's action that excludes every listed table.
pub const EXCLUDE_LISTED: &str = "Exclude all listed";
/// "Focus on selected table" without a selected table.
pub const SELECT_A_TABLE: &str = "Select a table first.";
/// The palette's hint while picking the table to focus on.
pub const PICK_HINT: &str = "Pick a table to focus on";
/// The direction choices of the controls and the prompt (R2).
pub const DIRECTIONS: [(Direction, &str); 3] = [
    (Direction::Both, "Both directions"),
    (Direction::Outgoing, "Outgoing only"),
    (Direction::Incoming, "Incoming only"),
];

/// "1 hop", "2 hops".
pub fn hops_label(hops: usize) -> String {
    plural(hops, "hop", "hops")
}

/// The R4 prompt's count line.
pub fn too_many(count: usize) -> String {
    format!("This focus would hold {count} tables, more than {FOCUS_LIMIT}.")
}

/// The R4 prompt's button for one contributor: "Exclude users (300 tables)".
pub fn exclude_label(table: &str, introduced: usize) -> String {
    format!(
        "Exclude {table} ({})",
        plural(introduced, "table", "tables")
    )
}

/// The accessible label of an exclusion chip: clicking it brings the table
/// back (R3).
pub fn chip_label(table: &str) -> String {
    format!("Show {table} again")
}

/// The R4 prompt (Assumptions): the count, the largest contributors, and
/// the settings it would open with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusPrompt {
    pub settings: FocusSettings,
    /// Change the shown focus rather than open a new one.
    pub update: bool,
    /// Tables the focus would hold.
    pub count: usize,
    /// At most [`TOP_CONTRIBUTORS`] tables with the number of tables first
    /// reached through each, most first.
    pub top: Vec<(QualifiedName, usize)>,
    /// For short table names.
    pub dialect: Option<Dialect>,
}

/// What the developer chose in the R4 prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusAnswer {
    /// Exclude these tables, then count again.
    Exclude(Vec<QualifiedName>),
    /// Use this many hops, then count again.
    Hops(usize),
    /// Use this direction, then count again.
    Direction(Direction),
    /// Open (or change) the focus as it is.
    OpenAnyway,
    Cancel,
}

impl AppState {
    /// Opens a focus (`update` false) or changes the shown one (`update`
    /// true) with `settings`, after the R4 check: a focus that would hold
    /// more than [`FOCUS_LIMIT`] tables shows the prompt instead.
    pub fn request_focus(&mut self, settings: FocusSettings, update: bool) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let (Some(graph), dialect) = (ws.fk_graph(), ws.dialect()) else {
            return;
        };
        let count =
            session_members(&graph, &SessionKind::Focus(settings.clone())).map_or(0, |m| m.len());
        if count > FOCUS_LIMIT {
            let top = graph
                .neighborhood(&settings.query())
                .top_contributors(TOP_CONTRIBUTORS);
            self.dialog = Some(Dialog::FocusLimit(Box::new(FocusPrompt {
                settings,
                update,
                count,
                top,
                dialect,
            })));
            return;
        }
        self.apply_focus(settings, update);
    }

    fn apply_focus(&mut self, settings: FocusSettings, update: bool) {
        if update {
            self.update_focus(settings);
        } else {
            self.open_focus(settings);
        }
    }

    /// The developer's answer to the R4 prompt: a changed setting counts
    /// again (and may prompt again), "Open anyway" opens as it is.
    pub fn answer_focus_prompt(&mut self, answer: FocusAnswer) {
        let Some(Dialog::FocusLimit(prompt)) = self.dialog.take() else {
            return;
        };
        let FocusPrompt {
            mut settings,
            update,
            ..
        } = *prompt;
        match answer {
            FocusAnswer::Exclude(tables) => {
                for t in tables.into_iter().filter(|t| *t != settings.table) {
                    settings.pinned.remove(&t);
                    settings.excluded.insert(t);
                }
                self.request_focus(settings, update);
            }
            FocusAnswer::Hops(hops) => {
                settings.hops = hops.clamp(1, MAX_HOPS);
                self.request_focus(settings, update);
            }
            FocusAnswer::Direction(direction) => {
                settings.direction = direction;
                self.request_focus(settings, update);
            }
            FocusAnswer::OpenAnyway => self.apply_focus(settings, update),
            FocusAnswer::Cancel => {}
        }
    }

    /// The settings of the shown focus, if a focus is shown.
    pub fn focus_settings(&self) -> Option<&FocusSettings> {
        match &self.workspace.as_ref()?.surface {
            Surface::Session(s) => match &s.kind {
                SessionKind::Focus(f) => Some(f),
                SessionKind::Path(_) => None,
            },
            _ => None,
        }
    }

    /// Whether the shown focus is still being laid out (the canvas shows
    /// [`ARRANGING`]).
    pub fn focus_pending(&self) -> bool {
        self.workspace
            .as_ref()
            .and_then(|w| w.surface.session())
            .is_some_and(|s| s.layout_pending)
    }

    /// The note under the focus controls: why a focus on a view shows the
    /// view alone.
    pub fn focus_note(&self) -> Option<&'static str> {
        let table = &self.focus_settings()?.table;
        let ws = self.workspace.as_ref()?;
        ws.schema
            .as_ref()?
            .table(table)?
            .is_view()
            .then_some(VIEW_NO_KEYS)
    }
}

/// The focus controls under the canvas header (R2, R3, R13): hops,
/// direction, one chip per excluded table, and "Save as viewpoint…". Every
/// change recomputes the focus.
pub fn controls(ui: &mut egui::Ui, state: &AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let Some(f) = state.focus_settings() else {
        return out;
    };
    let t = super::toolbar::tokens(ui, state);
    let dialect = state.workspace.as_ref().and_then(|w| w.dialect());
    egui::Frame::new()
        .fill(t.panels)
        .stroke(egui::Stroke::new(1.0, t.lines))
        .inner_margin(egui::Margin::symmetric(12, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                for hops in 1..=MAX_HOPS {
                    let label = hops_label(hops);
                    let pressed = f.hops == hops;
                    if FrameButton::text(&label, None, Look::Ghost)
                        .pressed(pressed)
                        .height(24.0)
                        .show(ui, t)
                        .clicked()
                        && !pressed
                    {
                        out.push(UiAction::SetFocus(FocusSettings { hops, ..f.clone() }));
                    }
                }
                ui.add_space(12.0);
                for (direction, label) in DIRECTIONS {
                    let pressed = f.direction == direction;
                    if FrameButton::text(label, None, Look::Ghost)
                        .pressed(pressed)
                        .height(24.0)
                        .show(ui, t)
                        .clicked()
                        && !pressed
                    {
                        out.push(UiAction::SetFocus(FocusSettings {
                            direction,
                            ..f.clone()
                        }));
                    }
                }
                if !f.excluded.is_empty() {
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new("Excluded:").color(t.muted));
                }
                for q in &f.excluded {
                    let name = short_name(q, dialect);
                    if super::toolbar::chip(ui, t, &name, &chip_label(&name)).clicked() {
                        let mut next = f.clone();
                        next.excluded.remove(q);
                        out.push(UiAction::SetFocus(next));
                    }
                }
                if let Some(note) = state.focus_note() {
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new(note).color(t.muted));
                }
                ui.add_space(12.0);
                out.extend(super::toolbar::registry_button(
                    ui,
                    state,
                    t,
                    CommandId::SaveAsViewpoint,
                    |l| FrameButton::text(l, None, Look::Outline).height(24.0),
                ));
            });
        });
    out
}

/// The R4 prompt: the count, the largest contributors with an Exclude
/// button each, fewer hops, another direction, "Open anyway" and Cancel.
pub(crate) fn prompt(ctx: &egui::Context, p: &FocusPrompt) -> (Option<UiAction>, bool) {
    let dialect = p.dialect;
    modal(ctx, "focus-limit", PROMPT_TITLE, 460.0, |ui| {
        let mut out = None;
        let mut answer = |a: FocusAnswer| out = Some(UiAction::FocusPrompt(a));
        ui.label(too_many(p.count));
        if p.top.is_empty() {
            ui.label(weak(
                ui,
                "No single table adds most of them; try fewer hops or one direction.",
            ));
        } else {
            ui.label(weak(ui, "These tables bring in the most neighbours:"));
            for (q, n) in &p.top {
                if ui
                    .button(exclude_label(&short_name(q, dialect), *n))
                    .clicked()
                {
                    answer(FocusAnswer::Exclude(vec![q.clone()]));
                }
            }
            if p.top.len() > 1 && ui.button(EXCLUDE_LISTED).clicked() {
                answer(FocusAnswer::Exclude(
                    p.top.iter().map(|(q, _)| q.clone()).collect(),
                ));
            }
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for hops in (1..p.settings.hops).rev() {
                if ui.button(hops_label(hops)).clicked() {
                    answer(FocusAnswer::Hops(hops));
                }
            }
            for (direction, label) in DIRECTIONS {
                if direction != p.settings.direction && ui.button(label).clicked() {
                    answer(FocusAnswer::Direction(direction));
                }
            }
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button(OPEN_ANYWAY).clicked() {
                answer(FocusAnswer::OpenAnyway);
            }
            if ui.button(CANCEL).clicked() {
                answer(FocusAnswer::Cancel);
            }
        });
        out
    })
}
