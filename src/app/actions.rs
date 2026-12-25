//! What the UI asks the state machine to do. Panels and dialogs return
//! [`UiAction`]s; [`super::state::AppState::dispatch`] performs them. Keeping
//! them as data makes the flow testable without clicking.

use std::collections::BTreeMap;
use std::path::PathBuf;

use sh_layout::LayoutScope;
use sh_model::{AcceptedChanges, Dialect, QualifiedName};
use sh_project::{MergeKey, Side};

use crate::canvas::DocCommand;

use super::prefs::ThemePref;

/// How a conflicted `schemahouse.toml` is resolved (R17, AE6).
#[derive(Debug, Clone, PartialEq)]
pub enum DiagramChoice {
    UseMine,
    UseTheirs,
    /// Per-entry choices for the conflicting entries of the per-table merge.
    MergePerTable(BTreeMap<MergeKey, Side>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    // ----- welcome / global
    OpenFolderDialog,
    OpenPath(PathBuf),
    RemoveRecent(PathBuf),
    /// The welcome screen appeared: read the recent projects' dialect and
    /// file count off the UI thread (once per appearance).
    ProbeRecentProjects,
    ShowPasteSql,
    RetryDocker,
    OpenSettings,
    /// Open Settings scrolled to the SQL Server license checkbox.
    OpenEulaSettings,
    CloseProject,
    ToggleTheme,
    SetTheme(ThemePref),
    SetColorTheme(super::theme::ColorTheme),
    ToggleSidebar,
    FitView,
    FocusSearch,
    /// Ctrl K: open the command palette, or close it when open. Does
    /// nothing while another modal is open.
    TogglePalette,
    /// Close the palette (Esc, backdrop click, or before running the
    /// chosen entry); focus returns where it was.
    ClosePalette,
    Undo,
    Redo,
    SaveNow,
    CloseDialog,
    // ----- open choices
    PickCandidate(usize),
    PickAdapter(String),
    /// "Open <project folder>" from the member-folder prompt.
    OpenMemberProject,
    // ----- gates
    TrustFolder,
    DeclineTrust,
    TrustImage,
    DeclineImageTrust,
    SetDialect(Dialect),
    /// "Save and build" in the placeholder-values dialog: store the
    /// (name, value) pairs in local preferences, then build (R10).
    SavePlaceholderValues(Vec<(String, String)>),
    /// "Placeholder values…": edit the stored throwaway values.
    ShowPlaceholderValues,
    AcceptEula,
    // ----- builds
    Rebuild,
    /// Run the new migrations (message bar "Run").
    RunNewMigrations,
    /// Hide the new-migrations message until the set of new files changes.
    LaterNewMigrations,
    AlwaysRunNewMigrations,
    CancelBuild,
    /// Show the last build failure again (message bar "Details").
    ShowBuildError,
    BuildParseOnly,
    SaveParseOnly,
    // ----- diff preview
    ApplyUpdate(AcceptedChanges),
    CancelUpdate,
    // ----- conflicts
    ResolveDiagram(DiagramChoice),
    ResolveSnapshot(Side),
    ResolveExternal(BTreeMap<MergeKey, Side>),
    /// Re-read `schemahouse.toml` after it couldn't be used or saved: a
    /// readable file is merged with the unsaved edits, a conflicted one opens
    /// the conflict resolver.
    ReloadDiagram,
    /// "Discard layout changes" in the unsaved-changes dialog: drop the
    /// edits that could not be saved and quit, close or open as asked.
    DiscardUnsaved,
    // ----- pasted SQL
    CreateFromPaste {
        name: String,
        dialect: Dialect,
        ddl: String,
        verify: bool,
    },
    VerifyInDatabase,
    // ----- DBML documents
    /// "Open DBML…": pick a `.dbml` file and open its document (asks for
    /// the database when the file names none).
    OpenDbmlDialog,
    /// Create (or open) the DBML document for `path` with `dialect` and
    /// show it.
    CreateDbml {
        path: PathBuf,
        dialect: Dialect,
    },
    // ----- arrange / AI / export
    Arrange(LayoutScope),
    ApplyArrangement,
    DiscardArrangement,
    /// Open Ask AI and start "Arrange into areas" (consent first).
    AiArrange,
    /// Probe the installed AI CLIs (AI menu opened before any probe).
    ProbeAi,
    /// An intent of the Ask AI panel (Allow, Don't send, Send, Apply, Try
    /// again…), see [`super::ai_panel::Intent`].
    AiPanel(super::ai_panel::Intent),
    /// Cancel the running AI request (kills the CLI's process tree).
    CancelAi,
    /// Open Ask AI to convert the deterministic DDL to this dialect (R19);
    /// Send in the panel runs it.
    AiExportDdl(Dialect),
    /// "Save as…" for AI-converted DDL.
    SaveAiDdl,
    /// Switch the AI provider (AI menu, panel select).
    SetAiProvider(sh_ai::ProviderId),
    /// The experimental opt-in for a provider (panel).
    SetAiExperimental(sh_ai::ProviderId, bool),
    OpenExport,
    /// Read the git state of the SchemaHouse files again (git chip popover
    /// opened, window focused). Coalesced with a job already running.
    RefreshGit,
    /// Read the repository's worktrees and local branches for the git
    /// chip's lists (popover opened).
    ListBranches,
    /// Switch this worktree to a local branch (git chip).
    SwitchBranch(String),
    /// Ask AI: show the AI panel on the right, or the inspector again.
    ToggleAiPanel,
    // ----- canvas (floating toolbar, KTD11)
    ZoomIn,
    ZoomOut,
    /// Zoom to 100 %.
    ResetZoom,
    /// A note in the middle of the view.
    AddNote,
    SetCanvasTool(super::state::CanvasTool),
    // ----- sidebar and inspector (U7)
    /// Icon rail: show this sidebar tab (opens the sidebar when hidden).
    SetSidebarTab(super::state::SidebarTab),
    /// Select these tables on the canvas and centre the first (a
    /// relationship picked in the sidebar). One table opens the inspector;
    /// none clears the selection.
    SelectTables(Vec<QualifiedName>),
    /// Migrations tab: select the visible tables the migration (index into
    /// the provenance units) created or altered (R14).
    SelectMigration(usize),
    /// The inspector's "Defined in" link: show the migration in the
    /// Migrations tab.
    RevealMigration(usize),
    // ----- schema checks (schema-lint U6)
    /// A finding picked in the Checks tab: select its table and centre it.
    /// A hidden table only opens in the inspector (it is not on the
    /// canvas, and unhiding it would be a committed change).
    SelectFinding(QualifiedName),
    /// Put this text on the clipboard (Copy SQL) with a "Copied" toast.
    CopyText(String),
    /// Copy every open finding as Markdown (R20).
    CopyChecksReport,
    /// Show or hide the finding markers on table headers (R9; a per-user
    /// preference).
    ToggleFindingMarkers,
    /// Dim every table without open findings, or stop doing so (R11).
    ToggleFindingsFilter,
    // ----- canvas surfaces
    /// Open a focus on the table (1 hop, both directions), replacing any
    /// focus or path session; past `focus::FOCUS_LIMIT` tables the R4
    /// prompt asks first.
    FocusOn(QualifiedName),
    /// Focus on the table open in the inspector (palette).
    FocusSelected,
    /// Open the palette's picker for "Focus on table…" (hidden tables
    /// included).
    PickFocusTable,
    /// Change the shown focus's hops, direction or exclusions (R2, R3),
    /// with the R4 check.
    SetFocus(super::canvas_surface::FocusSettings),
    /// The developer's answer to the R4 prompt.
    FocusPrompt(super::focus::FocusAnswer),
    /// Open the shortest foreign-key paths between two tables (R5); the
    /// same table twice or a view says why instead.
    FindPath {
        from: QualifiedName,
        to: QualifiedName,
    },
    /// "Find path from here": open the palette's target picker (hidden
    /// tables included).
    FindPathFrom(QualifiedName),
    /// Search the shown path again with these settings (another path,
    /// fewer avoided tables, "Search again").
    SetPath(super::canvas_surface::PathSettings),
    /// Avoid a table in the shown path and search again (R6).
    AvoidInPath(QualifiedName),
    /// Show the viewpoint with this id.
    OpenViewpoint(String),
    /// The canvas header's "Back to whole diagram" (R12).
    ShowWholeDiagram,
    /// Close the focus or path session: back to where it was opened.
    CloseSession,
    /// Add tables to the shown subset canvas, placed near related members.
    AddToCanvas(Vec<QualifiedName>),
    /// Add the tables behind the table's off-canvas relationships (R9).
    FollowRelations(QualifiedName),
    /// Take tables off the shown subset canvas.
    RemoveFromCanvas(Vec<QualifiedName>),
    /// Open the palette's table picker for "Add table to canvas…".
    PickTableToAdd,
    /// "Add anyway" in the prompt shown before an add would put more than
    /// `focus::FOCUS_LIMIT` tables on the canvas.
    ConfirmAddToCanvas(Vec<QualifiedName>),
    // ----- viewpoints
    /// Ask a name for a viewpoint holding the shown focus or path with its
    /// arrangement (R13, R14).
    SaveSessionAsViewpoint,
    /// Ask a name for a viewpoint holding these tables at their positions
    /// on the shown canvas (R13, R14).
    NewViewpointFromSelection(Vec<QualifiedName>),
    /// Ask a new name for the viewpoint with this id.
    RenameViewpoint(String),
    /// Delete the viewpoint with this id (undoable; a toast offers Undo).
    DeleteViewpoint(String),
    /// The delete toast's "Undo delete": undoes only while the newest step
    /// is still that viewpoint's delete (else a toast says it can't).
    UndoDeleteViewpoint(String),
    /// The name prompt's Save: checked (KTD5), then the viewpoint is
    /// created or renamed, or the prompt says why not.
    SubmitViewpointName(String),
    // ----- schema history (history U5)
    /// Open schema history after the replayed unit with this index, or jump
    /// there when history is open (R1, R6).
    OpenHistory(usize),
    /// "Open schema history": after the last replayed unit.
    OpenHistoryAtEnd,
    /// One migration back in history.
    PreviousMigration,
    /// One migration forward in history.
    NextMigration,
    /// Leave history: the live diagram with the view and selection it had
    /// (R3).
    ExitHistory,
    // ----- schema review (migration review U8)
    /// "Compare schema with...": open a review of the default base (R1,
    /// R2), or the base picker of the open review.
    StartReview,
    /// "Change base": open the base picker (R2).
    ChangeReviewBase,
    /// A base picked or typed in the picker (typed text is checked against
    /// KTD4 first).
    ChooseReviewBase(sh_project::BaseChoice),
    /// The picker's filter text, which is also the typed ref.
    SetReviewPickerQuery(String),
    /// The picker's merge-base / tip toggle.
    SetReviewBaseMode(sh_project::BaseMode),
    /// Close the picker (the review ends when it was its first screen).
    CloseReviewPicker,
    /// "Retry" after a timeout or a missing object.
    RetryReview,
    /// "Refresh" after the base moved (KTD15).
    RefreshReview,
    /// Tick or untick a rename suggestion (R17).
    SetReviewRename {
        from: QualifiedName,
        to: QualifiedName,
        accepted: bool,
    },
    /// "Changed only" on or off (R19).
    SetReviewChangedOnly(bool),
    /// Leave the review: the view and selection it had come back.
    ExitReview,
    /// Copy the review as pull-request Markdown (R20).
    CopyReviewMarkdown,
    /// Save the review's Markdown to a `.md` file (R20).
    SaveReviewMarkdown,
    // ----- document
    SelectTable(QualifiedName),
    /// An edit to the whole diagram's document.
    Doc(DocCommand),
    /// An edit made on the canvas, routed by the shown surface (a session's
    /// scratch document, a viewpoint, or the whole diagram).
    CanvasDoc(DocCommand),
}
