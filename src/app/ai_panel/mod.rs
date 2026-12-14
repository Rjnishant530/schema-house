//! Ask AI (R18-R22, R25, AE7, KTD5, KTD12): the right-hand panel and the
//! app side of the AI features.
//!
//! - [`state`] is the panel's pure state machine (intents and AI events in,
//!   effects out). This module is the glue: [`AppState::ai_intent`] runs an
//!   intent through the reducer with the app as its [`AiEnv`] and performs
//!   the effects (probe the CLIs, record a consent, start or cancel the
//!   blocking AI call, show the arrangement preview, dispatch actions).
//! - [`view`] draws the panel in `Panel::right("sh-ai-panel")`.
//! - **AI arrange**: the Arrange card, the palette's and menus' "AI
//!   arrange…" and `CanvasAction::RequestAiArrange` (`UiAction::AiArrange`)
//!   open the panel and start the task. Without a covering consent the
//!   inline consent card lists the fields sent (declining sends nothing);
//!   with one, the call runs on a blocking thread with progress in the panel
//!   and the status bar. A valid `sh_ai::Arrangement` becomes
//!   `sh_layout::AiGroupings`, is laid out by `sh_layout::apply_groupings`
//!   with the canonical layout metric (`sh_pipeline::layout_metrics`, KTD1)
//!   (off the UI thread) and previewed (`state.arrange`, dashed areas on the
//!   canvas); Apply is one `DocCommand::ApplyArrangement`.
//! - **AI DDL conversion**: the Convert card, the export dialog and the
//!   palette's "Convert DDL to … with AI…" (`UiAction::AiExportDdl`) open
//!   the panel with the target chips; Send runs it. The DDL is shown with
//!   Copy and "Save as…", never saved or run automatically; flagged
//!   statements must be reviewed first.
//! - **Providers**: every adapter is currently Experimental, so a provider
//!   is usable only after the explicit opt-in (panel or Settings,
//!   `prefs.ai.experimental_opt_in`).

pub mod state;
pub mod view;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use eframe::egui::{self, RichText, Ui};
use sh_ai::{
    AiFeature, AiMenuState, Arrangement, ArrangementPayload, Availability, DdlExportPayload,
    ExtraInstructions, ProviderId, ProviderStatus, ai_menu_state,
};
use sh_geometry::GeometryStyle;
use sh_layout::{AiGroup, AiGroupings, GroupingResult};
use sh_model::{Area, Dialect};

use super::actions::UiAction;
use super::ai_consent;
use super::command_registry::{AI_PROBING, AI_RUNNING, NO_DIAGRAM, OPEN_PROJECT_FIRST};
use super::events::AppEvent;
use super::prefs::{Prefs, display_path};
use super::services::AiJob;
use super::state::{AppState, ArrangePreview, RightPanel, short_name};
use crate::canvas::ArrangedArea;

pub use state::{
    AiEnv, AiPanel, AiPayload, AiTask, AreaSummary, ArrangeSummary, DdlView, Effect, Intent,
    PanelEvent, PendingConsent, Phase, RunRequest, RunningAi,
};

/// Results of AI jobs, sent to the UI thread as `AppEvent::Ai`.
#[derive(Debug)]
pub enum AiEvent {
    Arranged {
        id: u64,
        generation: u64,
        provider: ProviderId,
        result: Result<GroupingResult, String>,
    },
    Ddl {
        id: u64,
        provider: ProviderId,
        target: Dialect,
        result: Result<sh_ai::DdlExportResult, String>,
    },
}

/// The AI menu state for the current providers and prefs (`None` while
/// the CLIs have not been probed yet).
pub fn menu_state(state: &AppState) -> Option<AiMenuState> {
    state.ai_providers.as_ref().map(|s| {
        ai_menu_state(
            s,
            state.prefs.ai.default_provider,
            &state.prefs.ai.experimental_opt_in,
        )
    })
}

fn availability_label(s: &ProviderStatus) -> &'static str {
    match s.availability {
        Availability::Verified => "verified",
        Availability::Experimental { .. } => "experimental",
        Availability::Unavailable { .. } => "unavailable",
    }
}

/// The AI entries of the Arrange menu: the active provider with its status,
/// a provider switch, and "AI arrange…" (disabled with the explanation when
/// no provider is usable).
pub fn menu_entries(ui: &mut Ui, state: &AppState, out: &mut Vec<UiAction>) {
    let Some(menu) = menu_state(state) else {
        if !state.ai_panel.probing {
            out.push(UiAction::ProbeAi);
        }
        ui.add_enabled(false, egui::Button::new("AI arrange…"))
            .on_disabled_hover_text(AI_PROBING);
        return;
    };
    let statuses = state.ai_providers.as_deref().unwrap_or_default();
    match menu.active {
        Some(p) => {
            let st = statuses.iter().find(|s| s.provider == p);
            ui.label(
                RichText::new(format!(
                    "AI: {} ({})",
                    p.display_name(),
                    st.map_or("unknown", availability_label)
                ))
                .weak(),
            );
        }
        None => {
            ui.label(RichText::new("AI: no usable provider").weak());
        }
    }
    let usable: Vec<ProviderId> = statuses
        .iter()
        .filter(|s| s.is_usable(state.prefs.ai.experimental_opt_in.contains(&s.provider)))
        .map(|s| s.provider)
        .collect();
    let busy = state.ai_panel.is_running();
    if usable.len() > 1 {
        ui.add_enabled_ui(!busy, |ui| {
            ui.menu_button("AI provider", |ui| {
                for p in usable {
                    if ui.radio(menu.active == Some(p), p.display_name()).clicked() {
                        out.push(UiAction::SetAiProvider(p));
                        ui.close();
                    }
                }
            });
        });
    }
    let resp = ui.add_enabled(menu.enabled && !busy, egui::Button::new("AI arrange…"));
    let resp = match (&menu.explanation, menu.enabled, busy) {
        (_, true, true) => resp.on_disabled_hover_text(AI_RUNNING),
        (Some(e), false, _) => resp.on_disabled_hover_text(e.as_str()),
        (Some(e), true, _) => resp.on_hover_text(e.as_str()),
        _ => resp,
    };
    if resp.clicked() {
        out.push(UiAction::AiArrange);
        ui.close();
    }
    if !menu.enabled
        && let Some(e) = &menu.explanation
    {
        ui.label(RichText::new(e).weak().small());
    }
}

// ------------------------------------------------------------------ env

impl AiEnv for AppState {
    fn menu(&self) -> Option<AiMenuState> {
        menu_state(self)
    }

    fn project_key(&self) -> Option<String> {
        self.project_key_string()
    }

    fn project_dialect(&self) -> Option<Dialect> {
        self.workspace.as_ref()?.doc.as_ref()?.source.dialect
    }

    fn has_consent(&self, provider: ProviderId, project_key: &str, feature: AiFeature) -> bool {
        ai_consent::is_granted(&self.prefs, provider, project_key, feature)
    }

    fn payload(&self, task: AiTask, extra: Option<ExtraInstructions>) -> Result<AiPayload, String> {
        let ws = self.workspace.as_ref().ok_or(OPEN_PROJECT_FIRST)?;
        let Some((schema, doc)) = ws.diagram() else {
            return Err(NO_DIAGRAM.into());
        };
        Ok(match task {
            AiTask::Arrange => {
                let p = ArrangementPayload::from_schema(schema, |q| !doc.is_hidden(q));
                if p.tables.is_empty() {
                    return Err("There are no visible tables to arrange.".into());
                }
                AiPayload::Arrange(p.with_extra_instructions(extra))
            }
            AiTask::Ddl { target } => {
                let source = doc.source.dialect.ok_or(state::NO_DIALECT)?;
                AiPayload::Ddl(
                    DdlExportPayload::new(
                        Some(source),
                        target,
                        sh_export::export_sql(schema, source),
                    )
                    .with_extra_instructions(extra),
                )
            }
        })
    }
}

// ------------------------------------------------------------------ flow

impl AppState {
    /// The open project's repo bound (`ProjectKey::repo`, the folder itself
    /// without a repo): AI CLIs and PATH entries inside it are never used
    /// (KTD12). Pasted SQL has none.
    pub fn ai_project_root(&self) -> Option<PathBuf> {
        self.ai_project_root_ref().map(Path::to_path_buf)
    }

    fn ai_project_root_ref(&self) -> Option<&Path> {
        self.workspace
            .as_ref()?
            .project()
            .map(|p| Path::new(p.project.key().repo.as_str()))
    }

    /// Hands the open project's repo bound to the AI service. When it
    /// changed, the cached provider list (resolved for the previous project)
    /// is dropped and re-probed if Settings shows it. Runs every frame and
    /// before every AI request.
    pub fn sync_ai_project_root(&mut self) {
        if self.ai_project_root_ref() == self.ai_panel.project_root.as_deref() {
            return;
        }
        let root = self.ai_project_root();
        self.services.ai.set_project_root(root.as_deref());
        self.ai_panel.project_root = root;
        if self.ai_providers.take().is_some() && self.settings_open {
            self.probe_ai();
        }
    }

    /// Runs a panel intent through the reducer and performs its effects.
    pub fn ai_intent(&mut self, intent: Intent) {
        self.sync_ai_project_root();
        let mut panel = std::mem::take(&mut self.ai_panel);
        let fx = panel.reduce(intent, self);
        self.ai_panel = panel;
        self.perform_ai_with(fx, &mut None);
    }

    fn ai_panel_event(&mut self, event: PanelEvent, mut preview: Option<ArrangePreview>) {
        let was_running = self.ai_panel.is_running();
        let mut panel = std::mem::take(&mut self.ai_panel);
        let fx = panel.on_event(event, self);
        self.ai_panel = panel;
        // A run that ends while the panel is closed leaves a note (an
        // arrangement preview shows on the canvas by itself).
        if was_running && self.right_panel != RightPanel::Ai {
            match &self.ai_panel.phase {
                Phase::Failed { message, .. } => {
                    self.toast(format!("AI request failed: {message}"));
                }
                Phase::ConversionResult(_) => {
                    self.toast("The converted SQL is ready in Ask AI.");
                }
                _ => {}
            }
        }
        self.perform_ai_with(fx, &mut preview);
    }

    fn perform_ai_with(&mut self, fx: Vec<Effect>, preview: &mut Option<ArrangePreview>) {
        for e in fx {
            match e {
                Effect::Probe => self.probe_ai(),
                Effect::Start(req) => self.spawn_ai(*req),
                Effect::Cancel(token) => token.cancel(),
                Effect::GrantConsent {
                    provider,
                    project_key,
                    feature,
                } => {
                    ai_consent::grant(&mut self.prefs, provider, &project_key, feature);
                    self.prefs_dirty = true;
                }
                Effect::ShowPreview => {
                    if let Some(p) = preview.take() {
                        self.arrange = Some(p);
                    }
                }
                Effect::Dispatch(a) => self.dispatch(a),
            }
        }
    }

    /// AI actions (see `UiAction`).
    pub(crate) fn dispatch_ai(&mut self, action: UiAction) {
        match action {
            UiAction::ProbeAi => self.probe_ai(),
            UiAction::AiArrange => {
                self.show_ai_panel();
                self.ai_intent(Intent::Start(AiTask::Arrange));
            }
            UiAction::AiExportDdl(target) => {
                // The panel opens with the target chosen; Send runs it.
                self.show_ai_panel();
                self.ai_intent(Intent::PickTarget(target));
            }
            UiAction::AiPanel(intent) => self.ai_intent(intent),
            UiAction::CancelAi => self.ai_intent(Intent::Cancel),
            UiAction::SaveAiDdl => self.save_ai_ddl(),
            UiAction::SetAiProvider(p) => {
                if !self.ai_panel.is_running() {
                    self.prefs.ai.default_provider = Some(p);
                    self.prefs_dirty = true;
                }
            }
            UiAction::SetAiExperimental(p, on) => {
                self.prefs.ai.set_experimental_opt_in(p, on);
                self.prefs_dirty = true;
            }
            _ => {}
        }
    }

    /// Shows the AI panel on the right (finding the CLIs when unknown).
    pub(crate) fn show_ai_panel(&mut self) {
        if self.right_panel != RightPanel::Ai {
            self.right_panel = RightPanel::Ai;
            self.ai_intent(Intent::Open);
        }
    }

    pub(crate) fn probe_ai(&mut self) {
        if self.ai_panel.probing {
            return;
        }
        self.ai_panel.probing = true;
        self.refresh_ai_providers();
    }

    /// Called after `AppEvent::AiProviders` updated `ai_providers`.
    pub(crate) fn on_ai_providers_updated(&mut self) {
        self.ai_panel.probing = false;
        self.ai_panel_event(PanelEvent::ProvidersUpdated, None);
    }

    /// Starts the blocking AI call for `req` (the payload is the one the
    /// consent card showed).
    fn spawn_ai(&mut self, req: RunRequest) {
        let RunRequest {
            id,
            task,
            provider,
            project_key,
            payload,
            cancel,
        } = req;
        let binary = self
            .ai_providers
            .as_ref()
            .and_then(|l| l.iter().find(|s| s.provider == provider))
            .and_then(|s| s.binary.clone());
        let fail = |message: String| match task {
            AiTask::Arrange => PanelEvent::Arranged {
                id,
                result: Err(message),
            },
            AiTask::Ddl { .. } => PanelEvent::Converted {
                id,
                result: Err(message),
            },
        };
        let Some(binary) = binary else {
            let msg = format!("{} was not found.", provider.display_name());
            self.ai_panel_event(fail(msg), None);
            return;
        };
        let Some((schema, doc, generation)) = self
            .workspace
            .as_ref()
            .and_then(|ws| Some((ws.schema.clone()?, ws.doc.clone()?, ws.generation)))
        else {
            self.ai_panel_event(fail(NO_DIAGRAM.into()), None);
            return;
        };
        let ai = self.services.ai.clone();
        let consents = self.prefs.ai.consents.clone();
        let root = self.ai_project_root();
        let tx = self.sender();
        self.services.runtime.spawn_blocking(move || {
            let job = AiJob {
                provider,
                binary: &binary,
                consents: &consents,
                project_key: &project_key,
                project_root: root.as_deref(),
                cancel: &cancel,
            };
            let event = match payload {
                AiPayload::Arrange(p) => {
                    let result = ai
                        .arrange(&job, &p)
                        .map_err(|e| one_line(&e.to_string()))
                        .and_then(|arr| {
                            sh_layout::apply_groupings(
                                &schema,
                                &doc,
                                &to_groupings(arr),
                                sh_pipeline::layout_metrics(),
                                &GeometryStyle::default(),
                            )
                            .map_err(|e| one_line(&format!("the AI arrangement was rejected: {e}")))
                        });
                    AiEvent::Arranged {
                        id,
                        generation,
                        provider,
                        result,
                    }
                }
                AiPayload::Ddl(p) => AiEvent::Ddl {
                    id,
                    provider,
                    target: p.target_dialect,
                    result: ai
                        .export_ddl(&job, &p)
                        .map_err(|e| one_line(&e.to_string())),
                },
            };
            tx.send(AppEvent::Ai(event));
        });
    }

    /// Handles a finished AI job (results of anything but the run on screen
    /// are dropped by the reducer).
    pub(crate) fn on_ai_event(&mut self, event: AiEvent) {
        match event {
            AiEvent::Arranged {
                id,
                generation,
                provider,
                result,
            } => {
                if self.ai_panel.running().is_none_or(|r| r.id != id) {
                    return;
                }
                let mut preview = None;
                // Made for the whole diagram: like `ArrangeReady`, never
                // shown (or applied) on another canvas.
                let whole_shown =
                    self.surface_is_whole() && !self.in_history() && !self.in_review();
                let summary = match result {
                    Ok(_) if !whole_shown => Err(state::CANVAS_CHANGED.to_string()),
                    Ok(r) if r.positions.is_empty() => Err("Nothing to arrange.".to_string()),
                    Ok(r) => match self.workspace.as_ref().and_then(|w| w.doc.as_ref()) {
                        None => Err(NO_DIAGRAM.to_string()),
                        Some(doc) => {
                            let areas = arranged_areas(&r, doc);
                            let dialect = doc.source.dialect;
                            let summary = ArrangeSummary {
                                provider,
                                areas: areas
                                    .iter()
                                    .map(|a| AreaSummary {
                                        name: a.area.label.clone(),
                                        tables: a
                                            .members
                                            .iter()
                                            .map(|q| short_name(q, dialect))
                                            .collect(),
                                    })
                                    .collect(),
                            };
                            preview = Some(ArrangePreview {
                                generation,
                                label: summary.title(),
                                positions: r.positions,
                                areas,
                            });
                            Ok(summary)
                        }
                    },
                    Err(e) => Err(e),
                };
                self.ai_panel_event(
                    PanelEvent::Arranged {
                        id,
                        result: summary,
                    },
                    preview,
                );
            }
            AiEvent::Ddl {
                id,
                provider,
                target,
                result,
            } => {
                let result = result.map(|r| DdlView::new(provider, target, r));
                self.ai_panel_event(PanelEvent::Converted { id, result }, None);
            }
        }
    }

    /// "Save as…" for AI DDL: asks for a file; never runs without the
    /// developer's click, and never before flagged statements were
    /// reviewed.
    fn save_ai_ddl(&mut self) {
        let Some(view) = self.ai_panel.ddl() else {
            return;
        };
        if !view.can_copy_or_save() {
            self.toast(state::REVIEW_FLAGGED_FIRST);
            return;
        }
        let name = format!(
            "{}.{}.sql",
            self.workspace
                .as_ref()
                .map(|w| w.title())
                .unwrap_or_else(|| "schema".into()),
            view.target.id()
        );
        let text = view.result.ddl.clone();
        let Some(path) = self
            .services
            .dialogs
            .save_file("Save converted DDL", &name, "sql")
        else {
            return;
        };
        let tx = self.sender();
        self.services.runtime.spawn_blocking(move || {
            let msg = match std::fs::write(&path, text.as_bytes()) {
                Ok(()) => format!("Saved {}", path.display()),
                Err(e) => format!("Could not save {}: {e}", path.display()),
            };
            tx.send(AppEvent::Notice(msg));
        });
    }
}

/// `sh_ai::Arrangement` → `sh_layout::AiGroupings` (field for field).
pub fn to_groupings(arr: Arrangement) -> AiGroupings {
    AiGroupings {
        groups: arr
            .groups
            .into_iter()
            .map(|g| AiGroup {
                name: g.name,
                tables: g.tables,
                order: g.order,
            })
            .collect(),
    }
}

/// Areas for a grouping result, with ids unique among the doc's areas
/// (`ai-<label slug>`, `-2`, `-3`… on collisions).
pub fn arranged_areas(r: &GroupingResult, doc: &sh_model::DiagramDoc) -> Vec<ArrangedArea> {
    let mut used: BTreeSet<String> = doc.areas.keys().cloned().collect();
    r.areas
        .iter()
        .map(|a| {
            let base = format!("ai-{}", slug(&a.label));
            let mut id = base.clone();
            let mut n = 2;
            while used.contains(&id) {
                id = format!("{base}-{n}");
                n += 1;
            }
            used.insert(id.clone());
            ArrangedArea {
                id,
                area: Area {
                    x: a.x,
                    y: a.y,
                    w: a.w,
                    h: a.h,
                    label: a.label.clone(),
                    color: None,
                },
                members: a.tables.clone(),
            }
        })
        .collect()
}

fn slug(label: &str) -> String {
    let mut s = String::new();
    for c in label.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
        if s.len() >= 40 {
            break;
        }
    }
    let s = s.trim_end_matches('-');
    if s.is_empty() {
        "group".into()
    } else {
        s.into()
    }
}

/// Error text for the panel: the first line, at most 200 characters.
fn one_line(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    sh_model::truncate_chars(line.trim(), 200)
}

// ------------------------------------------------------------------ settings

/// The AI section of Settings: default provider, each CLI's resolved path
/// and verification status, the experimental opt-in (with its warning) and
/// the consent list with Revoke. Returns whether prefs changed.
pub fn settings_section(
    ui: &mut Ui,
    prefs: &mut Prefs,
    providers: Option<&[ProviderStatus]>,
    out: &mut Vec<UiAction>,
) -> bool {
    let mut changed = false;
    ui.heading("AI");
    ui.label(
        RichText::new(
            "AI features run through a locally installed CLI. Data is sent only after you \
             consent per provider and project.",
        )
        .weak(),
    );
    match providers {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(AI_PROBING);
            });
        }
        Some(list) => {
            if list.iter().all(|p| !p.is_found()) {
                ui.label(sh_ai::providers::NONE_FOUND_EXPLANATION);
            }
            egui::Grid::new("ai-providers")
                .num_columns(2)
                .striped(true)
                .show(ui, |ui| {
                    for p in list {
                        ui.label(RichText::new(p.provider.display_name()).strong());
                        ui.vertical(|ui| {
                            changed |= settings_provider_row(ui, prefs, p);
                        });
                        ui.end_row();
                    }
                });
        }
    }
    ui.horizontal(|ui| {
        let label = ui.label("Default provider");
        let current = prefs
            .ai
            .default_provider
            .map(ProviderId::display_name)
            .unwrap_or("Automatic (first usable)");
        egui::ComboBox::from_id_salt("ai-default")
            .selected_text(current)
            .show_ui(ui, |ui| {
                changed |= ui
                    .selectable_value(&mut prefs.ai.default_provider, None, "Automatic")
                    .changed();
                for p in ProviderId::ALL {
                    changed |= ui
                        .selectable_value(&mut prefs.ai.default_provider, Some(p), p.display_name())
                        .changed();
                }
            })
            .response
            .labelled_by(label.id);
    });
    if ui.button("Check again").clicked() {
        out.push(UiAction::OpenSettings);
    }

    ui.add_space(6.0);
    ui.label(RichText::new("Consents").strong());
    if prefs.ai.consents.is_empty() {
        ui.label(RichText::new("None yet.").weak());
    }
    let mut revoke = None;
    for (i, c) in prefs.ai.consents.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.label(format!(
                "{} · {} · {}",
                c.provider.display_name(),
                c.feature.label(),
                display_path(std::path::Path::new(&c.project_key)).display()
            ))
            .on_hover_text(format!("Sends: {}", c.fields.join(", ")));
            if ui.small_button("Revoke").clicked() {
                revoke = Some(i);
            }
        });
    }
    if let Some(i) = revoke {
        prefs.ai.consents.remove(i);
        changed = true;
    }
    changed
}

/// One provider of the Settings AI section: status, path, version, login
/// hint and the experimental opt-in. Returns whether prefs changed.
fn settings_provider_row(ui: &mut Ui, prefs: &mut Prefs, p: &ProviderStatus) -> bool {
    let mut changed = false;
    let (text, color) = match &p.availability {
        Availability::Verified => ("Verified".to_string(), ui.visuals().text_color()),
        Availability::Experimental { reason } => (
            format!("Experimental: {reason}"),
            ui.visuals().warn_fg_color,
        ),
        Availability::Unavailable { reason } => (
            format!("Unavailable: {reason}"),
            ui.visuals().weak_text_color(),
        ),
    };
    ui.label(RichText::new(text).color(color));
    match &p.binary {
        Some(b) => {
            ui.label(
                RichText::new(display_path(b).display().to_string())
                    .monospace()
                    .small(),
            );
        }
        None => {
            ui.label(RichText::new("not found").weak());
        }
    }
    if let Some(v) = p.probe.as_ref().and_then(|r| r.version_text.as_ref()) {
        ui.label(RichText::new(format!("version: {v}")).weak().small());
    }
    if p.auth() == sh_ai::AuthStatus::LoggedOut {
        ui.label(RichText::new(sh_ai::login_hint(p.provider)).color(ui.visuals().warn_fg_color));
    }
    if matches!(p.availability, Availability::Experimental { .. }) {
        let mut on = prefs.ai.experimental_opt_in.contains(&p.provider);
        if ui
            .checkbox(&mut on, "Enable experimental provider")
            .on_hover_text(
                "This CLI version has not passed SchemaHouse's tool-free verification: it is \
                 not verified that it cannot run tools or read files while answering.",
            )
            .changed()
        {
            prefs.ai.set_experimental_opt_in(p.provider, on);
            changed = true;
        }
        ui.label(
            RichText::new(
                "Warning: tool-free behavior is unverified for this version. SchemaHouse runs it \
                 from an empty temporary folder with tools disabled by flags, but cannot \
                 guarantee it will not run tools or read files.",
            )
            .small()
            .color(ui.visuals().warn_fg_color),
        );
    }
    changed
}
