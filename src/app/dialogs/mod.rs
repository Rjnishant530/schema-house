//! Modal dialogs. The state machine keeps at most one [`Dialog`] in
//! `AppState::dialog`; [`show`] draws it (plus the build-progress window
//! and Settings) and returns the [`UiAction`]s the developer chose.

mod build_error;
mod build_progress;
mod conflict;
mod dialect;
mod diff_preview;
mod history_rewritten;
pub mod import_dbml;
mod paste_sql;
mod placeholder_values;
mod rebuild_offer;
pub mod settings;
mod trust;
pub mod viewpoint_name;

use std::collections::BTreeMap;
use std::path::PathBuf;

use eframe::egui::{self, Id, RichText, Ui};
use sh_model::{AcceptedChanges, ChangeSummary, DiagramDoc, Dialect, QualifiedName};
use sh_project::{
    BuildError, BuildMode, Conflicts, DiagramConflict, HistoryRewritten, MergeKey, MergeOutcome,
    Side, SnapshotConflict, UnreadableConflict, UpdatePreview,
};
use sh_sources::{AdapterMatch, CandidateFolder, RefusedFolder, SourceFolder, Tool};

use super::actions::UiAction;
use super::state::AppState;

pub use build_error::BuildErrorView;
pub use build_progress::EMULATED_NOTE;
pub use diff_preview::{
    CHECKS_HEADING, PreviewChecks, PreviewLint, added_finding_label, removed_suppression_label,
    resolved_finding_label,
};
pub use rebuild_offer::RebuildOffer;
pub use viewpoint_name::{NamePurpose, ViewpointNameState};

/// The cancel button of the focus-views prompts (R4 prompt, canvas limit,
/// viewpoint name).
pub const CANCEL: &str = "Cancel";

/// The dialog on screen.
pub enum Dialog {
    /// "Run migrations from this folder?" (R10, AE8).
    Trust {
        folder: String,
    },
    /// "Trust this image?" with the full image reference (AE8).
    ImageTrust {
        repo_id: String,
        image: String,
    },
    /// R6: ask once, stored in `schemahouse.toml`.
    Dialect {
        candidates: Vec<Dialect>,
    },
    /// R10: throwaway values for placeholders, kept in local preferences.
    PlaceholderValues(PlaceholderValuesState),
    /// SQL Server container EULA.
    Eula,
    /// R11 classified failure.
    BuildError(BuildErrorView),
    /// Edited or deleted migrations: offer a full rebuild.
    HistoryRewritten(HistoryRewritten),
    /// The format changed or a tool config changed: offer a rebuild or
    /// keep the current diagram (KTD9, KTD14).
    RebuildOffer(RebuildOffer),
    DiffPreview(Box<DiffPreviewState>),
    /// Git conflict markers in SchemaHouse files (R17, AE6).
    Conflict(Box<ConflictState>),
    /// `schemahouse.toml` changed on disk while local edits were pending.
    ExternalMerge(Box<ExternalMergeState>),
    PasteSql(PasteSqlState),
    /// "Open DBML…" for a file that names no supported database (R5).
    ImportDbml(ImportDbmlState),
    /// Folders found below the opened one: readable ones to pick, and
    /// refused ones (shown with their tool, never selectable).
    PickFolder {
        candidates: Vec<CandidateFolder>,
        refused: Vec<RefusedFolder>,
    },
    /// The opened folder is one migration of a larger project (or a tool
    /// config's folder): offer to open `project` instead.
    MemberOfProject {
        folder: PathBuf,
        project: PathBuf,
        tool: Tool,
    },
    PickAdapter {
        folder: SourceFolder,
        candidates: Vec<AdapterMatch>,
    },
    Message {
        title: String,
        body: String,
    },
    /// A focus would hold more than `focus::FOCUS_LIMIT` tables
    /// (focus-views R4).
    FocusLimit(Box<super::focus::FocusPrompt>),
    /// An add would take a canvas past `focus::FOCUS_LIMIT` tables
    /// (focus-views R4's assumption).
    CanvasLimit(Box<super::canvas_surface::CanvasLimitPrompt>),
    /// A name for a new viewpoint, or a new name for one (focus-views
    /// R13).
    ViewpointName(Box<ViewpointNameState>),
    /// Layout edits could not be saved and the developer is leaving the
    /// project: discard them, or keep editing (the dialog that was on
    /// screen, if any, comes back).
    UnsavedChanges {
        message: String,
        then: Leave,
        previous: Option<Box<Dialog>>,
    },
}

/// What the developer was doing when unsaved edits stopped them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leave {
    Quit,
    Close,
    Open(PathBuf),
}

impl Dialog {
    pub fn message(title: impl Into<String>, body: impl Into<String>) -> Self {
        Dialog::Message {
            title: title.into(),
            body: clean_paths(&body.into()),
        }
    }

    /// Short name (logs, tests).
    pub fn kind(&self) -> &'static str {
        match self {
            Dialog::Trust { .. } => "trust",
            Dialog::ImageTrust { .. } => "image_trust",
            Dialog::Dialect { .. } => "dialect",
            Dialog::PlaceholderValues(_) => "placeholder_values",
            Dialog::Eula => "eula",
            Dialog::BuildError(_) => "build_error",
            Dialog::HistoryRewritten(_) => "history_rewritten",
            Dialog::RebuildOffer(o) => o.kind(),
            Dialog::DiffPreview(_) => "diff_preview",
            Dialog::Conflict(_) => "conflict",
            Dialog::ExternalMerge(_) => "external_merge",
            Dialog::PasteSql(_) => "paste_sql",
            Dialog::ImportDbml(_) => "import_dbml",
            Dialog::PickFolder { .. } => "pick_folder",
            Dialog::MemberOfProject { .. } => "member_of_project",
            Dialog::PickAdapter { .. } => "pick_adapter",
            Dialog::Message { .. } => "message",
            Dialog::FocusLimit(_) => "focus_limit",
            Dialog::CanvasLimit(_) => "canvas_limit",
            Dialog::ViewpointName(_) => "viewpoint_name",
            Dialog::UnsavedChanges { .. } => "unsaved_changes",
        }
    }
}

/// Diff preview state: the preview, the rename checkboxes and what the
/// change does to the lint findings.
pub struct DiffPreviewState {
    pub preview: UpdatePreview,
    pub accepted: AcceptedChanges,
    /// `preview.summary(&accepted)`, rebuilt when a rename checkbox changes
    /// instead of every frame.
    summary: ChangeSummary,
    /// Added and resolved findings (schema-lint R18), rebuilt with
    /// `summary`. `None` when they could not be computed (no document).
    checks: Option<PreviewChecks>,
}

impl DiffPreviewState {
    /// Every suggested rename starts pre-checked (AE4).
    pub fn new(preview: UpdatePreview, lint: Option<(PreviewLint, DiagramDoc)>) -> Self {
        let accepted = preview.suggested.clone();
        let summary = preview.summary(&accepted);
        let checks = lint.map(|(lint, doc)| PreviewChecks::new(lint, doc, &preview, &accepted));
        DiffPreviewState {
            preview,
            accepted,
            summary,
            checks,
        }
    }

    pub fn checks(&self) -> Option<&PreviewChecks> {
        self.checks.as_ref()
    }

    /// Ticks or unticks a rename and rebuilds the summary and the checks.
    pub fn set_rename(&mut self, from: QualifiedName, to: QualifiedName, accepted: bool) {
        self.accepted.set_rename(from, to, accepted);
        self.summary = self.preview.summary(&self.accepted);
        if let Some(c) = self.checks.as_mut() {
            c.recompute(&self.preview, &self.accepted);
        }
    }
}

/// Conflict resolver state.
pub struct ConflictState {
    pub diagram: Option<DiagramConflict>,
    pub snapshot: Option<SnapshotConflict>,
    pub unreadable: Vec<UnreadableConflict>,
    pub merge: Option<MergeOutcome>,
    pub choices: BTreeMap<MergeKey, Side>,
    pub show_merge: bool,
}

impl ConflictState {
    pub fn new(c: &Conflicts) -> Self {
        let merge = c
            .diagram
            .as_ref()
            .and_then(DiagramConflict::merge_per_table);
        let choices = merge
            .as_ref()
            .map(|m| {
                m.conflicts
                    .iter()
                    .map(|k| (k.clone(), Side::Mine))
                    .collect()
            })
            .unwrap_or_default();
        ConflictState {
            diagram: c.diagram.clone(),
            snapshot: c.snapshot.clone(),
            unreadable: c.unreadable.clone(),
            merge,
            choices,
            show_merge: false,
        }
    }
}

/// External-change merge state.
pub struct ExternalMergeState {
    pub outcome: MergeOutcome,
    pub external: DiagramDoc,
    pub choices: BTreeMap<MergeKey, Side>,
}

impl ExternalMergeState {
    pub fn new(outcome: MergeOutcome, external: DiagramDoc) -> Self {
        let choices = outcome
            .conflicts
            .iter()
            .map(|k| (k.clone(), Side::Mine))
            .collect();
        ExternalMergeState {
            outcome,
            external,
            choices,
        }
    }
}

/// "Values for this project" form state (R10, KTD7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceholderValuesState {
    /// (placeholder name, value being edited), in name order.
    pub fields: Vec<(String, String)>,
    /// The build to run once the values are saved.
    pub mode: BuildMode,
}

/// Paste-SQL form state.
pub struct PasteSqlState {
    pub name: String,
    pub dialect: Dialect,
    pub ddl: String,
    pub error: Option<String>,
}

impl Default for PasteSqlState {
    fn default() -> Self {
        PasteSqlState {
            name: "pasted-schema".into(),
            dialect: Dialect::PostgreSql,
            ddl: String::new(),
            error: None,
        }
    }
}

/// "Open DBML" form state: the picked file and the database to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDbmlState {
    pub path: PathBuf,
    pub dialect: Dialect,
    pub error: Option<String>,
}

impl ImportDbmlState {
    /// PostgreSQL is preselected (R5).
    pub fn new(path: PathBuf) -> Self {
        ImportDbmlState {
            path,
            dialect: Dialect::PostgreSql,
            error: None,
        }
    }
}

/// Draws a modal with a heading; returns the action chosen inside.
pub(crate) fn modal(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    width: f32,
    body: impl FnOnce(&mut Ui) -> Option<UiAction>,
) -> (Option<UiAction>, bool) {
    let mut action = None;
    let resp = egui::Modal::new(Id::unique(("sh-dialog", id))).show(ctx, |ui| {
        ui.set_width(width);
        ui.heading(title);
        ui.add_space(6.0);
        action = body(ui);
    });
    (action, resp.should_close())
}

/// Draws the current dialog, the build-progress window and Settings.
pub fn show(ctx: &egui::Context, state: &mut AppState) -> Vec<UiAction> {
    let mut actions = Vec::new();
    if let Some(mut dialog) = state.dialog.take() {
        let action = draw(ctx, &mut dialog);
        state.dialog = Some(dialog);
        actions.extend(action);
    }
    if let Some(a) = build_progress::show(ctx, state) {
        actions.push(a);
    }
    actions.extend(settings::show(ctx, state));
    actions
}

fn draw(ctx: &egui::Context, dialog: &mut Dialog) -> Option<UiAction> {
    let (action, close) = match dialog {
        Dialog::Trust { folder } => trust::folder(ctx, folder),
        Dialog::ImageTrust { image, .. } => trust::image(ctx, image),
        Dialog::Dialect { candidates } => dialect::show(ctx, candidates),
        Dialog::PlaceholderValues(s) => placeholder_values::show(ctx, s),
        Dialog::Eula => settings::eula(ctx),
        Dialog::BuildError(v) => build_error::show(ctx, v),
        Dialog::HistoryRewritten(h) => history_rewritten::show(ctx, h),
        Dialog::RebuildOffer(o) => rebuild_offer::show(ctx, o),
        Dialog::DiffPreview(d) => diff_preview::show(ctx, d),
        Dialog::Conflict(c) => conflict::show(ctx, c),
        Dialog::ExternalMerge(m) => conflict::external(ctx, m),
        Dialog::PasteSql(p) => paste_sql::show(ctx, p),
        Dialog::ImportDbml(s) => import_dbml::show(ctx, s),
        Dialog::PickFolder {
            candidates,
            refused,
        } => pick_folder(ctx, candidates, refused),
        Dialog::MemberOfProject {
            folder,
            project,
            tool,
        } => member_of_project(ctx, folder, project, *tool),
        Dialog::PickAdapter { candidates, .. } => pick_adapter(ctx, candidates),
        Dialog::Message { title, body } => message(ctx, title, body),
        Dialog::FocusLimit(p) => super::focus::prompt(ctx, p),
        Dialog::CanvasLimit(p) => super::canvas_surface::canvas_limit_prompt(ctx, p),
        Dialog::ViewpointName(p) => viewpoint_name::show(ctx, p),
        Dialog::UnsavedChanges { message, then, .. } => unsaved(ctx, message, then),
    };
    if action.is_some() {
        return action;
    }
    if close {
        // Backdrop click / Escape: the dialog's "cancel".
        return Some(match dialog {
            Dialog::Trust { .. } => UiAction::DeclineTrust,
            Dialog::ImageTrust { .. } => UiAction::DeclineImageTrust,
            Dialog::DiffPreview(_) => UiAction::CancelUpdate,
            // Resolving conflicts and merges is required; keep them open.
            Dialog::Conflict(_) | Dialog::ExternalMerge(_) => return None,
            Dialog::FocusLimit(_) => UiAction::FocusPrompt(super::focus::FocusAnswer::Cancel),
            _ => UiAction::CloseDialog,
        });
    }
    None
}

fn message(ctx: &egui::Context, title: &str, body: &str) -> (Option<UiAction>, bool) {
    modal(ctx, "message", title, 420.0, |ui| {
        ui.label(body);
        ui.add_space(8.0);
        ui.button("OK").clicked().then_some(UiAction::CloseDialog)
    })
}

fn unsaved(ctx: &egui::Context, message: &str, then: &Leave) -> (Option<UiAction>, bool) {
    modal(
        ctx,
        "unsaved-changes",
        "Layout changes are not saved",
        440.0,
        |ui| {
            ui.label(clean_paths(message));
            ui.add_space(4.0);
            ui.label(weak(
                ui,
                "Your edits are still in memory. Keep editing to fix the file (then Reload), or discard them.",
            ));
            ui.add_space(8.0);
            let discard = match then {
                Leave::Quit => "Discard changes and quit",
                Leave::Close => "Discard changes and close",
                Leave::Open(_) => "Discard changes and open",
            };
            let mut out = None;
            ui.horizontal(|ui| {
                if ui.button("Keep editing").clicked() {
                    out = Some(UiAction::CloseDialog);
                }
                if ui.button(discard).clicked() {
                    out = Some(UiAction::DiscardUnsaved);
                }
            });
            out
        },
    )
}

fn pick_folder(
    ctx: &egui::Context,
    candidates: &[CandidateFolder],
    refused: &[RefusedFolder],
) -> (Option<UiAction>, bool) {
    let title = if candidates.is_empty() {
        "No folder here can be opened"
    } else {
        "Which folder holds the migrations?"
    };
    modal(ctx, "pick-folder", title, 460.0, |ui| {
        let mut out = None;
        if candidates.is_empty() {
            ui.label(format!(
                "SchemaHouse found migrations, but none in a format it reads. It reads: {}.",
                supported_formats()
            ));
            ui.add_space(6.0);
        }
        for (i, c) in candidates.iter().enumerate() {
            let best = c.best();
            let name = super::services::REGISTRY.display_name_of(best.adapter_id);
            if ui
                .button(format!("{}  ({name})", relative_label(&c.relative)))
                .clicked()
            {
                out = Some(UiAction::PickCandidate(i));
            }
        }
        if !refused.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("Not supported").strong());
            for r in refused {
                ui.add_enabled(
                    false,
                    egui::Button::new(format!(
                        "{}  ({})",
                        relative_label(&r.relative),
                        r.tool.display_name()
                    )),
                );
                ui.label(weak(ui, clean_paths(&r.reason)));
            }
        }
        ui.add_space(8.0);
        if ui.button("Cancel").clicked() {
            out = Some(UiAction::CloseDialog);
        }
        out
    })
}

fn relative_label(relative: &std::path::Path) -> String {
    let rel = relative.to_string_lossy();
    if rel.is_empty() {
        "This folder".to_string()
    } else {
        clean_paths(&rel)
    }
}

fn member_of_project(
    ctx: &egui::Context,
    folder: &std::path::Path,
    project: &std::path::Path,
    tool: Tool,
) -> (Option<UiAction>, bool) {
    modal(
        ctx,
        "member-of-project",
        "Open the project folder?",
        440.0,
        |ui| {
            ui.label(member_message(folder, project, tool));
            ui.add_space(8.0);
            let name = project
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| clean_paths(&project.to_string_lossy()));
            let mut out = None;
            ui.horizontal(|ui| {
                if ui.button(format!("Open {name}")).clicked() {
                    out = Some(UiAction::OpenMemberProject);
                }
                if ui.button("Cancel").clicked() {
                    out = Some(UiAction::CloseDialog);
                }
            });
            out
        },
    )
}

/// The member-folder prompt's text.
fn member_message(folder: &std::path::Path, project: &std::path::Path, tool: Tool) -> String {
    clean_paths(&format!(
        "{} belongs to a {} project. Its migrations folder is {}.",
        folder.display(),
        tool.display_name(),
        project.display()
    ))
}

/// The formats SchemaHouse reads, from the registry (for refusal messages).
pub(crate) fn supported_formats() -> String {
    let mut names: Vec<&str> = super::services::REGISTRY
        .adapters()
        .map(|a| a.display_name())
        .collect();
    names.sort_unstable();
    names.join(", ")
}

fn pick_adapter(ctx: &egui::Context, candidates: &[AdapterMatch]) -> (Option<UiAction>, bool) {
    modal(
        ctx,
        "pick-adapter",
        "Which migration format is this?",
        420.0,
        |ui| {
            let mut out = None;
            for m in candidates {
                let name = super::services::REGISTRY.display_name_of(m.adapter_id);
                if ui.button(name).clicked() {
                    out = Some(UiAction::PickAdapter(m.adapter_id.to_string()));
                }
            }
            ui.add_space(8.0);
            if ui.button("Cancel").clicked() {
                out = Some(UiAction::CloseDialog);
            }
            out
        },
    )
}

/// Strips Windows' `\\?\` verbatim prefixes from messages for display.
pub fn clean_paths(text: &str) -> String {
    text.replace(r"\\?\UNC\", r"\\").replace(r"\\?\", "")
}

/// Secondary text color.
pub(crate) fn weak(ui: &Ui, text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(ui.visuals().weak_text_color())
}

/// For build-error copy: only in Auto mode is parse-only a new option.
pub(crate) fn parse_only_offered(e: &BuildError, mode: BuildMode) -> bool {
    mode == BuildMode::Auto && e.offers_parse_only()
}
