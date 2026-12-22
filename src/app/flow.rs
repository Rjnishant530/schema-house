//! The project flow: open →
//! classify → dialect/trust/image gates → build job → first-build save or
//! diff preview → reconcile (an undo fence) → watch → drift → prompts.
//! Conflicts, external edits, pasted SQL and the arrangement preview live
//! here too. Every slow step runs on the tokio runtime and reports back
//! with an [`AppEvent`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use sh_geometry::GeometryStyle;
use sh_layout::LayoutScope;
use sh_model::{AcceptedChanges, DiagramDoc, Dialect, QualifiedName, SchemaModel, WriteOutcome};
use sh_project::{
    BuildError, BuildMode, BuildResult, CancelToken, DbmlApply, DiagramResolution, FileLoad,
    FileWatchEvent, LocalPrefs, OpenOptions, OpenOutcome, ParseOnlyPolicy, Project, ProjectError,
    ProjectState, SCRATCH_SUFFIX, SavedBuild, ScratchSession, UpdatePreview, WatchEvent,
    merge_three_way,
};

use sh_sources::{Detection, SourceFolder};

use sh_pipeline::{
    DBML_FALLBACK_DIALECT, Refusal, canonical_layout, canonical_placer, layout_metrics, render_doc,
};

use crate::canvas::DocCommand;

use super::actions::{DiagramChoice, UiAction};
use super::canvas_surface::FocusSettings;
use super::dialogs::{
    BuildErrorView, ConflictState, Dialog, DiffPreviewState, ExternalMergeState, ImportDbmlState,
    Leave, PasteSqlState, PlaceholderValuesState, PreviewLint, RebuildOffer,
};
use super::events::{AppEvent, DbmlOutcome, DbmlParsed, Inspected};
use super::prefs::display_path;
use super::services::{BuildRequest, REGISTRY};
use super::state::{
    AppState, BuildPurpose, CanvasRequest, CanvasTool, DbmlApplied, DockerBadge, ProjectSource,
    ProvenanceData, ProvenanceStatus, RecentInfo, RightPanel, RunningBuild, SaveError, SidebarTab,
    Source, UnitSource, Workspace,
};

/// What the provenance job replays: the migration units the shown snapshot
/// was built from, named the way the snapshot names its tables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProvenanceScope {
    /// Ids of the units the shown snapshot was built from (its
    /// `built_from`); `None` when unknown (no snapshot, or one saved before
    /// `built_from` existed). Other units on disk are not run yet.
    pub built_from: Option<BTreeSet<String>>,
    /// File names of the new migrations not run yet (the message bar's).
    pub pending: BTreeSet<String>,
    /// The schema unqualified names resolve to, when the dialect's default
    /// does not match the shown snapshot (an executed Oracle build names
    /// its tables after the user the migrations ran as).
    pub default_schema: Option<String>,
}

impl ProvenanceScope {
    /// The scope of the schema `ws` shows.
    pub fn of(ws: &Workspace) -> Self {
        let shown = ws.unsaved_parse_only.as_ref().or(ws.snapshot.as_ref());
        let built_from = shown
            .filter(|s| !s.built_from.is_empty())
            .map(|s| s.built_from.iter().map(|b| b.unit_id.clone()).collect());
        let default_schema = shown
            .filter(|s| s.provenance.executed && s.provenance.dialect == Dialect::Oracle)
            .map(|_| sh_engine::drivers::oracle::USER.to_string());
        ProvenanceScope {
            built_from,
            pending: pending_names(ws),
            default_schema,
        }
    }

    /// Whether the unit `id` (in `file_name`) was not run into the shown
    /// snapshot.
    fn is_pending(&self, id: &str, file_name: &str) -> bool {
        self.pending.contains(file_name)
            || self.built_from.as_ref().is_some_and(|b| !b.contains(id))
    }
}

/// The file names of the new migrations not run yet.
fn pending_names(ws: &Workspace) -> BTreeSet<String> {
    ws.pending_new
        .as_ref()
        .map(super::state::new_migration_names)
        .unwrap_or_default()
}

/// The provenance job (U8, KTD10): reads the project's migration files and
/// replays, as `dialect` DDL, the ones the shown snapshot was built from
/// (`scope`); files not run yet are listed but attribute nothing. `Ok(None)`
/// when there are no files. The replay sees exactly the text the build
/// applies ([`sh_project::prepare_units`]: the adapter's preamble, and
/// placeholders rendered with the local `values`; a unit missing a value
/// keeps its committed text). Replay unit ids are the file names
/// ("20240105090100_create_users.sql"); each unit's `MigrationUnit::id` and
/// path are recorded in [`ProvenanceData::sources`] (history KTD12).
/// Blocking; needs a stack of at least 1 MiB.
pub fn provenance_of(
    project: &Project,
    dialect: Dialect,
    scope: &ProvenanceScope,
    values: &BTreeMap<String, String>,
) -> Result<Option<Arc<ProvenanceData>>, String> {
    let adapter = project.adapter(&REGISTRY).map_err(|e| e.to_string())?;
    let prepared = sh_project::prepare_units(
        project.folder(),
        adapter,
        dialect,
        values,
        sh_project::MissingValues::KeepText,
    )
    .map_err(|e| e.to_string())?;
    if prepared.units.is_empty() {
        return Ok(None);
    }
    let mut run = Vec::new();
    let mut pending = Vec::new();
    for p in &prepared.units {
        let u = &p.unit;
        let name = u
            .source_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| u.id.clone());
        if scope.is_pending(&u.id, &name) {
            pending.push(name);
        } else {
            run.push((name, p));
        }
    }
    let data = ProvenanceData::compute_after(
        &prepared.setup,
        run.iter().map(|(name, p)| (name.as_str(), p.sql.as_str())),
        dialect,
        scope.default_schema.as_deref(),
    )
    .with_pending(pending)
    .with_sources(
        run.iter()
            .map(|(_, p)| UnitSource {
                id: p.unit.id.clone(),
                path: p.unit.source_path.clone(),
            })
            .collect(),
    );
    Ok(Some(Arc::new(data)))
}

/// Takes in a build whose files were saved (or whose parse-only snapshot was
/// kept unsaved): new schema and document, then an undo fence (reconcile
/// cannot be undone, KTD9) and an inspect.
fn adopt_saved_build(ws: &mut Workspace, saved: SavedBuild) {
    ws.set_schema(saved.snapshot.schema.clone());
    ws.not_executed = !saved.snapshot.provenance.executed;
    ws.doc = Some(saved.doc.clone());
    if saved.report.saved() {
        ws.base = Some(saved.doc);
        ws.snapshot = Some(saved.snapshot);
        ws.unsaved_parse_only = None;
    } else {
        ws.unsaved_parse_only = Some(saved.snapshot);
    }
    ws.history.fence();
    ws.autosave.reset();
    ws.bump();
    ws.build.inspect_after = true;
}

/// The toast for a `schemahouse.dbml` mirror that could not be written
/// while saving (KTD7: the save itself succeeded).
fn mirror_error(saved: &SavedBuild) -> Option<String> {
    match &saved.report.mirror {
        Some(Err(e)) => Some(mirror_write_failed(e)),
        _ => None,
    }
}

/// "Could not write schemahouse.dbml: <error>".
fn mirror_write_failed(e: &str) -> String {
    format!("Could not write {}: {e}", sh_model::DBML_MIRROR_FILE_NAME)
}

/// The session name of a pasted-SQL document (`<name>.schemahouse.toml`), or
/// `None` for any other path.
fn scratch_name(path: &Path) -> Option<String> {
    path.file_name()?
        .to_string_lossy()
        .strip_suffix(SCRATCH_SUFFIX)
        .map(str::to_string)
}

/// What an open job reports: the outcome with its first canvas render, or the
/// error text.
fn opened_event(path: PathBuf, result: Result<OpenOutcome, impl std::fmt::Display>) -> AppEvent {
    let result = result
        .map(|o| {
            let render = opened_render(&o);
            Box::new((o, render))
        })
        .map_err(|e| e.to_string());
    AppEvent::Opened { path, result }
}

fn opened_render(outcome: &OpenOutcome) -> Option<DiagramDoc> {
    match outcome {
        OpenOutcome::Opened(o) => render_doc(&o.project, &o.status),
        _ => None,
    }
}

/// What the welcome screen shows for a recent project: its name, dialect,
/// format and migration file count. Reads only (never backs up a conflicted
/// file the way opening does); `None` when the path is gone, unreadable or
/// not a single detected project.
pub fn probe_recent(path: &Path, options: &OpenOptions) -> Option<RecentInfo> {
    if let Some(name) = scratch_name(path) {
        if !path.is_file() {
            return None;
        }
        let session = ScratchSession::load(path).ok()?;
        return Some(RecentInfo {
            name,
            dialect: session.dialect(),
            adapter: if session.is_dbml() {
                "DBML"
            } else {
                "pasted SQL"
            },
            files: None,
        });
    }
    let folder = SourceFolder::open_with_home(path, options.home.as_deref()).ok()?;
    let (folder, adapter_id) = match REGISTRY.detect_folder(&folder) {
        Detection::Detected {
            folder, adapter_id, ..
        } => (folder, adapter_id),
        Detection::NotFound {
            candidate_folders, ..
        } if candidate_folders.len() == 1 => {
            let only = &candidate_folders[0];
            (only.folder.clone(), only.best().adapter_id)
        }
        _ => return None,
    };
    let project = Project::new(folder, adapter_id, &REGISTRY).ok()?;
    let adapter = project.adapter(&REGISTRY).ok()?;
    let units = adapter.units(project.folder()).ok();
    let files = project.files();
    let dialect = match files.load_diagram() {
        FileLoad::Loaded(doc) | FileLoad::LoadedReadOnly { value: doc, .. } => doc.source.dialect,
        _ => None,
    }
    .or_else(|| match files.load_snapshot() {
        FileLoad::Loaded(snap) | FileLoad::LoadedReadOnly { value: snap, .. } => {
            Some(snap.provenance.dialect)
        }
        _ => None,
    })
    .or_else(|| {
        let hints = adapter.dialect_hints(project.folder());
        sh_sources::infer_from_units(&hints.hints, units.as_deref().unwrap_or_default()).dialect()
    });
    let name = sh_pipeline::project_title(&display_path(project.folder().bound()));
    Some(RecentInfo {
        name,
        dialect,
        adapter: match adapter_id {
            sh_sources::dbmate::DBMATE_ID => "dbmate",
            sh_sources::plain_sql::PLAIN_SQL_ID => "plain SQL",
            other => REGISTRY
                .get(other)
                .map_or("migrations", |a| a.display_name()),
        },
        files: units.map(|u| u.len()),
    })
}

impl AppState {
    /// Performs a UI action.
    pub fn dispatch(&mut self, action: UiAction) {
        self.log_action(&action);
        if self.in_history() && super::history::refused(&action) {
            self.toast(super::history::READ_ONLY);
            return;
        }
        if self.in_review() && super::review::refused(&action) {
            self.toast(super::review::READ_ONLY);
            return;
        }
        match action {
            UiAction::OpenFolderDialog => {
                if let Some(p) = self.services.dialogs.pick_folder("Open migrations folder") {
                    self.open_path(p);
                }
            }
            UiAction::OpenPath(p) => self.open_path(p),
            UiAction::RemoveRecent(p) => {
                self.prefs.remove_recent(&p);
                self.prefs_dirty = true;
            }
            UiAction::ProbeRecentProjects => self.probe_recent_projects(),
            UiAction::ShowPasteSql => {
                self.replace_dialog(Dialog::PasteSql(PasteSqlState::default()))
            }
            UiAction::RetryDocker => self.check_docker(),
            UiAction::OpenSettings => {
                self.settings_open = true;
                self.refresh_ai_providers();
            }
            UiAction::OpenEulaSettings => {
                self.dialog = None;
                self.settings_open = true;
                self.settings_focus_eula = true;
                self.refresh_ai_providers();
            }
            UiAction::CloseProject => {
                if self.ensure_saved(Leave::Close) {
                    self.close_workspace();
                }
            }
            UiAction::ToggleTheme => {
                self.prefs.theme = self.prefs.theme.next();
                self.prefs_dirty = true;
            }
            UiAction::SetTheme(t) => {
                self.prefs.theme = t;
                self.prefs_dirty = true;
            }
            UiAction::SetColorTheme(t) => {
                self.prefs.color_theme = t;
                self.prefs_dirty = true;
            }
            UiAction::ToggleSidebar => {
                self.prefs.sidebar_open = !self.prefs.sidebar_open;
                self.prefs_dirty = true;
            }
            UiAction::FitView => self.canvas_requests.push(CanvasRequest::Fit),
            UiAction::FocusSearch => {
                self.prefs.sidebar_open = true;
                self.sidebar.tab = SidebarTab::Tables;
                self.sidebar.focus_search = true;
            }
            UiAction::TogglePalette => {
                if self.palette.open {
                    self.palette.close();
                } else if !self.modal_open() {
                    self.palette.open();
                    // Like opening the Arrange menu: find the AI CLIs so the
                    // AI entries can say whether they are usable.
                    let has_diagram = self.workspace.as_ref().is_some_and(Workspace::has_diagram);
                    if has_diagram && self.ai_providers.is_none() && !self.ai_panel.probing {
                        self.dispatch(UiAction::ProbeAi);
                    }
                }
            }
            UiAction::ClosePalette => self.palette.close(),
            UiAction::Undo => self.undo(),
            UiAction::Redo => self.redo(),
            UiAction::SaveNow => {
                if let Some(ws) = self.workspace.as_mut() {
                    ws.autosave.request_flush();
                }
                let blocked = self
                    .workspace
                    .as_ref()
                    .and_then(|w| w.save_error.clone())
                    .filter(|e| e.blocked);
                match blocked {
                    Some(e) => self.toast(e.message),
                    None => self.run_autosave(Instant::now()),
                }
            }
            UiAction::CloseDialog => {
                // "Keep editing" brings back the dialog the unsaved-changes
                // prompt covered.
                if let Some(Dialog::UnsavedChanges { previous, .. }) = self.dialog.take() {
                    self.dialog = previous.map(|d| *d);
                }
            }
            UiAction::PickCandidate(i) => self.pick_candidate(i),
            UiAction::PickAdapter(id) => self.pick_adapter(&id),
            UiAction::OpenMemberProject => self.open_member_project(),
            UiAction::TrustFolder => self.trust_folder(),
            UiAction::DeclineTrust => {
                self.dialog = None;
                if let Some(ws) = self.workspace.as_mut() {
                    ws.pending_build = None;
                    ws.notice =
                        Some("Migrations were not run. Use Rebuild to be asked again.".to_string());
                }
            }
            UiAction::TrustImage => self.trust_image(),
            UiAction::DeclineImageTrust => {
                self.dialog = None;
                if let Some(ws) = self.workspace.as_mut() {
                    ws.pending_build = None;
                    ws.notice = Some(
                        "The image set in schemahouse.toml was not trusted; nothing was run."
                            .into(),
                    );
                }
            }
            UiAction::SetDialect(d) => self.set_dialect(d),
            UiAction::SavePlaceholderValues(fields) => self.save_placeholder_values(fields),
            UiAction::ShowPlaceholderValues => self.show_placeholder_values(),
            UiAction::AcceptEula => {
                self.prefs.accept_mssql_eula = true;
                self.prefs_dirty = true;
                self.dialog = None;
                self.resume_pending_build();
            }
            UiAction::Rebuild => {
                if matches!(
                    self.dialog,
                    Some(Dialog::HistoryRewritten(_) | Dialog::RebuildOffer(_))
                ) {
                    self.dialog = None;
                }
                self.request_build(BuildMode::Auto);
            }
            UiAction::RunNewMigrations => {
                if let Some(ws) = self.workspace.as_mut() {
                    ws.pending_new = None;
                    ws.new_later = None;
                }
                self.request_build(BuildMode::Auto);
            }
            UiAction::LaterNewMigrations => {
                // Hidden until the set of new files changes (R9).
                if let Some(ws) = self.workspace.as_mut()
                    && let Some(n) = &ws.pending_new
                {
                    ws.new_later = Some(super::state::new_migration_names(n));
                }
            }
            UiAction::AlwaysRunNewMigrations => {
                let key = self
                    .workspace
                    .as_ref()
                    .and_then(|w| w.project())
                    .map(|p| p.project.key().clone());
                if let Some(key) = key {
                    match self.prefs.trust.set_auto_run(&key, true) {
                        Ok(()) => self.prefs_dirty = true,
                        Err(e) => self.toast(e.to_string()),
                    }
                }
                self.dispatch(UiAction::RunNewMigrations);
            }
            UiAction::ShowBuildError => {
                if let Some(v) = self
                    .workspace
                    .as_ref()
                    .and_then(|w| w.build_failure.clone())
                {
                    self.replace_dialog(Dialog::BuildError(v));
                }
            }
            UiAction::CancelBuild => {
                if let Some(run) = self
                    .workspace
                    .as_ref()
                    .and_then(|w| w.build.running.as_ref())
                {
                    run.cancel.cancel();
                }
            }
            UiAction::BuildParseOnly => {
                self.dialog = None;
                self.request_build(BuildMode::ParseOnly);
            }
            UiAction::SaveParseOnly => self.save_parse_only(),
            UiAction::ApplyUpdate(accepted) => self.apply_update(accepted),
            UiAction::CancelUpdate => {
                self.dialog = None;
                self.cancel_update();
            }
            UiAction::ResolveDiagram(choice) => self.resolve_diagram(choice),
            UiAction::ResolveSnapshot(side) => self.resolve_snapshot(side),
            UiAction::ResolveExternal(choices) => self.resolve_external(&choices),
            UiAction::ReloadDiagram => self.reload_external_diagram(),
            UiAction::DiscardUnsaved => self.discard_unsaved(),
            UiAction::CreateFromPaste {
                name,
                dialect,
                ddl,
                verify,
            } => self.create_from_paste(&name, dialect, &ddl, verify),
            UiAction::VerifyInDatabase => self.request_build(BuildMode::Auto),
            UiAction::OpenDbmlDialog => {
                if let Some(p) = self.services.dialogs.pick_file("Open DBML file", "dbml") {
                    self.open_dbml(p);
                }
            }
            UiAction::CreateDbml { path, dialect } => self.create_dbml(&path, dialect),
            UiAction::Arrange(scope) => self.arrange(scope),
            UiAction::ApplyArrangement => {
                if let Some(mut p) = self.arrange.take() {
                    // Switching canvas discards a preview, so one shown on a
                    // viewpoint was made there.
                    let viewpoint = self
                        .workspace
                        .as_ref()
                        .and_then(|w| w.surface.viewpoint())
                        .map(str::to_string);
                    if let Some(id) = viewpoint {
                        self.apply_viewpoint_arrangement(id, p);
                        self.ai_intent(super::ai_panel::Intent::PreviewClosed);
                        return;
                    }
                    // Only tables of the schema on screen get a position: a
                    // stale preview never adds layout entries for tables that
                    // don't exist.
                    let schema = self.workspace.as_ref().and_then(|w| w.schema.as_ref());
                    p.positions
                        .retain(|q, _| schema.is_some_and(|s| s.tables.contains_key(q)));
                    self.apply_command(DocCommand::ApplyArrangement {
                        positions: p.positions,
                        areas: p.areas,
                    });
                }
                self.ai_intent(super::ai_panel::Intent::PreviewClosed);
            }
            UiAction::DiscardArrangement => {
                self.arrange = None;
                self.ai_intent(super::ai_panel::Intent::PreviewClosed);
            }
            a @ (UiAction::AiArrange
            | UiAction::ProbeAi
            | UiAction::AiPanel(_)
            | UiAction::CancelAi
            | UiAction::AiExportDdl(_)
            | UiAction::SaveAiDdl
            | UiAction::SetAiProvider(_)
            | UiAction::SetAiExperimental(..)) => self.dispatch_ai(a),
            UiAction::OpenExport => self.open_export(),
            UiAction::RefreshGit => self.refresh_git(),
            UiAction::ListBranches => self.list_branches(),
            UiAction::SwitchBranch(b) => self.switch_branch(b),
            UiAction::ToggleAiPanel => self.toggle_ai_panel(),
            UiAction::ZoomIn => self.canvas_requests.push(CanvasRequest::ZoomIn),
            UiAction::ZoomOut => self.canvas_requests.push(CanvasRequest::ZoomOut),
            UiAction::ResetZoom => self.canvas_requests.push(CanvasRequest::ResetZoom),
            UiAction::AddNote => {
                if self.workspace.as_ref().is_some_and(|w| !w.read_only())
                    && self.annotation_reason().is_none()
                {
                    self.canvas_requests.push(CanvasRequest::AddNote);
                }
            }
            UiAction::SetCanvasTool(tool) => self.canvas_tool = tool,
            UiAction::SelectTable(q) => self.select_tables(vec![q]),
            UiAction::SelectTables(tables) => self.select_tables(tables),
            UiAction::SetSidebarTab(tab) => {
                self.sidebar.tab = tab;
                if !self.prefs.sidebar_open {
                    self.prefs.sidebar_open = true;
                    self.prefs_dirty = true;
                }
            }
            // In history a row jumps to its step (history U6).
            UiAction::SelectMigration(unit) if self.in_history() => self.open_history(Some(unit)),
            UiAction::SelectMigration(unit) => {
                let tables = self.migration_tables(unit);
                self.select_tables(tables);
                self.sidebar.migration = Some(unit);
            }
            UiAction::RevealMigration(unit) => {
                // Highlighted like a click (it stays), and scrolled to once
                // the provenance is ready.
                self.dispatch(UiAction::SetSidebarTab(SidebarTab::Migrations));
                self.sidebar.migration = Some(unit);
                self.sidebar.reveal_migration = Some(unit);
            }
            UiAction::SelectFinding(q) => self.select_finding(q),
            UiAction::CopyText(text) => self.copy_to_clipboard(text),
            UiAction::CopyChecksReport => {
                let report = self.workspace.as_ref().and_then(|w| {
                    Some(sh_lint::report_markdown(&w.findings()?.open, w.dialect()?))
                });
                match report {
                    Some(text) => self.copy_to_clipboard(text),
                    None => self.toast(super::command_registry::CHECKS_PENDING),
                }
            }
            UiAction::ToggleFindingMarkers => {
                self.prefs.finding_markers = !self.prefs.finding_markers;
                self.prefs_dirty = true;
            }
            UiAction::ToggleFindingsFilter => self.findings_filter = !self.findings_filter,
            UiAction::Doc(cmd) => self.apply_command(cmd),
            UiAction::CanvasDoc(cmd) => self.apply_canvas_command(cmd),
            UiAction::FocusOn(q) => self.request_focus(FocusSettings::new(q), false),
            UiAction::FocusSelected => {
                if let Some(q) = self.sidebar.selected.clone() {
                    self.request_focus(FocusSettings::new(q), false);
                }
            }
            UiAction::PickFocusTable => {
                if self.workspace.as_ref().is_some_and(|w| w.has_diagram()) && !self.modal_open() {
                    self.palette.open_pick(super::palette::Pick::FocusOn);
                }
            }
            UiAction::SetFocus(settings) => self.request_focus(settings, true),
            UiAction::FocusPrompt(answer) => self.answer_focus_prompt(answer),
            UiAction::FindPath { from, to } => self.find_path(from, to),
            UiAction::FindPathFrom(q) => {
                if self.workspace.as_ref().is_some_and(|w| w.has_diagram()) && !self.modal_open() {
                    self.palette.open_pick(super::palette::Pick::PathTarget(q));
                }
            }
            UiAction::SetPath(settings) => self.update_path(settings),
            UiAction::AvoidInPath(q) => self.avoid_in_path(q),
            UiAction::OpenViewpoint(id) => self.open_viewpoint(id),
            UiAction::ShowWholeDiagram => self.show_whole(),
            UiAction::CloseSession => self.close_session(),
            UiAction::AddToCanvas(tables) => self.add_to_canvas(tables),
            UiAction::FollowRelations(q) => self.follow_relations(q),
            UiAction::RemoveFromCanvas(tables) => self.remove_from_canvas(tables),
            UiAction::PickTableToAdd => {
                if !self.surface_is_whole() && !self.modal_open() {
                    self.palette.open_pick(super::palette::Pick::AddToCanvas);
                }
            }
            UiAction::ConfirmAddToCanvas(tables) => self.confirm_add_to_canvas(tables),
            UiAction::SaveSessionAsViewpoint => self.save_session_as_viewpoint(),
            UiAction::NewViewpointFromSelection(tables) => self.new_viewpoint_from(tables),
            UiAction::RenameViewpoint(id) => self.ask_rename_viewpoint(id),
            UiAction::DeleteViewpoint(id) => self.delete_viewpoint(id),
            UiAction::UndoDeleteViewpoint(id) => self.undo_delete_viewpoint(id),
            UiAction::SubmitViewpointName(name) => self.submit_viewpoint_name(name),
            UiAction::OpenHistory(unit) => self.open_history(Some(unit)),
            UiAction::OpenHistoryAtEnd => self.open_history(None),
            UiAction::PreviousMigration => self.step_history(false),
            UiAction::NextMigration => self.step_history(true),
            UiAction::ExitHistory => self.exit_history(),
            UiAction::StartReview => self.start_review(),
            UiAction::ChangeReviewBase => self.open_review_picker(None),
            UiAction::ChooseReviewBase(choice) => self.choose_review_base(choice),
            UiAction::SetReviewPickerQuery(q) => self.set_review_picker_query(q),
            UiAction::SetReviewBaseMode(mode) => self.set_review_base_mode(mode),
            UiAction::CloseReviewPicker => self.close_review_picker(),
            UiAction::RetryReview | UiAction::RefreshReview => self.reload_review(),
            UiAction::SetReviewRename { from, to, accepted } => {
                self.set_review_rename(from, to, accepted)
            }
            UiAction::SetReviewChangedOnly(on) => self.set_review_changed_only(on),
            UiAction::ExitReview => self.exit_review(),
            UiAction::CopyReviewMarkdown => self.copy_review_markdown(),
            UiAction::SaveReviewMarkdown => self.save_review_markdown(),
        }
    }

    /// Queues `text` for the clipboard (the app copies it at the end of the
    /// frame) and confirms with a toast.
    pub(crate) fn copy_to_clipboard(&mut self, text: String) {
        self.clipboard = Some(text);
        self.toast("Copied to the clipboard");
    }

    /// A finding picked in the Checks tab. A table that is hidden on the
    /// canvas opens in the inspector only: no canvas selection, no centre.
    fn select_finding(&mut self, table: QualifiedName) {
        // Hidden on the shown canvas: a history step has its own layout.
        let hidden = self
            .workspace
            .as_ref()
            .and_then(|w| w.shown())
            .is_some_and(|(_, d)| d.is_hidden(&table));
        if hidden {
            self.sidebar.migration = None;
            self.sidebar.selected = Some(table);
        } else {
            self.select_tables(vec![table]);
        }
    }

    /// Selects `tables` on the canvas and centres the first. Exactly one
    /// table opens it in the inspector; several or none leave the inspector
    /// empty. The right panel is never switched (R18: the Ask AI panel stays
    /// while the selection changes). On a subset canvas only its members
    /// are selected and centred; one table that is not on it still opens
    /// the inspector, which offers "Add to canvas", and the canvas stays.
    fn select_tables(&mut self, mut tables: Vec<QualifiedName>) {
        let mut seen = std::collections::BTreeSet::new();
        tables.retain(|q| seen.insert(q.clone()));
        self.sidebar.migration = None;
        let members = self.canvas_member_set();
        let shown: Vec<QualifiedName> = tables
            .iter()
            .filter(|q| members.as_ref().is_none_or(|m| m.contains(*q)))
            .cloned()
            .collect();
        match tables.as_slice() {
            [] => {
                self.sidebar.selected = None;
                self.canvas_requests
                    .push(CanvasRequest::SelectMany(Vec::new()));
            }
            [q] => {
                self.sidebar.selected = Some(q.clone());
                if !shown.is_empty() {
                    self.canvas_requests.push(CanvasRequest::Select(q.clone()));
                    self.canvas_requests.push(CanvasRequest::Center(q.clone()));
                }
            }
            [_, ..] => {
                self.sidebar.selected = None;
                if let Some(first) = shown.first() {
                    self.canvas_requests
                        .push(CanvasRequest::Center(first.clone()));
                }
                self.canvas_requests.push(CanvasRequest::SelectMany(shown));
            }
        }
    }

    /// The tables migration `unit` created or altered that are on the
    /// canvas now (in the schema and not hidden), for R14.
    fn migration_tables(&self, unit: usize) -> Vec<QualifiedName> {
        let Some(ws) = self.workspace.as_ref() else {
            return Vec::new();
        };
        let ProvenanceStatus::Ready(data) = &ws.provenance else {
            return Vec::new();
        };
        let Some((schema, doc)) = ws.diagram() else {
            return Vec::new();
        };
        data.provenance
            .tables_touched_by(unit)
            .into_iter()
            .filter(|q| schema.tables.contains_key(q) && !doc.is_hidden(q))
            .collect()
    }

    /// Forgets the inspector's table when it is no longer in the schema
    /// (a rebuild dropped or renamed it).
    pub(crate) fn prune_selection(&mut self) {
        let Some(q) = self.sidebar.selected.as_ref() else {
            return;
        };
        let gone = self
            .workspace
            .as_ref()
            .and_then(Workspace::shown)
            .is_none_or(|(s, _)| !s.tables.contains_key(q));
        if gone {
            self.sidebar.selected = None;
        }
    }

    // ------------------------------------------------------------ provenance

    /// Replays the project's migration files off the UI thread to find which
    /// file created, altered or dropped each table (U8, KTD10). Runs after
    /// every successful build, when a snapshot is shown on open and when the
    /// set of new migrations not run yet changes; it depends only on the
    /// migration files the shown snapshot was built from
    /// ([`ProvenanceScope`]), not on whether the build used `db/schema.sql`.
    /// A newer request supersedes a running one (its result is dropped by
    /// job id). Pasted SQL has nothing to attribute.
    pub fn refresh_provenance(&mut self) {
        let job = self.next_job_id();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(p) = ws.project() else {
            ws.provenance = ProvenanceStatus::NotApplicable;
            return;
        };
        // Without a dialect there is nothing to parse with yet; choosing
        // one starts a build, which comes back here.
        let Some(dialect) = p.status.dialect() else {
            return;
        };
        let project = p.project.clone();
        let values = sh_project::LocalPrefs::env_values(&self.prefs.trust, project.key());
        let scope = ProvenanceScope::of(ws);
        let workspace = ws.id;
        ws.provenance = ProvenanceStatus::Loading;
        ws.provenance_job = job;
        // The blocking pool's threads have tokio's 2 MiB stack, above the
        // 1 MiB the replay needs.
        self.spawn_job(move || AppEvent::Provenance {
            workspace,
            job,
            result: provenance_of(&project, dialect, &scope, &values),
        });
    }

    pub(crate) fn on_provenance(
        &mut self,
        job: u64,
        result: Result<Option<Arc<ProvenanceData>>, String>,
    ) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        if ws.provenance_job != job {
            tracing::debug!(job, "dropped a superseded provenance result");
            return;
        }
        ws.provenance = match result {
            Ok(Some(data)) => ProvenanceStatus::Ready(data),
            Ok(None) => ProvenanceStatus::NotApplicable,
            Err(e) => {
                tracing::warn!(error = %e, "migration provenance failed");
                ProvenanceStatus::Failed(e)
            }
        };
        self.reanchor_history();
        self.refresh_commits();
    }

    /// Ask AI (R18): the right panel switches between the inspector and the
    /// AI panel. Opening it probes the AI CLIs once; closing it never
    /// cancels a running request (R22).
    fn toggle_ai_panel(&mut self) {
        match self.right_panel {
            RightPanel::Ai => {
                self.right_panel = RightPanel::Inspector;
                self.ai_intent(super::ai_panel::Intent::Close);
            }
            RightPanel::Inspector => self.show_ai_panel(),
        }
    }

    /// `ProjectKey::folder` of the open project (AI consent key).
    pub fn project_key_string(&self) -> Option<String> {
        let ws = self.workspace.as_ref()?;
        Some(match &ws.source {
            Source::Project(p) => p.project.key().folder.clone(),
            Source::Scratch(s) => s.path.to_string_lossy().into_owned(),
        })
    }

    // ------------------------------------------------------------ jobs

    pub(super) fn spawn_job(&self, job: impl FnOnce() -> AppEvent + Send + 'static) {
        let tx = self.sender();
        self.services.runtime.spawn_blocking(move || tx.send(job()));
    }

    pub fn check_docker(&mut self) {
        self.docker = DockerBadge::Checking;
        let fut = self.services.docker.status(self.prefs.docker_allow_remote);
        let tx = self.sender();
        self.services.runtime.spawn(async move {
            tx.send(AppEvent::DockerStatus(fut.await));
        });
    }

    /// Reads the recent projects' dialect, format and file count on a
    /// worker thread ([`AppEvent::RecentProbed`]). Runs once per appearance
    /// of the welcome screen; the view never touches the filesystem.
    pub fn probe_recent_projects(&mut self) {
        if self.recent_probe.started {
            return;
        }
        self.recent_probe.started = true;
        self.recent_probe.done = false;
        let paths = self.prefs.recent_projects.clone();
        let options = self.services.open_options.clone();
        self.spawn_job(move || {
            AppEvent::RecentProbed(
                paths
                    .into_iter()
                    .map(|p| {
                        let info = probe_recent(&p, &options);
                        (p, info)
                    })
                    .collect(),
            )
        });
    }

    pub fn refresh_ai_providers(&mut self) {
        let ai = self.services.ai.clone();
        self.spawn_job(move || AppEvent::AiProviders(ai.providers()));
    }

    // ------------------------------------------------------------ open

    pub fn open_path(&mut self, path: PathBuf) {
        if path.is_file() && scratch_name(&path).is_some() {
            self.open_scratch(&path);
            return;
        }
        let prefs = self.prefs.trust.clone();
        let options = self.services.open_options.clone();
        self.busy = Some("Opening…".into());
        self.spawn_job(move || {
            let result = sh_project::open_with(&path, &REGISTRY, &prefs, &options);
            opened_event(path, result)
        });
    }

    fn pick_candidate(&mut self, index: usize) {
        let Some(Dialog::PickFolder { candidates, .. }) = self.dialog.take() else {
            return;
        };
        let Some(c) = candidates.get(index).cloned() else {
            return;
        };
        let prefs = self.prefs.trust.clone();
        let path = c.folder.dir().to_path_buf();
        self.busy = Some("Opening…".into());
        self.spawn_job(move || {
            let result = sh_project::open_candidate(&c, &REGISTRY, &prefs);
            opened_event(path, result)
        });
    }

    fn open_member_project(&mut self) {
        let Some(Dialog::MemberOfProject { project, .. }) = self.dialog.take() else {
            return;
        };
        self.open_path(project);
    }

    fn pick_adapter(&mut self, adapter_id: &str) {
        let Some(Dialog::PickAdapter { folder, .. }) = self.dialog.take() else {
            return;
        };
        let prefs = self.prefs.trust.clone();
        let id = adapter_id.to_string();
        let path = folder.dir().to_path_buf();
        self.busy = Some("Opening…".into());
        self.spawn_job(move || {
            let result = sh_project::open_folder(folder, &id, &REGISTRY, &prefs);
            opened_event(path, result)
        });
    }

    pub(crate) fn on_opened(
        &mut self,
        path: PathBuf,
        result: Result<Box<(OpenOutcome, Option<DiagramDoc>)>, String>,
    ) {
        let result = result.map(|b| *b);
        self.busy = None;
        match result {
            Err(e) => {
                self.replace_dialog(Dialog::message("Could not open the folder", e));
            }
            Ok((
                OpenOutcome::PickFolder {
                    candidates,
                    refused,
                },
                _,
            )) => {
                self.replace_dialog(Dialog::PickFolder {
                    candidates,
                    refused,
                });
            }
            Ok((OpenOutcome::PickAdapter { folder, candidates }, _)) => {
                self.replace_dialog(Dialog::PickAdapter { folder, candidates });
            }
            Ok((OpenOutcome::NoMigrationsFound { folder, refused }, _)) => {
                if refused.is_empty() {
                    self.replace_dialog(Dialog::message(
                        "No migrations found",
                        format!(
                            "{} has no migrations SchemaHouse can read. It reads: {}.",
                            display_path(&folder).display(),
                            super::dialogs::supported_formats()
                        ),
                    ));
                } else {
                    self.replace_dialog(Dialog::PickFolder {
                        candidates: Vec::new(),
                        refused,
                    });
                }
            }
            Ok((OpenOutcome::Unsupported { folder, reason, .. }, _)) => {
                self.replace_dialog(Dialog::message(
                    "Unsupported migration format",
                    format!(
                        "{}\n\n{reason}\n\nSchemaHouse reads: {}.",
                        display_path(&folder).display(),
                        super::dialogs::supported_formats()
                    ),
                ));
            }
            Ok((
                OpenOutcome::MemberOfProject {
                    folder,
                    project,
                    tool,
                },
                _,
            )) => {
                self.replace_dialog(Dialog::MemberOfProject {
                    folder: display_path(&folder),
                    project: display_path(project.dir()),
                    tool,
                });
            }
            Ok((OpenOutcome::Opened(o), render)) => {
                if !self.ensure_saved(Leave::Open(path.clone())) {
                    return;
                }
                let o = *o;
                self.close_workspace();
                self.prefs.add_recent(&path);
                self.prefs_dirty = true;
                let watcher = self.start_watcher(&o.project);
                let ws = Workspace::new(Source::Project(Box::new(ProjectSource {
                    project: o.project,
                    status: o.status.clone(),
                    watcher,
                })));
                self.workspace = Some(ws);
                self.canvas_requests.push(CanvasRequest::Reset);
                self.apply_inspected(Inspected {
                    status: o.status,
                    render,
                    reload: true,
                });
                self.refresh_git();
            }
        }
    }

    fn start_watcher(&mut self, project: &Project) -> Option<sh_project::ProjectWatcher> {
        if !self.services.watch {
            return None;
        }
        let tx = self.sender();
        match sh_project::watch(
            project,
            Arc::new(sh_sources::default_registry()),
            self.services.watch_config,
            move |ev| tx.send(AppEvent::Watch(ev)),
        ) {
            Ok(w) => Some(w),
            Err(e) => {
                self.toast(format!("Watching for changes is off: {e}"));
                None
            }
        }
    }

    /// Re-reads the project on a worker thread.
    pub fn inspect(&mut self, reload: bool) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let Some(p) = ws.project() else {
            return;
        };
        let workspace = ws.id;
        let project = p.project.clone();
        let prefs = self.prefs.trust.clone();
        self.spawn_job(move || AppEvent::Inspected {
            workspace,
            result: project
                .inspect(&REGISTRY, &prefs)
                .map(|status| {
                    let render = render_doc(&project, &status);
                    Box::new(Inspected {
                        status,
                        render,
                        reload,
                    })
                })
                .map_err(|e| e.to_string()),
        });
    }

    pub(crate) fn on_inspected(&mut self, r: Result<Box<Inspected>, String>) {
        match r {
            Ok(ins) => self.apply_inspected(*ins),
            Err(e) => self.toast(format!("Could not read the project: {e}")),
        }
    }

    /// Renders what is on disk and acts on the state (the flow's dispatcher).
    /// A snapshot that is shown for the first time or changed on disk, or a
    /// change of the new migrations not run yet, also starts the provenance
    /// job.
    pub fn apply_inspected(&mut self, ins: Inspected) {
        let provenance_due = self.workspace.as_ref().is_some_and(|ws| {
            ws.unsaved_parse_only.is_none()
                && ins.status.snapshot.is_some()
                && (ins.reload || ws.doc.is_none() || ws.snapshot != ins.status.snapshot)
        });
        let pending_before = self.workspace.as_ref().map(pending_names);
        self.apply_inspected_status(ins);
        let pending_changed = self.workspace.as_ref().is_some_and(|ws| {
            (ws.snapshot.is_some() || ws.unsaved_parse_only.is_some())
                && Some(pending_names(ws)) != pending_before
        });
        if provenance_due || pending_changed {
            self.refresh_provenance();
        }
        self.ensure_mirror();
    }

    /// Writes `schemahouse.dbml` when it is missing or out of date for the
    /// snapshot on disk (KTD7), off the UI thread. Runs after every open
    /// and inspect that shows a snapshot; nothing happens while the files
    /// are conflicted or the snapshot can't be read.
    fn ensure_mirror(&mut self) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let Some(p) = ws.project() else {
            return;
        };
        if p.status.snapshot.is_none() || matches!(p.status.state, ProjectState::Conflicted { .. })
        {
            return;
        }
        let project = p.project.clone();
        let workspace = ws.id;
        self.spawn_job(move || {
            let result = project.files().ensure_mirror().map_err(|e| e.to_string());
            AppEvent::MirrorChecked { workspace, result }
        });
    }

    pub(crate) fn on_mirror_checked(&mut self, result: Result<Option<WriteOutcome>, String>) {
        match result {
            Ok(Some(WriteOutcome::Written)) => self.refresh_git(),
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "could not write the DBML mirror");
                self.toast(mirror_write_failed(&e));
            }
        }
    }

    fn apply_inspected_status(&mut self, ins: Inspected) {
        let Inspected {
            status,
            render,
            reload,
        } = ins;
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(p) = ws.project_mut() else {
            return;
        };
        p.status = status.clone();
        let diagram_path = p.project.files().diagram_path().to_path_buf();
        let snapshot_path = p.project.files().snapshot_path().to_path_buf();

        // Render from the snapshot (no Docker needed, AE2).
        let replace = reload || ws.doc.is_none();
        if ws.unsaved_parse_only.is_none() {
            if let Some(snap) = &status.snapshot {
                let changed = ws.snapshot.as_ref() != Some(snap);
                ws.snapshot = Some(snap.clone());
                if replace || changed {
                    ws.set_schema(snap.schema.clone());
                    ws.not_executed = !snap.provenance.executed;
                    ws.bump();
                    self.arrange = None;
                }
                if replace && let Some(doc) = render {
                    ws.doc = Some(doc);
                    ws.base = status.doc.clone();
                    ws.history.fence();
                    ws.autosave.reset();
                    ws.bump();
                    self.arrange = None;
                    self.canvas_requests.push(CanvasRequest::Fit);
                }
            } else if replace {
                ws.doc = status.doc.clone();
                ws.base = status.doc.clone();
                ws.history.fence();
                ws.bump();
                self.arrange = None;
            }
        }

        // An unreadable schemahouse.toml is never overwritten (R17): edits
        // pause until it is fixed and reloaded. One with keys this build
        // does not know is shown read-only the same way (KTD1).
        if let Some(e) = status.file_errors.iter().find(|e| e.path == diagram_path) {
            ws.save_error = Some(SaveError {
                message: format!("Not saving layout changes: {}", e.message),
                blocked: true,
            });
        } else if let Some(e) = status.read_only_file(&diagram_path) {
            ws.save_error = Some(read_only_save_error(&e.message));
        } else if replace && status.doc.is_some() && ws.save_blocked() {
            ws.save_error = None;
        }

        if ws.build.is_busy() {
            ws.build.inspect_after = true;
            return;
        }
        // A snapshot with fields this build does not know: shown as it is
        // understood; a build replaces it (KTD1).
        ws.notice = status
            .read_only_file(&snapshot_path)
            .map(|e| e.message.clone());
        match status.state.clone() {
            ProjectState::Conflicted { .. } => {
                self.dialog = Some(Dialog::Conflict(Box::new(ConflictState::new(
                    &status.conflicts,
                ))));
            }
            ProjectState::FileError(e) => {
                let msg = format!("{}: {}", display_path(&e.path).display(), e.message);
                ws.notice = Some(msg.clone());
                self.dialog = Some(Dialog::message("A SchemaHouse file can't be used", msg));
            }
            ProjectState::Unsupported { reason } => {
                self.dialog = Some(Dialog::message("Unsupported migration format", reason));
            }
            ProjectState::SourceError { message } => {
                ws.notice = Some(format!(
                    "The migrations can't be read: {}",
                    super::dialogs::clean_paths(&message)
                ));
            }
            ProjectState::NoMigrations => {
                ws.notice = Some("This folder has no migrations yet.".into());
            }
            ProjectState::InSync => {
                ws.pending_new = None;
                ws.new_later = None;
            }
            ProjectState::NeedsDialect { candidates, .. } => {
                self.dialog = Some(Dialog::Dialect { candidates });
            }
            ProjectState::NeedsTrust { .. } => {
                self.dialog = Some(Dialog::Trust {
                    folder: display_path(Path::new(&p_key_folder(ws)))
                        .display()
                        .to_string(),
                });
            }
            ProjectState::NeedsImageTrust { repo_id, image, .. } => {
                self.dialog = Some(Dialog::ImageTrust { repo_id, image });
            }
            ProjectState::InvalidImage { message, .. } => {
                self.dialog = Some(Dialog::message(
                    "Invalid image in schemahouse.toml",
                    message,
                ));
            }
            ProjectState::NeedsFirstBuild => {
                // Held while history is open (A5); it runs after exit.
                if !self.hold_build_in_history() {
                    self.request_build(BuildMode::Auto);
                }
            }
            ProjectState::NewMigrations(n) => {
                let auto = ws
                    .project()
                    .is_some_and(|p| p.status.auto_run(&p.project, &self.prefs.trust));
                if auto && ws.in_history() {
                    // Held while history is open (A5): the bar offers it, and
                    // it runs on exit or when Run is clicked.
                    ws.pending_new = Some(n);
                    self.hold_build_in_history();
                } else if auto {
                    // "Always run" skips the prompt but still shows the preview.
                    ws.last_new = Some(n);
                    self.request_build(BuildMode::Auto);
                } else {
                    // The message bar offers Run / Later / Always run (R9);
                    // after "Later" it comes back when the set changes.
                    ws.pending_new = Some(n);
                }
            }
            ProjectState::HistoryRewritten(h) => {
                self.dialog = Some(Dialog::HistoryRewritten(h));
            }
            ProjectState::FormatChanged { from, to } => {
                let name = |id: &str| REGISTRY.display_name_of(id).to_string();
                let offer = RebuildOffer::FormatChanged {
                    from: name(&from),
                    to: name(&to),
                };
                ws.notice = Some(offer.stale_notice());
                self.dialog = Some(Dialog::RebuildOffer(offer));
            }
            ProjectState::NeedsRebuild(n) => {
                // A context change, or no edited repeatable to name, gets
                // the generic offer; otherwise the edited files are listed.
                let offer = if n.context_changed || n.edited_repeatables.is_empty() {
                    RebuildOffer::ContextChanged
                } else {
                    RebuildOffer::RepeatablesEdited {
                        files: n.edited_repeatables.iter().map(|u| u.file_name()).collect(),
                    }
                };
                ws.notice = Some(offer.stale_notice());
                self.dialog = Some(Dialog::RebuildOffer(offer));
            }
        }
    }

    // ------------------------------------------------------------ gates

    fn trust_folder(&mut self) {
        self.dialog = None;
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let pending = ws.pending_build.is_some();
        let Some(p) = ws.project_mut() else {
            return;
        };
        self.prefs.trust.trust_folder(p.project.key());
        self.after_trust(pending);
    }

    fn trust_image(&mut self) {
        let Some(Dialog::ImageTrust { image, .. }) = self.dialog.take() else {
            return;
        };
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let pending = ws.pending_build.is_some();
        let Some(p) = ws.project_mut() else {
            return;
        };
        self.prefs.trust.trust_image(p.project.key(), &image);
        self.after_trust(pending);
    }

    /// A trust decision was recorded: re-gate the project, then resume the
    /// build it held back (`pending`) or show the new status.
    fn after_trust(&mut self, pending: bool) {
        self.prefs_dirty = true;
        let Some(p) = self.workspace.as_mut().and_then(Workspace::project_mut) else {
            return;
        };
        p.status.reclassify(&p.project, &self.prefs.trust);
        if pending {
            self.resume_pending_build();
        } else {
            let status = p.status.clone();
            self.apply_inspected(Inspected {
                status,
                render: None,
                reload: false,
            });
        }
    }

    fn set_dialect(&mut self, dialect: Dialect) {
        self.dialog = None;
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let doc = ws.doc.clone();
        let Some(p) = ws.project_mut() else {
            return;
        };
        match p.project.set_dialect(doc.as_ref(), dialect) {
            Ok(saved) => {
                ws.doc = Some(saved.clone());
                ws.base = Some(saved);
                ws.bump();
                let resume = ws.pending_build.is_some();
                // The status re-reads the toml (dialect is now configured).
                self.inspect(false);
                if resume && let Some(ws) = self.workspace.as_mut() {
                    // The next inspect drives the gates; a Rebuild asked
                    // before the dialect existed runs from there.
                    ws.pending_build = None;
                }
            }
            Err(e) => {
                self.dialog = Some(Dialog::message("Could not save the dialect", e.to_string()))
            }
        }
    }

    /// Stores the values from the placeholder dialog in local preferences
    /// (per migrations folder, never the repo) and runs the build it was
    /// shown for. A retry that still misses names shows the dialog again
    /// with only those.
    fn save_placeholder_values(&mut self, fields: Vec<(String, String)>) {
        let mode = match self.dialog.take() {
            Some(Dialog::PlaceholderValues(s)) => s.mode,
            other => {
                self.dialog = other;
                return;
            }
        };
        let Some(key) = self
            .workspace
            .as_ref()
            .and_then(Workspace::project)
            .map(|p| p.project.key().clone())
        else {
            return;
        };
        for (name, value) in &fields {
            self.prefs.trust.set_env_value(&key, name, value);
        }
        self.prefs_dirty = true;
        self.request_build(mode);
    }

    /// "Placeholder values…": every name the migrations need a throwaway
    /// value for, filled in with the stored values. Saving rebuilds.
    fn show_placeholder_values(&mut self) {
        let Some(p) = self.workspace.as_ref().and_then(Workspace::project) else {
            return;
        };
        let names = match sh_sources::required_values(&p.status.units) {
            Ok(names) => names,
            Err(e) => {
                let d = Dialog::message("Can't read the placeholders", e.to_string());
                self.replace_dialog(d);
                return;
            }
        };
        if names.is_empty() {
            let d = Dialog::message(
                "Placeholder values",
                "The project defines every placeholder its migrations use; there is nothing to enter.",
            );
            self.replace_dialog(d);
            return;
        }
        let key = p.project.key();
        let fields = names
            .into_iter()
            .map(|n| {
                let v = self.prefs.trust.env_value(key, &n).unwrap_or_default();
                (n, v)
            })
            .collect();
        self.replace_dialog(Dialog::PlaceholderValues(PlaceholderValuesState {
            fields,
            mode: BuildMode::Auto,
        }));
    }

    fn resume_pending_build(&mut self) {
        if let Some(mode) = self.workspace.as_mut().and_then(|w| w.pending_build.take()) {
            self.request_build(mode);
        }
    }

    // ------------------------------------------------------------ builds

    /// Starts a build (or queues it when one runs). Every trigger passes the
    /// dialect, EULA, folder-trust and image-trust gates first.
    pub fn request_build(&mut self, mode: BuildMode) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        // A DBML document never builds: it is read and parsed (KTD5).
        if ws.source.is_dbml() {
            self.request_dbml_parse();
            return;
        }
        if ws.build.is_busy() {
            ws.build.queued = Some(mode);
            self.toast("A build is already running; this one is queued.");
            return;
        }
        let (input, options, purpose) = match &ws.source {
            Source::Scratch(s) => {
                let Some(input) = s.build_input() else {
                    self.toast("This pasted SQL has no dialect.");
                    return;
                };
                let options = sh_engine::SessionOptions {
                    accept_mssql_eula: self.prefs.accept_mssql_eula,
                    ..sh_engine::SessionOptions::default()
                };
                (input, options, BuildPurpose::Scratch)
            }
            Source::Project(p) => {
                let Some(dialect) = p.status.dialect() else {
                    let candidates = match &p.status.dialect {
                        sh_project::DialectStatus::Ambiguous { candidates }
                            if !candidates.is_empty() =>
                        {
                            candidates.clone()
                        }
                        _ => Dialect::ALL.to_vec(),
                    };
                    ws.pending_build = Some(mode);
                    self.dialog = Some(Dialog::Dialect { candidates });
                    return;
                };
                match sh_pipeline::gate_build(
                    &p.project,
                    &REGISTRY,
                    ws.doc.as_ref(),
                    dialect,
                    mode,
                    &self.prefs.trust,
                    self.prefs.accept_mssql_eula,
                ) {
                    Ok(gated) => {
                        let purpose = sh_pipeline::Purpose::of(ws.snapshot.as_ref());
                        (gated.input, gated.options, purpose.into())
                    }
                    Err(Refusal::EulaNotAccepted) => {
                        ws.pending_build = Some(mode);
                        self.dialog = Some(Dialog::Eula);
                        return;
                    }
                    Err(Refusal::Gate(ProjectError::NotTrusted)) => {
                        ws.pending_build = Some(mode);
                        let folder = display_path(Path::new(&p.project.key().folder))
                            .display()
                            .to_string();
                        self.dialog = Some(Dialog::Trust { folder });
                        return;
                    }
                    Err(Refusal::Gate(ProjectError::NeedsImageTrust { repo_id, image })) => {
                        ws.pending_build = Some(mode);
                        self.dialog = Some(Dialog::ImageTrust { repo_id, image });
                        return;
                    }
                    Err(e) => {
                        self.dialog = Some(Dialog::message("Can't build", e.to_string()));
                        return;
                    }
                }
            }
        };
        // Every gate passed: the build starts now, so history ends first
        // (history KTD14). A declined gate returned above with history open.
        self.exit_history();
        let id = self.next_job_id();
        let cancel = CancelToken::new();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        ws.notice = None;
        ws.build.running = Some(RunningBuild {
            id,
            cancel: cancel.clone(),
            progress: None,
            mode,
            purpose,
            started: Instant::now(),
            emulated: mode == BuildMode::Auto
                && sh_engine::drivers::is_emulated_here(input.dialect),
        });
        if purpose == BuildPurpose::Update && ws.last_new.is_none() {
            ws.last_new = ws.project().and_then(|p| match &p.status.state {
                ProjectState::NewMigrations(n) => Some(n.clone()),
                _ => None,
            });
        }
        tracing::info!(id, ?mode, ?purpose, "build started");
        self.services.builds.start(
            BuildRequest {
                id,
                input,
                mode,
                options,
                allow_remote: self.prefs.docker_allow_remote,
                cancel,
            },
            self.sender(),
            &self.services.runtime,
        );
    }

    pub(crate) fn on_build_finished(&mut self, id: u64, outcome: Result<BuildResult, BuildError>) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(run) = ws.build.running.take_if(|r| r.id == id) else {
            return;
        };
        let workspace = ws.id;
        match outcome {
            Ok(result) => {
                ws.build_failure = None;
                ws.warnings = result.warnings.iter().map(ToString::to_string).collect();
                ws.build.post = true;
                let job: Option<Box<dyn FnOnce() -> AppEvent + Send>> =
                    match (&ws.source, run.purpose) {
                        (Source::Project(p), BuildPurpose::First) => {
                            let project = p.project.clone();
                            let existing = p.status.doc.clone();
                            Some(Box::new(move || {
                                let r =
                                    sh_pipeline::save_first(&project, existing.as_ref(), &result)
                                        .map_err(|e| e.to_string());
                                AppEvent::FirstBuildSaved {
                                    workspace,
                                    id,
                                    result: r,
                                }
                            }))
                        }
                        (Source::Project(p), _) => {
                            let project = p.project.clone();
                            ws.snapshot.clone().map(|old| {
                                Box::new(move || {
                                    let r = sh_pipeline::prepare_preview(
                                        &project, &REGISTRY, &old, &result,
                                    )
                                    .map_err(|e| e.to_string());
                                    // Checked here, off the UI thread (KTD2).
                                    let lint =
                                        r.as_ref().ok().filter(|p| !p.changes.is_empty()).map(
                                            |p| {
                                                PreviewLint::check(
                                                    &old.schema,
                                                    &p.snapshot.schema,
                                                    p.snapshot.provenance.dialect,
                                                )
                                            },
                                        );
                                    AppEvent::UpdatePrepared {
                                        workspace,
                                        id,
                                        result: r,
                                        lint,
                                    }
                                })
                                    as Box<dyn FnOnce() -> AppEvent + Send>
                            })
                        }
                        (Source::Scratch(s), _) => {
                            let mut session = s.clone();
                            Some(Box::new(move || {
                                let placer = canonical_placer();
                                session.apply_schema(&result.schema, &placer);
                                let r = session
                                    .save()
                                    .map(|_| {
                                        (
                                            result.schema.clone(),
                                            session.doc.clone(),
                                            result.executed(),
                                        )
                                    })
                                    .map_err(|e| e.to_string());
                                AppEvent::ScratchBuilt {
                                    workspace,
                                    id,
                                    result: r,
                                }
                            }))
                        }
                    };
                match job {
                    Some(job) => self.spawn_job(job),
                    None => {
                        ws.build.post = false;
                        self.end_build_cycle();
                    }
                }
            }
            Err(BuildError::NeedsValues { names }) => {
                // Nothing ran: ask for the values, then retry this build.
                ws.restore_pending_new();
                let fields = names.into_iter().map(|n| (n, String::new())).collect();
                self.dialog = Some(Dialog::PlaceholderValues(PlaceholderValuesState {
                    fields,
                    mode: run.mode,
                }));
                self.end_build_cycle();
            }
            Err(BuildError::Cancelled) => {
                // The new migrations it ran for are still new.
                ws.restore_pending_new();
                self.toast("Build cancelled. The diagram is unchanged.");
                self.end_build_cycle();
            }
            Err(e) => {
                tracing::warn!(kind = e.kind(), "build failed");
                ws.restore_pending_new();
                let view = BuildErrorView::new(&e, run.mode);
                ws.build_failure = Some(view.clone());
                self.dialog = Some(Dialog::BuildError(view));
                self.end_build_cycle();
            }
        }
    }

    pub(crate) fn on_first_build_saved(&mut self, _id: u64, result: Result<SavedBuild, String>) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        ws.build.post = false;
        match result {
            Ok(saved) => {
                let mirror = mirror_error(&saved);
                adopt_saved_build(ws, saved);
                self.arrange = None;
                self.canvas_requests.push(CanvasRequest::Fit);
                if let Some(e) = mirror {
                    self.toast(e);
                }
                // Both files were (re)written: the git chip reads them again.
                self.refresh_git();
                self.refresh_provenance();
            }
            Err(e) => {
                self.dialog = Some(Dialog::message("Could not save the diagram", e));
            }
        }
        self.end_build_cycle();
    }

    pub(crate) fn on_update_prepared(
        &mut self,
        _id: u64,
        result: Result<UpdatePreview, String>,
        lint: Option<PreviewLint>,
    ) {
        match result {
            Ok(preview) => {
                // Nothing to review: record the new migrations right away.
                let auto_accept = preview
                    .changes
                    .is_empty()
                    .then(|| preview.suggested.clone());
                // Old findings are partitioned by the document as it is now.
                let doc = self.workspace.as_ref().and_then(|w| w.doc.clone());
                let lint = lint.zip(doc);
                self.dialog = Some(Dialog::DiffPreview(Box::new(DiffPreviewState::new(
                    preview, lint,
                ))));
                if let Some(accepted) = auto_accept {
                    self.apply_update(accepted);
                }
            }
            Err(e) => {
                if let Some(ws) = self.workspace.as_mut() {
                    ws.build.post = false;
                }
                self.dialog = Some(Dialog::message("Could not compare the new schema", e));
                self.end_build_cycle();
            }
        }
    }

    /// "Apply" in the diff preview: reconcile against the document as it is
    /// now, save both files (an undo fence).
    fn apply_update(&mut self, accepted: AcceptedChanges) {
        let Some(Dialog::DiffPreview(state)) = self.dialog.take() else {
            return;
        };
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let (Some(doc), Some(p)) = (ws.doc.clone(), ws.project()) else {
            return;
        };
        let project = p.project.clone();
        let workspace = ws.id;
        ws.applying = true;
        let preview = state.preview;
        self.spawn_job(move || AppEvent::UpdateApplied {
            workspace,
            result: sh_pipeline::apply_preview(&project, &doc, &preview, &accepted)
                .map_err(|e| e.to_string()),
        });
    }

    fn save_parse_only(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let (Some(snapshot), Some(mut doc), Some(p)) =
            (ws.unsaved_parse_only.clone(), ws.doc.clone(), ws.project())
        else {
            return;
        };
        let project = p.project.clone();
        // Saving a rebuild records the format it was built as (KTD9).
        doc.source.adapter = project.adapter_id().to_string();
        let workspace = ws.id;
        ws.applying = true;
        ws.build.post = true;
        self.spawn_job(move || AppEvent::UpdateApplied {
            workspace,
            result: project
                .save_build(&doc, &snapshot, ParseOnlyPolicy::ReplaceExecuted)
                .map(|report| SavedBuild {
                    doc,
                    snapshot,
                    report,
                })
                .map_err(|e| e.to_string()),
        });
    }

    pub(crate) fn on_update_applied(&mut self, result: Result<SavedBuild, String>) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        ws.applying = false;
        ws.build.post = false;
        match result {
            Ok(saved) => {
                ws.pending_new = None;
                ws.last_new = None;
                let mirror = mirror_error(&saved);
                adopt_saved_build(ws, saved);
                if let Some(e) = mirror {
                    self.toast(e);
                }
                self.arrange = None;
                self.refresh_git();
                self.refresh_provenance();
            }
            Err(e) => self.dialog = Some(Dialog::message("Could not apply the update", e)),
        }
        self.end_build_cycle();
    }

    /// Bookkeeping of "Cancel" in the diff preview (the dialog is already
    /// gone): the build cycle ends and the new migrations stay pending.
    fn cancel_update(&mut self) {
        if let Some(ws) = self.workspace.as_mut() {
            ws.build.post = false;
            ws.restore_pending_new();
        }
        self.end_build_cycle();
    }

    /// Puts `dialog` on screen. A diff preview it replaces is cancelled
    /// first, so the build slot it holds is released.
    fn replace_dialog(&mut self, dialog: Dialog) {
        if matches!(self.dialog, Some(Dialog::DiffPreview(_))) {
            self.dialog = None;
            self.cancel_update();
        }
        self.dialog = Some(dialog);
    }

    /// The build cycle ended: run what waited for it.
    fn end_build_cycle(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        if ws.build.is_busy() {
            return;
        }
        if std::mem::take(&mut ws.build.inspect_after) {
            if let Some(mode) = ws.build.queued.take() {
                ws.pending_build = Some(mode);
            }
            self.inspect(false);
            // A queued explicit request runs after the inspect settles.
            self.resume_pending_build_if_idle();
        } else if let Some(mode) = ws.build.queued.take() {
            self.request_build(mode);
        }
    }

    fn resume_pending_build_if_idle(&mut self) {
        let idle = self
            .workspace
            .as_ref()
            .is_some_and(|w| !w.build.is_busy() && w.pending_build.is_some());
        if idle && self.dialog.is_none() {
            self.resume_pending_build();
        }
    }

    // ------------------------------------------------------------ autosave

    pub(crate) fn run_autosave(&mut self, now: Instant) {
        // A merge or conflict on screen decides what the file gets first.
        let paused = matches!(
            self.dialog,
            Some(Dialog::ExternalMerge(_) | Dialog::Conflict(_))
        );
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        // History and a review hold every save until they close (history
        // KTD15, review KTD15).
        if paused
            || ws.unsaved_parse_only.is_some()
            || ws.applying
            || ws.save_blocked()
            || ws.in_history()
            || ws.in_review()
        {
            return;
        }
        // Runs every frame: decide first, clone the document only to save it.
        if ws.doc.is_none() || !ws.autosave.take_due(now) {
            return;
        }
        let Some(doc) = ws.doc.clone() else {
            return;
        };
        let workspace = ws.id;
        match &mut ws.source {
            Source::Project(p) => {
                let project = p.project.clone();
                // Written only while the file still holds what was last
                // loaded or saved (R17): a pulled change is merged, never
                // reverted.
                let base = ws.base.clone();
                self.spawn_job(move || {
                    let result = project.save_diagram_if_unchanged(&doc, base.as_ref());
                    AppEvent::DiagramSaved {
                        workspace,
                        doc: Box::new(doc),
                        result,
                    }
                });
            }
            Source::Scratch(s) => {
                s.doc = doc.clone();
                let session = s.clone();
                self.spawn_job(move || {
                    let result = session.save();
                    AppEvent::DiagramSaved {
                        workspace,
                        doc: Box::new(doc),
                        result,
                    }
                });
            }
        }
    }

    pub(crate) fn on_saved(&mut self, doc: DiagramDoc, result: Result<WriteOutcome, ProjectError>) {
        let now = Instant::now();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        match result {
            Ok(_) => {
                ws.autosave.finished();
                ws.base = Some(doc);
                ws.save_error = None;
                // The layout file changed on disk: the git chip reads it again.
                self.refresh_git();
            }
            Err(ProjectError::ChangedOnDisk { .. }) => {
                // Someone else wrote the file: merge it with the edits (a
                // clean merge is saved, overlaps open the merge dialog).
                ws.autosave.refused(now);
                self.reload_external_diagram();
            }
            Err(
                e @ (ProjectError::FileUnusable { .. }
                | ProjectError::ConflictMarkers { .. }
                | ProjectError::OutsideRepo { .. }),
            ) => {
                // The file can't be replaced as it is: keep the edits in
                // memory and stop saving until it is fixed and reloaded.
                ws.autosave.refused(now);
                let conflicted = matches!(e, ProjectError::ConflictMarkers { .. });
                ws.save_error = Some(SaveError {
                    message: format!("Not saving layout changes: {e}"),
                    blocked: true,
                });
                if conflicted {
                    // Opens the conflict resolver; the edits stay on screen.
                    self.inspect(false);
                }
            }
            Err(e) => {
                ws.autosave.failed(now);
                let first = ws.autosave.failures() == 1;
                ws.save_error = Some(SaveError {
                    message: format!("Layout changes are not saved yet ({e}); retrying."),
                    blocked: false,
                });
                if first {
                    self.toast(format!("Could not save the diagram: {e}"));
                }
            }
        }
    }

    /// Saves pending edits synchronously (closing a project, quitting). A
    /// pulled change that merges cleanly is merged and saved. On failure
    /// the edits stay in memory, still dirty, and the error is returned.
    pub fn flush_blocking(&mut self) -> Result<(), String> {
        let Some(ws) = self.workspace.as_mut() else {
            return Ok(());
        };
        if ws.unsaved_parse_only.is_some() || !ws.autosave.is_dirty() {
            return Ok(());
        }
        let Some(doc) = ws.doc.clone() else {
            return Ok(());
        };
        let saved = match &mut ws.source {
            Source::Project(p) => save_merging(&p.project, &doc, ws.base.as_ref()),
            Source::Scratch(s) => {
                s.doc = doc.clone();
                s.save().map(|_| doc).map_err(|e| e.to_string())
            }
        };
        match saved {
            Ok(saved) => {
                ws.autosave.reset();
                ws.doc = Some(saved.clone());
                ws.base = Some(saved);
                ws.save_error = None;
                Ok(())
            }
            Err(e) => {
                tracing::warn!(error = %e, "saving pending layout edits failed");
                Err(e)
            }
        }
    }

    /// Before leaving the open project: saves pending edits. When they
    /// can't be saved, asks whether to discard them (the developer may keep
    /// editing instead) and returns false.
    pub fn ensure_saved(&mut self, then: Leave) -> bool {
        let Err(message) = self.flush_blocking() else {
            return true;
        };
        let previous = match self.dialog.take() {
            Some(Dialog::UnsavedChanges { previous, .. }) => previous,
            d => d.map(Box::new),
        };
        self.dialog = Some(Dialog::UnsavedChanges {
            message,
            then,
            previous,
        });
        false
    }

    /// The window is closing: true when nothing unsaved is lost (saved now,
    /// or the developer chose to discard it). Otherwise the
    /// unsaved-changes dialog is up and the close must be cancelled.
    pub fn confirm_quit(&mut self) -> bool {
        if !self.quit_confirmed && self.ensure_saved(Leave::Quit) {
            self.quit_confirmed = true;
        }
        self.quit_confirmed
    }

    fn discard_unsaved(&mut self) {
        let Some(Dialog::UnsavedChanges { then, previous, .. }) = self.dialog.take() else {
            return;
        };
        if let Some(ws) = self.workspace.as_mut() {
            ws.autosave.discard();
            ws.save_error = None;
        }
        match then {
            Leave::Quit => {
                self.quit_confirmed = true;
                self.quit_requested = true;
            }
            Leave::Close => {
                self.close_workspace();
                // The pasted-SQL form that asked to close stays filled in.
                if let Some(d) = previous.filter(|d| matches!(**d, Dialog::PasteSql(_))) {
                    self.dialog = Some(*d);
                }
            }
            Leave::Open(path) => self.open_path(path),
        }
    }

    /// Closes the open workspace. Callers that can still ask the developer
    /// run [`AppState::ensure_saved`] first; here a failed save is logged.
    pub fn close_workspace(&mut self) {
        // History ends first, then pending edits are saved (history KTD15).
        // No view is restored: the canvas reset below wins.
        if let Some(ws) = self.workspace.as_mut() {
            ws.schema_history = None;
            // A review's in-flight git calls stop; late results are dropped
            // by the workspace id.
            if let Some(r) = ws.review.take() {
                r.cancel_jobs();
            }
        }
        let _ = self.flush_blocking();
        if let Some(ws) = self.workspace.as_ref()
            && let Some(run) = ws.build.running.as_ref()
        {
            run.cancel.cancel();
        }
        // The whole Ask AI panel goes (R25): a run is cancelled, and a
        // pending consent, results and status of this project are dropped.
        for effect in self.ai_panel.reset() {
            if let super::ai_panel::Effect::Cancel(token) = effect {
                token.cancel();
            }
        }
        self.workspace = None;
        self.arrange = None;
        self.sidebar = Default::default();
        self.right_panel = RightPanel::Inspector;
        self.canvas_tool = CanvasTool::Select;
        self.canvas_requests.push(CanvasRequest::Reset);
        self.dialog = None;
        // A toast's button (Undo delete) acted on this project.
        self.toasts.retain(|t| t.action.is_none());
        // The welcome screen probes the recent projects again next time.
        self.recent_probe.started = false;
        // A late git result of this workspace is dropped (R25).
        self.git.clear();
    }

    // ------------------------------------------------------------ watcher

    pub(crate) fn on_watch(&mut self, ev: WatchEvent) {
        tracing::debug!(?ev, "watch event");
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        match ev {
            WatchEvent::MigrationsChanged { .. } | WatchEvent::SnapshotFileChanged => {
                if ws.build.is_busy() {
                    ws.build.inspect_after = true;
                } else {
                    self.inspect(false);
                }
            }
            WatchEvent::DiagramFileChanged => self.reload_external_diagram(),
            WatchEvent::Error { message } => self.toast(format!("File watcher: {message}")),
        }
    }

    /// Re-reads `schemahouse.toml` (watcher, a refused save, "Reload"). A
    /// readable file replaces a clean document or is merged with pending
    /// edits; overlapping edits open the merge dialog (R17: neither side is
    /// dropped silently). A conflicted file opens the conflict resolver; an
    /// unreadable one pauses saving.
    fn reload_external_diagram(&mut self) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let Some(p) = ws.project() else {
            return;
        };
        let dirty = ws.autosave.is_dirty();
        match p.project.files().load_diagram() {
            FileLoad::Loaded(external) => {
                if ws.save_blocked() {
                    ws.save_error = None;
                }
                if ws.doc.as_ref() == Some(&external) {
                    ws.base = Some(external);
                    return;
                }
                if !dirty {
                    ws.doc = Some(external.clone());
                    ws.base = Some(external);
                    ws.history.fence();
                    ws.bump();
                    self.arrange = None;
                    self.toast("schemahouse.toml changed on disk and was reloaded.");
                    return;
                }
                let local = ws.doc.clone().unwrap_or_else(|| external.clone());
                // Without a base (the file was missing or unreadable when
                // loaded) nothing is taken as deleted: differing entries
                // become choices.
                let m = merge_three_way(&local, ws.base.as_ref(), &external);
                if m.is_clean() {
                    ws.doc = Some(m.merged);
                    ws.base = Some(external);
                    ws.bump();
                    ws.autosave.touch(Instant::now());
                    ws.autosave.request_flush();
                    self.arrange = None;
                } else {
                    self.replace_dialog(Dialog::ExternalMerge(Box::new(ExternalMergeState::new(
                        m, external,
                    ))));
                }
            }
            // Keys this build does not know (KTD1): show what it
            // understands, never merge, flush or save.
            FileLoad::LoadedReadOnly { value, message } => {
                ws.save_error = Some(read_only_save_error(&message));
                if !dirty && ws.doc.as_ref() != Some(&value) {
                    ws.doc = Some(value.clone());
                    ws.base = Some(value);
                    ws.history.fence();
                    ws.bump();
                    self.arrange = None;
                }
            }
            // Unsaved edits stay on screen while the resolver is open.
            FileLoad::Conflicted { .. } => self.inspect(!dirty),
            FileLoad::Invalid { message } => {
                ws.save_error = Some(SaveError {
                    message: format!("Not saving layout changes: {message}"),
                    blocked: true,
                });
            }
            FileLoad::Missing => {
                if ws.save_blocked() {
                    ws.save_error = None;
                }
                self.toast("schemahouse.toml was removed; it is written again on the next change.");
            }
        }
    }

    fn resolve_external(
        &mut self,
        choices: &std::collections::BTreeMap<sh_project::MergeKey, sh_project::Side>,
    ) {
        let Some(Dialog::ExternalMerge(state)) = self.dialog.take() else {
            return;
        };
        match state.outcome.resolve_with(choices) {
            Ok(doc) => {
                if let Some(ws) = self.workspace.as_mut() {
                    ws.doc = Some(doc);
                    ws.base = Some(state.external);
                    ws.bump();
                    ws.autosave.touch(Instant::now());
                    ws.autosave.request_flush();
                    self.arrange = None;
                }
            }
            Err(missing) => {
                let n = missing.len();
                self.dialog = Some(Dialog::ExternalMerge(state));
                self.toast(format!("Choose a side for {n} more entries."));
            }
        }
    }

    // ------------------------------------------------------------ conflicts

    fn resolve_diagram(&mut self, choice: DiagramChoice) {
        let Some(Dialog::Conflict(mut state)) = self.dialog.take() else {
            return;
        };
        let Some(c) = state.diagram.clone() else {
            self.dialog = Some(Dialog::Conflict(state));
            return;
        };
        let resolution = match choice {
            DiagramChoice::UseMine => DiagramResolution::UseMine,
            DiagramChoice::UseTheirs => DiagramResolution::UseTheirs,
            DiagramChoice::MergePerTable(choices) => match c.merge_per_table() {
                None => {
                    self.toast("A per-table merge needs both sides to be readable.");
                    self.dialog = Some(Dialog::Conflict(state));
                    return;
                }
                Some(m) if m.is_clean() => DiagramResolution::Merged(m.merged),
                Some(m) => match m.resolve_with(&choices) {
                    Ok(doc) => DiagramResolution::Merged(doc),
                    Err(missing) => {
                        self.toast(format!("Choose a side for {} more entries.", missing.len()));
                        self.dialog = Some(Dialog::Conflict(state));
                        return;
                    }
                },
            },
        };
        let Some(p) = self.workspace.as_ref().and_then(|w| w.project()) else {
            return;
        };
        match p.project.resolve_diagram_conflict(&c, resolution) {
            Ok(_) => {
                state.diagram = None;
                self.after_conflict_step(state);
            }
            Err(e) => {
                self.toast(e.to_string());
                self.dialog = Some(Dialog::Conflict(state));
            }
        }
    }

    fn resolve_snapshot(&mut self, side: sh_project::Side) {
        let Some(Dialog::Conflict(mut state)) = self.dialog.take() else {
            return;
        };
        let Some(c) = state.snapshot.clone() else {
            self.dialog = Some(Dialog::Conflict(state));
            return;
        };
        let Some(p) = self.workspace.as_ref().and_then(|w| w.project()) else {
            return;
        };
        match p.project.resolve_snapshot_conflict(&c, side) {
            Ok(_) => {
                state.snapshot = None;
                self.after_conflict_step(state);
            }
            Err(e) => {
                self.toast(e.to_string());
                self.dialog = Some(Dialog::Conflict(state));
            }
        }
    }

    fn after_conflict_step(&mut self, state: Box<ConflictState>) {
        if state.diagram.is_some() || state.snapshot.is_some() {
            self.dialog = Some(Dialog::Conflict(state));
            return;
        }
        let dirty = self
            .workspace
            .as_ref()
            .is_some_and(|w| w.autosave.is_dirty());
        if dirty {
            // Unsaved edits made before the conflict appeared are merged
            // with the resolved file, not replaced by it.
            self.reload_external_diagram();
            self.inspect(false);
        } else {
            self.inspect(true);
        }
    }

    // ------------------------------------------------------------ pasted SQL

    fn open_scratch(&mut self, path: &Path) {
        match ScratchSession::load(path) {
            Ok(session) => {
                if !self.ensure_saved(Leave::Open(path.to_path_buf())) {
                    return;
                }
                self.enter_scratch(session, BuildMode::ParseOnly);
            }
            Err(e) => {
                self.dialog = Some(Dialog::message("Could not open the diagram", e.to_string()))
            }
        }
    }

    /// Makes a pasted-SQL or DBML session the workspace (it joins the recent
    /// list) and builds or parses it.
    fn enter_scratch(&mut self, session: ScratchSession, mode: BuildMode) {
        self.close_workspace();
        self.prefs.add_recent(&session.path);
        self.prefs_dirty = true;
        let dbml_path = session.dbml_path();
        let mut ws = Workspace::new(Source::Scratch(Box::new(session.clone())));
        ws.doc = Some(session.doc.clone());
        ws.base = Some(session.doc);
        ws.dbml.watcher = dbml_path.and_then(|path| self.start_dbml_watcher(ws.id, &path));
        self.workspace = Some(ws);
        self.canvas_requests.push(CanvasRequest::Reset);
        self.request_build(mode);
    }

    fn create_from_paste(&mut self, name: &str, dialect: Dialect, ddl: &str, verify: bool) {
        if !self.ensure_saved(Leave::Close) {
            return;
        }
        let Some(dir) = self
            .services
            .dialogs
            .pick_folder("Choose a folder for the pasted SQL diagram")
        else {
            return;
        };
        match ScratchSession::create(&dir, name, ddl, dialect) {
            Ok(session) => {
                self.dialog = None;
                let mode = if verify {
                    BuildMode::Auto
                } else {
                    BuildMode::ParseOnly
                };
                self.enter_scratch(session, mode);
            }
            Err(e) => {
                if let Some(Dialog::PasteSql(s)) = self.dialog.as_mut() {
                    s.error = Some(e.to_string());
                } else {
                    self.toast(e.to_string());
                }
            }
        }
    }

    pub(crate) fn on_scratch_built(
        &mut self,
        _id: u64,
        result: Result<(SchemaModel, DiagramDoc, bool), String>,
    ) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        ws.build.post = false;
        match result {
            Ok((schema, doc, executed)) => {
                if let Source::Scratch(s) = &mut ws.source {
                    s.doc = doc.clone();
                }
                ws.set_schema(schema);
                ws.doc = Some(doc.clone());
                ws.base = Some(doc);
                ws.not_executed = !executed;
                ws.history.fence();
                ws.bump();
                self.canvas_requests.push(CanvasRequest::Fit);
            }
            Err(e) => self.dialog = Some(Dialog::message("Could not lay out the pasted SQL", e)),
        }
        self.end_build_cycle();
    }

    // ------------------------------------------------------------ DBML

    /// "Open DBML…" picked `path`: reads its `Project { database_type }`.
    /// A supported database, or an existing document for the file, opens
    /// right away; otherwise the developer picks the database (R5).
    fn open_dbml(&mut self, path: PathBuf) {
        if dbml_document_exists(&path) {
            // Its stored database is used; the one passed is ignored, so
            // the file is not read here.
            self.create_dbml(&path, DBML_FALLBACK_DIALECT);
            return;
        }
        match dbml_database(&path) {
            Ok(Some(d)) => self.create_dbml(&path, d),
            Ok(None) => self.replace_dialog(Dialog::ImportDbml(ImportDbmlState::new(path))),
            Err(e) => self.replace_dialog(Dialog::message("Could not open the DBML file", e)),
        }
    }

    /// Creates (or opens) the DBML document for `path` and shows it.
    fn create_dbml(&mut self, path: &Path, dialect: Dialect) {
        if !self.ensure_saved(Leave::Close) {
            return;
        }
        match ScratchSession::create_dbml(path, dialect) {
            Ok(session) => {
                self.dialog = None;
                self.enter_scratch(session, BuildMode::ParseOnly);
            }
            Err(e) => match self.dialog.as_mut() {
                Some(Dialog::ImportDbml(s)) => s.error = Some(e.to_string()),
                _ => self.replace_dialog(Dialog::message(
                    "Could not open the DBML file",
                    e.to_string(),
                )),
            },
        }
    }

    /// Watches a DBML document's `.dbml` file (KTD6); each change parses it
    /// again.
    fn start_dbml_watcher(
        &mut self,
        workspace: u64,
        path: &Path,
    ) -> Option<sh_project::ProjectWatcher> {
        if !self.services.watch {
            return None;
        }
        let tx = self.sender();
        match sh_project::watch_file(path, self.services.watch_config, move |event| {
            tx.send(AppEvent::DbmlFile { workspace, event })
        }) {
            Ok(w) => Some(w),
            Err(e) => {
                self.toast(format!("Watching the DBML file is off: {e}"));
                None
            }
        }
    }

    pub(crate) fn on_dbml_file(&mut self, event: FileWatchEvent) {
        tracing::debug!(?event, "DBML file event");
        match event {
            FileWatchEvent::Changed { .. } => self.request_dbml_parse(),
            FileWatchEvent::Error { message } => self.toast(format!("File watcher: {message}")),
        }
    }

    /// Reads, parses, applies and saves the open DBML document off the UI
    /// thread (KTD5). It starts from the layout on screen, unsaved edits
    /// included; a request made while a parse runs starts when it reports.
    pub fn request_dbml_parse(&mut self) {
        let job = self.next_job_id();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        if ws.dbml.job.is_some() {
            ws.dbml.again = true;
            return;
        }
        let Source::Scratch(s) = &mut ws.source else {
            return;
        };
        if !s.is_dbml() {
            return;
        }
        if let Some(doc) = &ws.doc {
            s.doc = doc.clone();
        }
        let mut session = (**s).clone();
        let workspace = ws.id;
        let generation = ws.generation;
        // The text of the last applied parse, while the layout and dialect
        // it was applied to are still the current ones.
        let last_text = ws
            .dbml
            .applied
            .as_ref()
            .filter(|a| a.generation == generation && a.dialect == session.dialect())
            .map(|a| a.text.clone());
        ws.dbml.job = Some(job);
        self.spawn_job(move || AppEvent::DbmlParsed {
            workspace,
            job,
            generation,
            result: dbml_parse_job(&mut session, last_text.as_deref()),
        });
    }

    pub(crate) fn on_dbml_parsed(
        &mut self,
        job: u64,
        generation: u64,
        result: Result<DbmlOutcome, String>,
    ) {
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        if ws.dbml.job != Some(job) {
            tracing::debug!(job, "dropped a superseded DBML parse");
            return;
        }
        ws.dbml.job = None;
        if ws.generation != generation {
            // The diagram changed while parsing (a move, an undo): parse
            // again from the layout as it is now, so the edit is kept.
            ws.dbml.again = false;
            self.request_dbml_parse();
            return;
        }
        match result {
            // What is shown is already this text's result: only a stale
            // read error (a restored file) goes.
            Ok(DbmlOutcome::Unchanged) => ws.notice = None,
            Ok(DbmlOutcome::Parsed(parsed)) => {
                let DbmlParsed {
                    schema,
                    doc,
                    warnings,
                    save_error,
                    text,
                } = *parsed;
                if let Source::Scratch(s) = &mut ws.source {
                    s.doc = doc.clone();
                }
                let dialect = doc.source.dialect;
                ws.set_schema(schema);
                ws.doc = Some(doc.clone());
                ws.base = Some(doc);
                ws.not_executed = false;
                ws.warnings = warnings;
                ws.notice = None;
                if save_error.is_none() {
                    ws.autosave.reset();
                }
                ws.bump();
                // A failed save is retried by the next parse.
                ws.dbml.applied = save_error.is_none().then_some(DbmlApplied {
                    text,
                    dialect,
                    generation: ws.generation,
                });
                if !ws.dbml.parsed {
                    ws.dbml.parsed = true;
                    ws.history.fence();
                    self.canvas_requests.push(CanvasRequest::Fit);
                }
                if let Some(e) = save_error {
                    self.toast(format!("Could not save the diagram: {e}"));
                }
            }
            Err(e) => {
                // The last diagram stays on screen (R6).
                ws.notice = Some(if ws.schema.is_some() {
                    format!("{e}. The diagram shows the last version that could be read.")
                } else {
                    e
                });
            }
        }
        if let Some(ws) = self.workspace.as_mut()
            && std::mem::take(&mut ws.dbml.again)
        {
            self.request_dbml_parse();
        }
    }

    // ------------------------------------------------------------ arrange

    fn arrange(&mut self, scope: LayoutScope) {
        if !self.surface_is_whole() {
            self.arrange_surface(&scope);
            return;
        }
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let (Some(schema), Some(doc)) = (ws.schema.clone(), ws.doc.clone()) else {
            return;
        };
        let generation = ws.generation;
        let workspace = ws.id;
        let label = match &scope {
            LayoutScope::All => "Arrange whole diagram".to_string(),
            LayoutScope::Schema(s) => format!("Arrange schema {s}"),
            LayoutScope::Area(a) => format!("Arrange area {a}"),
        };
        self.spawn_job(move || {
            let r = canonical_layout(&schema, &doc, &scope).map_err(|e| e.to_string());
            AppEvent::ArrangeReady {
                workspace,
                generation,
                label,
                viewpoint: None,
                result: r,
            }
        });
    }
}

/// The database a `.dbml` file names in `Project { database_type }`, when it
/// is a supported one. Reads at most `sh_dbml::MAX_DBML_BYTES`.
fn dbml_database(path: &Path) -> Result<Option<Dialect>, String> {
    let text = sh_project::read_dbml_file(path).map_err(|e| e.to_string())?;
    let import = sh_dbml::parse(&text, DBML_FALLBACK_DIALECT);
    Ok(import
        .project
        .database_type
        .as_deref()
        .and_then(sh_dbml::dialect_from_database_type))
}

/// Whether `<stem>.schemahouse.toml` already exists next to `dbml`.
fn dbml_document_exists(dbml: &Path) -> bool {
    sh_project::dbml_document_path(dbml).is_ok_and(|p| p.is_file())
}

/// "line 12: ..." (no line for warnings about the whole file).
fn dbml_warning(w: &sh_dbml::Warning) -> String {
    if w.line == 0 {
        w.message.clone()
    } else {
        format!("line {}: {}", w.line, w.message)
    }
}

/// The DBML document's parse job (KTD5): reads the `.dbml`, parses it with
/// the stored dialect (again with the file's own when its `database_type`
/// names another), applies it to `session`'s layout, lays out new
/// `TableGroup`s as areas and saves the document. Blocking. Only a read
/// failure is an error; a failed save is reported in the result.
pub fn parse_dbml_document(session: &mut ScratchSession) -> Result<DbmlParsed, String> {
    let text = session.read_dbml().map_err(|e| e.to_string())?;
    Ok(apply_dbml_text(session, text))
}

/// [`parse_dbml_document`], or [`DbmlOutcome::Unchanged`] without parsing
/// when the file holds `last_text`.
fn dbml_parse_job(
    session: &mut ScratchSession,
    last_text: Option<&str>,
) -> Result<DbmlOutcome, String> {
    let text = session.read_dbml().map_err(|e| e.to_string())?;
    if last_text == Some(text.as_str()) {
        return Ok(DbmlOutcome::Unchanged);
    }
    Ok(DbmlOutcome::Parsed(Box::new(apply_dbml_text(
        session, text,
    ))))
}

/// The part of [`parse_dbml_document`] after reading the file.
fn apply_dbml_text(session: &mut ScratchSession, text: String) -> DbmlParsed {
    let dialect = session.dialect().unwrap_or(DBML_FALLBACK_DIALECT);
    let placer = canonical_placer();
    let before = session.doc.clone();
    let mut import = sh_dbml::parse(&text, dialect);
    let mut applied = session.apply_dbml(&import, &placer);
    if let Some(d) = applied.dialect
        && d != dialect
    {
        session.doc = before;
        import = sh_dbml::parse(&text, d);
        applied = session.apply_dbml(&import, &placer);
    }
    let mut warnings: Vec<String> = import.warnings.iter().map(dbml_warning).collect();
    if let Err(e) = lay_out_new_groups(&import.schema, &mut session.doc, &applied) {
        warnings.push(e);
    }
    let save_error = session.save().err().map(|e| e.to_string());
    DbmlParsed {
        schema: import.schema,
        doc: session.doc.clone(),
        warnings,
        save_error,
        text: text.into(),
    }
}

/// Space kept between newly arranged groups and the rest of the diagram.
const GROUP_GAP: i64 = 80;

/// `(left, top, right, bottom)`.
type Bounds = (i64, i64, i64, i64);

fn bounds_at(x: i32, y: i32, w: i64, h: i64) -> Bounds {
    let (x, y) = (i64::from(x), i64::from(y));
    (x, y, x + w, y + h)
}

fn overlaps(a: &Bounds, b: &Bounds) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

fn union(rs: &[Bounds]) -> Option<Bounds> {
    rs.iter()
        .copied()
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
}

/// Lays out the `TableGroup`s whose tables were all placed by this apply
/// (`applied.new_groups`) with `sh_layout::apply_groupings` and adds an
/// area per group (KTD5). Only new tables move: the group members, plus
/// the other new tables when the diagram had no tables before. The
/// arranged block goes right of the existing content when it would
/// overlap it. Sizes come from the canonical metric (KTD1).
fn lay_out_new_groups(
    schema: &SchemaModel,
    doc: &mut DiagramDoc,
    applied: &DbmlApply,
) -> Result<(), String> {
    use sh_layout::{AiGroup, AiGroupings};
    if applied.new_groups.is_empty() {
        return Ok(());
    }
    let metrics = layout_metrics();
    // apply_groupings wants unique, valid names and each table once.
    let mut names = BTreeSet::new();
    let mut members = BTreeSet::new();
    let mut groups = Vec::new();
    let mut hints = std::collections::BTreeMap::new();
    for g in &applied.new_groups {
        let name = g.name.trim();
        if name.is_empty()
            || name.len() > sh_model::limits::MAX_IDENT_BYTES
            || groups.len() >= sh_model::limits::MAX_AREAS
            || !names.insert(name.to_string())
        {
            continue;
        }
        let tables: Vec<QualifiedName> = g
            .tables
            .iter()
            .filter(|t| !doc.is_hidden(t) && members.insert((*t).clone()))
            .cloned()
            .collect();
        if tables.is_empty() {
            continue;
        }
        groups.push(AiGroup {
            name: name.to_string(),
            tables,
            order: None,
        });
        hints.insert(name.to_string(), g);
    }
    if groups.is_empty() {
        return Ok(());
    }
    let first_open = doc.tables.keys().all(|q| applied.new_tables.contains(q));
    let arranged: BTreeSet<QualifiedName> = if first_open {
        applied.new_tables.clone()
    } else {
        members
    };
    let mut sub_schema = SchemaModel::new();
    for q in &arranged {
        if let Some(t) = schema.table(q) {
            sub_schema.insert_table(t.clone());
        }
    }
    let mut sub_doc = doc.clone();
    sub_doc.tables.retain(|q, _| arranged.contains(q));
    let style = GeometryStyle::default();
    let result = sh_layout::apply_groupings(
        &sub_schema,
        &sub_doc,
        &AiGroupings { groups },
        metrics,
        &style,
    )
    .map_err(|e| format!("The TableGroups could not be laid out: {e}"))?;

    let size = |q: &QualifiedName| -> (i64, i64) {
        let collapsed = doc.table(q).is_some_and(|l| l.collapsed);
        schema.table(q).map_or((0, 0), |t| {
            let s = sh_geometry::table::table_size(t, collapsed, metrics, &style);
            (s.w.ceil() as i64, s.h.ceil() as i64)
        })
    };
    // What must not be covered: the tables that keep their place, and the
    // existing areas and notes.
    let mut obstacles: Vec<Bounds> = Vec::new();
    for (q, l) in &doc.tables {
        if !arranged.contains(q) && schema.table(q).is_some() {
            let (w, h) = size(q);
            obstacles.push(bounds_at(l.x, l.y, w, h));
        }
    }
    for a in doc.areas.values() {
        obstacles.push(bounds_at(a.x, a.y, a.w.into(), a.h.into()));
    }
    for n in doc.notes.values() {
        obstacles.push(bounds_at(n.x, n.y, n.w.into(), n.h.into()));
    }
    let mut block: Vec<Bounds> = result
        .positions
        .iter()
        .filter(|(q, _)| arranged.contains(*q))
        .map(|(q, &(x, y))| {
            let (w, h) = size(q);
            bounds_at(x, y, w, h)
        })
        .collect();
    block.extend(
        result
            .areas
            .iter()
            .map(|a| bounds_at(a.x, a.y, a.w.into(), a.h.into())),
    );
    let (mut dx, mut dy) = (0i64, 0i64);
    if block
        .iter()
        .any(|b| obstacles.iter().any(|o| overlaps(b, o)))
        && let (Some(o), Some(b)) = (union(&obstacles), union(&block))
    {
        dx = o.2 + GROUP_GAP - b.0;
        dy = o.1 - b.1;
    }
    let shift = |v: i32, d: i64| sh_model::limits::clamp_coord(i64::from(v) + d);
    for (q, &(x, y)) in &result.positions {
        if arranged.contains(q)
            && let Some(l) = doc.tables.get_mut(q)
        {
            l.x = shift(x, dx);
            l.y = shift(y, dy);
        }
    }
    for a in &result.areas {
        let Some(hint) = hints.get(&a.label) else {
            continue;
        };
        // Membership as laid out (a table named by two groups is in the
        // first only).
        let hint = sh_dbml::GroupHint {
            tables: a.tables.clone(),
            ..(*hint).clone()
        };
        let (x, y) = (shift(a.x, dx), shift(a.y, dy));
        if sh_project::add_group_area(doc, &hint, x, y, a.w, a.h).is_none() {
            tracing::debug!(group = %hint.name, "no room for another area");
        }
    }
    Ok(())
}

/// The blocked-save notice for a `schemahouse.toml` loaded read-only
/// because it holds keys this build does not know (KTD1). `message` names
/// the file and the first unknown key and suggests an update.
fn read_only_save_error(message: &str) -> SaveError {
    SaveError {
        message: format!("Layout is read-only: {message}"),
        blocked: true,
    }
}

/// Saves `doc` over `base`; when the file changed on disk meanwhile, saves
/// the clean three-way merge instead. Overlapping changes are refused (the
/// developer decides in the merge dialog). Returns what was saved.
fn save_merging(
    project: &Project,
    doc: &DiagramDoc,
    base: Option<&DiagramDoc>,
) -> Result<DiagramDoc, String> {
    match project.save_diagram_if_unchanged(doc, base) {
        Ok(_) => Ok(doc.clone()),
        Err(ProjectError::ChangedOnDisk { .. }) => {
            let FileLoad::Loaded(external) = project.files().load_diagram() else {
                return Err("schemahouse.toml changed on disk while saving".into());
            };
            let m = merge_three_way(doc, base, &external);
            if !m.is_clean() {
                return Err(format!(
                    "schemahouse.toml changed on disk and {} of its entries overlap your unsaved layout edits",
                    m.conflicts.len()
                ));
            }
            project
                .save_diagram_if_unchanged(&m.merged, Some(&external))
                .map(|_| m.merged)
                .map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    }
}

fn p_key_folder(ws: &Workspace) -> String {
    ws.project()
        .map(|p| p.project.key().folder.clone())
        .unwrap_or_default()
}
