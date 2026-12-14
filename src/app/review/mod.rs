//! Schema review (migration review U8, KTD15): a read-only session that
//! compares a base commit's committed snapshot with the open project's
//! last built schema.
//!
//! Lifecycle (HTD state diagram): "Compare schema with..." starts a load
//! of the default base (the merge-base with the default branch); the
//! picker opens first when there is no default branch. A loaded base is
//! shown at once and its staleness is checked in a second job; copy and
//! export wait for that check (R8). Head changes (a rebuild Apply, a
//! snapshot or layout reload, new migrations on disk) recompute the
//! comparison locally, keep the declined renames and reuse the cached
//! staleness. Focus regained and head changes re-read the base and the
//! head facts: when either moved, "Base moved" offers Refresh and nothing
//! recomputes until then.
//!
//! Every job reaches git through [`super::services::ReviewGit`] with the
//! session's cancel token, and its event carries the workspace id and a
//! job id: results of a superseded job, a left review or a closed project
//! are dropped. Leaving cancels the in-flight calls.
//!
//! Interplay with the rest of the workspace (following schema history):
//! - Read-only: [`super::state::Workspace::read_only`] is true for the
//!   whole session, so every edit guard covers it; doc-editing actions are
//!   refused with [`READ_ONLY`]. Autosave pauses (pending edits are saved
//!   when the review starts). Nothing the review shows is written.
//! - One view accessor: [`super::state::Workspace::shown`] returns the
//!   review scene (head plus ghosts) once a comparison is shown, else the
//!   head; display caches key on its generation.
//! - Canvas surfaces: the review is drawn on the whole diagram. From a
//!   viewpoint it switches to the whole diagram and returns on exit; over
//!   a focus or path session it is refused, and no surface opens while it
//!   runs.
//! - Schema history: the two never run together; each refuses to start
//!   while the other is open.
//! - Lint: findings keep describing the live schema; the canvas shows no
//!   finding markers during a review.
//! - Builds: allowed. A rebuild's diff preview opens on top of the review
//!   and its Apply recomputes the comparison.

pub mod export;
pub mod header;
pub mod panel;
pub mod picker;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use eframe::egui::{self, Frame, Margin, Rect, RichText, Stroke, Ui};
use sh_model::{DiagramDoc, QualifiedName, Snapshot};
use sh_project::{
    BaseChoice, BaseError, BaseFacts, BaseMode, BaseNotice, CancelToken, GitReadError, GitStatus,
    HeadFacts, HeadSide, RefInfo, ReviewBase, ReviewPaths, Staleness, UnavailableReason,
    UnknownReason,
};
use sh_review::{BaseLabel, HeadLabel, Notice, Review, ReviewHeader, ReviewInput};
use sh_sources::MigrationUnit;

use super::actions::UiAction;
use super::canvas_surface::Surface;
use super::events::AppEvent;
use super::services::ReviewTarget;
use super::state::{AppState, CanvasRequest, RightPanel, Source, Workspace};
use super::toolbar::{FrameButton, Look, tokens};
pub use header::bar;
use picker::{Picker, RefList};

/// DBML and pasted-SQL documents have no git base (R4).
pub const NEEDS_PROJECT: &str = "Reviews need a migrations project.";
/// The head has no snapshot to compare (R4).
pub const NOT_BUILT: &str = "Build the diagram first.";
/// KTD15: never started over a modal dialog (the diff preview included).
pub const CLOSE_DIALOG_FIRST: &str = "Close the dialog first.";
/// Review and schema history never run together.
pub const EXIT_HISTORY_FIRST: &str = "Exit schema history first.";
/// Leaving a focus or path session drops it, so the review waits for it.
pub const CLOSE_SESSION_FIRST: &str = super::history::CLOSE_SESSION_FIRST;
/// The git chip's job has not answered yet.
pub const GIT_PENDING: &str = "Reading the project's git status…";
/// History, surfaces and edits while a review is open.
pub const REVIEW_OPEN: &str = "Exit the schema review first.";
/// Why edits, saves, arranges and AI requests are off (R12).
pub const READ_ONLY: &str =
    "The schema review is read-only. Exit the review to change the diagram.";
/// Review commands outside a review.
pub const NOT_IN_REVIEW: &str = "No schema review is open.";
/// Header while the base is resolved and loaded.
pub const LOADING_BASE: &str = "Loading base";
/// Header while the picker is the first screen.
pub const CHOOSE_BASE: &str = "Choose a base";
/// Header while the staleness check runs (KTD8).
pub const CHECKING_BASE: &str = "Checking base snapshot";
/// KTD15: the base ref or HEAD moved since the comparison.
pub const BASE_MOVED: &str = "Base moved";
/// Copy and export with no comparison on screen.
pub const NO_COMPARISON: &str = "There is no comparison to copy or export.";
/// Copy and export after the base moved.
pub const REFRESH_FIRST: &str = "The base moved; refresh the review first.";
/// The failure overlay's buttons.
pub const CHOOSE_ANOTHER_BASE: &str = "Choose another base";
pub const RETRY: &str = "Retry";
pub const EXIT_REVIEW: &str = "Exit review";
/// The inspector's note on a removed table (KTD15).
pub const GHOST_NOTE: &str = "Removed on this branch: shown from the base, read-only.";

/// Why a review can't start while the git chip is hidden (R4).
pub fn git_reason(status: Option<&GitStatus>) -> Option<&'static str> {
    Some(match status? {
        GitStatus::Repo(_) => return None,
        GitStatus::NotARepo => "The project is not in a git repository.",
        GitStatus::Unknown(reason) => match reason {
            UnknownReason::GitNotFound => "Git was not found on this computer.",
            UnknownReason::LocalFilterDriver => {
                "The repository defines its own filter drivers, which SchemaHouse does not run."
            }
            UnknownReason::DubiousOwnership => {
                "Git does not trust this repository (dubious ownership)."
            }
            UnknownReason::NetworkPath => "The repository refers to a network path.",
            UnknownReason::TimedOut | UnknownReason::InvalidPath(_) | UnknownReason::Failed(_) => {
                "Git could not read this repository (git 2.44 or later is needed)."
            }
        },
    })
}

/// The failure overlay's text (R6, R7, R9, KTD5).
pub fn failure_text(e: &BaseError) -> String {
    let text = match e {
        BaseError::Git(GitReadError::Unavailable(UnavailableReason::GitTooOld)) => {
            "git 2.44 or later is needed".to_string()
        }
        e => e.to_string(),
    };
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => format!("Can't compare: {}{}", c.to_uppercase(), chars.as_str()),
        None => "Can't compare".to_string(),
    }
}

/// Whether "Retry" can help: a timeout or an object not available locally.
pub fn offers_retry(e: &BaseError) -> bool {
    matches!(
        e,
        BaseError::Git(GitReadError::TimedOut) | BaseError::NotLocal { .. }
    )
}

/// Review scenes draw their canvas generation from here: far from every
/// workspace generation (which count up from 1) and from history steps
/// (which start at `1 << 63`).
static NEXT_VIEW_GENERATION: AtomicU64 = AtomicU64::new(1 << 62);

fn next_view_generation() -> u64 {
    NEXT_VIEW_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// A finished review job ([`AppEvent::Review`]).
#[derive(Debug)]
pub enum ReviewEvent {
    /// The base was resolved, read and compared.
    Loaded(Result<Box<LoadedBase>, BaseError>),
    /// The base snapshot's freshness (KTD8).
    Staleness(Staleness),
    /// The picker's refs.
    Refs(Result<Vec<RefInfo>, GitReadError>),
    /// The base and head facts read again ("base moved" check).
    Resolved(Result<(BaseFacts, HeadFacts), BaseError>),
    /// The Markdown was rendered for the clipboard or written (U10).
    Output(export::Output),
}

/// A loaded base and its first comparison.
#[derive(Debug)]
pub struct LoadedBase {
    pub base: ReviewBase,
    pub review: Review,
    /// The head the comparison was computed from: its key (workspace
    /// generation, migrations not built yet) and units.
    pub head: (u64, usize),
    pub units: Vec<MigrationUnit>,
}

/// What a review shows.
#[derive(Debug)]
pub enum ReviewPhase {
    /// The base is being resolved and loaded: the head diagram, no marks.
    Loading,
    /// The picker is the first screen (no default branch, ...).
    Picking,
    /// No comparison; the reason is shown over the head diagram (AE4).
    Failed(BaseError),
    Shown(Box<Comparison>),
}

/// A shown comparison.
#[derive(Debug)]
pub struct Comparison {
    base: Arc<ReviewBase>,
    review: Review,
    /// `None` while the staleness check runs (copy and export wait).
    staleness: Option<Staleness>,
    /// The base adapter the staleness check runs with (cache key).
    adapter: String,
    /// The head it was computed from: (workspace generation, migrations
    /// not built yet).
    head: (u64, usize),
    /// The head key and units `review` was really computed from (a loaded
    /// base's comparison was computed in its job, maybe from an older head).
    computed_from: (u64, usize),
    units: Vec<MigrationUnit>,
    view_generation: u64,
    /// The base ref or HEAD moved since (KTD15).
    moved: bool,
    /// The header's lines for `review`.
    texts: header::Texts,
}

impl Comparison {
    pub fn review(&self) -> &Review {
        &self.review
    }

    pub fn base(&self) -> &ReviewBase {
        &self.base
    }

    /// The staleness result; `None` while it is checked.
    pub fn staleness(&self) -> Option<&Staleness> {
        self.staleness.as_ref()
    }

    pub fn moved(&self) -> bool {
        self.moved
    }

    /// The scene's canvas generation.
    pub fn view_generation(&self) -> u64 {
        self.view_generation
    }

    /// The staleness cache key of this comparison's base.
    fn stale_key(&self) -> StaleKey {
        stale_key(&self.base, &self.adapter)
    }

    /// Takes a review of the current head (or new notices for it): a new
    /// canvas generation and header lines.
    fn set_review(&mut self, review: Review, head: (u64, usize), units: Vec<MigrationUnit>) {
        self.review = review;
        self.head = head;
        self.computed_from = head;
        self.units = units;
        self.refreshed();
    }

    /// `review` changed in place: a new canvas generation and header lines.
    fn refreshed(&mut self) {
        self.view_generation = next_view_generation();
        self.texts = header::Texts::of(&self.review);
    }
}

/// The staleness cache key: (base commit, base adapter).
type StaleKey = (String, String);

fn stale_key(base: &ReviewBase, adapter: &str) -> StaleKey {
    (base.base.commit.as_str().to_string(), adapter.to_string())
}

/// An open schema review.
#[derive(Debug)]
pub struct ReviewSession {
    choice: BaseChoice,
    phase: ReviewPhase,
    picker: Option<Picker>,
    /// Cancels the session's in-flight git calls; replaced on every load.
    cancel: CancelToken,
    load_job: Option<u64>,
    staleness_job: Option<u64>,
    resolve_job: Option<u64>,
    refs_job: Option<u64>,
    /// Copy or save of the Markdown (U10).
    output_job: Option<u64>,
    /// Rename suggestions the developer unticked, kept across head changes.
    declined: BTreeSet<(QualifiedName, QualifiedName)>,
    /// "Changed only" (R19), kept across head changes and base loads.
    changed_only: bool,
    panel: panel::PanelState,
    stale_cache: Option<(StaleKey, Staleness)>,
    saved_view: Option<Rect>,
    saved_selection: Vec<QualifiedName>,
    saved_inspected: Option<QualifiedName>,
    saved_viewpoint: Option<String>,
}

impl ReviewSession {
    pub fn phase(&self) -> &ReviewPhase {
        &self.phase
    }

    /// The base the review compares (or tries to).
    pub fn choice(&self) -> &BaseChoice {
        &self.choice
    }

    pub fn picker(&self) -> Option<&Picker> {
        self.picker.as_ref()
    }

    pub fn comparison(&self) -> Option<&Comparison> {
        match &self.phase {
            ReviewPhase::Shown(c) => Some(c),
            _ => None,
        }
    }

    /// The failure shown over the canvas.
    pub fn failure(&self) -> Option<&BaseError> {
        match &self.phase {
            ReviewPhase::Failed(e) => Some(e),
            _ => None,
        }
    }

    /// Why copying the Markdown or exporting the image is off now (R8,
    /// KTD15), or `None`.
    pub fn export_block_reason(&self) -> Option<&'static str> {
        match &self.phase {
            ReviewPhase::Loading => Some(LOADING_BASE),
            ReviewPhase::Picking | ReviewPhase::Failed(_) => Some(NO_COMPARISON),
            ReviewPhase::Shown(c) if c.staleness.is_none() => Some(CHECKING_BASE),
            ReviewPhase::Shown(c) if c.moved => Some(REFRESH_FIRST),
            ReviewPhase::Shown(_) => None,
        }
    }

    /// The whole canvas's view on entry (filled in by the app).
    pub fn saved_view(&self) -> Option<Rect> {
        self.saved_view
    }

    pub(crate) fn set_saved_view(&mut self, rect: Rect) {
        self.saved_view = Some(rect);
    }

    /// Cancels the in-flight git calls (closing the project).
    pub(crate) fn cancel_jobs(&self) {
        self.cancel.cancel();
    }

    /// Whether the session waits for `job`.
    fn awaits(&self, job: u64) -> bool {
        [
            self.load_job,
            self.staleness_job,
            self.resolve_job,
            self.refs_job,
            self.output_job,
        ]
        .contains(&Some(job))
    }
}

/// The header sides (R3) in `sh-review`'s terms.
pub fn header(base: &BaseFacts, head: &HeadFacts) -> ReviewHeader {
    ReviewHeader {
        base: BaseLabel {
            label: base.label.clone(),
            commit: base.commit.as_str().to_string(),
            mode: match base.mode {
                BaseMode::MergeBase => sh_review::BaseMode::MergeBase,
                BaseMode::Tip => sh_review::BaseMode::Tip,
            },
            is_head: base.is_head,
        },
        head: HeadLabel {
            branch: head.branch.clone(),
            commit: head.commit.as_ref().map(|c| c.as_str().to_string()),
        },
    }
}

/// The review's notices from the base load, the staleness check and the
/// drift (as `api-sh-review.md` maps them; provenance is computed by
/// `Review::new`).
pub fn notices(base: &ReviewBase, staleness: Option<&Staleness>, unbuilt: usize) -> Vec<Notice> {
    let mut out = Vec::new();
    match staleness {
        Some(Staleness::Stale {
            missing,
            differing,
            extra,
            settings_differ,
        }) => out.push(Notice::Stale {
            missing: *missing,
            differing: differing + extra,
            settings_differ: *settings_differ,
        }),
        Some(Staleness::NotChecked { reason }) => out.push(Notice::FreshnessNotChecked {
            reason: reason.clone(),
        }),
        Some(Staleness::Fresh) | None => {}
    }
    if unbuilt > 0 {
        out.push(Notice::Drift { unbuilt });
    }
    if base.base.multiple_merge_bases {
        out.push(Notice::MultipleMergeBases);
    }
    for n in &base.notices {
        if let BaseNotice::ReadOnly { file, message } = n {
            out.push(Notice::BaseUnknownKeys {
                file: file.clone(),
                message: message.clone(),
            });
        }
    }
    out
}

/// The head side of a comparison.
struct Head<'a> {
    snapshot: &'a Snapshot,
    doc: &'a DiagramDoc,
    units: &'a [MigrationUnit],
    unbuilt: usize,
}

/// One comparison of `base` with `head`, the declined renames unticked
/// and "changed only" as chosen.
fn compare(
    base: &ReviewBase,
    head: &Head<'_>,
    staleness: Option<&Staleness>,
    declined: &BTreeSet<(QualifiedName, QualifiedName)>,
    changed_only: bool,
) -> Review {
    // KTD9: the same rule as `sh_project::load_base`, recomputed when the
    // head changes.
    let renames = sh_project::head_renames(
        &base.snapshot,
        &HeadSide {
            snapshot: head.snapshot,
            units: head.units,
        },
    );
    let mut review = Review::new(ReviewInput {
        base: &base.snapshot,
        base_doc: base.doc.as_ref(),
        head: head.snapshot,
        head_doc: head.doc,
        explicit_renames: &renames,
        header: header(&base.base, &base.head),
        notices: notices(base, staleness, head.unbuilt),
    });
    review.apply_choices(declined, changed_only);
    review
}

/// Migrations on disk that the head snapshot was not built from (R10).
fn unbuilt(ws: &Workspace) -> usize {
    ws.pending_new.as_ref().map_or(0, |n| n.added.len())
}

/// A comparison's head key: (workspace generation, migrations not built
/// yet).
fn head_key(ws: &Workspace) -> (u64, usize) {
    (ws.generation, unbuilt(ws))
}

impl Workspace {
    /// A schema review is open.
    pub fn in_review(&self) -> bool {
        self.review.is_some()
    }

    /// The review whose scene [`Workspace::shown`] returns (a comparison is
    /// shown), else `None`.
    pub fn shown_review(&self) -> Option<&Review> {
        if self.in_history() {
            return None;
        }
        self.review
            .as_deref()
            .and_then(ReviewSession::comparison)
            .map(Comparison::review)
    }
}

impl AppState {
    /// Why a review can't start now (R4, KTD15), or `None`.
    pub fn review_entry_reason(&self) -> Option<String> {
        let Some(ws) = self.workspace.as_ref() else {
            return Some(super::command_registry::OPEN_PROJECT_FIRST.into());
        };
        let Source::Project(_) = &ws.source else {
            return Some(NEEDS_PROJECT.into());
        };
        if self.git_status().is_none() {
            return Some(GIT_PENDING.into());
        }
        if let Some(reason) = git_reason(self.git_status()) {
            return Some(reason.into());
        }
        if ws.snapshot.is_none() || !ws.has_diagram() {
            return Some(NOT_BUILT.into());
        }
        if self.modal_open() {
            return Some(CLOSE_DIALOG_FIRST.into());
        }
        if ws.in_history() {
            return Some(EXIT_HISTORY_FIRST.into());
        }
        if matches!(ws.surface, Surface::Session(_)) {
            return Some(CLOSE_SESSION_FIRST.into());
        }
        None
    }

    /// Whether a schema review is open.
    pub fn in_review(&self) -> bool {
        self.workspace.as_ref().is_some_and(Workspace::in_review)
    }

    pub fn review_session(&self) -> Option<&ReviewSession> {
        self.workspace.as_ref()?.review.as_deref()
    }

    pub(crate) fn review_mut(&mut self) -> Option<&mut ReviewSession> {
        self.workspace.as_mut()?.review.as_deref_mut()
    }

    /// "Compare schema with...": opens a review of the default base, or
    /// reopens the picker of an open one. Refused with a toast when
    /// [`AppState::review_entry_reason`] says so.
    pub(crate) fn start_review(&mut self) {
        if self.in_review() {
            self.open_review_picker(None);
            return;
        }
        if let Some(reason) = self.review_entry_reason() {
            self.toast(reason);
            return;
        }
        // Pending edits are saved first: autosave pauses for the review.
        if let Err(e) = self.flush_blocking() {
            self.toast(format!("The layout could not be saved: {e}"));
        }
        let saved_viewpoint = self
            .workspace
            .as_ref()
            .and_then(|w| w.surface.viewpoint().map(str::to_string));
        if saved_viewpoint.is_some() {
            self.set_surface(Surface::Whole);
        }
        if self.arrange.take().is_some() {
            self.ai_intent(super::ai_panel::Intent::PreviewClosed);
        }
        let saved_selection: Vec<QualifiedName> = self.canvas_selection.iter().cloned().collect();
        let saved_inspected = self.sidebar.selected.clone();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        ws.review = Some(Box::new(ReviewSession {
            choice: BaseChoice::Default,
            phase: ReviewPhase::Loading,
            picker: None,
            cancel: CancelToken::new(),
            load_job: None,
            staleness_job: None,
            resolve_job: None,
            refs_job: None,
            output_job: None,
            declined: BTreeSet::new(),
            changed_only: false,
            panel: panel::PanelState::default(),
            stale_cache: None,
            saved_view: None,
            saved_selection,
            saved_inspected,
            saved_viewpoint,
        }));
        self.right_panel = RightPanel::Inspector;
        self.canvas_requests.push(CanvasRequest::SaveReviewView);
        self.load_review(BaseChoice::Default);
    }

    /// Where the open project's review reads git.
    fn review_target(&self) -> Option<(ReviewTarget, Option<ReviewPaths>)> {
        let p = self.workspace.as_ref()?.project()?;
        Some((
            ReviewTarget {
                repo_bound: std::path::PathBuf::from(&p.project.key().repo),
                project_root: p.project.files().dir().to_path_buf(),
            },
            ReviewPaths::of(&p.project),
        ))
    }

    /// Starts resolving and loading `choice`: earlier jobs are cancelled
    /// and their results dropped.
    fn load_review(&mut self, choice: BaseChoice) {
        let job = self.next_job_id();
        let Some((target, paths)) = self.review_target() else {
            return;
        };
        let git = self.services.review_git.clone();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let workspace = ws.id;
        let head_key = head_key(ws);
        let (Some(snapshot), Some(doc), Some(p)) =
            (ws.snapshot.clone(), ws.doc.clone(), ws.project())
        else {
            return;
        };
        let units = p.status.units.clone();
        let Some(r) = ws.review.as_deref_mut() else {
            return;
        };
        r.cancel.cancel();
        r.cancel = CancelToken::new();
        r.choice = choice.clone();
        r.picker = None;
        r.staleness_job = None;
        r.resolve_job = None;
        r.refs_job = None;
        let Some(paths) = paths else {
            r.load_job = None;
            r.phase = ReviewPhase::Failed(BaseError::Git(GitReadError::Unavailable(
                UnavailableReason::NotARepo,
            )));
            return;
        };
        r.load_job = Some(job);
        r.phase = ReviewPhase::Loading;
        let cancel = r.cancel.clone();
        let declined = r.declined.clone();
        let changed_only = r.changed_only;
        self.spawn_review_job(workspace, job, move || {
            let side = HeadSide {
                snapshot: &snapshot,
                units: &units,
            };
            let result = git
                .load(&target, &choice, &paths, &side, &cancel)
                .map(|base| {
                    let head = Head {
                        snapshot: &snapshot,
                        doc: &doc,
                        units: &units,
                        unbuilt: head_key.1,
                    };
                    let review = compare(&base, &head, None, &declined, changed_only);
                    Box::new(LoadedBase {
                        base,
                        review,
                        head: head_key,
                        units,
                    })
                });
            ReviewEvent::Loaded(result)
        });
    }

    /// "Change base": opens the picker and reads the refs.
    pub(crate) fn open_review_picker(&mut self, message: Option<String>) {
        let job = self.next_job_id();
        let Some((target, _)) = self.review_target() else {
            return;
        };
        let git = self.services.review_git.clone();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let workspace = ws.id;
        let Some(r) = ws.review.as_deref_mut() else {
            return;
        };
        let mode = match &r.choice {
            BaseChoice::Default => BaseMode::MergeBase,
            BaseChoice::Ref { mode, .. } | BaseChoice::Typed { mode, .. } => *mode,
        };
        r.picker = Some(Picker::new(mode, message));
        r.refs_job = Some(job);
        let cancel = r.cancel.clone();
        self.spawn_review_job(workspace, job, move || {
            ReviewEvent::Refs(git.refs(&target, &cancel))
        });
    }

    /// A base picked or typed in the picker. Typed text that fails KTD4
    /// shows its reason in the picker and makes no git call.
    pub(crate) fn choose_review_base(&mut self, choice: BaseChoice) {
        if let BaseChoice::Typed { input, .. } = &choice
            && let Some(reason) = picker::typed_reason(input)
        {
            if let Some(p) = self.review_mut().and_then(|r| r.picker.as_mut()) {
                p.typed_error = Some(reason);
            }
            return;
        }
        if self.in_review() {
            self.load_review(choice);
        }
    }

    pub(crate) fn set_review_picker_query(&mut self, query: String) {
        if let Some(p) = self.review_mut().and_then(|r| r.picker.as_mut()) {
            p.query = query;
            p.typed_error = None;
        }
    }

    pub(crate) fn set_review_base_mode(&mut self, mode: BaseMode) {
        if let Some(p) = self.review_mut().and_then(|r| r.picker.as_mut()) {
            p.mode = mode;
        }
    }

    /// Closes the picker; when it was the first screen, the review ends.
    pub(crate) fn close_review_picker(&mut self) {
        let Some(r) = self.review_mut() else {
            return;
        };
        r.picker = None;
        r.refs_job = None;
        if matches!(r.phase, ReviewPhase::Picking) {
            self.exit_review();
        }
    }

    /// "Retry" after a failure and "Refresh" after the base moved: the same
    /// base choice, resolved and loaded again.
    pub(crate) fn reload_review(&mut self) {
        if let Some(choice) = self.review_session().map(|r| r.choice.clone()) {
            self.load_review(choice);
        }
    }

    /// Ticks or unticks a rename suggestion (R17); kept across head changes.
    pub(crate) fn set_review_rename(
        &mut self,
        from: QualifiedName,
        to: QualifiedName,
        accepted: bool,
    ) {
        let Some(r) = self.review_mut() else {
            return;
        };
        let ReviewPhase::Shown(c) = &mut r.phase else {
            return;
        };
        if !c.review.set_rename(&from, &to, accepted) {
            return;
        }
        c.view_generation = next_view_generation();
        if accepted {
            r.declined.remove(&(from, to));
        } else {
            r.declined.insert((from, to));
        }
    }

    /// Turns "changed only" on or off (R19, KTD17). A selected table it
    /// hides is deselected, on the canvas and in the inspector.
    pub(crate) fn set_review_changed_only(&mut self, on: bool) {
        let Some(r) = self
            .workspace
            .as_mut()
            .and_then(|w| w.review.as_deref_mut())
        else {
            return;
        };
        r.changed_only = on;
        let ReviewPhase::Shown(c) = &mut r.phase else {
            return;
        };
        if c.review.changed_only() == on {
            return;
        }
        c.review.set_changed_only(on);
        c.view_generation = next_view_generation();
        let doc = &c.review.scene().doc;
        let hidden = |q: &QualifiedName| doc.is_hidden(q);
        let inspected_hidden = self.sidebar.selected.as_ref().is_some_and(hidden);
        let kept: Vec<QualifiedName> = self
            .canvas_selection
            .iter()
            .filter(|q| !hidden(q))
            .cloned()
            .collect();
        if kept.len() != self.canvas_selection.len() {
            self.canvas_requests.push(CanvasRequest::SelectMany(kept));
        }
        if inspected_hidden {
            self.sidebar.selected = None;
            self.sidebar.inspector_draft = None;
        }
    }

    /// Escape during a review (U13): clears the Tables search first, then
    /// exits the review.
    pub(crate) fn review_escape(&mut self) {
        if !self.sidebar.search.is_empty() {
            self.sidebar.search.clear();
            self.sidebar.match_cursor = 0;
        } else {
            self.exit_review();
        }
    }

    /// Leaves the review (R12): in-flight git calls are cancelled, and the
    /// view, selection and viewpoint of entry come back (a saved table no
    /// longer in the live schema is dropped).
    pub(crate) fn exit_review(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(r) = ws.review.take() else {
            return;
        };
        r.cancel.cancel();
        let live = |q: &QualifiedName| ws.schema.as_ref().is_some_and(|s| s.tables.contains_key(q));
        let selection: Vec<QualifiedName> = r
            .saved_selection
            .iter()
            .filter(|q| live(q))
            .cloned()
            .collect();
        let inspected = r.saved_inspected.filter(|q| live(q));
        let viewpoint = r.saved_viewpoint.filter(|id| ws.viewpoint(id).is_some());
        if let Some(id) = viewpoint {
            self.set_surface(Surface::Viewpoint(id));
        }
        if let Some(rect) = r.saved_view {
            self.canvas_requests.push(CanvasRequest::RestoreView(rect));
        }
        self.sidebar.selected = inspected;
        self.sidebar.inspector_draft = None;
        self.canvas_requests
            .push(CanvasRequest::SelectMany(selection));
    }

    /// Reads the base and the head facts again (focus regained, head
    /// changed). When either moved, the review says "Base moved" and waits
    /// for Refresh (KTD15). One check at a time; none before the
    /// comparison is shown or once it moved.
    pub fn check_review_base(&mut self) {
        let job = self.next_job_id();
        let Some((target, _)) = self.review_target() else {
            return;
        };
        let git = self.services.review_git.clone();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let workspace = ws.id;
        let Some(r) = ws.review.as_deref_mut() else {
            return;
        };
        let ReviewPhase::Shown(c) = &r.phase else {
            return;
        };
        if c.moved || r.resolve_job.is_some() {
            return;
        }
        r.resolve_job = Some(job);
        let cancel = r.cancel.clone();
        let choice = r.choice.clone();
        self.spawn_review_job(workspace, job, move || {
            ReviewEvent::Resolved(git.resolve(&target, &choice, &cancel))
        });
    }

    /// Runs `job` off the UI thread; its event goes to `workspace`'s review
    /// as job `job`.
    fn spawn_review_job(
        &self,
        workspace: u64,
        job: u64,
        event: impl FnOnce() -> ReviewEvent + Send + 'static,
    ) {
        self.spawn_job(move || AppEvent::Review {
            workspace,
            job,
            event: event(),
        });
    }

    /// A review job finished for the open workspace. Results of a job the
    /// session no longer waits for are dropped.
    pub(crate) fn on_review_event(&mut self, job: u64, event: ReviewEvent) {
        let Some(r) = self.review_mut() else {
            tracing::debug!(job, "dropped a review result: no review is open");
            return;
        };
        if !r.awaits(job) {
            tracing::debug!(job, "dropped a superseded review result");
            return;
        }
        match event {
            ReviewEvent::Loaded(result) => {
                r.load_job = None;
                self.on_review_loaded(result);
            }
            ReviewEvent::Staleness(staleness) => {
                r.staleness_job = None;
                if let ReviewPhase::Shown(c) = &mut r.phase {
                    r.stale_cache = Some((c.stale_key(), staleness.clone()));
                    c.staleness = Some(staleness);
                }
                self.refresh_review_notices();
            }
            ReviewEvent::Refs(result) => {
                r.refs_job = None;
                if let Some(p) = r.picker.as_mut() {
                    p.refs = match result {
                        Ok(refs) => RefList::Ready(Arc::new(refs)),
                        Err(e) => RefList::Failed(format!("The refs could not be read: {e}")),
                    };
                }
            }
            ReviewEvent::Output(output) => {
                r.output_job = None;
                self.on_review_output(output);
            }
            ReviewEvent::Resolved(result) => {
                r.resolve_job = None;
                if let ReviewPhase::Shown(c) = &mut r.phase {
                    c.moved = match &result {
                        Ok((base, head)) => {
                            base.commit != c.base.base.commit || *head != c.base.head
                        }
                        Err(_) => true,
                    };
                }
            }
        }
    }

    fn on_review_loaded(&mut self, result: Result<Box<LoadedBase>, BaseError>) {
        let head_key = self.workspace.as_ref().map_or((0, 0), head_key);
        let head_adapter = self
            .workspace
            .as_ref()
            .and_then(|w| w.project())
            .map(|p| p.project.adapter_id().to_string())
            .unwrap_or_default();
        let Some(r) = self.review_mut() else {
            return;
        };
        let loaded = match result {
            Ok(loaded) => loaded,
            Err(BaseError::NoDefaultBranch) => {
                r.phase = ReviewPhase::Picking;
                self.open_review_picker(Some(BaseError::NoDefaultBranch.to_string()));
                return;
            }
            Err(e) => {
                tracing::debug!(error = %e, "review base not loaded");
                r.phase = ReviewPhase::Failed(e);
                return;
            }
        };
        let LoadedBase {
            base,
            mut review,
            head: computed_from,
            units,
        } = *loaded;
        if review.changed_only() != r.changed_only {
            review.set_changed_only(r.changed_only);
        }
        let base = Arc::new(base);
        let adapter = base
            .doc
            .as_ref()
            .map(|d| d.source.adapter.clone())
            .filter(|a| !a.is_empty())
            .unwrap_or(head_adapter);
        let key = stale_key(&base, &adapter);
        let cached = r
            .stale_cache
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, s)| s.clone());
        let needs_check = cached.is_none();
        let stale_base = needs_check.then(|| base.clone());
        let texts = header::Texts::of(&review);
        r.phase = ReviewPhase::Shown(Box::new(Comparison {
            base,
            review,
            staleness: cached,
            adapter: adapter.clone(),
            head: head_key,
            computed_from,
            units,
            view_generation: next_view_generation(),
            moved: false,
            texts,
        }));
        match stale_base {
            Some(base) => self.check_review_staleness(base, adapter),
            // The cached result goes into the comparison's notices.
            None => self.refresh_review_notices(),
        }
    }

    /// KTD8's second job: the base snapshot against its commit's
    /// migrations.
    fn check_review_staleness(&mut self, base: Arc<ReviewBase>, adapter: String) {
        let job = self.next_job_id();
        let Some((target, Some(paths))) = self.review_target() else {
            return;
        };
        let git = self.services.review_git.clone();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let workspace = ws.id;
        let Some(r) = ws.review.as_deref_mut() else {
            return;
        };
        r.staleness_job = Some(job);
        let cancel = r.cancel.clone();
        self.spawn_review_job(workspace, job, move || {
            ReviewEvent::Staleness(git.staleness(&target, &base, &paths, &adapter, &cancel))
        });
    }

    /// Recomputes the shown comparison from the current head, keeping the
    /// declined renames and the staleness result (no git call).
    fn recompute_review(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let key = head_key(ws);
        let Workspace {
            source,
            snapshot,
            doc,
            review,
            ..
        } = ws;
        let (Some(snapshot), Some(doc), Source::Project(p), Some(r)) = (
            snapshot.as_ref(),
            doc.as_ref(),
            &*source,
            review.as_deref_mut(),
        ) else {
            return;
        };
        let ReviewPhase::Shown(c) = &mut r.phase else {
            return;
        };
        let head = Head {
            snapshot,
            doc,
            units: &p.status.units,
            unbuilt: key.1,
        };
        let review = compare(
            &c.base,
            &head,
            c.staleness.as_ref(),
            &r.declined,
            r.changed_only,
        );
        c.set_review(review, key, p.status.units.clone());
    }

    /// The staleness result is in: the shown comparison takes its notices.
    /// When the head it was computed from is still the current one, only
    /// the notices are replaced (the rest of a recompute would come out the
    /// same); otherwise it is recomputed.
    fn refresh_review_notices(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let key = head_key(ws);
        let Workspace {
            source,
            snapshot,
            doc,
            review,
            ..
        } = ws;
        let (true, true, Source::Project(p), Some(r)) = (
            snapshot.is_some(),
            doc.is_some(),
            &*source,
            review.as_deref_mut(),
        ) else {
            return;
        };
        let ReviewPhase::Shown(c) = &mut r.phase else {
            return;
        };
        if c.computed_from != key || c.units != p.status.units {
            self.recompute_review();
            return;
        }
        c.review
            .set_notices(notices(&c.base, c.staleness.as_ref(), key.1));
        c.head = key;
        c.refreshed();
    }

    /// Keeps the shown comparison in step with the head; cheap when nothing
    /// changed, so it runs after every event and tick. A changed head (a
    /// rebuild Apply, a reload, new migrations on disk) recomputes it and
    /// re-reads the base; a head without a snapshot ends the review.
    pub(crate) fn sync_review(&mut self) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let Some(r) = ws.review.as_deref() else {
            return;
        };
        if ws.snapshot.is_none() || ws.doc.is_none() {
            self.exit_review();
            return;
        }
        let ReviewPhase::Shown(c) = &r.phase else {
            return;
        };
        if c.head == head_key(ws) {
            return;
        }
        self.recompute_review();
        self.check_review_base();
    }
}

/// Whether `action` changes the diagram, its files or the canvas surface,
/// which a review refuses (R12): schema history's list, except saving a
/// rebuild's parse-only result (builds run during a review) and "Export…",
/// which exports the review image (U10, R23).
pub(crate) fn refused(action: &UiAction) -> bool {
    !matches!(action, UiAction::SaveParseOnly | UiAction::OpenExport)
        && (super::history::refused(action)
            || matches!(
                action,
                UiAction::OpenHistory(_) | UiAction::OpenHistoryAtEnd
            ))
}

/// The failure message over the canvas (AE4, AE8): the specific reason,
/// "Choose another base", "Retry" (timeout and not available locally
/// only) and "Exit review". The head diagram stays under it, unmarked.
pub fn failure_overlay(ui: &mut Ui, state: &AppState, canvas: Rect) -> Vec<UiAction> {
    let mut out = Vec::new();
    let Some(e) = state.review_session().and_then(ReviewSession::failure) else {
        return out;
    };
    if state.review_session().is_some_and(|r| r.picker.is_some()) {
        return out;
    }
    let t = tokens(ui, state);
    egui::Area::new(egui::Id::unique("sh-review-failure"))
        .fixed_pos(canvas.center())
        .pivot(egui::Align2::CENTER_CENTER)
        .show(ui.ctx(), |ui| {
            Frame::new()
                .fill(t.cards)
                .stroke(Stroke::new(1.0, t.lines))
                .corner_radius(12)
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.add(egui::Label::new(RichText::new(failure_text(e)).color(t.text)).wrap());
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if FrameButton::text(CHOOSE_ANOTHER_BASE, None, Look::Primary)
                            .show(ui, t)
                            .clicked()
                        {
                            out.push(UiAction::ChangeReviewBase);
                        }
                        if offers_retry(e)
                            && FrameButton::text(RETRY, None, Look::Outline)
                                .show(ui, t)
                                .clicked()
                        {
                            out.push(UiAction::RetryReview);
                        }
                        if FrameButton::text(EXIT_REVIEW, None, Look::Ghost)
                            .show(ui, t)
                            .clicked()
                        {
                            out.push(UiAction::ExitReview);
                        }
                    });
                });
        });
    out
}

#[cfg(test)]
mod tests {
    use sh_project::Oid;

    use super::*;

    #[test]
    fn retry_is_offered_for_timeouts_and_missing_objects_only() {
        assert!(offers_retry(&BaseError::Git(GitReadError::TimedOut)));
        assert!(offers_retry(&BaseError::NotLocal {
            what: "schemahouse.snapshot.json".into()
        }));
        let commit = Oid::parse(&"a".repeat(40)).unwrap();
        assert!(!offers_retry(&BaseError::NoSnapshot { commit }));
        assert!(!offers_retry(&BaseError::NoCommonAncestor));
    }

    #[test]
    fn failure_text_names_the_reason() {
        let commit = Oid::parse(&"ab".repeat(20)).unwrap();
        let text = failure_text(&BaseError::NoSnapshot { commit });
        assert!(
            text.starts_with("Can't compare: Commit abababababab"),
            "{text}"
        );
    }

    /// KTD6: the header, Markdown and image ids (`sh-review`) are the ones
    /// `sh-project` resolves and reports.
    #[test]
    fn short_ids_have_one_length() {
        assert_eq!(sh_project::git_read::SHORT_ID_LEN, sh_review::SHORT_ID_LEN);
        let commit = Oid::parse(&"ab".repeat(20)).unwrap();
        assert_eq!(commit.short(), sh_review::short_id(commit.as_str()));
    }

    #[test]
    fn hidden_chip_reasons() {
        assert_eq!(git_reason(None), None);
        assert!(git_reason(Some(&GitStatus::NotARepo)).is_some());
        assert!(git_reason(Some(&GitStatus::Unknown(UnknownReason::GitNotFound))).is_some());
    }
}
