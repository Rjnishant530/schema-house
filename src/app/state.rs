//! The app state (KTD9): the open workspace with its document, undo
//! history, dirty flag and generation, the dialog on screen, preferences
//! and the event queue. The UI thread owns it; background jobs report back
//! through [`AppEvent`]s.
//!
//! The project flow itself (open → gates → build → save/diff → reconcile)
//! lives in `flow.rs` as more `impl AppState` blocks.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use sh_ai::ProviderStatus;
use sh_engine::EngineStatus;
use sh_model::{
    DiagramDoc, Dialect, QualifiedName, SchemaModel, Snapshot, Suppression, SuppressionKey,
};
use sh_project::{
    BuildMode, BuildProgress, CancelToken, NewMigrations, Project, ProjectStatus, ProjectWatcher,
    ScratchSession,
};

use crate::canvas::{
    AppMetrics, ArrangedArea, CanvasTag, DocCommand, EguiMetrics, History, TableFindings,
    table_findings,
};

use super::actions::UiAction;
use super::ai_panel::AiPanel;
use super::autosave::Autosave;
use super::canvas_surface::{Surface, SurfaceCache};
use super::dialogs::{BuildErrorView, Dialog};
use super::events::{AppEvent, EventQueue, EventSender};
use super::export_dialog::ExportDialog;
use super::git_chip::GitChipState;
use super::history::{CommitContext, HistorySession};
use super::palette::PaletteState;
use super::prefs::Prefs;
use super::services::Services;

/// How long a toast stays on screen.
pub const TOAST_TTL: Duration = Duration::from_secs(6);

/// Why an edit was refused while `schemahouse.toml` can't be saved (the
/// existing "not saving layout changes" state, R20).
pub const EDITS_PAUSED: &str =
    "Edits are paused: schemahouse.toml can't be saved. Fix it, then Reload.";

/// Most actions [`AppState::action_log`] keeps; past it the older half is
/// dropped, so a long session's log stays small.
pub const ACTION_LOG_CAP: usize = 512;

/// Docker status for the welcome badge.
#[derive(Debug, Clone, PartialEq)]
pub enum DockerBadge {
    Checking,
    Known(EngineStatus),
}

impl DockerBadge {
    /// Short badge text: "Docker is running", "Docker is not running", ...
    pub fn label(&self) -> String {
        match self {
            DockerBadge::Checking => "Checking Docker…".into(),
            DockerBadge::Known(EngineStatus::Ready { .. }) => "Docker is running".into(),
            DockerBadge::Known(EngineStatus::Missing { .. }) => "Docker is not installed".into(),
            DockerBadge::Known(EngineStatus::NotRunning { .. }) => "Docker is not running".into(),
            DockerBadge::Known(EngineStatus::RemoteNotAllowed { .. }) => {
                "Remote Docker engine not allowed".into()
            }
            DockerBadge::Known(EngineStatus::Error { .. }) => "Docker is unavailable".into(),
        }
    }

    /// The check finished and Docker can't be used (Retry and Install
    /// Docker are offered).
    pub fn is_unavailable(&self) -> bool {
        matches!(self, DockerBadge::Known(s) if !matches!(s, EngineStatus::Ready { .. }))
    }

    /// Details for the tooltip (already redacted by sh-engine).
    pub fn detail(&self) -> Option<String> {
        match self {
            DockerBadge::Known(EngineStatus::Ready { server_version, .. }) => server_version
                .as_ref()
                .map(|v| format!("Engine version {v}")),
            DockerBadge::Known(
                EngineStatus::Missing { detail }
                | EngineStatus::NotRunning { detail }
                | EngineStatus::Error { detail },
            ) => Some(detail.clone()),
            DockerBadge::Known(EngineStatus::RemoteNotAllowed { endpoint }) => Some(format!(
                "{endpoint} is a remote engine; allow remote engines in Settings"
            )),
            DockerBadge::Checking => None,
        }
    }
}

/// What the welcome screen knows about a recent project, found by the
/// off-thread probe ([`AppState::probe_recent_projects`]). Absent until the
/// probe answered, and when the path can't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentInfo {
    /// The project's name: the repository folder (or the opened folder).
    pub name: String,
    /// From `schemahouse.toml`, the snapshot, or inferred from the files.
    pub dialect: Option<Dialect>,
    /// "dbmate", "plain SQL", "pasted SQL" or "DBML".
    pub adapter: &'static str,
    /// Migration files (`None` for pasted SQL and DBML, or when they can't
    /// be read).
    pub files: Option<usize>,
}

impl RecentInfo {
    /// "SQLite · dbmate · 5 files" (parts that are unknown are left out).
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(d) = self.dialect {
            parts.push(d.display_name().to_string());
        }
        parts.push(self.adapter.to_string());
        if let Some(n) = self.files {
            parts.push(plural(n, "file", "files"));
        }
        parts.join(" · ")
    }
}

/// The recent-projects probe of the welcome screen: started once each time
/// the welcome screen appears, results cached by path.
#[derive(Debug, Clone, Default)]
pub struct RecentProbe {
    /// A probe was started for this appearance of the welcome screen.
    pub started: bool,
    /// Its results arrived.
    pub done: bool,
    pub results: BTreeMap<PathBuf, RecentInfo>,
}

impl RecentProbe {
    /// The welcome screen should start a probe.
    pub fn needs_start(&self) -> bool {
        !self.started
    }

    pub fn is_done(&self) -> bool {
        self.started && self.done
    }

    pub fn info(&self, path: &Path) -> Option<&RecentInfo> {
        self.results.get(path)
    }
}

/// Why a build runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildPurpose {
    /// No snapshot yet: lay out everything and save both files.
    First,
    /// A snapshot exists: diff, preview, reconcile.
    Update,
    /// A pasted-SQL document.
    Scratch,
}

impl From<sh_pipeline::Purpose> for BuildPurpose {
    fn from(p: sh_pipeline::Purpose) -> Self {
        match p {
            sh_pipeline::Purpose::First => BuildPurpose::First,
            sh_pipeline::Purpose::Update => BuildPurpose::Update,
        }
    }
}

/// The build in progress.
#[derive(Debug, Clone)]
pub struct RunningBuild {
    pub id: u64,
    pub cancel: CancelToken,
    pub progress: Option<BuildProgress>,
    pub mode: BuildMode,
    pub purpose: BuildPurpose,
    pub started: Instant,
    /// The database runs under CPU emulation here (SQL Server / Oracle on
    /// Apple silicon): the progress window says it is slow.
    pub emulated: bool,
}

/// One build at a time (KTD9); later requests are queued.
#[derive(Debug, Default)]
pub struct BuildSlot {
    pub running: Option<RunningBuild>,
    /// The finished build's results are still being saved / previewed.
    pub post: bool,
    /// A build requested while busy (runs when the cycle ends).
    pub queued: Option<BuildMode>,
    /// Files changed while busy: inspect when the cycle ends.
    pub inspect_after: bool,
}

impl BuildSlot {
    pub fn is_busy(&self) -> bool {
        self.running.is_some() || self.post
    }
}

/// A migrations folder opened through sh-project.
pub struct ProjectSource {
    pub project: Project,
    pub status: ProjectStatus,
    pub watcher: Option<ProjectWatcher>,
}

pub enum Source {
    Project(Box<ProjectSource>),
    /// A pasted-SQL or DBML document (boxed: the variants differ a lot in
    /// size).
    Scratch(Box<ScratchSession>),
}

impl Source {
    /// The DBML document, when this is one.
    pub fn dbml(&self) -> Option<&ScratchSession> {
        match self {
            Source::Scratch(s) if s.is_dbml() => Some(s),
            _ => None,
        }
    }

    /// Whether this is a DBML document (KTD5 of the DBML plan).
    pub fn is_dbml(&self) -> bool {
        self.dbml().is_some()
    }
}

/// A DBML document's watcher and parse job (KTD5, KTD6 of the DBML plan).
#[derive(Default)]
pub struct DbmlState {
    /// Watches the `.dbml` file; dropped (watching stops) with the
    /// workspace.
    pub watcher: Option<ProjectWatcher>,
    /// The parse job whose result is awaited.
    pub job: Option<u64>,
    /// Another parse was asked for while one ran: it starts when that one
    /// reports.
    pub again: bool,
    /// A parse succeeded since the workspace was entered (only the first
    /// one fits the canvas and fences undo history).
    pub parsed: bool,
    /// The last parse that was applied and saved; a re-read finding the
    /// same text with the same dialect and generation is not applied again.
    pub applied: Option<DbmlApplied>,
}

/// What [`DbmlState::applied`] remembers of a parse.
pub struct DbmlApplied {
    /// The `.dbml` text.
    pub text: Arc<str>,
    /// The document's dialect after the apply.
    pub dialect: Option<Dialect>,
    /// [`Workspace::generation`] after the apply.
    pub generation: u64,
}

/// Why the layout on screen is not saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveError {
    /// What went wrong, naming the file.
    pub message: String,
    /// The file can't be written as it is (unreadable, conflict markers,
    /// outside the repo): saving stops and the canvas is read-only until it
    /// is fixed and reloaded. Otherwise the save is retried.
    pub blocked: bool,
}

/// Unique workspace ids: background results carry the id of the workspace
/// they were started for and are dropped when another one is open.
static NEXT_WORKSPACE_ID: AtomicU64 = AtomicU64::new(1);

/// An open project or pasted-SQL document and its in-memory diagram.
pub struct Workspace {
    /// Unique per opened workspace (never reused in this process).
    pub id: u64,
    pub source: Source,
    /// The schema on screen (snapshot, or an unsaved parse-only preview).
    pub schema: Option<SchemaModel>,
    /// The layout on screen (owned by the app; autosaved).
    pub doc: Option<DiagramDoc>,
    /// The snapshot on disk.
    pub snapshot: Option<Snapshot>,
    /// The diagram as last loaded or saved (base for external merges).
    pub base: Option<DiagramDoc>,
    pub history: History,
    /// Bumped on every change of `schema` or `doc`.
    pub generation: u64,
    /// Bumped on every change of `schema` only ([`Workspace::set_schema`]):
    /// raw lint findings are cached per schema revision, so layout edits
    /// never recheck the schema (schema-lint KTD2).
    pub schema_revision: u64,
    /// The shown schema was parsed, not executed (R11 banner).
    pub not_executed: bool,
    /// A parse-only result kept back by the parse-only rule (KTD6): shown,
    /// not saved, until "Save parse-only diagram".
    pub unsaved_parse_only: Option<Snapshot>,
    /// New migrations on disk that were not run yet (message bar, R9).
    pub pending_new: Option<NewMigrations>,
    /// The file names of the new migrations hidden with "Later": the bar
    /// stays hidden until the set of new files changes (in memory only).
    pub new_later: Option<BTreeSet<String>>,
    /// The last build failed (build chip and message bar); cleared by the
    /// next successful build.
    pub build_failure: Option<BuildErrorView>,
    /// The new migrations the current/last build ran for.
    pub last_new: Option<NewMigrations>,
    pub build: BuildSlot,
    /// A build waiting for a gate dialog (trust, image, dialect, EULA).
    pub pending_build: Option<BuildMode>,
    pub autosave: Autosave,
    /// A persistent notice under the toolbar (source errors, declined trust).
    pub notice: Option<String>,
    /// Warnings of the last build.
    pub warnings: Vec<String>,
    /// A reconcile is being applied: edits are blocked.
    pub applying: bool,
    /// The last save failed or was refused (toolbar notice).
    pub save_error: Option<SaveError>,
    /// Which migration created, altered or dropped each table (U8, KTD10):
    /// the Migrations tab and the inspector's "Defined in" line.
    pub provenance: ProvenanceStatus,
    /// The provenance job whose result is awaited; results of older jobs
    /// are dropped.
    pub provenance_job: u64,
    /// The DBML document's watcher and parse job (unused otherwise).
    pub dbml: DbmlState,
    /// What the canvas shows (focus-views U6). Never saved: a new
    /// workspace starts on the whole diagram (R19).
    pub surface: Surface,
    /// The open schema history session (history U5, KTD5): a read-only
    /// overlay. The live `schema`, `doc`, `history` and autosave are never
    /// swapped for it; everything that displays the diagram reads
    /// [`Workspace::shown`].
    pub schema_history: Option<Box<HistorySession>>,
    /// The commits that added the replayed migration files (history U8,
    /// KTD9): shown in the Migrations tab, origins and the history bar;
    /// never saved, logged or sent to AI (R16).
    pub commits: CommitContext,
    /// The open schema review (migration review U8, KTD15): a read-only
    /// overlay like history. Its scene is shown through
    /// [`Workspace::shown`]; the live fields are never swapped.
    pub review: Option<Box<super::review::ReviewSession>>,
    /// The shown viewpoint's last known name (its "no longer exists" toast
    /// names it after it is gone).
    pub(crate) surface_name: String,
    /// Per-frame derived data (search result, sidebar rows), rebuilt only
    /// when `generation` or the search changes.
    pub(crate) derived: Derived,
}

/// Data the UI derives from the workspace every frame, cached by the inputs
/// it depends on (R14: a 1,000-table schema stays interactive).
#[derive(Default)]
pub(crate) struct Derived {
    /// `(generation, normalized query)` → matches. A mutex so the cache
    /// works behind `&self` ([`AppState::search_matches`]).
    search: Mutex<Option<SearchCache>>,
    /// The sidebar's flat row list.
    pub(crate) sidebar_rows: Option<super::sidebar::SidebarRows>,
    /// The Relationships tab's rows (per generation).
    pub(crate) relationship_rows: Option<super::sidebar::RelationshipRows>,
    /// The status bar's counts and summaries (per generation). A mutex so
    /// the cache works behind `&self`.
    pub(crate) status_counts: Mutex<Option<super::status_bar::CountsCache>>,
    /// Lint findings: raw per schema revision, partitioned per generation.
    pub(crate) lint: LintCache,
    /// The Checks tab's rows (per partition and "show suppressed").
    pub(crate) check_rows: Option<super::sidebar::CheckRows>,
    /// Finding markers and the tables with open findings (per partition).
    /// A mutex so the cache works behind `&self`.
    finding_marks: Mutex<Option<FindingMarks>>,
    /// The subset canvas's projection (focus-views U6).
    pub(crate) surface: Mutex<Option<SurfaceCache>>,
    /// The foreign-key graph per schema revision.
    pub(crate) fk_graph: Mutex<Option<(u64, Arc<sh_model::FkGraph>)>>,
    /// The listed order of the viewpoints' ids (per generation).
    pub(crate) viewpoint_order: Mutex<Option<(u64, Arc<[String]>)>>,
}

/// What the canvas shows of the open findings (schema-lint U7), rebuilt
/// only when the partition changes: never per frame (R14).
struct FindingMarks {
    partition: Arc<sh_lint::Partition>,
    markers: Arc<BTreeMap<QualifiedName, TableFindings>>,
    /// Each table's open findings, in the partition's order (inspector).
    by_table: BTreeMap<QualifiedName, Arc<[sh_lint::Finding]>>,
    /// The open findings' count and highest severity (the Checks rail pill).
    summary: (usize, Option<sh_lint::Severity>),
    /// The tables with open findings (R11's undimmed set).
    tables: Arc<BTreeSet<QualifiedName>>,
    /// The search matches last combined with `tables`, and the result.
    with_search: Option<(TableSet, TableSet)>,
}

type TableSet = Arc<BTreeSet<QualifiedName>>;

/// The schema-lint findings of the shown schema (schema-lint U5, KTD2).
/// Raw findings come from a background job ([`AppState::refresh_lint`]) so
/// a 1,000-table schema never stalls a frame (R14); the partition into open
/// and suppressed findings is cheap and follows every document edit.
#[derive(Default)]
pub(crate) struct LintCache {
    /// The schema revision and dialect the last check job was started for.
    requested: Option<(u64, Dialect)>,
    /// The latest finished check: `(schema revision, dialect, findings)`.
    raw: Option<(u64, Dialect, Arc<Vec<sh_lint::Finding>>)>,
    /// The last partition. A mutex so the cache works behind `&self`.
    partition: Mutex<Option<PartitionCache>>,
}

/// A partition and what it was made from. A new generation whose lint
/// inputs are unchanged (a drag, a colour) keeps the same `Arc`, so the
/// caches built on it (markers, Checks rows) survive layout edits.
struct PartitionCache {
    generation: u64,
    revision: u64,
    raw: Arc<Vec<sh_lint::Finding>>,
    inputs: LintInputs,
    partition: Arc<sh_lint::Partition>,
}

/// What the partition and the Checks tab's rows read from the document:
/// the rule switches, the suppressions and the hidden flags (row labels).
struct LintInputs {
    disabled_rules: BTreeSet<String>,
    /// Tables that are hidden or have suppressions.
    tables: Vec<(QualifiedName, bool, BTreeMap<SuppressionKey, Suppression>)>,
    hidden_schemas: Vec<String>,
}

impl LintInputs {
    fn of(doc: &DiagramDoc) -> Self {
        LintInputs {
            disabled_rules: doc.lint.disabled_rules.clone(),
            tables: lint_tables(doc)
                .map(|(q, hidden, s)| (q.clone(), hidden, s.clone()))
                .collect(),
            hidden_schemas: hidden_schemas(doc).cloned().collect(),
        }
    }

    /// `doc` has these inputs (compared without copying).
    fn matches(&self, doc: &DiagramDoc) -> bool {
        self.disabled_rules == doc.lint.disabled_rules
            && self
                .tables
                .iter()
                .map(|(q, hidden, s)| (q, *hidden, s))
                .eq(lint_tables(doc))
            && self.hidden_schemas.iter().eq(hidden_schemas(doc))
    }
}

/// The tables of `doc` that are hidden or have suppressions.
fn lint_tables(
    doc: &DiagramDoc,
) -> impl Iterator<Item = (&QualifiedName, bool, &BTreeMap<SuppressionKey, Suppression>)> {
    doc.tables
        .iter()
        .filter(|(_, l)| l.hidden || !l.suppress.is_empty())
        .map(|(q, l)| (q, l.hidden, &l.suppress))
}

fn hidden_schemas(doc: &DiagramDoc) -> impl Iterator<Item = &String> {
    doc.schemas
        .iter()
        .filter(|(_, l)| l.hidden)
        .map(|(name, _)| name)
}

struct SearchCache {
    generation: u64,
    query: String,
    matches: Option<Arc<BTreeSet<QualifiedName>>>,
}

impl Workspace {
    pub fn new(source: Source) -> Self {
        // Pasted SQL has no migration files to attribute tables to.
        let provenance = match &source {
            Source::Project(_) => ProvenanceStatus::Idle,
            Source::Scratch(_) => ProvenanceStatus::NotApplicable,
        };
        Workspace {
            id: NEXT_WORKSPACE_ID.fetch_add(1, Ordering::Relaxed),
            source,
            schema: None,
            doc: None,
            snapshot: None,
            base: None,
            history: History::default(),
            generation: 1,
            schema_revision: 0,
            not_executed: false,
            unsaved_parse_only: None,
            pending_new: None,
            new_later: None,
            build_failure: None,
            last_new: None,
            build: BuildSlot::default(),
            pending_build: None,
            autosave: Autosave::default(),
            notice: None,
            warnings: Vec::new(),
            applying: false,
            save_error: None,
            provenance,
            provenance_job: 0,
            dbml: DbmlState::default(),
            surface: Surface::Whole,
            schema_history: None,
            commits: CommitContext::default(),
            review: None,
            surface_name: String::new(),
            derived: Derived::default(),
        }
    }

    /// The dialect of the open project or pasted SQL, if known.
    pub fn dialect(&self) -> Option<Dialect> {
        match &self.source {
            Source::Project(p) => p.status.dialect(),
            Source::Scratch(s) => s.dialect(),
        }
    }

    pub fn project(&self) -> Option<&ProjectSource> {
        match &self.source {
            Source::Project(p) => Some(p),
            Source::Scratch(_) => None,
        }
    }

    pub fn project_mut(&mut self) -> Option<&mut ProjectSource> {
        match &mut self.source {
            Source::Project(p) => Some(p),
            Source::Scratch(_) => None,
        }
    }

    /// Window/toolbar title: the folder or document name.
    pub fn title(&self) -> String {
        let path = match &self.source {
            Source::Project(p) => p.project.folder().dir().to_path_buf(),
            Source::Scratch(s) => s.path.clone(),
        };
        sh_pipeline::project_title(&super::prefs::display_path(&path))
    }

    pub fn bump(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Shows `schema` and bumps [`Workspace::schema_revision`]. The caller
    /// still bumps `generation` (with its other changes).
    pub fn set_schema(&mut self, schema: SchemaModel) {
        self.schema = Some(schema);
        self.schema_revision = self.schema_revision.wrapping_add(1);
    }

    /// The raw lint findings of the shown schema and dialect, or `None`
    /// while they are being computed (or there is no schema or dialect).
    pub fn raw_findings(&self) -> Option<Arc<Vec<sh_lint::Finding>>> {
        let (revision, dialect, findings) = self.derived.lint.raw.as_ref()?;
        (self.schema.is_some()
            && *revision == self.schema_revision
            && Some(*dialect) == self.dialect())
        .then(|| findings.clone())
    }

    /// The current findings split by the document's rule switches and
    /// suppressions (R13, R17). Cached per (generation, schema revision);
    /// a new generation that leaves the lint inputs alone (a drag) returns
    /// the same `Arc`, so calling this every frame is cheap. `None` while
    /// the raw findings are being computed or there is no document.
    pub fn findings(&self) -> Option<Arc<sh_lint::Partition>> {
        let raw = self.raw_findings()?;
        let doc = self.doc.as_ref()?;
        let mut cache = self
            .derived
            .lint
            .partition
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(c) = cache.as_mut()
            && c.revision == self.schema_revision
        {
            if c.generation == self.generation {
                return Some(c.partition.clone());
            }
            if Arc::ptr_eq(&c.raw, &raw) && c.inputs.matches(doc) {
                c.generation = self.generation;
                return Some(c.partition.clone());
            }
        }
        let partition = Arc::new(sh_lint::partition(&raw, doc));
        *cache = Some(PartitionCache {
            generation: self.generation,
            revision: self.schema_revision,
            raw,
            inputs: LintInputs::of(doc),
            partition: partition.clone(),
        });
        Some(partition)
    }

    /// The open findings' count and highest severity. `None` while the
    /// findings are being computed.
    pub fn open_summary(&self) -> Option<(usize, Option<sh_lint::Severity>)> {
        self.with_finding_marks(|m| m.summary)
    }

    /// The open findings of `table`, in the partition's order (empty for
    /// none). `None` while the findings are being computed.
    pub fn table_open_findings(&self, table: &QualifiedName) -> Option<Arc<[sh_lint::Finding]>> {
        self.with_finding_marks(|m| {
            m.by_table
                .get(table)
                .cloned()
                .unwrap_or_else(|| Arc::new([]))
        })
    }

    /// The header markers of the open findings, per table (R9). `None`
    /// while the findings are being computed.
    pub fn finding_markers(&self) -> Option<Arc<BTreeMap<QualifiedName, TableFindings>>> {
        self.with_finding_marks(|m| m.markers.clone())
    }

    /// Runs `f` on the finding marks of the current partition, rebuilding
    /// them when the partition changed.
    fn with_finding_marks<R>(&self, f: impl FnOnce(&mut FindingMarks) -> R) -> Option<R> {
        let partition = self.findings()?;
        let mut cache = self
            .derived
            .finding_marks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = cache
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(&c.partition, &partition));
        if !current {
            let markers = table_findings(&partition.open);
            let tables = markers.keys().cloned().collect();
            let mut by_table: BTreeMap<QualifiedName, Vec<sh_lint::Finding>> = BTreeMap::new();
            for f in &partition.open {
                by_table.entry(f.table.clone()).or_default().push(f.clone());
            }
            let summary = (
                partition.open.len(),
                partition.open.iter().map(|f| f.severity()).max(),
            );
            *cache = Some(FindingMarks {
                partition,
                markers: Arc::new(markers),
                by_table: by_table.into_iter().map(|(q, f)| (q, f.into())).collect(),
                summary,
                tables: Arc::new(tables),
                with_search: None,
            });
        }
        cache.as_mut().map(f)
    }

    /// The new migrations the message bar offers to run: pending and not
    /// hidden with "Later" (R9).
    pub fn new_migrations_bar(&self) -> Option<&NewMigrations> {
        let n = self.pending_new.as_ref()?;
        match &self.new_later {
            Some(later) if *later == new_migration_names(n) => None,
            _ => Some(n),
        }
    }

    /// The schema and the layout on screen, when both exist.
    pub fn diagram(&self) -> Option<(&SchemaModel, &DiagramDoc)> {
        Some((self.schema.as_ref()?, self.doc.as_ref()?))
    }

    /// Both the schema and the layout are on screen.
    pub fn has_diagram(&self) -> bool {
        self.schema.is_some() && self.doc.is_some()
    }

    /// A schema history session is open.
    pub fn in_history(&self) -> bool {
        self.schema_history.is_some()
    }

    /// The diagram on screen (KTD5): the history step's schema and layout
    /// while history is open, the review scene (head plus ghosts) once a
    /// review shows a comparison (review KTD15), else the live ones. Only
    /// display code reads this; every write path (autosave, save, export,
    /// AI, DBML mirror, reconcile) keeps reading the live fields.
    pub fn shown(&self) -> Option<(&SchemaModel, &DiagramDoc)> {
        shown_of(&self.schema_history, &self.review, &self.schema, &self.doc)
    }

    /// The generation of [`Workspace::shown`]: a history step's or review
    /// scene's own generation (never equal to a live one), else the live
    /// generation. Display caches key on it, so their caches never mix.
    pub fn shown_generation(&self) -> u64 {
        if let Some(h) = &self.schema_history {
            return h.view().generation;
        }
        match self.review.as_deref().and_then(|r| r.comparison()) {
            Some(c) => c.view_generation(),
            None => self.generation,
        }
    }

    /// [`Workspace::shown`] and [`Workspace::shown_generation`] next to
    /// the derived caches, borrowed apart so a cache can be rebuilt from
    /// the shown diagram.
    pub(crate) fn shown_with_derived(
        &mut self,
    ) -> (Option<(&SchemaModel, &DiagramDoc)>, u64, &mut Derived) {
        let generation = self.shown_generation();
        let shown = shown_of(&self.schema_history, &self.review, &self.schema, &self.doc);
        (shown, generation, &mut self.derived)
    }

    /// The new migrations the last build ran for are still new (the build
    /// failed or was cancelled, or its update was): back to `pending_new`.
    pub fn restore_pending_new(&mut self) {
        if let Some(n) = self.last_new.take() {
            self.pending_new = Some(n);
        }
    }

    /// Edits can't be saved until the diagram file is fixed (read-only).
    pub fn save_blocked(&self) -> bool {
        self.save_error.as_ref().is_some_and(|e| e.blocked)
    }

    /// Edits are not accepted: a reconcile is being applied, the diagram
    /// file can't be written, schema history is shown (KTD5) or a schema
    /// review is open (review KTD15).
    pub fn read_only(&self) -> bool {
        self.applying || self.save_blocked() || self.in_history() || self.in_review()
    }
}

/// The file names of `n`'s new migrations ("Later" remembers this set).
pub fn new_migration_names(n: &NewMigrations) -> BTreeSet<String> {
    n.added.iter().map(|u| u.file_name()).collect()
}

/// What the right-hand panel shows (R18): the table inspector or Ask AI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RightPanel {
    #[default]
    Inspector,
    Ai,
}

/// The pointer tool of the floating canvas toolbar (R10). Pan keeps the
/// layout read-only, so dragging never moves a table by accident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasTool {
    #[default]
    Select,
    Pan,
}

/// A transient message.
#[derive(Debug, Clone)]
pub struct Toast {
    pub text: String,
    pub at: Instant,
    /// A button on the toast: its label and what it does ("Undo delete"
    /// after deleting a viewpoint).
    pub action: Option<(&'static str, super::actions::UiAction)>,
}

/// A deterministic arrangement shown as a ghost (R13).
#[derive(Debug, Clone)]
pub struct ArrangePreview {
    pub generation: u64,
    pub label: String,
    pub positions: BTreeMap<QualifiedName, (i32, i32)>,
    /// Areas created on Apply (AI arrangement; empty for deterministic ones).
    pub areas: Vec<ArrangedArea>,
}

/// The sidebar tab picked on the icon rail (R12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarTab {
    #[default]
    Tables,
    Relationships,
    Migrations,
    /// The committed viewpoints (focus-views U9, R13).
    Viewpoints,
    /// Schema-lint findings (schema-lint U6, R8).
    Checks,
}

impl SidebarTab {
    pub const ALL: [SidebarTab; 5] = [
        SidebarTab::Tables,
        SidebarTab::Relationships,
        SidebarTab::Migrations,
        SidebarTab::Viewpoints,
        SidebarTab::Checks,
    ];

    /// The rail button's accessible label and the tab's title.
    pub fn label(self) -> &'static str {
        match self {
            SidebarTab::Tables => "Tables",
            SidebarTab::Relationships => "Relationships",
            SidebarTab::Migrations => "Migrations",
            SidebarTab::Viewpoints => "Viewpoints",
            SidebarTab::Checks => "Checks",
        }
    }
}

/// Sidebar tab, search and selection.
#[derive(Debug, Default, Clone)]
pub struct SidebarState {
    pub tab: SidebarTab,
    pub search: String,
    pub focus_search: bool,
    /// The table the inspector shows (one table selected).
    pub selected: Option<QualifiedName>,
    /// Index into the matches for Enter → next match.
    pub match_cursor: usize,
    /// The migration last picked in the Migrations tab (index into
    /// [`ProvenanceData::files`]); cleared by any other selection.
    pub migration: Option<usize>,
    /// Scroll the Migrations tab to this row (the inspector's "Defined in"
    /// link). Kept while the provenance job runs and consumed by the first
    /// frame that can scroll to the row.
    pub reveal_migration: Option<usize>,
    /// The Checks tab also lists suppressed findings (R17).
    pub show_suppressed: bool,
    /// The Checks tab's inline reason field, while a finding is being
    /// suppressed (Enter confirms, Esc cancels).
    pub suppress_draft: Option<SuppressDraft>,
    /// The same for the inspector's Findings section, kept apart so the
    /// two never edit one field.
    pub inspector_draft: Option<SuppressDraft>,
}

/// A suppression being typed in the Checks tab or the inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuppressDraft {
    pub table: QualifiedName,
    pub key: sh_model::SuppressionKey,
    pub reason: String,
    /// Focus the field on its first frame.
    pub focus: bool,
}

/// One migration file as the Migrations tab shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationFile {
    /// The file name ("20240105090100_create_users.sql").
    pub file_name: String,
    /// The version prefix of the file name, as a date when it is a
    /// `YYYYMMDDhhmm[ss]` timestamp ("5 Jan 2024, 09:01"), else as written.
    pub timestamp: Option<String>,
    /// The rest of the file name without the extension ("create_users").
    pub name: String,
    /// What the file did to the tables: "Creates users", "Alters
    /// sales.orders", "No table changes".
    pub summary: String,
}

impl MigrationFile {
    /// Splits a migration file name into its version prefix and name.
    pub fn new(file_name: &str, summary: String) -> Self {
        let (timestamp, name) = split_migration_file_name(file_name);
        MigrationFile {
            file_name: file_name.to_string(),
            timestamp,
            name,
            summary,
        }
    }
}

/// `"20240105090100_create_users.sql"` → `(Some("5 Jan 2024, 09:01"),
/// "create_users")`; `"001-init.up.sql"` → `(Some("001"), "init")`; a name
/// without a numeric prefix has no timestamp.
pub fn split_migration_file_name(file_name: &str) -> (Option<String>, String) {
    let mut stem = file_name;
    for ext in [".sql", ".SQL"] {
        if let Some(s) = stem.strip_suffix(ext) {
            stem = s;
            break;
        }
    }
    for ext in [".up", ".down"] {
        if let Some(s) = stem.strip_suffix(ext) {
            stem = s;
            break;
        }
    }
    let digits = stem.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return (None, stem.to_string());
    }
    let (prefix, rest) = stem.split_at(digits);
    let name = rest.trim_start_matches(['_', '-', '.', ' ']);
    let name = if name.is_empty() { stem } else { name };
    (Some(format_version(prefix)), name.to_string())
}

/// [`Workspace::shown`] from the fields it reads, so it can be borrowed
/// apart from the derived caches.
fn shown_of<'a>(
    history: &'a Option<Box<HistorySession>>,
    review: &'a Option<Box<super::review::ReviewSession>>,
    schema: &'a Option<SchemaModel>,
    doc: &'a Option<DiagramDoc>,
) -> Option<(&'a SchemaModel, &'a DiagramDoc)> {
    if let Some(h) = history {
        return Some((&h.view().schema, &h.view().doc));
    }
    match review.as_deref().and_then(|r| r.comparison()) {
        Some(c) => {
            let scene = c.review().scene();
            Some((&scene.schema, &scene.doc))
        }
        None => schema.as_ref().zip(doc.as_ref()),
    }
}

/// `YYYYMMDDhhmm[ss]` → "5 Jan 2024, 09:01"; anything else as written.
fn format_version(v: &str) -> String {
    if v.len() != 12 && v.len() != 14 {
        return v.to_string();
    }
    let num = |r: std::ops::Range<usize>| v[r].parse::<u32>().ok();
    match (num(0..4), num(4..6), num(6..8), num(8..10), num(10..12)) {
        (Some(y), Some(mo @ 1..=12), Some(d @ 1..=31), Some(h @ 0..=23), Some(mi @ 0..=59)) => {
            format!("{}, {h:02}:{mi:02}", short_date(y, mo, d))
        }
        _ => v.to_string(),
    }
}

/// "5 Jan 2024". `month` is 1 to 12.
pub(crate) fn short_date(year: u32, month: u32, day: u32) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!("{day} {} {year}", MONTHS[month as usize - 1])
}

/// "1 table" / "3 tables": `n` with the singular or the plural noun.
pub fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// A table name as the sidebar lists it: without the dialect's default
/// schema ("users", "sales.orders"), quoted where needed.
pub fn short_name(q: &QualifiedName, dialect: Option<Dialect>) -> String {
    let default = dialect.and_then(|d| d.default_schema()).unwrap_or("");
    if q.schema.is_empty() || q.schema == default {
        QualifiedName::unqualified(q.name.clone()).to_string()
    } else {
        q.to_string()
    }
}

/// The provenance of an open project, ready for the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct ProvenanceData {
    /// The replay result. Unit ids are the migration file names.
    pub provenance: sh_ddl::Provenance,
    /// One entry per unit, same order as `provenance.units`.
    pub files: Vec<MigrationFile>,
    /// Migration files on disk that the shown diagram was not built from
    /// (new files not run yet), in apply order. Listed in the Migrations
    /// tab as "Not run yet"; never replayed, so they attribute nothing.
    pub pending: Vec<MigrationFile>,
    /// Each replayed unit's `MigrationUnit::id` and source file, same order
    /// as `provenance.units` (history KTD12: Prisma and Diesel repeat file
    /// names, so steps key on these ids). Empty when computed from bare
    /// `(file name, SQL)` pairs: the file names are the ids then.
    pub sources: Vec<UnitSource>,
}

/// Where a replayed unit came from (history KTD12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitSource {
    /// `MigrationUnit::id` (unique per project, unlike the file name).
    pub id: String,
    /// The unit's file on disk.
    pub path: PathBuf,
}

impl ProvenanceData {
    /// Replays `units` (`(file name, up SQL)` in apply order) as `dialect`
    /// DDL. Slow on large projects: run it off the UI thread, on a stack of
    /// at least 1 MiB.
    pub fn compute<'a>(
        units: impl IntoIterator<Item = (&'a str, &'a str)>,
        dialect: Dialect,
    ) -> Self {
        Self::compute_in(units, dialect, None)
    }

    /// [`ProvenanceData::compute`] with unqualified names resolved to
    /// `default_schema` (Oracle: the user an executed build ran as, so the
    /// names match the introspected tables).
    pub fn compute_in<'a>(
        units: impl IntoIterator<Item = (&'a str, &'a str)>,
        dialect: Dialect,
        default_schema: Option<&str>,
    ) -> Self {
        Self::compute_after("", units, dialect, default_schema)
    }

    /// [`ProvenanceData::compute_in`] after replaying `setup`, the script a
    /// build applies before the first unit (a tool's preamble).
    pub fn compute_after<'a>(
        setup: &str,
        units: impl IntoIterator<Item = (&'a str, &'a str)>,
        dialect: Dialect,
        default_schema: Option<&str>,
    ) -> Self {
        let provenance = sh_ddl::migration_provenance_after(setup, units, dialect, default_schema);
        let files = provenance
            .units
            .iter()
            .map(|u| MigrationFile::new(&u.id, unit_summary(u, dialect)))
            .collect();
        ProvenanceData {
            provenance,
            files,
            pending: Vec::new(),
            sources: Vec::new(),
        }
    }

    /// Records each replayed unit's id and file (same order as the units).
    pub fn with_sources(mut self, sources: Vec<UnitSource>) -> Self {
        self.sources = sources;
        self
    }

    /// The `MigrationUnit::id` of replayed unit `unit` (KTD12).
    pub fn unit_id(&self, unit: usize) -> Option<&str> {
        match self.sources.get(unit) {
            Some(s) => Some(&s.id),
            None => self.provenance.units.get(unit).map(|u| u.id.as_str()),
        }
    }

    /// The index of the replayed unit whose `MigrationUnit::id` is `id`.
    pub fn unit_index(&self, id: &str) -> Option<usize> {
        (0..self.provenance.units.len()).find(|&i| self.unit_id(i) == Some(id))
    }

    /// Lists `file_names` (in apply order) as files not run yet.
    pub fn with_pending<S: AsRef<str>>(mut self, file_names: impl IntoIterator<Item = S>) -> Self {
        self.pending = file_names
            .into_iter()
            .map(|n| MigrationFile::new(n.as_ref(), NOT_RUN_YET.to_string()))
            .collect();
        self
    }

    /// Every migration file on disk: the replayed ones and the ones not run
    /// yet.
    pub fn file_count(&self) -> usize {
        self.files.len() + self.pending.len()
    }

    /// The file that created `table`, if the replay attributed it.
    pub fn created_in(&self, table: &QualifiedName) -> Option<(usize, &MigrationFile)> {
        let i = self.provenance.tables.get(table)?.created_in;
        self.files.get(i).map(|f| (i, f))
    }

    /// R18: an earlier unit has statements the replay could not parse, so
    /// the state after `unit` may be incomplete.
    pub fn may_be_incomplete(&self, unit: usize) -> bool {
        self.provenance
            .units
            .iter()
            .take(unit)
            .any(|u| u.parse_failed)
    }

    /// The files of units `0..=unit` with statements the replay could not
    /// parse.
    pub fn failed_files_through(&self, unit: usize) -> Vec<&str> {
        self.provenance
            .units
            .iter()
            .zip(&self.files)
            .take(unit.saturating_add(1))
            .filter(|(u, _)| u.parse_failed)
            .map(|(_, f)| f.file_name.as_str())
            .collect()
    }

    /// Files with a statement the replay could not parse.
    pub fn failed_files(&self) -> Vec<&str> {
        self.provenance
            .failed_units()
            .map(|u| u.id.as_str())
            .collect()
    }
}

/// The summary of a migration file the shown diagram was not built from.
pub const NOT_RUN_YET: &str = "Not run yet";

/// "Creates users · alters sales.orders · drops old" (names without the
/// default schema; at most four per verb).
fn unit_summary(u: &sh_ddl::UnitProvenance, dialect: Dialect) -> String {
    fn names(set: &BTreeSet<QualifiedName>, dialect: Dialect) -> String {
        const MAX: usize = 4;
        let mut v: Vec<String> = set
            .iter()
            .take(MAX)
            .map(|q| short_name(q, Some(dialect)))
            .collect();
        if set.len() > MAX {
            v.push(format!("{} more", set.len() - MAX));
        }
        v.join(", ")
    }
    let mut parts = Vec::new();
    for (verb, set) in [
        ("creates", &u.created),
        ("alters", &u.altered),
        ("drops", &u.dropped),
    ] {
        if !set.is_empty() {
            parts.push(format!("{verb} {}", names(set, dialect)));
        }
    }
    let mut s = if parts.is_empty() {
        "no table changes".to_string()
    } else {
        parts.join(" · ")
    };
    if let Some(first) = s.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    s
}

/// Where the provenance of the open workspace stands (KTD10).
#[derive(Debug, Clone, Default)]
pub enum ProvenanceStatus {
    /// Not computed yet (no build so far, or the dialect is unknown).
    #[default]
    Idle,
    /// A replay job runs.
    Loading,
    Ready(Arc<ProvenanceData>),
    /// The migration files could not be read.
    Failed(String),
    /// Nothing to attribute: pasted SQL, or a project without migration
    /// files.
    NotApplicable,
}

/// View requests for the canvas, applied by the app each frame.
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasRequest {
    Fit,
    Center(QualifiedName),
    Select(QualifiedName),
    Reset,
    /// One zoom step in / out around the view centre (KTD11).
    ZoomIn,
    ZoomOut,
    /// Zoom to 100 %.
    ResetZoom,
    /// A new note in the middle of the view, attached to the selection.
    AddNote,
    /// Replace the selection with these tables (relationship or migration
    /// picked in the sidebar; empty = clear).
    SelectMany(Vec<QualifiedName>),
    /// A subset canvas was opened: start it fitted, nothing selected.
    OpenSurface,
    /// Schema history opened: the app records the whole canvas's view in
    /// the session (history KTD7).
    SaveHistoryView,
    /// Record the whole canvas's view in the review session (review U8).
    SaveReviewView,
    /// Schema history closed: show this diagram-space rect on the whole
    /// canvas again (history KTD7).
    RestoreView(egui::Rect),
}

/// The whole app state.
pub struct AppState {
    pub services: Services,
    pub(crate) events: EventQueue,
    pub prefs: Prefs,
    pub prefs_dirty: bool,
    pub docker: DockerBadge,
    pub workspace: Option<Workspace>,
    pub dialog: Option<Dialog>,
    pub settings_open: bool,
    /// Scroll Settings to the SQL Server license checkbox on its next frame.
    pub settings_focus_eula: bool,
    pub ai_providers: Option<Vec<ProviderStatus>>,
    pub toasts: Vec<Toast>,
    pub sidebar: SidebarState,
    pub arrange: Option<ArrangePreview>,
    pub metrics: AppMetrics,
    pub export: ExportDialog,
    pub ai_panel: AiPanel,
    /// Inspector or Ask AI on the right (`UiAction::ToggleAiPanel`).
    pub right_panel: RightPanel,
    /// Select or pan (floating canvas toolbar).
    pub canvas_tool: CanvasTool,
    /// "Show only tables with findings" (R11): dim the other tables. A
    /// view setting of this session, never saved.
    pub findings_filter: bool,
    /// The Ctrl K command palette.
    pub palette: PaletteState,
    /// The selection of the shown canvas, copied by the app each frame so
    /// commands (the palette's "New viewpoint from selection") can use it.
    pub canvas_selection: BTreeSet<QualifiedName>,
    /// Dialect and file count of the recent projects (welcome screen).
    pub recent_probe: RecentProbe,
    /// The open project's git status (top bar chip, R8).
    pub git: GitChipState,
    /// "Opening…" while an open job runs.
    pub busy: Option<String>,
    pub canvas_requests: Vec<CanvasRequest>,
    /// Text to put on the clipboard at the end of the frame (Copy SQL,
    /// Copy report): actions run without the UI context.
    pub(crate) clipboard: Option<String>,
    pub(crate) action_log: Vec<UiAction>,
    pub(crate) next_id: u64,
    /// Quitting was confirmed (nothing unsaved, or the developer chose to
    /// discard what could not be saved).
    pub quit_confirmed: bool,
    /// Close the window on the next frame (after "Discard and quit").
    pub quit_requested: bool,
    context_ready: bool,
}

impl AppState {
    pub fn new(services: Services, prefs: Prefs) -> Self {
        let mut s = AppState {
            services,
            events: EventQueue::default(),
            prefs,
            prefs_dirty: false,
            docker: DockerBadge::Checking,
            workspace: None,
            dialog: None,
            settings_open: false,
            settings_focus_eula: false,
            ai_providers: None,
            toasts: Vec::new(),
            sidebar: SidebarState::default(),
            arrange: None,
            metrics: AppMetrics::default(),
            export: ExportDialog::default(),
            ai_panel: AiPanel::default(),
            right_panel: RightPanel::default(),
            canvas_tool: CanvasTool::default(),
            findings_filter: false,
            palette: PaletteState::default(),
            canvas_selection: BTreeSet::new(),
            recent_probe: RecentProbe::default(),
            git: GitChipState::default(),
            busy: None,
            canvas_requests: Vec::new(),
            clipboard: None,
            action_log: Vec::new(),
            next_id: 1,
            quit_confirmed: false,
            quit_requested: false,
            context_ready: false,
        };
        s.check_docker();
        s
    }

    /// Called at the start of every frame with the UI context.
    pub fn attach_context(&mut self, ctx: &egui::Context) {
        if !self.context_ready {
            self.events.set_context(ctx);
            if self.services.egui_metrics {
                self.metrics = AppMetrics::Egui(EguiMetrics::new(ctx.clone()));
                self.canvas_requests.push(CanvasRequest::Reset);
            }
            self.context_ready = true;
        }
    }

    pub fn sender(&self) -> EventSender {
        self.events.sender()
    }

    pub(crate) fn next_job_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// The actions dispatched so far, oldest first (tests). Only the latest
    /// [`ACTION_LOG_CAP`] or fewer are kept.
    #[doc(hidden)]
    pub fn action_log(&self) -> &[UiAction] {
        &self.action_log
    }

    pub(crate) fn log_action(&mut self, action: &UiAction) {
        if self.action_log.len() >= ACTION_LOG_CAP {
            self.action_log.drain(..ACTION_LOG_CAP / 2);
        }
        self.action_log.push(action.clone());
    }

    /// A modal-like surface other than the palette is on screen (a dialog,
    /// Settings or Export): Ctrl K does nothing and an open palette closes.
    /// The AI consent card sits inline in the Ask AI panel and is not modal.
    pub fn modal_open(&self) -> bool {
        self.dialog.is_some() || self.settings_open || self.export.open
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        let text = text.into();
        tracing::info!(message = %text, "toast");
        self.toasts.push(Toast {
            text,
            at: Instant::now(),
            action: None,
        });
    }

    /// A toast with a button (`label`) that dispatches `action`.
    pub fn toast_with(
        &mut self,
        text: impl Into<String>,
        label: &'static str,
        action: super::actions::UiAction,
    ) {
        self.toast(text);
        if let Some(t) = self.toasts.last_mut() {
            t.action = Some((label, action));
        }
    }

    /// Handles every queued event (call once per frame).
    pub fn pump_events(&mut self) {
        while let Some(ev) = self.events.try_recv() {
            self.handle_event(ev);
        }
    }

    /// Blocks up to `timeout` for one event and handles it. Returns false on
    /// timeout (headless tests drive the flow with this).
    pub fn wait_for_event(&mut self, timeout: Duration) -> bool {
        match self.events.recv_timeout(timeout) {
            Some(ev) => {
                self.handle_event(ev);
                true
            }
            None => false,
        }
    }

    /// Receives the next event without handling it (tests reorder events to
    /// reproduce races, then pass them to [`AppState::handle_event`]).
    #[doc(hidden)]
    pub fn next_event(&mut self, timeout: Duration) -> Option<AppEvent> {
        self.events.recv_timeout(timeout)
    }

    /// Handles events until `done` holds or `timeout` passes.
    pub fn run_until(
        &mut self,
        timeout: Duration,
        mut done: impl FnMut(&AppState) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        while !done(self) {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            self.wait_for_event((deadline - now).min(Duration::from_millis(50)));
            self.tick(Instant::now());
        }
        true
    }

    /// Applies an edit to the open document as one undo step made on the
    /// whole diagram. Refused while a focus or path session is shown (R8).
    pub fn apply_command(&mut self, cmd: DocCommand) {
        self.apply_command_on(cmd, CanvasTag::Whole);
    }

    /// Undo and redo wait while an arrangement preview is on screen or an
    /// AI request runs: both were computed from the current layout.
    pub fn history_locked(&self) -> bool {
        self.arrange.is_some() || self.ai_panel.is_running()
    }

    /// Undo on the shown canvas's history, unless history is locked or the
    /// canvas is read-only ([`AppState::step_surface_history`]). A step
    /// that changed the document schedules an autosave.
    pub fn undo(&mut self) {
        self.step_surface_history(true);
    }

    pub fn redo(&mut self) {
        self.step_surface_history(false);
    }

    /// Tables matching the sidebar search (table or column names, case
    /// insensitive). `None` when the search is empty.
    pub fn search_matches(&self) -> Option<BTreeSet<QualifiedName>> {
        self.search_matches_shared().map(|m| (*m).clone())
    }

    /// The tables the canvas leaves undimmed (KTD13): the search matches,
    /// and with "Show only tables with findings" on, the tables with open
    /// findings (among the matches when a search is active too). While the
    /// findings are being computed the filter has no effect. `None` dims
    /// nothing. Cached, so calling this every frame is cheap.
    pub fn canvas_highlight(&self) -> Option<Arc<BTreeSet<QualifiedName>>> {
        let matches = self.search_matches_shared();
        // Findings describe the live schema, not a history step or a
        // review scene.
        if !self.findings_filter || self.in_history() || self.in_review() {
            return matches;
        }
        let Some(ws) = self.workspace.as_ref() else {
            return matches;
        };
        let search = matches.clone();
        ws.with_finding_marks(|m| match search {
            None => m.tables.clone(),
            Some(search) => {
                if let Some((key, both)) = &m.with_search
                    && Arc::ptr_eq(key, &search)
                {
                    return both.clone();
                }
                let both: Arc<BTreeSet<QualifiedName>> =
                    Arc::new(m.tables.intersection(&search).cloned().collect());
                m.with_search = Some((search, both.clone()));
                both
            }
        })
        .or(matches)
    }

    /// [`AppState::search_matches`] without the copy: the result is cached
    /// per (generation, search text), so calling this every frame is cheap.
    pub fn search_matches_shared(&self) -> Option<Arc<BTreeSet<QualifiedName>>> {
        let q = self.sidebar.search.trim().to_lowercase();
        if q.is_empty() {
            return None;
        }
        let ws = self.workspace.as_ref()?;
        let generation = ws.shown_generation();
        let mut cache = ws.derived.search.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = cache.as_ref()
            && c.generation == generation
            && c.query == q
        {
            return c.matches.clone();
        }
        let matches = ws.shown().map(|(schema, _)| {
            Arc::new(
                schema
                    .tables
                    .values()
                    .filter(|t| {
                        t.name.name.to_lowercase().contains(&q)
                            || t.name.schema.to_lowercase().contains(&q)
                            || t.columns.iter().any(|c| c.name.to_lowercase().contains(&q))
                    })
                    .map(|t| t.name.clone())
                    .collect(),
            )
        });
        *cache = Some(SearchCache {
            generation,
            query: q,
            matches: matches.clone(),
        });
        matches
    }

    /// Drops expired toasts; runs autosave. Returns how long until the next
    /// timed thing (for `request_repaint_after`).
    pub fn tick(&mut self, now: Instant) -> Option<Duration> {
        self.toasts.retain(|t| now.duration_since(t.at) < TOAST_TTL);
        self.sync_surface();
        self.sync_history();
        self.sync_review();
        self.refresh_lint();
        self.run_autosave(now);
        let mut wait = self.workspace.as_ref().and_then(|w| w.autosave.wait(now));
        if let Some(t) = self.toasts.first() {
            let left = TOAST_TTL.saturating_sub(now.duration_since(t.at));
            wait = Some(wait.map_or(left, |w| w.min(left)));
        }
        wait
    }

    /// Whether `workspace` is the open workspace's id. Results of jobs
    /// started for a workspace that has since been closed are dropped.
    fn is_current(&self, workspace: u64) -> bool {
        let current = self.workspace.as_ref().is_some_and(|w| w.id == workspace);
        if !current {
            tracing::debug!(workspace, "dropped a result for a closed workspace");
        }
        current
    }

    /// Handles one background event.
    pub fn handle_event(&mut self, ev: AppEvent) {
        if let Some(workspace) = ev.workspace()
            && !self.is_current(workspace)
        {
            return;
        }
        match ev {
            AppEvent::DockerStatus(s) => self.docker = DockerBadge::Known(s),
            AppEvent::RecentProbed(results) => {
                for (path, info) in results {
                    match info {
                        Some(info) => self.recent_probe.results.insert(path, info),
                        None => self.recent_probe.results.remove(&path),
                    };
                }
                self.recent_probe.done = true;
            }
            AppEvent::Opened { path, result } => self.on_opened(path, result),
            AppEvent::Inspected { result, .. } => self.on_inspected(result),
            AppEvent::BuildProgress { id, progress } => {
                if let Some(run) = self
                    .workspace
                    .as_mut()
                    .and_then(|w| w.build.running.as_mut())
                    .filter(|r| r.id == id)
                {
                    run.progress = Some(progress);
                }
            }
            AppEvent::BuildFinished { id, outcome } => self.on_build_finished(id, outcome),
            AppEvent::FirstBuildSaved { id, result, .. } => self.on_first_build_saved(id, result),
            AppEvent::UpdatePrepared {
                id, result, lint, ..
            } => self.on_update_prepared(id, result, lint),
            AppEvent::UpdateApplied { result, .. } => self.on_update_applied(result),
            AppEvent::ScratchBuilt { id, result, .. } => self.on_scratch_built(id, result),
            AppEvent::DbmlParsed {
                job,
                generation,
                result,
                ..
            } => self.on_dbml_parsed(job, generation, result),
            AppEvent::DbmlFile { event, .. } => self.on_dbml_file(event),
            AppEvent::MirrorChecked { result, .. } => self.on_mirror_checked(result),
            AppEvent::Watch(w) => self.on_watch(w),
            AppEvent::DiagramSaved { doc, result, .. } => self.on_saved(*doc, result),
            AppEvent::FocusLaidOut {
                session, positions, ..
            } => self.on_focus_laid_out(session, positions),
            AppEvent::ArrangeReady {
                generation,
                label,
                viewpoint,
                result,
                ..
            } => match result {
                // Made for another canvas: switching canvas discarded it.
                _ if self.workspace.as_ref().is_some_and(|w| match &viewpoint {
                    None => !w.surface.is_whole(),
                    Some(id) => w.surface.viewpoint() != Some(id.as_str()),
                }) => {}
                _ if self
                    .workspace
                    .as_ref()
                    .is_some_and(|w| w.generation != generation) =>
                {
                    self.toast("The diagram changed while arranging; arrange again.");
                }
                Ok(r) if !r.is_empty() => {
                    self.arrange = Some(ArrangePreview {
                        generation,
                        label,
                        positions: r.positions,
                        areas: Vec::new(),
                    });
                    // It replaced an AI arrangement the panel was showing.
                    self.ai_intent(super::ai_panel::Intent::PreviewClosed);
                }
                Ok(_) => self.toast("Nothing to arrange"),
                Err(e) => self.toast(format!("Arrange failed: {e}")),
            },
            AppEvent::Git { workspace, status } => self.on_git_status(workspace, status),
            AppEvent::GitBranches { workspace, places } => self.on_git_branches(workspace, places),
            AppEvent::BranchSwitched {
                workspace,
                branch,
                result,
            } => self.on_branch_switched(workspace, branch, result),
            AppEvent::Provenance { job, result, .. } => self.on_provenance(job, result),
            AppEvent::Commits { job, result, .. } => self.on_commits(job, result),
            AppEvent::LintChecked {
                revision,
                dialect,
                findings,
                ..
            } => self.on_lint_checked(revision, dialect, findings),
            AppEvent::Review { job, event, .. } => self.on_review_event(job, event),
            AppEvent::AiProviders(list) => {
                for p in &list {
                    if let Some(b) = &p.binary {
                        self.prefs
                            .ai
                            .resolved_paths
                            .insert(p.provider.id().to_string(), b.clone());
                    }
                }
                self.prefs_dirty = true;
                self.ai_providers = Some(list);
                self.on_ai_providers_updated();
            }
            AppEvent::Ai(e) => self.on_ai_event(e),
            AppEvent::Export(e) => self.on_export_event(e),
            AppEvent::Notice(t) => self.toast(t),
            AppEvent::Select(q) => self.dispatch(UiAction::SelectTable(q)),
        }
        // The inspector closes when a rebuild took its table away.
        self.sync_history();
        self.sync_review();
        self.prune_selection();
        self.sync_surface();
        self.refresh_lint();
    }

    /// Starts a lint check off the UI thread when the shown schema or
    /// dialect changed since the last one was started (KTD2). Runs after
    /// every event and every tick; it does nothing while they are the same.
    pub fn refresh_lint(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let (Some(schema), Some(dialect)) = (ws.schema.as_ref(), ws.dialect()) else {
            return;
        };
        let key = (ws.schema_revision, dialect);
        if ws.derived.lint.requested == Some(key) {
            return;
        }
        ws.derived.lint.requested = Some(key);
        let schema = schema.clone();
        let workspace = ws.id;
        self.spawn_job(move || AppEvent::LintChecked {
            workspace,
            revision: key.0,
            dialect,
            findings: Arc::new(sh_lint::check(&schema, dialect)),
        });
    }

    fn on_lint_checked(
        &mut self,
        revision: u64,
        dialect: Dialect,
        findings: Arc<Vec<sh_lint::Finding>>,
    ) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        if ws.derived.lint.requested != Some((revision, dialect)) {
            tracing::debug!(revision, "dropped a superseded lint result");
            return;
        }
        ws.derived.lint.raw = Some((revision, dialect, findings));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_summary_leaves_out_unknown_parts() {
        let mut info = RecentInfo {
            name: "shop".into(),
            dialect: Some(Dialect::PostgreSql),
            adapter: "dbmate",
            files: Some(7),
        };
        assert_eq!(info.summary(), "PostgreSQL · dbmate · 7 files");
        info.files = Some(1);
        assert_eq!(info.summary(), "PostgreSQL · dbmate · 1 file");
        info.dialect = None;
        info.files = None;
        assert_eq!(info.summary(), "dbmate");
    }

    #[test]
    fn migration_file_names_split_into_timestamp_and_name() {
        let split = |f: &str| split_migration_file_name(f);
        assert_eq!(
            split("20240105090100_create_users.sql"),
            (Some("5 Jan 2024, 09:01".into()), "create_users".into())
        );
        assert_eq!(
            split("202312312359_last.sql"),
            (Some("31 Dec 2023, 23:59".into()), "last".into())
        );
        assert_eq!(
            split("001-init.up.sql"),
            (Some("001".into()), "init".into())
        );
        // Not a date: shown as written.
        assert_eq!(
            split("20241399000000_bad_month.sql"),
            (Some("20241399000000".into()), "bad_month".into())
        );
        assert_eq!(split("schema.sql"), (None, "schema".into()));
        assert_eq!(split("0042.sql"), (Some("0042".into()), "0042".into()));
    }

    #[test]
    fn short_names_drop_the_default_schema_only() {
        let pg = Some(Dialect::PostgreSql);
        assert_eq!(
            short_name(&QualifiedName::new("public", "users"), pg),
            "users"
        );
        assert_eq!(
            short_name(&QualifiedName::new("sales", "orders"), pg),
            "sales.orders"
        );
        assert_eq!(
            short_name(&QualifiedName::new("public", "my table"), pg),
            "\"my table\""
        );
        assert_eq!(
            short_name(&QualifiedName::unqualified("books"), None),
            "books"
        );
    }

    #[test]
    fn provenance_summaries_name_what_each_file_did() {
        let data = ProvenanceData::compute(
            [
                (
                    "1_a.sql",
                    "CREATE TABLE a (id int); CREATE TABLE b (id int);",
                ),
                ("2_b.sql", "ALTER TABLE a ADD COLUMN x int; DROP TABLE b;"),
                ("3_c.sql", "CREATE TABL oops;"),
                ("4_d.sql", "INSERT INTO a VALUES (1, 2);"),
            ],
            Dialect::PostgreSql,
        );
        let summaries: Vec<&str> = data.files.iter().map(|f| f.summary.as_str()).collect();
        assert_eq!(
            summaries,
            [
                "Creates a, b",
                "Alters a · drops b",
                "No table changes",
                "No table changes"
            ]
        );
        assert_eq!(data.failed_files(), ["3_c.sql"]);
        let (unit, file) = data.created_in(&QualifiedName::new("public", "a")).unwrap();
        assert_eq!((unit, file.name.as_str()), (0, "a"));
        assert!(
            data.created_in(&QualifiedName::new("public", "b"))
                .is_none()
        );
    }

    #[test]
    fn docker_badge_offers_retry_only_when_known_and_not_ready() {
        assert!(!DockerBadge::Checking.is_unavailable());
        let not_running = DockerBadge::Known(EngineStatus::NotRunning {
            detail: "no answer".into(),
        });
        assert!(not_running.is_unavailable());
        assert_eq!(not_running.label(), "Docker is not running");
    }
}
