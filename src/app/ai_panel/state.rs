//! The Ask AI panel as a pure state machine (KTD5, R18-R22, R25).
//!
//! [`AiPanel::reduce`] takes the developer's [`Intent`]s and
//! [`AiPanel::on_event`] the results of AI jobs ([`PanelEvent`]). Both
//! change the panel state and return [`Effect`]s for the app to perform
//! (probe the CLIs, start or cancel a run, record a consent, show the
//! arrangement preview, dispatch a [`UiAction`]). Nothing here touches egui,
//! threads or preferences, so every transition is tested without a UI
//! (`tests/ai_panel_reducer.rs`). What the reducer needs to know about the
//! app (providers, consents, the project, the payload) comes from an
//! [`AiEnv`].
//!
//! Guarantees kept from the window-based flow:
//! - nothing is sent before a consent for the provider, project and feature
//!   exists; the consent preview is the prompt of the payload value that is
//!   later sent (it travels from [`PendingConsent`] to [`RunRequest`]);
//! - one run at a time, identified by a run id that never repeats, so a
//!   late result of a cancelled or previous run is dropped;
//! - closing the panel never cancels a run (R22); [`AiPanel::reset`]
//!   (workspace closed or switched, R25) cancels the run and forgets the
//!   pending consent, results, status and the last request.

use std::path::PathBuf;
use std::time::Instant;

use sh_ai::{
    AiFeature, AiMenuState, ArrangementPayload, CancelToken, ConsentRequest, DdlExportPayload,
    DdlExportResult, ExtraInstructions, InstructionsError, ProviderId,
};
use sh_model::Dialect;

use crate::app::actions::UiAction;

/// "The project has no dialect yet." (Convert is disabled with it).
pub const NO_DIALECT: &str = "The project has no dialect yet.";
/// Starting a task while one runs.
pub const ALREADY_RUNNING: &str = "An AI request is already running.";
/// "Don't send" on the consent card.
pub const NOTHING_SENT: &str = "Nothing was sent.";
/// Cancel during a run.
pub const CANCELLED: &str = "Cancelled. Nothing changed.";
/// An AI arrangement (made for the whole diagram) that landed while a
/// viewpoint, focus, path, history step or review was shown.
pub const CANVAS_CHANGED: &str = "The canvas changed while arranging; arrange again.";
/// Allow after the provider changed under the consent card.
pub const PROVIDER_CHANGED: &str = "The AI provider changed. Choose the task again.";
/// No usable provider and no explanation from `sh_ai`.
pub const NO_PROVIDER: &str = "No usable AI provider.";
/// Copy or save of converted DDL before its flagged statements were reviewed.
pub const REVIEW_FLAGGED_FIRST: &str = "Review the flagged statements first.";
/// No project open (the registry's reason).
pub use crate::app::command_registry::OPEN_PROJECT_FIRST;

/// Conversion targets in the order of the chips (the project's own dialect
/// is left out, see [`convert_targets`]).
pub const CONVERT_TARGETS: [Dialect; 8] = [
    Dialect::PostgreSql,
    Dialect::MySql,
    Dialect::MariaDb,
    Dialect::Sqlite,
    Dialect::SqlServer,
    Dialect::Oracle,
    Dialect::CockroachDb,
    Dialect::ClickHouse,
];

/// The target-dialect chips for a project in `own`.
pub fn convert_targets(own: Option<Dialect>) -> Vec<Dialect> {
    CONVERT_TARGETS
        .into_iter()
        .filter(|d| Some(*d) != own)
        .collect()
}

/// What an AI request is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiTask {
    Arrange,
    Ddl { target: Dialect },
}

impl AiTask {
    pub fn feature(self) -> AiFeature {
        match self {
            AiTask::Arrange => AiFeature::Arrange,
            AiTask::Ddl { .. } => AiFeature::DdlExport,
        }
    }

    /// The request as the developer's chat bubble shows it.
    pub fn request_text(self) -> String {
        match self {
            AiTask::Arrange => "Arrange into areas".into(),
            AiTask::Ddl { target } => {
                format!("Convert the SQL to {}", target.display_name())
            }
        }
    }

    /// "Asking Claude Code to arrange the diagram…" (panel and status bar).
    pub fn running_text(self, provider: ProviderId) -> String {
        let what = match self {
            AiTask::Arrange => "arrange the diagram".to_string(),
            AiTask::Ddl { target } => format!("convert the DDL to {}", target.display_name()),
        };
        format!("Asking {} to {what}…", provider.display_name())
    }
}

/// Exactly what a call sends. The value built for the consent preview is
/// the value sent (its fence nonce, and so its text, never changes).
#[derive(Debug, Clone, PartialEq)]
pub enum AiPayload {
    Arrange(ArrangementPayload),
    Ddl(DdlExportPayload),
}

impl AiPayload {
    pub fn prompt(&self) -> String {
        match self {
            AiPayload::Arrange(p) => p.prompt(),
            AiPayload::Ddl(p) => p.prompt(),
        }
    }

    pub fn extra_instructions(&self) -> Option<&ExtraInstructions> {
        match self {
            AiPayload::Arrange(p) => p.extra_instructions(),
            AiPayload::Ddl(p) => p.extra_instructions(),
        }
    }
}

/// The consent card on screen.
#[derive(Debug, Clone)]
pub struct PendingConsent {
    pub task: AiTask,
    pub request: ConsentRequest,
    pub payload: AiPayload,
    /// The project the consent is asked for: Allow records nothing and
    /// sends nothing when another project is open by then (R25).
    pub project_key: String,
}

/// The AI call in flight (one at a time).
#[derive(Debug, Clone)]
pub struct RunningAi {
    pub id: u64,
    pub task: AiTask,
    pub provider: ProviderId,
    pub cancel: CancelToken,
    pub started: Instant,
}

/// One proposed area of an AI arrangement (panel list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AreaSummary {
    pub name: String,
    /// Table names as the sidebar shows them.
    pub tables: Vec<String>,
}

/// What the panel shows about an arrangement preview. The preview itself
/// (positions and areas) is `AppState::arrange`, drawn dashed on the
/// canvas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrangeSummary {
    pub provider: ProviderId,
    pub areas: Vec<AreaSummary>,
}

impl ArrangeSummary {
    /// "AI arrangement by Claude Code (3 areas)".
    pub fn title(&self) -> String {
        arrangement_title(self.provider, self.areas.len())
    }
}

/// "AI arrangement by Claude Code (1 area)".
pub fn arrangement_title(provider: ProviderId, areas: usize) -> String {
    format!(
        "AI arrangement by {} ({})",
        provider.display_name(),
        crate::app::state::plural(areas, "area", "areas")
    )
}

/// AI-converted DDL on screen (Copy and "Save as…" only, R21).
#[derive(Debug, Clone)]
pub struct DdlView {
    pub provider: ProviderId,
    pub target: Dialect,
    pub result: DdlExportResult,
    /// "I reviewed the flagged statements" (required before Copy and Save
    /// when there are any; a new result starts unchecked).
    pub reviewed: bool,
}

impl DdlView {
    pub fn new(provider: ProviderId, target: Dialect, result: DdlExportResult) -> Self {
        DdlView {
            provider,
            target,
            result,
            reviewed: false,
        }
    }

    pub fn can_copy_or_save(&self) -> bool {
        !self.result.has_warnings() || self.reviewed
    }
}

/// Where the panel is (the state diagram of KTD5).
#[derive(Debug, Clone, Default)]
pub enum Phase {
    /// Task cards (or the target chips when [`AiPanel::convert_target`] is
    /// set).
    #[default]
    Idle,
    /// Looking for the installed CLIs; `waiting` resumes once they are
    /// known.
    Probing {
        waiting: Option<AiTask>,
    },
    NeedsConsent(PendingConsent),
    Running(RunningAi),
    /// An arrangement is previewed on the canvas.
    Preview(ArrangeSummary),
    Failed {
        task: AiTask,
        message: String,
    },
    ConversionResult(DdlView),
}

/// What the developer did in the panel (or elsewhere, for the same task).
#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    /// The panel was shown: find the CLIs when they aren't known yet.
    Open,
    /// The panel was closed. A run keeps going (R22).
    Close,
    /// "New": back to the task cards (not while a run is in progress).
    New,
    /// Start a task now (Arrange card, palette, canvas menu).
    Start(AiTask),
    /// The Convert card: show the target chips.
    ChooseConvert,
    /// A target chip (or the export dialog's dialect).
    PickTarget(Dialect),
    /// "Send": convert to the chosen target.
    Send,
    /// "Allow and continue".
    Allow,
    /// "Don't send".
    Deny,
    Cancel,
    Apply,
    Discard,
    /// Run the last request again: same task, same instructions, and no new
    /// consent while the recorded one still covers it.
    TryAgain,
    /// "I reviewed the flagged statements".
    ToggleReviewed,
    EditInstructions(String),
    /// The arrangement preview went away outside the panel (message bar
    /// Apply/Discard, a new deterministic arrangement).
    PreviewClosed,
}

/// Results of AI work, for the panel.
#[derive(Debug, Clone)]
pub enum PanelEvent {
    /// The provider list is known (again).
    ProvidersUpdated,
    Arranged {
        id: u64,
        result: Result<ArrangeSummary, String>,
    },
    Converted {
        id: u64,
        result: Result<DdlView, String>,
    },
}

/// A run to start, with the exact payload to send.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub id: u64,
    pub task: AiTask,
    pub provider: ProviderId,
    pub project_key: String,
    pub payload: AiPayload,
    pub cancel: CancelToken,
}

/// What the app does after a transition.
#[derive(Debug, Clone)]
pub enum Effect {
    /// Look for the installed CLIs.
    Probe,
    Start(Box<RunRequest>),
    /// Kill the run's CLI.
    Cancel(CancelToken),
    /// Record the consent shown on the card.
    GrantConsent {
        provider: ProviderId,
        project_key: String,
        feature: AiFeature,
    },
    /// Put the finished arrangement on the canvas as the preview.
    ShowPreview,
    Dispatch(UiAction),
}

/// What the reducer reads from the app.
pub trait AiEnv {
    /// The AI menu state; `None` while the CLIs have not been probed.
    fn menu(&self) -> Option<AiMenuState>;
    /// The consent key of the open project.
    fn project_key(&self) -> Option<String>;
    /// The dialect of the open diagram.
    fn project_dialect(&self) -> Option<Dialect>;
    fn has_consent(&self, provider: ProviderId, project_key: &str, feature: AiFeature) -> bool;
    /// Builds what `task` sends, with the validated extra instructions.
    fn payload(&self, task: AiTask, extra: Option<ExtraInstructions>) -> Result<AiPayload, String>;
}

/// The instructions box under its counter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionsCheck {
    /// Characters that would be sent (after cleaning).
    pub chars: usize,
    /// Why the text can't be sent (shown under the box; Send and the task
    /// cards are disabled).
    pub error: Option<InstructionsError>,
}

/// Counts the cleaned text the way `sh_ai` sends it (R19).
pub fn check_instructions(raw: &str) -> InstructionsCheck {
    match ExtraInstructions::new(raw) {
        Ok(Some(e)) => InstructionsCheck {
            chars: e.as_str().chars().count(),
            error: None,
        },
        Ok(None) => InstructionsCheck {
            chars: 0,
            error: None,
        },
        Err(e) => InstructionsCheck {
            chars: match e {
                InstructionsError::TooLong { actual, .. } => actual,
                _ => raw.chars().count(),
            },
            error: Some(e),
        },
    }
}

#[derive(Debug, Clone)]
struct LastRequest {
    task: AiTask,
    payload: AiPayload,
}

/// The Ask AI panel state.
#[derive(Debug, Default)]
pub struct AiPanel {
    pub phase: Phase,
    /// The extra-instructions box (never persisted, R19).
    pub instructions: String,
    /// The chosen conversion target (`Some` shows the chips).
    pub convert_target: Option<Dialect>,
    /// One line about why nothing ran (shown in the panel).
    pub status: Option<String>,
    /// A provider probe is running (owned by the app, any origin).
    pub probing: bool,
    /// The repo bound last handed to the AI service (owned by the app).
    pub project_root: Option<PathBuf>,
    last: Option<LastRequest>,
    /// Run ids never repeat, not even after [`AiPanel::reset`].
    next_run: u64,
}

impl AiPanel {
    pub fn running(&self) -> Option<&RunningAi> {
        match &self.phase {
            Phase::Running(r) => Some(r),
            _ => None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running().is_some()
    }

    pub fn consent(&self) -> Option<&PendingConsent> {
        match &self.phase {
            Phase::NeedsConsent(p) => Some(p),
            _ => None,
        }
    }

    pub fn ddl(&self) -> Option<&DdlView> {
        match &self.phase {
            Phase::ConversionResult(v) => Some(v),
            _ => None,
        }
    }

    pub fn preview(&self) -> Option<&ArrangeSummary> {
        match &self.phase {
            Phase::Preview(s) => Some(s),
            _ => None,
        }
    }

    /// "Try again" has a request to repeat.
    pub fn can_try_again(&self) -> bool {
        self.last.is_some()
            && matches!(
                self.phase,
                Phase::Preview(_) | Phase::Failed { .. } | Phase::ConversionResult(_)
            )
    }

    /// The instructions box check (counter and over-limit message).
    pub fn instructions_check(&self) -> InstructionsCheck {
        check_instructions(&self.instructions)
    }

    /// Whether a new request may start now (task cards, Send).
    pub fn can_start(&self) -> bool {
        matches!(
            self.phase,
            Phase::Idle | Phase::Failed { .. } | Phase::ConversionResult(_) | Phase::Preview(_)
        ) && self.instructions_check().error.is_none()
    }

    /// The workspace closed or switched (R25): a run is cancelled; the
    /// pending consent, results, status, chosen target, instructions and
    /// last request are forgotten. Run ids keep counting.
    pub fn reset(&mut self) -> Vec<Effect> {
        let fx = match &self.phase {
            Phase::Running(r) => vec![Effect::Cancel(r.cancel.clone())],
            _ => Vec::new(),
        };
        *self = AiPanel {
            probing: self.probing,
            project_root: self.project_root.take(),
            next_run: self.next_run,
            ..AiPanel::default()
        };
        fx
    }

    /// Applies an intent.
    pub fn reduce(&mut self, intent: Intent, env: &dyn AiEnv) -> Vec<Effect> {
        match intent {
            Intent::Open => {
                if env.menu().is_some() {
                    return Vec::new();
                }
                if matches!(self.phase, Phase::Idle) {
                    self.phase = Phase::Probing { waiting: None };
                }
                vec![Effect::Probe]
            }
            Intent::Close => Vec::new(),
            Intent::New => {
                if matches!(self.phase, Phase::Running(_)) {
                    return Vec::new();
                }
                let fx = self.leave_preview();
                self.phase = Phase::Idle;
                self.convert_target = None;
                self.status = None;
                fx
            }
            Intent::Start(task) => self.start(task, env),
            Intent::ChooseConvert => {
                if !self.can_pick() {
                    return Vec::new();
                }
                let Some(own) = env.project_dialect() else {
                    self.status = Some(NO_DIALECT.into());
                    return Vec::new();
                };
                let fx = self.leave_preview();
                if let Phase::Failed { .. } | Phase::ConversionResult(_) = self.phase {
                    self.phase = Phase::Idle;
                }
                if self.convert_target.is_none_or(|t| t == own) {
                    self.convert_target = convert_targets(Some(own)).first().copied();
                }
                self.status = None;
                fx
            }
            Intent::PickTarget(target) => {
                if !self.can_pick() {
                    return Vec::new();
                }
                let Some(own) = env.project_dialect() else {
                    self.status = Some(NO_DIALECT.into());
                    return Vec::new();
                };
                if target == own {
                    return Vec::new();
                }
                self.convert_target = Some(target);
                self.status = None;
                match &self.phase {
                    Phase::ConversionResult(v) if v.target != target => self.phase = Phase::Idle,
                    Phase::Failed { .. } => self.phase = Phase::Idle,
                    _ => {}
                }
                Vec::new()
            }
            Intent::Send => match self.convert_target {
                Some(target) if !matches!(self.phase, Phase::Preview(_)) => {
                    self.start(AiTask::Ddl { target }, env)
                }
                _ => Vec::new(),
            },
            Intent::Allow => self.allow(env),
            Intent::Deny => {
                if matches!(self.phase, Phase::NeedsConsent(_)) {
                    self.phase = Phase::Idle;
                    self.status = Some(NOTHING_SENT.into());
                }
                Vec::new()
            }
            Intent::Cancel => match std::mem::take(&mut self.phase) {
                Phase::Running(r) => {
                    self.status = Some(CANCELLED.into());
                    vec![Effect::Cancel(r.cancel)]
                }
                Phase::Probing { .. } => Vec::new(),
                other => {
                    self.phase = other;
                    Vec::new()
                }
            },
            Intent::Apply => self.close_preview(UiAction::ApplyArrangement),
            Intent::Discard => self.close_preview(UiAction::DiscardArrangement),
            Intent::PreviewClosed => {
                if matches!(self.phase, Phase::Preview(_)) {
                    self.phase = Phase::Idle;
                    self.status = None;
                }
                Vec::new()
            }
            Intent::TryAgain => self.try_again(env),
            Intent::ToggleReviewed => {
                if let Phase::ConversionResult(v) = &mut self.phase {
                    v.reviewed = !v.reviewed;
                }
                Vec::new()
            }
            Intent::EditInstructions(text) => {
                self.instructions = text;
                Vec::new()
            }
        }
    }

    /// Applies the result of AI work. A result for anything but the run on
    /// screen is dropped.
    pub fn on_event(&mut self, event: PanelEvent, env: &dyn AiEnv) -> Vec<Effect> {
        match event {
            PanelEvent::ProvidersUpdated => match std::mem::take(&mut self.phase) {
                Phase::Probing {
                    waiting: Some(task),
                } => self.start(task, env),
                Phase::Probing { waiting: None } => Vec::new(),
                other => {
                    self.phase = other;
                    Vec::new()
                }
            },
            PanelEvent::Arranged { id, result } => {
                let Some(task) = self.finish(id) else {
                    return Vec::new();
                };
                match result {
                    Ok(summary) => {
                        self.phase = Phase::Preview(summary);
                        vec![Effect::ShowPreview]
                    }
                    Err(message) => {
                        self.phase = Phase::Failed { task, message };
                        Vec::new()
                    }
                }
            }
            PanelEvent::Converted { id, result } => {
                let Some(task) = self.finish(id) else {
                    return Vec::new();
                };
                match result {
                    Ok(mut view) => {
                        view.reviewed = false;
                        self.convert_target = Some(view.target);
                        self.phase = Phase::ConversionResult(view);
                    }
                    Err(message) => self.phase = Phase::Failed { task, message },
                }
                Vec::new()
            }
        }
    }

    /// The running task when `id` is the run on screen.
    fn finish(&self, id: u64) -> Option<AiTask> {
        self.running().filter(|r| r.id == id).map(|r| r.task)
    }

    /// Chips and the Convert card do nothing during consent or a run (while
    /// the CLIs are being found they only choose the target).
    fn can_pick(&self) -> bool {
        !matches!(self.phase, Phase::Running(_) | Phase::NeedsConsent(_))
    }

    /// Leaving a preview by starting something else discards it.
    fn leave_preview(&self) -> Vec<Effect> {
        if matches!(self.phase, Phase::Preview(_)) {
            vec![Effect::Dispatch(UiAction::DiscardArrangement)]
        } else {
            Vec::new()
        }
    }

    fn close_preview(&mut self, action: UiAction) -> Vec<Effect> {
        if !matches!(self.phase, Phase::Preview(_)) {
            return Vec::new();
        }
        self.phase = Phase::Idle;
        self.status = None;
        vec![Effect::Dispatch(action)]
    }

    /// Probe → availability → instructions → payload → consent → run.
    fn start(&mut self, task: AiTask, env: &dyn AiEnv) -> Vec<Effect> {
        match self.phase {
            Phase::Running(_) => {
                self.status = Some(ALREADY_RUNNING.into());
                return Vec::new();
            }
            Phase::Probing { .. } if env.menu().is_none() => {
                self.phase = Phase::Probing {
                    waiting: Some(task),
                };
                return Vec::new();
            }
            _ => {}
        }
        let mut fx = self.leave_preview();
        self.phase = Phase::Idle;
        self.status = None;
        if let AiTask::Ddl { target } = task {
            self.convert_target = Some(target);
        }
        let extra = match ExtraInstructions::new(&self.instructions) {
            Ok(e) => e,
            Err(e) => {
                self.status = Some(e.to_string());
                return fx;
            }
        };
        let Some((provider, key)) = self.resolve(task, env, &mut fx) else {
            return fx;
        };
        let payload = match env.payload(task, extra) {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(e);
                return fx;
            }
        };
        fx.extend(self.ask_or_run(task, provider, key, payload, env));
        fx
    }

    /// The usable provider and the project key, or why not (status set,
    /// or probing with `task` waiting).
    fn resolve(
        &mut self,
        task: AiTask,
        env: &dyn AiEnv,
        fx: &mut Vec<Effect>,
    ) -> Option<(ProviderId, String)> {
        let Some(menu) = env.menu() else {
            self.phase = Phase::Probing {
                waiting: Some(task),
            };
            fx.push(Effect::Probe);
            return None;
        };
        let Some(provider) = menu.active.filter(|_| menu.enabled) else {
            self.status = Some(menu.explanation.unwrap_or_else(|| NO_PROVIDER.into()));
            return None;
        };
        let Some(key) = env.project_key() else {
            self.status = Some(OPEN_PROJECT_FIRST.into());
            return None;
        };
        Some((provider, key))
    }

    fn ask_or_run(
        &mut self,
        task: AiTask,
        provider: ProviderId,
        project_key: String,
        payload: AiPayload,
        env: &dyn AiEnv,
    ) -> Vec<Effect> {
        if env.has_consent(provider, &project_key, task.feature()) {
            return self.run(task, provider, project_key, payload);
        }
        self.phase = Phase::NeedsConsent(PendingConsent {
            task,
            request: ConsentRequest::new(provider, task.feature(), &payload.prompt()),
            payload,
            project_key,
        });
        Vec::new()
    }

    fn allow(&mut self, env: &dyn AiEnv) -> Vec<Effect> {
        if !matches!(self.phase, Phase::NeedsConsent(_)) {
            return Vec::new();
        }
        let Phase::NeedsConsent(p) = std::mem::take(&mut self.phase) else {
            unreachable!("checked above");
        };
        // Another project is open by now: nothing is recorded or sent.
        if env.project_key().as_deref() != Some(p.project_key.as_str()) {
            self.status = None;
            return Vec::new();
        }
        let provider = p.request.provider;
        let active = env
            .menu()
            .and_then(|m| m.active.filter(|_| m.enabled))
            .filter(|a| *a == provider);
        if active.is_none() {
            self.status = Some(PROVIDER_CHANGED.into());
            return Vec::new();
        }
        let mut fx = vec![Effect::GrantConsent {
            provider,
            project_key: p.project_key.clone(),
            feature: p.task.feature(),
        }];
        fx.extend(self.run(p.task, provider, p.project_key, p.payload));
        fx
    }

    fn try_again(&mut self, env: &dyn AiEnv) -> Vec<Effect> {
        if !self.can_try_again() {
            return Vec::new();
        }
        let Some(last) = self.last.clone() else {
            return Vec::new();
        };
        let mut fx = self.leave_preview();
        self.phase = Phase::Idle;
        self.status = None;
        let Some((provider, key)) = self.resolve(last.task, env, &mut fx) else {
            return fx;
        };
        fx.extend(self.ask_or_run(last.task, provider, key, last.payload, env));
        fx
    }

    fn run(
        &mut self,
        task: AiTask,
        provider: ProviderId,
        project_key: String,
        payload: AiPayload,
    ) -> Vec<Effect> {
        self.next_run += 1;
        let id = self.next_run;
        let cancel = CancelToken::new();
        self.last = Some(LastRequest {
            task,
            payload: payload.clone(),
        });
        self.status = None;
        self.phase = Phase::Running(RunningAi {
            id,
            task,
            provider,
            cancel: cancel.clone(),
            started: Instant::now(),
        });
        vec![Effect::Start(Box::new(RunRequest {
            id,
            task,
            provider,
            project_key,
            payload,
            cancel,
        }))]
    }
}
