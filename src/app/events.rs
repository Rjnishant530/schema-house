//! The typed event bus (KTD9): background jobs report to the UI thread with
//! [`AppEvent`]s over a channel and request a repaint; the app drains the
//! channel at the start of every frame.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use eframe::egui;
use sh_ai::ProviderStatus;
use sh_engine::EngineStatus;
use sh_layout::LayoutResult;
use sh_model::{DiagramDoc, Dialect, QualifiedName, SchemaModel, WriteOutcome};
use sh_project::{
    BuildError, BuildProgress, BuildResult, FileWatchEvent, GitReadError, GitStatus, OpenOutcome,
    ProjectError, ProjectStatus, SavedBuild, UpdatePreview, WatchEvent,
};

use super::ai_panel::AiEvent;
use super::export_dialog::ExportEvent;
use super::history::CommitMap;
use super::state::{ProvenanceData, RecentInfo};

/// A finished open/inspect job: the status plus the document to render
/// (computed off the UI thread: a snapshot without a diagram needs a
/// layout).
#[derive(Debug)]
pub struct Inspected {
    pub status: ProjectStatus,
    /// The diagram to show (`status.doc` with any missing tables placed),
    /// when there is a snapshot to render.
    pub render: Option<DiagramDoc>,
    /// Replace the shown document with `render` (open, conflict resolved,
    /// dialect set) instead of keeping local edits.
    pub reload: bool,
}

/// A DBML document's parse job result: the schema, the layout (already
/// saved to `<stem>.schemahouse.toml`) and the parse warnings.
#[derive(Debug, Clone, PartialEq)]
pub struct DbmlParsed {
    pub schema: SchemaModel,
    pub doc: DiagramDoc,
    /// "line 12: Records blocks are not supported; skipped".
    pub warnings: Vec<String>,
    /// The document could not be saved (the parse is still shown).
    pub save_error: Option<String>,
    /// The `.dbml` text that was parsed.
    pub text: Arc<str>,
}

/// What a DBML document's parse job reports.
#[derive(Debug, Clone, PartialEq)]
pub enum DbmlOutcome {
    /// The file was parsed, applied and saved.
    Parsed(Box<DbmlParsed>),
    /// The file holds the text of the last applied parse and neither the
    /// layout nor the dialect changed since: nothing was applied or saved.
    Unchanged,
}

/// Everything that reaches the UI thread from elsewhere.
///
/// Results of jobs started for one workspace carry its id
/// ([`super::state::Workspace::id`], `workspace` fields) and are dropped
/// when another workspace is open by then: a late result of project A must
/// never be applied to project B.
#[derive(Debug)]
pub enum AppEvent {
    /// Docker engine status (welcome badge, Retry).
    DockerStatus(EngineStatus),
    /// The welcome screen's recent-projects probe finished: per path, its
    /// dialect, format and file count, or `None` when it can't be read.
    RecentProbed(Vec<(PathBuf, Option<RecentInfo>)>),
    /// `sh_project::open*` finished. `render` is set for `Opened` outcomes.
    Opened {
        path: PathBuf,
        result: Result<Box<(OpenOutcome, Option<DiagramDoc>)>, String>,
    },
    /// `Project::inspect` finished (after file changes or a build).
    Inspected {
        workspace: u64,
        result: Result<Box<Inspected>, String>,
    },
    BuildProgress {
        id: u64,
        progress: BuildProgress,
    },
    BuildFinished {
        id: u64,
        outcome: Result<BuildResult, BuildError>,
    },
    /// The first build's files were written (or kept back, see the report).
    FirstBuildSaved {
        workspace: u64,
        id: u64,
        result: Result<SavedBuild, String>,
    },
    /// A rebuild was diffed against the saved snapshot.
    UpdatePrepared {
        workspace: u64,
        id: u64,
        result: Result<UpdatePreview, String>,
        /// The lint findings of both schemas (schema-lint U8), checked in
        /// the same job; `None` when there is nothing to review.
        lint: Option<super::dialogs::PreviewLint>,
    },
    /// "Apply" of a diff preview finished (reconcile + save).
    UpdateApplied {
        workspace: u64,
        result: Result<SavedBuild, String>,
    },
    /// A pasted-SQL document was (re)parsed or verified and laid out.
    ScratchBuilt {
        workspace: u64,
        id: u64,
        result: Result<(SchemaModel, DiagramDoc, bool), String>,
    },
    /// A DBML document's `.dbml` was read, parsed, applied and saved (KTD5).
    /// Dropped when another job was started since (`job`); a result for an
    /// older `generation` is dropped and the parse asked for again.
    DbmlParsed {
        workspace: u64,
        job: u64,
        generation: u64,
        result: Result<DbmlOutcome, String>,
    },
    /// The DBML document's file watcher saw a change (KTD6).
    DbmlFile {
        workspace: u64,
        event: FileWatchEvent,
    },
    /// `schemahouse.dbml` was checked after an open or inspect (KTD7):
    /// `Ok(None)` when there was no usable snapshot.
    MirrorChecked {
        workspace: u64,
        result: Result<Option<WriteOutcome>, String>,
    },
    /// The project watcher saw a change.
    Watch(WatchEvent),
    /// An autosave finished. A refusal is typed: the file changed on disk
    /// ([`ProjectError::ChangedOnDisk`], merged next) or can't be used.
    DiagramSaved {
        workspace: u64,
        doc: Box<DiagramDoc>,
        result: Result<WriteOutcome, ProjectError>,
    },
    /// A deterministic arrangement preview is ready. Dropped when the
    /// document changed since (`generation`).
    ArrangeReady {
        workspace: u64,
        generation: u64,
        label: String,
        /// The viewpoint it was computed for (`None`: the whole diagram).
        viewpoint: Option<String>,
        result: Result<LayoutResult, String>,
    },
    /// A new focus was laid out off the UI thread (focus-views KTD8).
    /// Dropped unless `session` is the shown session and still waits.
    FocusLaidOut {
        workspace: u64,
        session: u64,
        positions: std::collections::BTreeMap<QualifiedName, sh_model::ViewpointTable>,
    },
    /// The git chip's status job finished (R8). Dropped when another
    /// workspace is open by then.
    Git {
        workspace: u64,
        status: GitStatus,
    },
    /// The git chip's list job finished: worktrees and local branches.
    /// Dropped when another workspace is open by then.
    GitBranches {
        workspace: u64,
        places: Result<super::git_chip::Places, GitReadError>,
    },
    /// The git chip's branch switch finished. Dropped when another
    /// workspace is open by then.
    BranchSwitched {
        workspace: u64,
        branch: String,
        result: Result<(), GitReadError>,
    },
    /// The migration provenance job finished (U8, KTD10): `Ok(None)` when
    /// the project has no migration files. Dropped when another workspace is
    /// open or a newer job was started (`job`).
    Provenance {
        workspace: u64,
        job: u64,
        result: Result<Option<Arc<ProvenanceData>>, String>,
    },
    /// The commit context job finished (history U8, KTD9): the commit that
    /// added each replayed migration file, or the error kind (commit
    /// context hidden). Dropped when another workspace is open or a newer
    /// job was started (`job`).
    Commits {
        workspace: u64,
        job: u64,
        result: Result<Arc<CommitMap>, &'static str>,
    },
    /// The schema-lint job finished (schema-lint U5, KTD2): the raw
    /// findings of the schema at `revision` ([`super::state::Workspace::schema_revision`])
    /// for `dialect`. Dropped when the shown schema or dialect changed since.
    LintChecked {
        workspace: u64,
        revision: u64,
        dialect: Dialect,
        findings: Arc<Vec<sh_lint::Finding>>,
    },
    /// A schema review job finished (migration review U8, KTD15). Dropped
    /// when another workspace is open or the review no longer waits for
    /// `job` (left, closed, or the base changed since).
    Review {
        workspace: u64,
        job: u64,
        event: super::review::ReviewEvent,
    },
    /// Settings: installed AI CLIs.
    AiProviders(Vec<ProviderStatus>),
    /// An AI arrange / DDL job finished.
    Ai(AiEvent),
    /// An export size check or file write finished.
    Export(ExportEvent),
    /// A generic background failure for a toast.
    Notice(String),
    /// Selection request from outside the canvas (tests, AI panel).
    Select(QualifiedName),
}

impl AppEvent {
    /// The workspace a job result belongs to (`None` for app-wide events).
    pub fn workspace(&self) -> Option<u64> {
        match self {
            AppEvent::Inspected { workspace, .. }
            | AppEvent::FirstBuildSaved { workspace, .. }
            | AppEvent::UpdatePrepared { workspace, .. }
            | AppEvent::UpdateApplied { workspace, .. }
            | AppEvent::ScratchBuilt { workspace, .. }
            | AppEvent::DbmlParsed { workspace, .. }
            | AppEvent::DbmlFile { workspace, .. }
            | AppEvent::MirrorChecked { workspace, .. }
            | AppEvent::DiagramSaved { workspace, .. }
            | AppEvent::ArrangeReady { workspace, .. }
            | AppEvent::FocusLaidOut { workspace, .. }
            | AppEvent::Git { workspace, .. }
            | AppEvent::GitBranches { workspace, .. }
            | AppEvent::BranchSwitched { workspace, .. }
            | AppEvent::Provenance { workspace, .. }
            | AppEvent::Commits { workspace, .. }
            | AppEvent::LintChecked { workspace, .. }
            | AppEvent::Review { workspace, .. } => Some(*workspace),
            _ => None,
        }
    }
}

/// Sends events to the UI thread and wakes it up.
#[derive(Clone)]
pub struct EventSender {
    tx: Sender<AppEvent>,
    ctx: Arc<OnceLock<egui::Context>>,
}

impl EventSender {
    pub fn send(&self, event: AppEvent) {
        let _ = self.tx.send(event);
        if let Some(ctx) = self.ctx.get() {
            ctx.request_repaint();
        }
    }
}

/// The receiving end, owned by the app.
pub struct EventQueue {
    rx: Receiver<AppEvent>,
    sender: EventSender,
}

impl Default for EventQueue {
    fn default() -> Self {
        let (tx, rx) = channel();
        EventQueue {
            rx,
            sender: EventSender {
                tx,
                ctx: Arc::new(OnceLock::new()),
            },
        }
    }
}

impl EventQueue {
    pub fn sender(&self) -> EventSender {
        self.sender.clone()
    }

    /// Registers the context to wake on new events (first frame).
    pub fn set_context(&self, ctx: &egui::Context) {
        let _ = self.sender.ctx.set(ctx.clone());
    }

    pub fn try_recv(&self) -> Option<AppEvent> {
        self.rx.try_recv().ok()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Option<AppEvent> {
        self.rx.recv_timeout(timeout).ok()
    }
}
