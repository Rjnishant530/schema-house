//! Schema history (history plan U5): a read-only overlay that shows the
//! diagram as it stood after one replayed migration (KTD5).
//!
//! The session holds its own `Arc<ProvenanceData>`, the step (unit index and
//! `MigrationUnit::id`, KTD12) and a built [`StepView`] with its own canvas
//! generation (KTD7). The live `schema`, `doc`, undo history and autosave
//! are never swapped: display code reads [`Workspace::shown`], write paths
//! keep reading the live fields, and [`Workspace::read_only`] is true for
//! the whole session, so every existing edit guard covers it.
//!
//! Interplay with the rest of the workspace:
//! - Canvas surfaces: history is drawn on the whole-diagram canvas. Opening
//!   it from a viewpoint shows the whole diagram and exit returns to the
//!   viewpoint (when it still exists); over a focus or path session it is
//!   refused ([`CLOSE_SESSION_FIRST`]), because leaving a session drops it.
//!   No surface can be opened while history is shown.
//! - Lint: findings keep describing the live schema (the background check
//!   keys on the live schema revision, which history never changes). The
//!   canvas shows no finding markers and ignores the findings filter while
//!   a step is shown, and the inspector leaves out the Findings section.
//! - Autosave (KTD15): paused for the whole session; pending edits save
//!   after exit. History can't open while a save is in flight.
//! - Builds (KTD14): history can't open while a build runs, closes when a
//!   build actually starts (after its gates), and holds builds that would
//!   start without a click (A5) until it closes.
//!
//! Commit context (U8, KTD9): once provenance is ready and the git chip
//! found a repository, one background read through the shared hardened
//! reader ([`super::services::GitProbe::added_in`], EXT-1) finds the commit
//! that added each replayed migration file. It is cached on the workspace
//! per file list and HEAD commit, cleaned for display, and shown in the
//! Migrations tab, origin lines and the history bar. Any failure hides it;
//! nothing from it is written, logged or sent to AI (R16).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Frame, Layout, Margin, Rect, RichText, Sense, Stroke, Ui, vec2};
use sh_model::{DiagramDoc, QualifiedName, SchemaModel};
use sh_pipeline::canonical_placer;
use sh_project::{AddedCommit, GitReadError, layout_missing};

use super::actions::UiAction;
use super::canvas_surface::Surface;
use super::command_registry::CommandId;
use super::events::AppEvent;
use super::fonts;
use super::prefs::display_path;
use super::services::GitProbe;
use super::state::{
    AppState, CanvasRequest, ProvenanceData, ProvenanceStatus, RightPanel, Source, Workspace,
};
use super::theme;
use super::toolbar::{self, FrameButton, Look, registry_button, tokens};
use crate::canvas::ChangeMarks;

/// Why pasted SQL and DBML documents offer no history (R2).
pub const NO_HISTORY_PASTED: &str = "Pasted SQL and DBML documents have no migration history.";
/// A project whose shown diagram was built from no migration files.
pub const NO_MIGRATION_FILES: &str = "This project has no migration files to step through.";
/// The provenance job has not answered yet.
pub const HISTORY_LOADING: &str = "The migrations are still being read.";
/// No diagram has been built from the migrations yet.
pub const NOT_BUILT: &str = "Build the diagram first.";
/// The migration files could not be read.
pub const HISTORY_UNAVAILABLE: &str = "The migrations could not be read.";
/// KTD14: never entered while a build runs.
pub const BUILD_RUNNING: &str = super::command_registry::BUILD_RUNNING;
/// KTD15: never entered while a layout save is in flight.
pub const SAVING_LAYOUT: &str = "Saving the layout…";
/// Leaving a focus or path session drops it, so history waits for it.
pub const CLOSE_SESSION_FIRST: &str = "Close the focus or path first.";
/// Why edits, saves, exports, arranges and AI requests are off (R4, A7).
pub const READ_ONLY: &str = "Schema history is read-only. Exit history to change the diagram.";
/// The step commands outside history (KTD11).
pub const HISTORY_FIRST: &str = "Open schema history first";
/// KTD13: the new provenance result failed or has no migrations.
pub const HISTORY_FAILED: &str = "Schema history closed: the migrations could not be read.";
/// "Exit history" outside history (KTD11).
pub const NOT_IN_HISTORY: &str = "Schema history is not open.";
/// "Previous migration" at the first step.
pub const FIRST_STEP: &str = "This is the first migration.";
/// "Next migration" at the last step.
pub const LAST_STEP: &str = "This is the last migration.";
/// The history bar's label for every step (R3).
pub const PARSED_NOT_EXECUTED: &str = "Parsed, not executed";
/// R18: the shown step's migration has statements the parser could not
/// read.
pub const PARTLY_UNPARSED: &str = "Partly unparsed";
/// R18: an earlier migration has statements the parser could not read.
pub const MAY_BE_INCOMPLETE: &str = "May be incomplete";
/// A10: the last step of a diagram that was never executed.
pub const NOT_COMPARED: &str = "No executed build to compare";

/// The history bar's step name (R3): "After 0004_orders.sql · 4 of 7".
/// `step` is the unit index.
pub fn step_title(file: &str, step: usize, count: usize) -> String {
    format!("After {file} · {} of {count}", step + 1)
}

/// The history bar's count of tables the step dropped (R8): "3 dropped".
pub fn dropped_label(n: usize) -> String {
    format!("{n} dropped")
}

/// The history bar's count of tables that differ from the executed build
/// (R19): "1 differs" / "3 differ".
pub fn differs_label(n: usize) -> String {
    if n == 1 {
        "1 differs".to_string()
    } else {
        format!("{n} differ")
    }
}

/// R19 (AE6): "1 table differs from the database build: job_queue".
pub fn divergence_text(tables: &[QualifiedName]) -> String {
    let names: Vec<String> = tables.iter().map(ToString::to_string).collect();
    let head = if tables.len() == 1 {
        "1 table differs".to_string()
    } else {
        format!("{} tables differ", tables.len())
    };
    format!("{head} from the database build: {}", names.join(", "))
}

/// R18: the files up to the shown step with statements the parser could
/// not read.
pub fn unparsed_text(files: &[&str]) -> String {
    format!("Statements the parser could not read: {}", files.join(", "))
}

/// KTD13: the new provenance result no longer replays the shown unit.
pub fn unit_gone(file: &str) -> String {
    format!("Schema history closed: {file} is no longer part of the diagram.")
}

/// Step views draw their canvas generation from here: the high bit keeps
/// them apart from every workspace generation (which count up from 1).
static NEXT_STEP_GENERATION: AtomicU64 = AtomicU64::new(1 << 63);

fn next_step_generation() -> u64 {
    NEXT_STEP_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// What one step did (R8), for the canvas marks and the history bar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepMarks {
    /// Tables the step created (names after the step).
    pub created: BTreeSet<QualifiedName>,
    /// Tables the step altered (names after the step).
    pub altered: BTreeSet<QualifiedName>,
    /// Tables the step dropped (names before the step).
    pub dropped: BTreeSet<QualifiedName>,
    /// Per table (name after the step), the columns it added.
    pub columns_added: BTreeMap<QualifiedName, BTreeSet<String>>,
    /// Per table (name after the step), the columns it renamed or changed.
    pub columns_changed: BTreeMap<QualifiedName, BTreeSet<String>>,
}

impl StepMarks {
    fn of(data: &ProvenanceData, step: usize) -> Self {
        let Some(u) = data.provenance.units.get(step) else {
            return StepMarks::default();
        };
        StepMarks {
            created: u.created.clone(),
            altered: u.altered.clone(),
            dropped: u.dropped.clone(),
            columns_added: u.columns_added.clone(),
            columns_changed: u.columns_changed.clone(),
        }
    }

    /// Whether `table` carries a table mark (created or altered).
    pub fn is_marked(&self, table: &QualifiedName) -> bool {
        self.created.contains(table) || self.altered.contains(table)
    }

    /// The canvas's view of the marks.
    pub fn changes(&self) -> ChangeMarks<'_> {
        ChangeMarks {
            created: &self.created,
            altered: &self.altered,
            columns_added: &self.columns_added,
            columns_changed: &self.columns_changed,
        }
    }
}

/// What the shown step did to one table (R9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepChange {
    /// The step created the table.
    Created,
    /// The step altered it: the rebuild preview's lines (renames first).
    Altered(Vec<String>),
    /// The step left it alone.
    Unchanged,
}

/// The diagram after one step: display only, never saved (KTD6).
#[derive(Debug, Clone)]
pub struct StepView {
    /// The tables and views that existed after the step (R7).
    pub schema: SchemaModel,
    /// The live layout re-keyed to the step's names, missing tables placed
    /// with the canonical placer; areas kept, notes and viewpoints left out
    /// (A6).
    pub doc: DiagramDoc,
    /// This view's canvas generation (KTD7).
    pub generation: u64,
    /// The identity of every table in `schema` (an index into
    /// `Provenance::identities`).
    pub identities: BTreeMap<QualifiedName, usize>,
    pub marks: StepMarks,
    /// The live generation the view was built from (KTD13: an external
    /// layout reload rebuilds it).
    live_generation: u64,
}

/// R19: how the replay's last step differs from the executed build.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Divergence {
    /// Tables and views present on one side only, and tables whose column
    /// names differ, in name order.
    pub tables: Vec<QualifiedName>,
}

/// An open schema history session (KTD5).
#[derive(Debug)]
pub struct HistorySession {
    data: Arc<ProvenanceData>,
    step: usize,
    unit_id: String,
    view: StepView,
    /// `None` when the shown schema is not an executed build (A10).
    divergence: Option<Divergence>,
    /// The whole canvas's view on entry (filled in by the app, KTD7).
    saved_view: Option<Rect>,
    saved_selection: Vec<QualifiedName>,
    saved_inspected: Option<QualifiedName>,
    /// The viewpoint shown on entry, shown again on exit.
    saved_viewpoint: Option<String>,
    /// A build that would have started without a click was held (A5).
    held_build: bool,
    /// The last [`HistorySession::step_change`] answer, with the table and
    /// view generation it was for.
    step_change_memo: Mutex<Option<(QualifiedName, u64, StepChange)>>,
}

impl HistorySession {
    /// The provenance result the steps come from.
    pub fn data(&self) -> &Arc<ProvenanceData> {
        &self.data
    }

    /// The shown step: an index into `provenance.units`.
    pub fn step(&self) -> usize {
        self.step
    }

    /// How many steps there are.
    pub fn step_count(&self) -> usize {
        self.data.provenance.units.len()
    }

    /// The shown step's `MigrationUnit::id` (KTD12).
    pub fn unit_id(&self) -> &str {
        &self.unit_id
    }

    /// The shown step's file on disk (empty when not recorded).
    pub fn source_path(&self) -> &Path {
        self.data
            .sources
            .get(self.step)
            .map_or(Path::new(""), |s| s.path.as_path())
    }

    pub fn view(&self) -> &StepView {
        &self.view
    }

    /// R19, computed once per session and provenance result (KTD10).
    pub fn divergence(&self) -> Option<&Divergence> {
        self.divergence.as_ref()
    }

    /// The whole canvas's view saved on entry (KTD7).
    pub fn saved_view(&self) -> Option<Rect> {
        self.saved_view
    }

    pub(crate) fn set_saved_view(&mut self, rect: Rect) {
        self.saved_view = Some(rect);
    }

    /// What the shown step did to `table` (its name at the step), in the
    /// rebuild diff preview's wording (R9): a table rename, then column
    /// renames, then the definition changes.
    pub fn step_change(&self, table: &QualifiedName) -> StepChange {
        let generation = self.view.generation;
        let mut memo = self
            .step_change_memo
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((t, g, change)) = memo.as_ref()
            && *g == generation
            && t == table
        {
            return change.clone();
        }
        let change = self.compute_step_change(table);
        *memo = Some((table.clone(), generation, change.clone()));
        change
    }

    fn compute_step_change(&self, table: &QualifiedName) -> StepChange {
        let marks = &self.view.marks;
        if marks.created.contains(table) {
            return StepChange::Created;
        }
        if !marks.altered.contains(table) {
            return StepChange::Unchanged;
        }
        let provenance = &self.data.provenance;
        let (Some(&id), Some(now)) = (
            self.view.identities.get(table),
            self.view.schema.tables.get(table),
        ) else {
            return StepChange::Unchanged;
        };
        let Some(mut before) = provenance.table_before(self.step, id) else {
            return StepChange::Unchanged;
        };
        let mut lines = Vec::new();
        if before.name != *table {
            lines.push(sh_model::table_rename_line(&before.name, table));
        }
        if let Some(renames) = provenance
            .units
            .get(self.step)
            .and_then(|u| u.column_renames.get(table))
        {
            for (old, new) in renames {
                lines.push(sh_model::column_rename_line(table, old, new));
            }
        }
        before.normalize();
        lines.extend(sh_model::diff_table(&before, now).summary_lines());
        StepChange::Altered(lines)
    }

    /// The shown step's file name.
    pub fn file_name(&self) -> String {
        self.data
            .files
            .get(self.step)
            .map_or_else(|| self.unit_id.clone(), |f| f.file_name.clone())
    }
}

/// The step view after `step`, from the live layout `live` (KTD6). Tables
/// that still exist (followed through renames) keep their live position,
/// colour and area under their step name; the others are placed by the
/// canonical placer, the same way each time. Tables the step created or
/// altered are always shown, and a collapsed one with column marks is
/// expanded, so R8's marks are never invisible.
pub fn build_view(
    data: &ProvenanceData,
    step: usize,
    live: &DiagramDoc,
    live_generation: u64,
) -> StepView {
    let state = data.provenance.state_after(step);
    let marks = StepMarks::of(data, step);
    let identities = &data.provenance.identities;
    let mut doc = DiagramDoc {
        source: live.source.clone(),
        lint: live.lint.clone(),
        schemas: live.schemas.clone(),
        tables: BTreeMap::new(),
        areas: live.areas.clone(),
        notes: BTreeMap::new(),
        viewpoints: BTreeMap::new(),
    };
    for (name, id) in &state.identities {
        let layout = identities
            .get(*id)
            .and_then(|i| i.final_name())
            .and_then(|f| live.tables.get(f));
        if let Some(l) = layout {
            doc.tables.insert(name.clone(), l.clone());
        }
    }
    let mut doc = layout_missing(&doc, &state.schema, &canonical_placer());
    for (name, layout) in doc.tables.iter_mut() {
        if marks.is_marked(name) {
            layout.hidden = false;
        }
        let column_marks =
            marks.columns_added.contains_key(name) || marks.columns_changed.contains_key(name);
        if column_marks {
            layout.collapsed = false;
        }
    }
    // A hidden schema stays hidden, except for the tables the step marked.
    let hidden: Vec<String> = doc
        .schemas
        .iter()
        .filter(|(schema, l)| {
            l.hidden
                && marks
                    .created
                    .iter()
                    .chain(&marks.altered)
                    .any(|q| q.schema == **schema)
        })
        .map(|(schema, _)| schema.clone())
        .collect();
    for schema in hidden {
        if let Some(l) = doc.schemas.get_mut(&schema) {
            l.hidden = false;
        }
        for (name, layout) in doc.tables.iter_mut() {
            if name.schema == schema && !marks.is_marked(name) {
                layout.hidden = true;
            }
        }
    }
    StepView {
        schema: state.schema,
        doc,
        generation: next_step_generation(),
        identities: state.identities,
        marks,
        live_generation,
    }
}

/// R19 (KTD10): the replay's last step against the executed schema `live`,
/// by name; tables also by column names, views by name only.
pub fn divergence(data: &ProvenanceData, live: &SchemaModel) -> Divergence {
    let last = data.provenance.units.len().saturating_sub(1);
    divergence_between(&data.provenance.state_after(last).schema, live)
}

/// [`divergence`] with the replay's last step `replay` already folded.
fn divergence_between(replay: &SchemaModel, live: &SchemaModel) -> Divergence {
    let names: BTreeSet<&QualifiedName> = replay.tables.keys().chain(live.tables.keys()).collect();
    let tables = names
        .into_iter()
        .filter(
            |name| match (replay.tables.get(*name), live.tables.get(*name)) {
                (Some(a), Some(b)) => {
                    if a.is_view() || b.is_view() {
                        a.is_view() != b.is_view()
                    } else {
                        column_names(a) != column_names(b)
                    }
                }
                _ => true,
            },
        )
        .cloned()
        .collect();
    Divergence { tables }
}

fn column_names(t: &sh_model::Table) -> BTreeSet<&str> {
    t.columns.iter().map(|c| c.name.as_str()).collect()
}

/// Whether `action` changes the diagram, its files or the canvas surface,
/// which history refuses (R4, A7, KTD5).
pub(crate) fn refused(action: &UiAction) -> bool {
    matches!(
        action,
        UiAction::Undo
            | UiAction::Redo
            | UiAction::SaveNow
            | UiAction::SaveParseOnly
            | UiAction::Arrange(_)
            | UiAction::ApplyArrangement
            | UiAction::AiArrange
            | UiAction::AiExportDdl(_)
            | UiAction::OpenExport
            | UiAction::AddNote
            | UiAction::Doc(_)
            | UiAction::CanvasDoc(_)
            | UiAction::FocusOn(_)
            | UiAction::FocusSelected
            | UiAction::PickFocusTable
            | UiAction::SetFocus(_)
            | UiAction::FindPath { .. }
            | UiAction::FindPathFrom(_)
            | UiAction::SetPath(_)
            | UiAction::AvoidInPath(_)
            | UiAction::OpenViewpoint(_)
            | UiAction::AddToCanvas(_)
            | UiAction::FollowRelations(_)
            | UiAction::RemoveFromCanvas(_)
            | UiAction::PickTableToAdd
            | UiAction::ConfirmAddToCanvas(_)
            | UiAction::SaveSessionAsViewpoint
            | UiAction::NewViewpointFromSelection(_)
            | UiAction::RenameViewpoint(_)
            | UiAction::DeleteViewpoint(_)
            | UiAction::UndoDeleteViewpoint(_)
            | UiAction::SubmitViewpointName(_)
    )
}

/// `names` (at the step `from` shows, or live when `from` is `None`)
/// followed through identity to their names at `step` (KTD8). Tables that
/// did not exist at `step` are left out.
fn follow(
    data: &ProvenanceData,
    from: Option<&StepView>,
    names: &[QualifiedName],
    step: usize,
) -> Vec<QualifiedName> {
    names
        .iter()
        .filter_map(|name| follow_one(data, from, name, step))
        .collect()
}

/// [`follow`] for one name.
fn follow_one(
    data: &ProvenanceData,
    from: Option<&StepView>,
    name: &QualifiedName,
    step: usize,
) -> Option<QualifiedName> {
    let identities = &data.provenance.identities;
    let id = match from {
        Some(view) => view.identities.get(name).copied(),
        None => identities.iter().position(|i| i.final_name() == Some(name)),
    }?;
    identities.get(id)?.name_at(step).cloned()
}

impl AppState {
    /// Why schema history can't open now (KTD14, KTD15, R2), or `None`.
    pub fn history_entry_reason(&self) -> Option<&'static str> {
        let ws = self.workspace.as_ref()?;
        match &ws.source {
            Source::Scratch(_) => return Some(NO_HISTORY_PASTED),
            Source::Project(_) => {}
        }
        if ws.in_review() {
            return Some(super::review::REVIEW_OPEN);
        }
        if ws.build.is_busy() {
            return Some(BUILD_RUNNING);
        }
        if ws.autosave.in_flight() {
            return Some(SAVING_LAYOUT);
        }
        if matches!(ws.surface, Surface::Session(_)) {
            return Some(CLOSE_SESSION_FIRST);
        }
        match &ws.provenance {
            ProvenanceStatus::Ready(d) if d.provenance.units.is_empty() => Some(NO_MIGRATION_FILES),
            ProvenanceStatus::Ready(_) if !ws.has_diagram() => Some(NOT_BUILT),
            ProvenanceStatus::Ready(_) => None,
            ProvenanceStatus::Loading => Some(HISTORY_LOADING),
            ProvenanceStatus::Idle => Some(NOT_BUILT),
            ProvenanceStatus::Failed(_) => Some(HISTORY_UNAVAILABLE),
            ProvenanceStatus::NotApplicable => Some(NO_MIGRATION_FILES),
        }
    }

    /// Whether a schema history session is open.
    pub fn in_history(&self) -> bool {
        self.workspace.as_ref().is_some_and(Workspace::in_history)
    }

    /// Opens history after unit `unit` (`None` = the last), or jumps there
    /// when history is open (R1, R6). Refused with a toast when
    /// [`AppState::history_entry_reason`] says so.
    pub(crate) fn open_history(&mut self, unit: Option<usize>) {
        if self.in_history() {
            let last = self.history_session().map_or(0, |h| h.step_count() - 1);
            self.jump_history(unit.unwrap_or(last));
            if let Some(step) = self.history_session().map(HistorySession::step) {
                self.dispatch(UiAction::RevealMigration(step));
            }
            return;
        }
        if let Some(reason) = self.history_entry_reason() {
            self.toast(reason);
            // An origin link still shows its file, as it did before
            // history existed.
            let listed = self.workspace.as_ref().is_some_and(|w| {
                matches!(&w.provenance, ProvenanceStatus::Ready(d)
                    if unit.is_some_and(|u| u < d.files.len()))
            });
            if let Some(unit) = unit.filter(|_| listed) {
                self.dispatch(UiAction::RevealMigration(unit));
            }
            return;
        }
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let ProvenanceStatus::Ready(data) = &ws.provenance else {
            return;
        };
        let data = data.clone();
        let count = data.provenance.units.len();
        let step = unit.unwrap_or(count - 1);
        if step >= count {
            return;
        }
        // History is drawn on the whole diagram; a viewpoint comes back on
        // exit. An arrangement preview was made for the live layout.
        let saved_viewpoint = ws.surface.viewpoint().map(str::to_string);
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
        let (Some(live_doc), Some(_)) = (ws.doc.as_ref(), ws.schema.as_ref()) else {
            return;
        };
        let view = build_view(&data, step, live_doc, ws.generation);
        let divergence = ws.history_divergence(&data, step, &view);
        let selection = follow(&data, None, &saved_selection, step);
        let inspected = saved_inspected
            .as_ref()
            .and_then(|q| follow_one(&data, None, q, step));
        let unit_id = data.unit_id(step).unwrap_or_default().to_string();
        ws.schema_history = Some(Box::new(HistorySession {
            data,
            step,
            unit_id,
            view,
            divergence,
            saved_view: None,
            saved_selection,
            saved_inspected,
            saved_viewpoint,
            held_build: false,
            step_change_memo: Mutex::default(),
        }));
        self.sidebar.selected = inspected;
        self.sidebar.inspector_draft = None;
        self.right_panel = RightPanel::Inspector;
        self.canvas_requests.push(CanvasRequest::SaveHistoryView);
        self.canvas_requests
            .push(CanvasRequest::SelectMany(selection));
        // The step's row, highlighted and scrolled to (U6).
        self.dispatch(UiAction::RevealMigration(step));
    }

    /// Moves the open history to `unit` (R6), keeping the viewport. The
    /// selection follows identity (KTD8).
    fn jump_history(&mut self, unit: usize) {
        let selection: Vec<QualifiedName> = self.canvas_selection.iter().cloned().collect();
        let inspected = self.sidebar.selected.clone();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let (Some(live), generation) = (ws.doc.as_ref(), ws.generation) else {
            return;
        };
        let Some(h) = ws.schema_history.as_deref_mut() else {
            return;
        };
        if unit >= h.step_count() || unit == h.step {
            return;
        }
        let view = build_view(&h.data, unit, live, generation);
        let selection = follow(&h.data, Some(&h.view), &selection, unit);
        let inspected = inspected.and_then(|q| follow_one(&h.data, Some(&h.view), &q, unit));
        h.unit_id = h.data.unit_id(unit).unwrap_or_default().to_string();
        h.step = unit;
        h.view = view;
        self.sidebar.migration = Some(unit);
        self.sidebar.reveal_migration = Some(unit);
        self.sidebar.selected = inspected;
        self.sidebar.inspector_draft = None;
        self.canvas_requests
            .push(CanvasRequest::SelectMany(selection));
    }

    /// One migration back or forward (R6); nothing past either end.
    pub(crate) fn step_history(&mut self, forward: bool) {
        let Some(step) = self.history_session().map(HistorySession::step) else {
            self.toast(HISTORY_FIRST);
            return;
        };
        let target = if forward {
            step.checked_add(1)
        } else {
            step.checked_sub(1)
        };
        if let Some(t) = target {
            self.jump_history(t);
        }
    }

    /// Leaves history (R3): the live diagram returns with the view and the
    /// selection saved on entry (a saved table no longer in the live schema
    /// is dropped, KTD7), the viewpoint shown on entry comes back, and a
    /// held build runs (A5). Nothing is bumped or fenced.
    pub(crate) fn exit_history(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(h) = ws.schema_history.take() else {
            return;
        };
        let live = |q: &QualifiedName| ws.schema.as_ref().is_some_and(|s| s.tables.contains_key(q));
        let selection: Vec<QualifiedName> = h
            .saved_selection
            .iter()
            .filter(|q| live(q))
            .cloned()
            .collect();
        let inspected = h.saved_inspected.filter(|q| live(q));
        let viewpoint = h.saved_viewpoint.filter(|id| ws.viewpoint(id).is_some());
        if let Some(id) = viewpoint {
            self.set_surface(Surface::Viewpoint(id));
        }
        if let Some(rect) = h.saved_view {
            self.canvas_requests.push(CanvasRequest::RestoreView(rect));
        }
        self.sidebar.selected = inspected;
        self.sidebar.inspector_draft = None;
        self.sidebar.migration = None;
        self.canvas_requests
            .push(CanvasRequest::SelectMany(selection));
        if h.held_build {
            self.inspect(false);
        }
    }

    pub(crate) fn history_session(&self) -> Option<&HistorySession> {
        self.workspace.as_ref()?.schema_history.as_deref()
    }

    /// Holds a build that would start without a click while history is
    /// open (A5); true when it was held.
    pub(crate) fn hold_build_in_history(&mut self) -> bool {
        match self
            .workspace
            .as_mut()
            .and_then(|w| w.schema_history.as_deref_mut())
        {
            Some(h) => {
                h.held_build = true;
                true
            }
            None => false,
        }
    }

    /// Keeps the open history consistent with the live workspace; cheap
    /// when nothing changed, so it runs after every event and tick. A new
    /// live layout (external reload) rebuilds the step view (KTD13); a
    /// workspace without a diagram leaves history.
    pub(crate) fn sync_history(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let generation = ws.generation;
        let Some(h) = ws.schema_history.as_deref_mut() else {
            return;
        };
        if h.view.live_generation == generation {
            return;
        }
        match ws.doc.as_ref() {
            Some(live) if ws.schema.is_some() => {
                h.view = build_view(&h.data, h.step, live, generation);
            }
            _ => self.exit_history(),
        }
    }

    /// KTD13: a new provenance result moves the open history to the same
    /// unit id and rebuilds its view; history closes with a toast when the
    /// unit is no longer replayed or the result failed. A result still
    /// loading changes nothing.
    pub(crate) fn reanchor_history(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(h) = ws.schema_history.as_deref() else {
            return;
        };
        let data = match &ws.provenance {
            ProvenanceStatus::Loading | ProvenanceStatus::Idle => return,
            ProvenanceStatus::Ready(d) if Arc::ptr_eq(d, &h.data) => return,
            ProvenanceStatus::Ready(d) if !d.provenance.units.is_empty() => d.clone(),
            ProvenanceStatus::Ready(_)
            | ProvenanceStatus::Failed(_)
            | ProvenanceStatus::NotApplicable => {
                self.exit_history();
                self.toast(HISTORY_FAILED);
                return;
            }
        };
        let Some(step) = data.unit_index(&h.unit_id) else {
            let file = h.file_name();
            self.exit_history();
            self.toast(unit_gone(&file));
            return;
        };
        let Some(live) = ws.doc.as_ref() else {
            return;
        };
        let view = build_view(&data, step, live, ws.generation);
        let divergence = ws.history_divergence(&data, step, &view);
        let Some(h) = ws.schema_history.as_deref_mut() else {
            return;
        };
        h.view = view;
        h.divergence = divergence;
        h.step = step;
        h.data = data;
    }
}

impl Workspace {
    /// R19 for a history session on `data` showing `view` (the view after
    /// `step`): `None` when the shown schema is not an executed build
    /// (A10, KTD10).
    fn history_divergence(
        &self,
        data: &ProvenanceData,
        step: usize,
        view: &StepView,
    ) -> Option<Divergence> {
        let executed = !self.not_executed && self.unsaved_parse_only.is_none();
        let live = self.schema.as_ref().filter(|_| executed)?;
        let last = data.provenance.units.len().saturating_sub(1);
        Some(if step == last {
            // The view already holds the last step's schema.
            divergence_between(&view.schema, live)
        } else {
            divergence(data, live)
        })
    }
}

// ------------------------------------------------------------ commit context

/// A replayed migration file git has no adding commit for (KTD9).
pub const NOT_COMMITTED: &str = "Not committed yet";
/// The longest commit author shown (KTD9).
pub const MAX_AUTHOR_CHARS: usize = 80;
/// The longest commit subject shown (KTD9).
pub const MAX_SUBJECT_CHARS: usize = 120;
/// Hover text of every commit line.
pub const COMMIT_HOVER: &str = "The git commit that added this migration file";

/// The commit that added one migration file, cleaned for display (R15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnitCommit {
    Commit {
        short_id: String,
        author: String,
        /// "5 Jan 2024".
        date: String,
        subject: String,
    },
    /// Git has no commit adding the file at its path.
    NotCommitted,
}

impl UnitCommit {
    /// The cleaned commit, or `None` for a shallow-boundary commit: it
    /// "adds" every file it holds, so the real adding commit is unknown.
    pub fn of(c: &AddedCommit) -> Option<Self> {
        (!c.shallow_boundary).then(|| UnitCommit::Commit {
            short_id: clean_text(&c.short_id, 64),
            author: clean_text(&c.author_name, MAX_AUTHOR_CHARS),
            date: display_date(&c.author_date),
            subject: clean_text(&c.subject, MAX_SUBJECT_CHARS),
        })
    }

    /// "a1b2c3d · Jane Doe · 5 Jan 2024 · Add tax region", or "Not
    /// committed yet".
    pub fn text(&self) -> String {
        match self {
            UnitCommit::Commit {
                short_id,
                author,
                date,
                subject,
            } => [short_id, author, date, subject]
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" · "),
            UnitCommit::NotCommitted => NOT_COMMITTED.to_string(),
        }
    }
}

/// The commit of each replayed migration file, by its source path. Files
/// with an unknown commit (shallow boundary, cut-off walk, outside the
/// repository) are absent.
pub type CommitMap = BTreeMap<PathBuf, UnitCommit>;

/// Text from git on one line (KTD9): bidi controls and other control
/// characters removed, whitespace runs folded to one space, cut to `max`
/// characters (the last one an ellipsis).
pub fn clean_text(s: &str, max: usize) -> String {
    let kept: String = s
        .chars()
        .filter(|&c| !is_bidi_control(c) && (c.is_whitespace() || !c.is_control()))
        .collect();
    let line = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        return line;
    }
    let mut cut: String = line.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Git's strict ISO date (`2024-01-05T09:00:00+01:00`) as "5 Jan 2024";
/// empty when it is not one.
fn display_date(iso: &str) -> String {
    let num = |r: std::ops::Range<usize>| iso.get(r).and_then(|s| s.parse::<u32>().ok());
    match (
        num(0..4),
        iso.get(4..5),
        num(5..7),
        iso.get(7..8),
        num(8..10),
    ) {
        (Some(y), Some("-"), Some(m @ 1..=12), Some("-"), Some(d @ 1..=31)) => {
            super::state::short_date(y, m, d)
        }
        _ => String::new(),
    }
}

/// The commit context of the open workspace (KTD9): one batched read per
/// migration file list and HEAD commit. Never written, logged or sent to
/// AI (R16).
#[derive(Debug, Default)]
pub struct CommitContext {
    /// What the shown or running result was read for.
    key: Option<CommitKey>,
    /// The awaited job; older results are dropped.
    job: u64,
    running: bool,
    /// `None` while unknown, outside a repository or after a reader error.
    commits: Option<Arc<CommitMap>>,
    /// [`UnitCommit::text`] of each entry of `commits`, made once per
    /// result.
    texts: BTreeMap<PathBuf, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CommitKey {
    files: Vec<PathBuf>,
    head: Option<String>,
}

impl CommitContext {
    /// A read is running.
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// The id of the last job started.
    pub fn job(&self) -> u64 {
        self.job
    }

    /// The commit that added the file at `path`, when known.
    pub fn get(&self, path: &Path) -> Option<&UnitCommit> {
        self.commits.as_deref()?.get(path)
    }

    /// [`UnitCommit::text`] of the commit that added the file at `path`,
    /// when known.
    pub fn text(&self, path: &Path) -> Option<&str> {
        self.texts.get(path).map(String::as_str)
    }

    /// At least one file's commit context is known.
    pub fn has_any(&self) -> bool {
        self.commits.as_ref().is_some_and(|m| !m.is_empty())
    }

    /// Hides commit context and forgets what it was read for (a running
    /// job's result is dropped).
    fn clear(&mut self) {
        self.key = None;
        self.running = false;
        self.commits = None;
        self.texts.clear();
    }
}

impl Workspace {
    /// The commit that added replayed unit `unit` of `data` (R15), when
    /// commit context is loaded and knows it.
    pub fn unit_commit(&self, data: &ProvenanceData, unit: usize) -> Option<&UnitCommit> {
        self.commits.get(&data.sources.get(unit)?.path)
    }

    /// [`UnitCommit::text`] of [`Workspace::unit_commit`], made once per
    /// commit context result.
    pub fn unit_commit_text(&self, data: &ProvenanceData, unit: usize) -> Option<&str> {
        self.commits.text(&data.sources.get(unit)?.path)
    }
}

/// A source path relative to the repository root, `/`-separated; `None`
/// outside it or when not UTF-8. Runs off the UI thread (it may
/// canonicalize).
fn repo_relative(bound: &Path, path: &Path) -> Option<String> {
    let rel = path
        .strip_prefix(bound)
        .ok()
        .map(Path::to_path_buf)
        .or_else(|| {
            let canonical = |p: &Path| std::fs::canonicalize(p).ok().map(|c| display_path(&c));
            canonical(path)?
                .strip_prefix(canonical(bound)?)
                .ok()
                .map(Path::to_path_buf)
        })?;
    let parts = rel
        .components()
        .map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The reader error's kind, the only thing logged about a failure (R16).
fn error_kind(e: &GitReadError) -> &'static str {
    match e {
        GitReadError::Unavailable(_) => "unavailable",
        GitReadError::InvalidRef(_) => "invalid_ref",
        GitReadError::AmbiguousRef(_) => "ambiguous_ref",
        GitReadError::NotFound => "not_found",
        GitReadError::NotLocal => "not_local",
        GitReadError::TimedOut => "timed_out",
        GitReadError::Cancelled => "cancelled",
        GitReadError::Truncated => "truncated",
        GitReadError::TooLarge(_) => "too_large",
        GitReadError::Failed(_) => "failed",
    }
}

/// The job's body: one `added_in` read over the distinct parent folders of
/// `files` (KTD9, EXT-1), mapped back to the source paths.
fn read_commits(
    probe: &dyn GitProbe,
    bound: &Path,
    root: &Path,
    files: &[PathBuf],
) -> Result<Arc<CommitMap>, &'static str> {
    let rel: Vec<(&PathBuf, String)> = files
        .iter()
        .filter_map(|f| Some((f, repo_relative(bound, f)?)))
        .collect();
    if rel.is_empty() {
        return Ok(Arc::default());
    }
    let folders: BTreeSet<&str> = rel
        .iter()
        .map(|(_, r)| r.rsplit_once('/').map_or("", |(dir, _)| dir))
        .collect();
    let folders: Vec<String> = folders.into_iter().map(str::to_string).collect();
    let wanted: Vec<String> = rel.iter().map(|(_, r)| r.clone()).collect();
    let log = probe
        .added_in(bound, root, &folders, &wanted)
        .map_err(|e| error_kind(&e))?;
    let mut map = CommitMap::new();
    for (path, r) in rel {
        let commit = match log.by_path.get(&r) {
            Some(c) => UnitCommit::of(c),
            // A cut-off walk never reached newer files: unknown.
            None if log.truncated => None,
            None => Some(UnitCommit::NotCommitted),
        };
        if let Some(c) = commit {
            map.insert(path.clone(), c);
        }
    }
    Ok(Arc::new(map))
}

impl AppState {
    /// Reads the commits that added the replayed migration files (KTD9),
    /// once provenance is ready and the git chip found a repository; again
    /// only when the file list or the HEAD commit changes. Outside a
    /// repository, or when provenance failed, commit context is hidden;
    /// while provenance reloads the last result stays.
    pub(crate) fn refresh_commits(&mut self) {
        let head = self.git_repo().map(|r| r.head_commit.clone());
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let data = match &ws.provenance {
            ProvenanceStatus::Ready(data) => data.clone(),
            ProvenanceStatus::Idle | ProvenanceStatus::Loading => return,
            ProvenanceStatus::Failed(_) | ProvenanceStatus::NotApplicable => {
                ws.commits.clear();
                return;
            }
        };
        let (Some(head), Some(p)) = (head, ws.project()) else {
            ws.commits.clear();
            return;
        };
        if data.sources.is_empty() {
            ws.commits.clear();
            return;
        }
        let same = ws.commits.key.as_ref().is_some_and(|k| {
            k.head == head && k.files.iter().eq(data.sources.iter().map(|s| &s.path))
        });
        if same {
            return;
        }
        let key = CommitKey {
            files: data.sources.iter().map(|s| s.path.clone()).collect(),
            head,
        };
        let bound = PathBuf::from(&p.project.key().repo);
        let root = p.project.files().dir().to_path_buf();
        let files = key.files.clone();
        let workspace = ws.id;
        let job = self.next_job_id();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        ws.commits = CommitContext {
            key: Some(key),
            job,
            running: true,
            commits: None,
            texts: BTreeMap::new(),
        };
        let probe = self.services.git.clone();
        self.spawn_job(move || AppEvent::Commits {
            workspace,
            job,
            result: read_commits(&*probe, &bound, &root, &files),
        });
    }

    /// A commit context job finished for the open workspace (results for
    /// another workspace never get here). A reader error hides commit
    /// context and logs its kind only (R16, R17).
    pub(crate) fn on_commits(&mut self, job: u64, result: Result<Arc<CommitMap>, &'static str>) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        if !ws.commits.running || ws.commits.job != job {
            tracing::debug!(job, "dropped a superseded commit context result");
            return;
        }
        ws.commits.running = false;
        ws.commits.commits = match result {
            Ok(map) => Some(map),
            Err(kind) => {
                tracing::debug!(kind, "commit context hidden: the git reader failed");
                None
            }
        };
        ws.commits.texts = ws
            .commits
            .commits
            .iter()
            .flat_map(|m| m.iter())
            .map(|(path, c)| (path.clone(), c.text()))
            .collect();
    }
}

// ------------------------------------------------------------ history bar

/// Height of the bar's detail area before it scrolls.
const DETAILS_HEIGHT: f32 = 140.0;

/// The history bar (R3, A11): under the message bar, above the canvas. One
/// fixed row always holds the step name and "N of M", "Parsed, not
/// executed", the details as counts, and Previous, Next and Exit at its
/// right end, so the controls never leave the screen. A count opens the
/// bounded, scrollable detail area under the row: the tables the step
/// dropped (R8), the unparsed files (R18) and the divergence from the
/// executed build on the last step (R19).
pub fn bar(ui: &mut Ui, state: &AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let Some(h) = state.history_session() else {
        return out;
    };
    let t = tokens(ui, state);
    let data = h.data();
    let step = h.step();
    let last = step + 1 == h.step_count();
    let failed_here = data
        .provenance
        .units
        .get(step)
        .is_some_and(|u| u.parse_failed);
    let incomplete = data.may_be_incomplete(step);
    let dropped = &h.view().marks.dropped;
    let differs = h
        .divergence()
        .filter(|d| last && !d.tables.is_empty())
        .map(|d| d.tables.as_slice());
    let has_details = !dropped.is_empty() || failed_here || incomplete || differs.is_some();
    let open_id = egui::Id::unique("sh-history-details");
    let mut open = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(open_id))
        .unwrap_or(false);
    egui::Panel::top("sh-history-bar")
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
                // Right to left: the controls first, so they always fit.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (id, text, look) in [
                        (CommandId::ExitHistory, "Exit", Look::Outline),
                        (CommandId::NextMigration, "Next", Look::Ghost),
                        (CommandId::PreviousMigration, "Previous", Look::Ghost),
                    ] {
                        out.extend(registry_button(ui, state, t, id, |title| FrameButton {
                            text: Some(text),
                            ..FrameButton::text(title, None, look).height(28.0)
                        }));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let title = step_title(&h.file_name(), step, h.step_count());
                        ui.add(
                            egui::Label::new(
                                RichText::new(title)
                                    .font(fonts::semibold(fonts::BODY_SIZE))
                                    .color(t.text),
                            )
                            .truncate(),
                        )
                        .on_hover_text(h.source_path().display().to_string());
                        ui.label(RichText::new(PARSED_NOT_EXECUTED).color(t.warning))
                            .on_hover_text(
                                "The state after this migration comes from parsing the \
                                 migration files, not from running them.",
                            );
                        if !dropped.is_empty() {
                            chip(
                                ui,
                                t,
                                &mut open,
                                &dropped_label(dropped.len()),
                                t.muted,
                                "Tables this migration dropped",
                            );
                        }
                        if failed_here {
                            chip(
                                ui,
                                t,
                                &mut open,
                                PARTLY_UNPARSED,
                                t.error,
                                "Some statements in this migration could not be parsed.",
                            );
                        }
                        if incomplete {
                            chip(
                                ui,
                                t,
                                &mut open,
                                MAY_BE_INCOMPLETE,
                                t.warning,
                                "An earlier migration has statements that could not be \
                                 parsed.",
                            );
                        }
                        if let Some(tables) = differs {
                            chip(
                                ui,
                                t,
                                &mut open,
                                &differs_label(tables.len()),
                                t.warning,
                                "Tables that differ from the database build",
                            );
                        } else if last && h.divergence().is_none() {
                            ui.label(RichText::new(NOT_COMPARED).color(t.muted));
                        }
                    });
                });
            });
            // The commit that added the step's file (R15).
            if let Some(c) = state
                .workspace
                .as_ref()
                .and_then(|w| w.unit_commit_text(data, step))
            {
                ui.add(egui::Label::new(RichText::new(c).size(12.0).color(t.muted)).truncate())
                    .on_hover_text(COMMIT_HOVER);
            }
            if open && has_details {
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("sh-history-details")
                    .max_height(DETAILS_HEIGHT)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if !dropped.is_empty() {
                            ui.label(
                                RichText::new(dropped_label(dropped.len()))
                                    .font(fonts::semibold(12.0))
                                    .color(t.muted),
                            );
                            for q in dropped {
                                ui.label(q.to_string());
                            }
                        }
                        if failed_here || incomplete {
                            let files = data.failed_files_through(step);
                            ui.label(RichText::new(unparsed_text(&files)).color(t.warning));
                        }
                        if let Some(tables) = differs {
                            ui.label(RichText::new(divergence_text(tables)).color(t.warning));
                        }
                    });
            }
        });
    ui.ctx().data_mut(|d| d.insert_temp(open_id, open));
    out
}

/// A count on the history bar's fixed row: a dot in `ink` and a button
/// that opens or closes the detail area.
fn chip(
    ui: &mut Ui,
    t: &theme::Tokens,
    open: &mut bool,
    text: &str,
    ink: egui::Color32,
    hover: &str,
) {
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(vec2(8.0, 16.0), Sense::hover());
    toolbar::paint_dot(ui.painter(), r.center(), ink);
    let resp = FrameButton::text(text, None, Look::Ghost)
        .height(24.0)
        .pressed(*open)
        .show(ui, t)
        .on_hover_text(hover);
    if resp.clicked() {
        *open = !*open;
    }
}
