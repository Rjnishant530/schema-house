//! The eframe application: state owner, event loop, panels and dialogs.
//! See `docs/work-notes/api-app.md` for the contracts between the app and
//! the canvas, AI panel, export dialog and preference keys.

pub mod actions;
pub mod ai_consent;
pub mod ai_panel;
pub mod autosave;
pub mod canvas_surface;
pub mod canvas_toolbar;
pub mod command_registry;
pub mod dialogs;
pub mod events;
pub mod export_dialog;
pub mod flow;
pub mod focus;
pub mod fonts;
pub mod git_chip;
pub mod history;
pub mod inspector;
pub mod instance;
pub mod logging;
pub mod message_bar;
pub mod palette;
pub mod path_panel;
pub mod prefs;
pub mod review;
pub mod services;
pub mod shortcuts;
pub mod sidebar;
pub mod state;
pub mod status_bar;
pub mod theme;
pub mod toolbar;
pub mod top_bar;
pub mod viewpoints;
pub mod welcome;

use std::time::{Duration, Instant};

use eframe::egui::{self, Rect, RichText};
use sh_layout::LayoutScope;

use crate::canvas::{Canvas, CanvasAction, CanvasInput};

pub use actions::UiAction;
pub use events::{AppEvent, EventSender};
pub use prefs::{LaunchSettings, Prefs};
pub use services::Services;
pub use state::{AppState, CanvasRequest, CanvasTool, RightPanel};

/// Window and application title.
pub const APP_TITLE: &str = "SchemaHouse";

/// The smallest window the frame is laid out for (top bar, status bar,
/// floating toolbar and minimap never overlap at this size).
pub const MIN_WINDOW_SIZE: [f32; 2] = [1024.0, 640.0];

/// Where the frame put its parts last frame (tests check they don't
/// overlap at [`MIN_WINDOW_SIZE`]). `None` when not drawn.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameRects {
    pub status_bar: Option<Rect>,
    pub canvas: Option<Rect>,
    pub canvas_toolbar: Option<Rect>,
    pub minimap: Option<Rect>,
}

/// How often eframe persists preferences (and on exit).
pub const PREFS_SAVE_INTERVAL: Duration = Duration::from_secs(5);

/// The root eframe application.
pub struct SchemaHouseApp {
    pub state: AppState,
    /// The whole diagram's canvas.
    pub canvas: Canvas,
    /// The canvas of focus, path and viewpoint surfaces (KTD11): kept apart
    /// so the whole diagram's view and selection survive a round trip.
    pub subset_canvas: Canvas,
    /// The colour theme currently in egui's style slots.
    installed_theme: Option<theme::ColorTheme>,
    #[doc(hidden)]
    pub frame_rects: FrameRects,
}

impl SchemaHouseApp {
    /// Creates the app from eframe's creation context (prefs from storage).
    pub fn new(cc: &eframe::CreationContext<'_>, services: Services) -> Self {
        let prefs = cc.storage.map(Prefs::load).unwrap_or_default();
        let mut app = Self::with_state(AppState::new(services, prefs));
        // Installs the embedded fonts (KTD2) and the colour theme before the
        // first frame.
        app.install_theme(&cc.egui_ctx);
        app
    }

    pub fn with_state(state: AppState) -> Self {
        SchemaHouseApp {
            state,
            canvas: Canvas::default(),
            subset_canvas: Canvas::default(),
            installed_theme: None,
            frame_rects: FrameRects::default(),
        }
    }

    /// Puts the preferred colour theme into egui's light and dark style
    /// slots when it changed (KTD1). Light or dark stays with `set_theme`.
    /// The first call also installs the embedded fonts (KTD2), so hosts that
    /// build the app with [`Self::with_state`] (tests) get them too.
    fn install_theme(&mut self, ctx: &egui::Context) {
        let wanted = self.state.prefs.color_theme;
        if self.installed_theme.is_none() {
            fonts::install(ctx);
        }
        if self.installed_theme != Some(wanted) {
            theme::install(ctx, wanted);
            self.installed_theme = Some(wanted);
            ctx.request_repaint();
        }
    }

    /// The canvas of the shown surface.
    pub fn active_canvas(&self) -> &Canvas {
        if self.state.surface_is_whole() {
            &self.canvas
        } else {
            &self.subset_canvas
        }
    }

    fn active_canvas_mut(&mut self) -> &mut Canvas {
        if self.state.surface_is_whole() {
            &mut self.canvas
        } else {
            &mut self.subset_canvas
        }
    }

    /// View requests go to the canvas of the surface shown when they are
    /// applied.
    fn apply_canvas_requests(&mut self) {
        for r in std::mem::take(&mut self.state.canvas_requests) {
            let canvas = self.active_canvas_mut();
            match r {
                CanvasRequest::Fit => canvas.fit_view(),
                CanvasRequest::Center(q) => canvas.center_on(&q),
                CanvasRequest::Select(q) => canvas.select(&q),
                CanvasRequest::Reset => {
                    self.canvas.reset();
                    self.subset_canvas.reset();
                }
                CanvasRequest::ZoomIn => canvas.zoom_in(),
                CanvasRequest::ZoomOut => canvas.zoom_out(),
                CanvasRequest::ResetZoom => canvas.reset_zoom(),
                CanvasRequest::AddNote => self.add_note(),
                CanvasRequest::SelectMany(tables) => canvas.select_many(&tables),
                CanvasRequest::OpenSurface => self.subset_canvas.reset(),
                // History is drawn on the whole canvas (history KTD7).
                CanvasRequest::SaveHistoryView => {
                    let view = self.canvas.view_rect();
                    if let Some(h) = self
                        .state
                        .workspace
                        .as_mut()
                        .and_then(|w| w.schema_history.as_deref_mut())
                    {
                        h.set_saved_view(view);
                    }
                }
                // The review is drawn on the whole canvas too (review U8).
                CanvasRequest::SaveReviewView => {
                    let view = self.canvas.view_rect();
                    if let Some(r) = self
                        .state
                        .workspace
                        .as_mut()
                        .and_then(|w| w.review.as_deref_mut())
                    {
                        r.set_saved_view(view);
                    }
                }
                CanvasRequest::RestoreView(rect) => self.canvas.set_view_rect(rect),
            }
        }
    }

    /// "Add note" (floating toolbar): a note in the middle of the view,
    /// attached to the selected tables, as one undo step.
    fn add_note(&mut self) {
        if self.state.annotation_reason().is_some() {
            return;
        }
        let view = self.canvas.view_rect();
        let Some(doc) = self.state.workspace.as_ref().and_then(|w| w.doc.as_ref()) else {
            return;
        };
        if !view.is_finite() || view.area() <= 0.0 {
            return;
        }
        let at = view.center() - crate::canvas::areas::DEFAULT_NOTE_SIZE / 2.0;
        let cmd = crate::canvas::areas::new_note_command(doc, self.canvas.selection(), at);
        self.state.apply_command(cmd);
    }

    /// Draws the whole UI into `ui`. Separate from [`eframe::App::ui`] so
    /// tests can drive it without an eframe `Frame`.
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.state.attach_context(&ctx);
        // Before this frame's actions can probe the AI CLIs (KTD12).
        self.state.sync_ai_project_root();
        self.state.pump_events();
        self.state.prune_selection();
        // Closing the window saves pending edits first; when they can't be
        // saved the close waits for the developer's answer.
        if ctx.input(|i| i.viewport().close_requested()) && !self.state.confirm_quit() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if std::mem::take(&mut self.state.quit_requested) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Coming back to the window (after a commit or a branch switch in
        // another tool) reads the git status again; never per frame.
        if self
            .state
            .note_window_focus(ctx.input(|i| i.viewport().focused))
        {
            self.state.dispatch(UiAction::RefreshGit);
            // An open review checks whether its base or HEAD moved (KTD15).
            self.state.check_review_base();
        }
        for a in shortcuts::collect(&ctx, &self.state) {
            self.state.dispatch(a);
        }
        // Before any widget: the palette's arrow keys and Enter.
        palette::take_keys(&ctx, &mut self.state);
        // Escape in a review clears the search, then exits (U13).
        if self.state.in_review()
            && !self.state.modal_open()
            && !self.state.palette.open
            && self
                .state
                .review_session()
                .is_none_or(|r| r.picker().is_none())
            && ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.state.review_escape();
        }
        let theme = self.state.prefs.theme.to_egui();
        if ctx.options(|o| o.theme_preference) != theme {
            ctx.set_theme(theme);
        }
        self.install_theme(&ctx);
        self.apply_canvas_requests();
        self.sync_canvas_selection();

        let mut actions = Vec::new();
        self.frame_rects = FrameRects::default();
        if self.state.workspace.is_none() {
            actions.extend(welcome::show(ui, &self.state));
        } else {
            // Panels in layout order: top bar and message bar, the status
            // bar (full width), the icon rail, the sidebar, the right panel,
            // the canvas.
            actions.extend(toolbar::show(ui, &self.state));
            let has_diagram = self
                .state
                .workspace
                .as_ref()
                .is_some_and(state::Workspace::has_diagram);
            let zoom = has_diagram.then(|| self.active_canvas().zoom());
            let (status, status_rect) = status_bar::show(ui, &self.state, zoom);
            actions.extend(status);
            self.frame_rects.status_bar = status_rect;
            let matches = self.state.search_matches_shared();

            let t = toolbar::tokens(ui, &self.state);
            egui::Panel::left("sh-rail")
                .exact_size(sidebar::RAIL_WIDTH)
                .resizable(false)
                .frame(panel_frame(t, t.cards))
                .show(ui, |ui| actions.extend(sidebar::rail(ui, &self.state)));

            let mut open = self.state.prefs.sidebar_open;
            egui::Panel::left("sh-sidebar")
                .default_size(248.0)
                .resizable(true)
                .frame(panel_frame(t, t.panels).inner_margin(egui::Margin::symmetric(8, 0)))
                .show_collapsible(ui, &mut open, |ui| {
                    let selection = if self.state.surface_is_whole() {
                        self.canvas.selection()
                    } else {
                        self.subset_canvas.selection()
                    };
                    actions.extend(sidebar::show(
                        ui,
                        &mut self.state,
                        matches.as_ref(),
                        selection,
                    ));
                });
            if open != self.state.prefs.sidebar_open {
                self.state.prefs.sidebar_open = open;
                self.state.prefs_dirty = true;
            }

            // The review's change panel, next to its canvas (U13).
            if self
                .state
                .review_session()
                .is_some_and(|r| r.comparison().is_some())
            {
                egui::Panel::left("sh-review-panel")
                    .default_size(review::panel::WIDTH)
                    .resizable(true)
                    .frame(panel_frame(t, t.cards).inner_margin(egui::Margin::symmetric(8, 0)))
                    .show(ui, |ui| {
                        actions.extend(review::panel::show(
                            ui,
                            &mut self.state,
                            self.canvas.selection(),
                        ));
                    });
            }

            // The right panel: Ask AI while it is open (selection changes
            // never swap it back, R18), else the Paths section of a shown
            // path (focus-views R5) above the inspector for one selected
            // table.
            if self.state.right_panel == RightPanel::Ai {
                // Narrower than its default when the window is small, so the
                // canvas keeps room for the floating toolbar.
                let max = (ui.available_width() - ai_panel::view::MIN_CANVAS_WIDTH)
                    .clamp(ai_panel::view::MIN_WIDTH, ai_panel::view::MAX_WIDTH);
                egui::Panel::right("sh-ai-panel")
                    .default_size(ai_panel::view::WIDTH.min(max))
                    .size_range(ai_panel::view::MIN_WIDTH..=max)
                    .resizable(true)
                    .frame(panel_frame(t, t.cards))
                    .show(ui, |ui| {
                        actions.extend(ai_panel::view::show(ui, &mut self.state))
                    });
            } else if self.state.sidebar.selected.is_some() || self.state.path_settings().is_some()
            {
                let sel = self.state.sidebar.selected.clone();
                let paths = self.state.path_settings().is_some();
                let mut close = false;
                let mut draft = self.state.sidebar.inspector_draft.take();
                // Like Ask AI, it leaves the canvas room. Its rows fit the
                // panel, so a width the developer drags it to sticks.
                let max = (ui.available_width() - ai_panel::view::MIN_CANVAS_WIDTH)
                    .clamp(inspector::MIN_WIDTH, inspector::MAX_WIDTH);
                egui::Panel::right("sh-detail")
                    .default_size(inspector::WIDTH.min(max))
                    .size_range(inspector::MIN_WIDTH..=max)
                    .resizable(true)
                    .frame(panel_frame(t, t.cards).inner_margin(egui::Margin::symmetric(16, 0)))
                    .show(ui, |ui| {
                        if paths {
                            actions.extend(path_panel::show(ui, &self.state, t));
                        }
                        if let Some(sel) = &sel {
                            let (a, c) = inspector::show(ui, &self.state, &mut draft, sel);
                            actions.extend(a);
                            close = c;
                        }
                    });
                self.state.sidebar.inspector_draft = draft;
                if close {
                    self.state.sidebar.selected = None;
                }
            }

            egui::CentralPanel::no_frame().show(ui, |ui| {
                if has_diagram && !self.state.surface_is_whole() {
                    actions.extend(canvas_surface::header(ui, &self.state));
                    actions.extend(focus::controls(ui, &self.state));
                }
                let canvas_rect = ui.available_rect_before_wrap();
                let highlight = self.state.canvas_highlight();
                if self.state.surface_is_whole() {
                    self.canvas_ui(ui, highlight.as_deref(), &mut actions);
                    actions.extend(review::failure_overlay(ui, &self.state, canvas_rect));
                } else {
                    self.subset_canvas_ui(ui, highlight.as_deref(), &mut actions);
                }
                if has_diagram {
                    let minimap = self
                        .state
                        .prefs
                        .minimap
                        .then(|| crate::canvas::minimap::minimap_rect(canvas_rect))
                        .filter(|m| canvas_rect.contains_rect(*m));
                    let (tool_actions, rect) = canvas_toolbar::show(
                        ui.ctx(),
                        canvas_rect,
                        minimap,
                        &self.state,
                        self.active_canvas().zoom(),
                    );
                    actions.extend(tool_actions);
                    self.frame_rects.canvas = Some(canvas_rect);
                    self.frame_rects.canvas_toolbar = Some(rect);
                    self.frame_rects.minimap = minimap;
                }
            });
        }

        actions.extend(dialogs::show(&ctx, &mut self.state));
        let (selection, selection_version) = if self.state.surface_is_whole() {
            (self.canvas.selection(), self.canvas.selection_version())
        } else {
            (
                self.subset_canvas.selection(),
                self.subset_canvas.selection_version(),
            )
        };
        export_dialog::ExportDialog::ui(&ctx, &mut self.state, selection, selection_version);
        actions.extend(review::picker::show(&ctx, &self.state));
        actions.extend(palette::show(&ctx, &mut self.state));
        actions.extend(self.toasts(&ctx));

        for a in actions {
            self.state.dispatch(a);
        }
        if let Some(text) = self.state.clipboard.take() {
            ctx.copy_text(text);
        }
        if self.state.quit_requested {
            ctx.request_repaint();
        }
        // This frame's actions may have changed the colour theme or queued
        // canvas requests: apply them now rather than a frame late.
        self.install_theme(&ctx);
        self.apply_canvas_requests();
        if let Some(wait) = self.state.tick(Instant::now()) {
            ctx.request_repaint_after(wait);
        }
    }

    /// The canvas. `highlight`: the tables left undimmed
    /// ([`AppState::canvas_highlight`]).
    fn canvas_ui(
        &mut self,
        ui: &mut egui::Ui,
        highlight: Option<&std::collections::BTreeSet<sh_model::QualifiedName>>,
        actions: &mut Vec<UiAction>,
    ) {
        let state = &mut self.state;
        let Some(ws) = state.workspace.as_ref() else {
            return;
        };
        // A history step while history is open (KTD5).
        let Some((schema, doc)) = ws.shown() else {
            ui.centered_and_justified(|ui| {
                if ws.build.is_busy() {
                    ui.spinner();
                } else {
                    ui.label(RichText::new("No diagram yet").color(ui.visuals().weak_text_color()));
                }
            });
            return;
        };
        let history = ws.in_history();
        // Findings and arrangement previews describe the live layout, not a
        // history step or a review scene.
        let overlay = history || ws.in_review();
        let preview = state
            .arrange
            .as_ref()
            .filter(|_| !overlay)
            .map(|p| &p.positions);
        let markers = if state.prefs.finding_markers && !overlay {
            ws.finding_markers()
        } else {
            None
        };
        self.canvas.set_snap_to_grid(state.prefs.snap_to_grid);
        self.canvas.set_preview_areas(
            state
                .arrange
                .as_ref()
                .filter(|_| !overlay)
                .map(|p| p.areas.iter().map(|a| a.area.clone()).collect())
                .unwrap_or_default(),
        );
        let out = self.canvas.ui(
            ui,
            CanvasInput {
                schema,
                doc,
                generation: ws.shown_generation(),
                metrics: &state.metrics,
                palette: crate::canvas::Palette::for_theme(
                    state.prefs.color_theme,
                    ui.visuals().dark_mode,
                ),
                highlight,
                preview,
                // A history step is parsed, never executed (R3).
                not_executed: ws.not_executed || history,
                // The pan tool locks the layout (R10).
                read_only: ws.read_only() || state.canvas_tool == CanvasTool::Pan,
                scroll_zooms: state.prefs.scroll == prefs::ScrollBehavior::Zoom,
                minimap: state.prefs.minimap,
                markers: markers.as_deref(),
                mode: crate::canvas::CanvasMode::Whole,
                marked: None,
                outside: None,
                avoidable: None,
                changes: ws
                    .schema_history
                    .as_deref()
                    .map(|h| h.view().marks.changes()),
                review: ws.shown_review(),
            },
        );
        actions.extend(out.commands.into_iter().map(UiAction::Doc));
        canvas_actions(state, out.actions, actions);
    }

    /// The canvas of a focus, path or viewpoint (KTD11): draws the
    /// surface's projection and routes its edits by surface (KTD9, KTD10).
    fn subset_canvas_ui(
        &mut self,
        ui: &mut egui::Ui,
        highlight: Option<&std::collections::BTreeSet<sh_model::QualifiedName>>,
        actions: &mut Vec<UiAction>,
    ) {
        let state = &mut self.state;
        let Some(view) = state.workspace.as_ref().and_then(|w| w.surface_view()) else {
            return;
        };
        let Some(ws) = state.workspace.as_ref() else {
            return;
        };
        let viewpoint = ws.surface.viewpoint();
        // Switching canvas discards a preview: one shown here was made here.
        let preview = state.arrange.as_ref().map(|p| &p.positions);
        let markers = if state.prefs.finding_markers {
            ws.finding_markers()
        } else {
            None
        };
        let placeholder = if state.focus_pending() {
            Some(focus::ARRANGING)
        } else if viewpoint.is_some() && view.projection.schema.tables.is_empty() {
            Some(canvas_surface::EMPTY_VIEWPOINT)
        } else {
            None
        };
        let rect = ui.available_rect_before_wrap();
        self.subset_canvas
            .set_snap_to_grid(state.prefs.snap_to_grid);
        let out = self.subset_canvas.ui(
            ui,
            CanvasInput {
                schema: &view.projection.schema,
                doc: &view.projection.doc,
                generation: view.generation,
                metrics: &state.metrics,
                palette: crate::canvas::Palette::for_theme(
                    state.prefs.color_theme,
                    ui.visuals().dark_mode,
                ),
                highlight,
                preview,
                not_executed: ws.not_executed,
                read_only: state.surface_read_only() || state.canvas_tool == CanvasTool::Pan,
                scroll_zooms: state.prefs.scroll == prefs::ScrollBehavior::Zoom,
                minimap: state.prefs.minimap,
                markers: markers.as_deref(),
                mode: ws.surface.mode(),
                marked: Some(&view.marked),
                outside: Some(&view.outside),
                avoidable: Some(&view.avoidable),
                changes: None,
                review: None,
            },
        );
        if let Some(text) = placeholder {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(14.0),
                ui.visuals().weak_text_color(),
            );
        }
        actions.extend(out.commands.into_iter().map(UiAction::CanvasDoc));
        canvas_actions(state, out.actions, actions);
    }

    /// Copies the shown canvas's selection into the state (commands read
    /// it there); only when it changed.
    fn sync_canvas_selection(&mut self) {
        let selection = self.active_canvas().selection();
        if self.state.canvas_selection != *selection {
            self.state.canvas_selection = selection.clone();
        }
    }

    /// The toasts, each with its button if it has one; a clicked button's
    /// toast goes away, so it runs once.
    fn toasts(&mut self, ctx: &egui::Context) -> Vec<UiAction> {
        let mut out: Vec<(usize, UiAction)> = Vec::new();
        if self.state.toasts.is_empty() {
            return Vec::new();
        }
        // Bottom-left, above the status bar (KTD12).
        let above = if self.state.workspace.is_some() {
            status_bar::STATUS_BAR_HEIGHT + 12.0
        } else {
            16.0
        };
        egui::Area::new(egui::Id::unique("sh-toasts"))
            .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(16.0, -above))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for (i, t) in self.state.toasts.iter().enumerate() {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(&t.text);
                            if let Some((label, action)) = &t.action
                                && ui.button(*label).clicked()
                            {
                                out.push((i, action.clone()));
                            }
                        });
                    });
                }
            });
        for (i, _) in out.iter().rev() {
            self.state.toasts.remove(*i);
        }
        out.into_iter().map(|(_, a)| a).collect()
    }
}

/// Handles the canvas's non-edit requests. The subset-only ones (follow,
/// remove, avoid) never come from the whole diagram, which has none of
/// their menu items or pills.
fn canvas_actions(state: &mut AppState, from: Vec<CanvasAction>, actions: &mut Vec<UiAction>) {
    for a in from {
        match a {
            CanvasAction::SelectTable(q) | CanvasAction::OpenDetail(q) => {
                state.sidebar.selected = Some(q);
                state.sidebar.migration = None;
            }
            CanvasAction::ClearSelection => {}
            CanvasAction::ArrangeArea(id) => actions.push(UiAction::Arrange(LayoutScope::Area(id))),
            CanvasAction::ArrangeSchema(s) => {
                actions.push(UiAction::Arrange(LayoutScope::Schema(s)));
            }
            CanvasAction::RequestAiArrange => actions.push(UiAction::AiArrange),
            CanvasAction::FocusOn(q) => actions.push(UiAction::FocusOn(q)),
            CanvasAction::FindPathFrom(q) => actions.push(UiAction::FindPathFrom(q)),
            CanvasAction::AvoidInPath(q) => actions.push(UiAction::AvoidInPath(q)),
            CanvasAction::FollowRelations(q) => actions.push(UiAction::FollowRelations(q)),
            CanvasAction::RemoveFromCanvas(tables) => {
                actions.push(UiAction::RemoveFromCanvas(tables));
            }
        }
    }
}

/// The frame of a side panel: `fill` with a hairline border.
fn panel_frame(t: &theme::Tokens, fill: egui::Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, t.lines))
}

impl eframe::App for SchemaHouseApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.state.prefs.save(storage);
        self.state.prefs_dirty = false;
        if let Some(dir) = &self.state.services.data_dir
            && let Err(e) = LaunchSettings::from_prefs(&self.state.prefs).write(dir)
        {
            tracing::warn!(error = %e, "could not write launch settings");
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // The close already went through `confirm_quit`; this catches exits
        // that skipped it. Discarded edits stay discarded.
        if let Err(e) = self.state.flush_blocking() {
            tracing::warn!(error = %e, "layout edits were not saved on exit");
        }
    }

    fn auto_save_interval(&self) -> Duration {
        PREFS_SAVE_INTERVAL
    }
}
