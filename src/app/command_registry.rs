//! The command registry (KTD4): one definition per app command with its
//! label, shortcuts, availability (a disabled reason) and the [`UiAction`]
//! it dispatches. The toolbar, keyboard shortcuts ([`super::shortcuts`])
//! and the Ctrl K palette ([`super::palette`]) all read this table, so they
//! never disagree on whether a command is enabled or why not. The palette
//! only ever emits `UiAction`s, so it can't bypass the AI consent flow.
//!
//! Three entries are families expanded per state by [`entries`]:
//! "Arrange schema <name>" (one per schema when there is more than one),
//! "Convert DDL to <dialect> with AI…" (one per dialect other than the
//! project's) and "Open viewpoint <name>" (one per viewpoint).

use std::borrow::Cow;
use std::sync::LazyLock;

use eframe::egui::{Key, KeyboardShortcut, Modifiers};
use sh_layout::LayoutScope;
use sh_model::Dialect;

use super::actions::UiAction;
use super::ai_panel;
use super::canvas_surface::{self, SessionKind, Surface};
use super::state::{AppState, CanvasTool, SidebarTab, Source};
use super::viewpoints;

pub const UNDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
pub const REDO: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z);
/// Windows/Linux convention for redo.
pub const REDO_ALT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Y);
pub const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
pub const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
pub const TOGGLE_SIDEBAR: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::B);
pub const FIT_VIEW: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Num0);
pub const TOGGLE_THEME: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::L);
pub const SEARCH: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::F);
/// Ctrl K (Cmd K on macOS), matched on the logical key.
pub const PALETTE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::K);
/// Schema history steps (history KTD11): no text-field meaning on any
/// platform, unlike Alt+arrows (word jumps on macOS).
pub const PREVIOUS_MIGRATION: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND, Key::OpenBracket);
pub const NEXT_MIGRATION: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND, Key::CloseBracket);

/// Disabled reason of every project command while no project is open.
pub const OPEN_PROJECT_FIRST: &str = "Open a project first.";
/// Disabled reason of diagram commands before the first build finished.
pub const NO_DIAGRAM: &str = "There is no diagram yet.";
pub const BUILD_RUNNING: &str = "A build is running.";
pub const AI_PROBING: &str = "Looking for installed AI CLIs…";
pub const AI_RUNNING: &str = "An AI request is running.";
/// Undo/redo while an arrangement preview is on screen.
pub const PREVIEW_OPEN: &str = "Apply or discard the arrangement preview first.";
pub const NO_NEW_MIGRATIONS: &str = "There are no new migrations.";
pub const NO_PLACEHOLDERS: &str = "The migrations use no placeholders.";
/// Copy report before the schema checks of the shown schema finished.
pub const CHECKS_PENDING: &str = "The schema checks are still running.";

/// Every command. `ArrangeSchema` and `AiConvert` are families (see the
/// module docs); the rest are single entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CommandId {
    Open,
    OpenDbml,
    CloseProject,
    Rebuild,
    ArrangeAll,
    ArrangeSchema,
    Export,
    Undo,
    Redo,
    FitView,
    Save,
    Search,
    ToggleTheme,
    ToggleSidebar,
    Settings,
    AiArrange,
    AiConvert,
    Palette,
    AskAi,
    RunNewMigrations,
    PlaceholderValues,
    ZoomIn,
    ZoomOut,
    ResetZoom,
    AddNote,
    SelectTool,
    PanTool,
    ShowChecks,
    CopyChecksReport,
    ToggleFindingsFilter,
    ToggleFindingMarkers,
    AddTableToCanvas,
    FocusSelected,
    FocusOnTable,
    OpenViewpoint,
    ShowWholeDiagram,
    SaveAsViewpoint,
    NewViewpointFromSelection,
    RenameViewpoint,
    DeleteViewpoint,
    OpenHistory,
    PreviousMigration,
    NextMigration,
    ExitHistory,
    StartReview,
    ChangeReviewBase,
    ExitReview,
    CopyReviewMarkdown,
    SaveReviewMarkdown,
}

/// How a command builds its [`UiAction`].
#[derive(Clone, Copy)]
pub enum Factory {
    Fixed(fn(&AppState) -> UiAction),
    /// One entry per schema of the diagram.
    PerSchema(fn(String) -> UiAction),
    /// One entry per target dialect other than the project's.
    PerDialect(fn(Dialect) -> UiAction),
    /// One entry per viewpoint (by its id), in list order.
    PerViewpoint(fn(String) -> UiAction),
}

/// One row of the registry.
pub struct Command {
    pub id: CommandId,
    /// The stable name (palette search also matches it). The text shown can
    /// depend on state: see [`Command::title`].
    pub label: &'static str,
    /// One line describing the command (palette).
    pub detail: &'static str,
    /// Keyboard shortcuts; the first is the one shown.
    pub shortcuts: &'static [KeyboardShortcut],
    /// Listed in the palette.
    pub in_palette: bool,
    availability: fn(&AppState) -> Option<String>,
    pub factory: Factory,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Command")
            .field("id", &self.id)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl Command {
    /// `None` when the command can run now, else why not (one sentence).
    pub fn disabled_reason(&self, state: &AppState) -> Option<String> {
        (self.availability)(state)
    }

    pub fn is_enabled(&self, state: &AppState) -> bool {
        self.disabled_reason(state).is_none()
    }

    /// The shortcut shown in menus, tooltips and the palette.
    pub fn shortcut(&self) -> Option<KeyboardShortcut> {
        self.shortcuts.first().copied()
    }

    /// The text shown for this command now (toolbar and palette).
    pub fn title(&self, state: &AppState) -> Cow<'static, str> {
        match self.id {
            CommandId::Rebuild => match state.workspace.as_ref().map(|w| &w.source) {
                Some(Source::Scratch(_)) => "Re-parse".into(),
                _ => self.label.into(),
            },
            CommandId::ToggleTheme => format!("Theme: {}", state.prefs.theme.label()).into(),
            CommandId::ToggleSidebar if state.prefs.sidebar_open => "Hide sidebar".into(),
            CommandId::ToggleSidebar => "Show sidebar".into(),
            CommandId::ArrangeAll => match state.workspace.as_ref().map(|w| &w.surface) {
                Some(Surface::Session(s)) => match s.kind {
                    SessionKind::Focus(_) => "Arrange focus".into(),
                    SessionKind::Path(_) => "Arrange path".into(),
                },
                Some(Surface::Viewpoint(_)) => "Arrange viewpoint".into(),
                _ => self.label.into(),
            },
            _ => self.label.into(),
        }
    }

    /// The action of a single (non-family) command.
    pub fn action(&self, state: &AppState) -> Option<UiAction> {
        match self.factory {
            Factory::Fixed(f) => Some(f(state)),
            Factory::PerSchema(_) | Factory::PerDialect(_) | Factory::PerViewpoint(_) => None,
        }
    }
}

/// A command ready to show: what the palette lists.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: CommandId,
    pub title: String,
    /// The registry label (also searched).
    pub label: &'static str,
    pub detail: String,
    pub shortcut: Option<KeyboardShortcut>,
    pub disabled: Option<String>,
    pub action: UiAction,
}

pub static COMMANDS: &[Command] = &[
    Command {
        id: CommandId::Open,
        label: "Open…",
        detail: "Open a migrations folder",
        shortcuts: &[OPEN],
        in_palette: true,
        availability: always,
        factory: Factory::Fixed(|_| UiAction::OpenFolderDialog),
    },
    Command {
        id: CommandId::OpenDbml,
        label: "Open DBML…",
        detail: "Open a .dbml file as a diagram that follows the file",
        shortcuts: &[],
        in_palette: true,
        availability: always,
        factory: Factory::Fixed(|_| UiAction::OpenDbmlDialog),
    },
    Command {
        id: CommandId::CloseProject,
        label: "Close project",
        detail: "Close the open project",
        shortcuts: &[],
        in_palette: true,
        availability: needs_workspace,
        factory: Factory::Fixed(|_| UiAction::CloseProject),
    },
    Command {
        id: CommandId::Rebuild,
        label: "Rebuild",
        detail: "Run the migrations again and update the diagram",
        shortcuts: &[],
        in_palette: true,
        availability: rebuild_reason,
        factory: Factory::Fixed(rebuild_action),
    },
    Command {
        id: CommandId::ArrangeAll,
        label: "Arrange whole diagram",
        detail: "Preview a fresh layout of every table",
        shortcuts: &[],
        in_palette: true,
        availability: live_diagram_reason,
        factory: Factory::Fixed(|_| UiAction::Arrange(LayoutScope::All)),
    },
    Command {
        id: CommandId::ArrangeSchema,
        label: "Arrange schema",
        detail: "Preview a fresh layout of one schema",
        shortcuts: &[],
        in_palette: true,
        availability: whole_diagram_reason,
        factory: Factory::PerSchema(|s| UiAction::Arrange(LayoutScope::Schema(s))),
    },
    Command {
        id: CommandId::Export,
        label: "Export…",
        detail: "SVG, PNG, SQL or DBML",
        shortcuts: &[],
        in_palette: true,
        availability: export_reason,
        factory: Factory::Fixed(|_| UiAction::OpenExport),
    },
    Command {
        id: CommandId::Undo,
        label: "Undo",
        detail: "Undo the last layout edit",
        shortcuts: &[UNDO],
        in_palette: true,
        availability: undo_reason,
        factory: Factory::Fixed(|_| UiAction::Undo),
    },
    Command {
        id: CommandId::Redo,
        label: "Redo",
        detail: "Redo the last undone edit",
        shortcuts: &[REDO, REDO_ALT],
        in_palette: true,
        availability: redo_reason,
        factory: Factory::Fixed(|_| UiAction::Redo),
    },
    Command {
        id: CommandId::FitView,
        label: "Fit",
        detail: "Fit the whole diagram in view",
        shortcuts: &[FIT_VIEW],
        in_palette: true,
        availability: needs_workspace,
        factory: Factory::Fixed(|_| UiAction::FitView),
    },
    Command {
        id: CommandId::Save,
        label: "Save layout now",
        detail: "Write schemahouse.toml without waiting for autosave",
        shortcuts: &[SAVE],
        in_palette: true,
        availability: save_reason,
        factory: Factory::Fixed(|_| UiAction::SaveNow),
    },
    Command {
        id: CommandId::Search,
        label: "Search tables and columns",
        detail: "Focus the sidebar search",
        shortcuts: &[SEARCH],
        in_palette: true,
        availability: needs_workspace,
        factory: Factory::Fixed(|_| UiAction::FocusSearch),
    },
    Command {
        id: CommandId::ToggleTheme,
        label: "Toggle theme",
        detail: "Cycle System, Light and Dark",
        shortcuts: &[TOGGLE_THEME],
        in_palette: true,
        availability: always,
        factory: Factory::Fixed(|_| UiAction::ToggleTheme),
    },
    Command {
        id: CommandId::ToggleSidebar,
        label: "Toggle sidebar",
        detail: "Show or hide the table list",
        shortcuts: &[TOGGLE_SIDEBAR],
        in_palette: true,
        availability: needs_workspace,
        factory: Factory::Fixed(|_| UiAction::ToggleSidebar),
    },
    Command {
        id: CommandId::Settings,
        label: "Settings",
        detail: "Appearance, Docker, AI providers",
        shortcuts: &[],
        in_palette: true,
        availability: always,
        factory: Factory::Fixed(|_| UiAction::OpenSettings),
    },
    Command {
        id: CommandId::AiArrange,
        label: "AI arrange…",
        detail: "Ask an AI CLI to group the tables",
        shortcuts: &[],
        in_palette: true,
        availability: ai_arrange_reason,
        factory: Factory::Fixed(|_| UiAction::AiArrange),
    },
    Command {
        id: CommandId::AiConvert,
        label: "Convert DDL with AI",
        detail: "Ask an AI CLI to convert the schema SQL",
        shortcuts: &[],
        in_palette: true,
        availability: ai_convert_reason,
        factory: Factory::PerDialect(UiAction::AiExportDdl),
    },
    Command {
        id: CommandId::Palette,
        label: "Command palette",
        detail: "Search tables, columns and actions",
        shortcuts: &[PALETTE],
        in_palette: false,
        availability: always,
        factory: Factory::Fixed(|_| UiAction::TogglePalette),
    },
    Command {
        id: CommandId::AskAi,
        label: "Ask AI",
        detail: "Arrange into areas or convert the SQL with an AI CLI",
        shortcuts: &[],
        in_palette: true,
        availability: needs_diagram,
        factory: Factory::Fixed(|_| UiAction::ToggleAiPanel),
    },
    Command {
        id: CommandId::RunNewMigrations,
        label: "Run new migrations",
        detail: "Rebuild with the new migration files and show what changed",
        shortcuts: &[],
        in_palette: true,
        availability: run_new_reason,
        factory: Factory::Fixed(|_| UiAction::RunNewMigrations),
    },
    Command {
        id: CommandId::PlaceholderValues,
        label: "Placeholder values…",
        detail: "Change the throwaway values used for the migrations' placeholders, then rebuild",
        shortcuts: &[],
        in_palette: true,
        availability: placeholder_values_reason,
        factory: Factory::Fixed(|_| UiAction::ShowPlaceholderValues),
    },
    Command {
        id: CommandId::ZoomIn,
        label: "Zoom in",
        detail: "Zoom the canvas in one step",
        shortcuts: &[],
        in_palette: true,
        availability: needs_diagram,
        factory: Factory::Fixed(|_| UiAction::ZoomIn),
    },
    Command {
        id: CommandId::ZoomOut,
        label: "Zoom out",
        detail: "Zoom the canvas out one step",
        shortcuts: &[],
        in_palette: true,
        availability: needs_diagram,
        factory: Factory::Fixed(|_| UiAction::ZoomOut),
    },
    Command {
        id: CommandId::ResetZoom,
        label: "Zoom to 100%",
        detail: "Show the diagram at its actual size",
        shortcuts: &[],
        in_palette: true,
        availability: needs_diagram,
        factory: Factory::Fixed(|_| UiAction::ResetZoom),
    },
    Command {
        id: CommandId::AddNote,
        label: "Add note",
        detail: "Add a markdown note in the middle of the view",
        shortcuts: &[],
        in_palette: true,
        availability: add_note_reason,
        factory: Factory::Fixed(|_| UiAction::AddNote),
    },
    Command {
        id: CommandId::SelectTool,
        label: "Select",
        detail: "Click to select, drag to move tables",
        shortcuts: &[],
        in_palette: false,
        availability: needs_diagram,
        factory: Factory::Fixed(|_| UiAction::SetCanvasTool(CanvasTool::Select)),
    },
    Command {
        id: CommandId::PanTool,
        label: "Pan",
        detail: "Drag to move the view; the layout stays locked",
        shortcuts: &[],
        in_palette: false,
        availability: needs_diagram,
        factory: Factory::Fixed(|_| UiAction::SetCanvasTool(CanvasTool::Pan)),
    },
    Command {
        id: CommandId::ShowChecks,
        label: "Show checks",
        detail: "Schema design checks: missing keys, unindexed foreign keys, redundant indexes",
        shortcuts: &[],
        in_palette: true,
        availability: needs_workspace,
        factory: Factory::Fixed(|_| UiAction::SetSidebarTab(SidebarTab::Checks)),
    },
    Command {
        id: CommandId::CopyChecksReport,
        label: "Copy checks report",
        detail: "Copy every open finding as Markdown, ready for a pull request",
        shortcuts: &[],
        in_palette: true,
        availability: checks_report_reason,
        factory: Factory::Fixed(|_| UiAction::CopyChecksReport),
    },
    Command {
        id: CommandId::ToggleFindingsFilter,
        label: "Show only tables with findings",
        detail: "Dim every table without open schema check findings",
        shortcuts: &[],
        in_palette: true,
        availability: needs_diagram,
        factory: Factory::Fixed(|_| UiAction::ToggleFindingsFilter),
    },
    Command {
        id: CommandId::ToggleFindingMarkers,
        label: "Show finding markers",
        detail: "Show or hide the finding count on table headers (only on this computer)",
        shortcuts: &[],
        in_palette: true,
        availability: needs_diagram,
        factory: Factory::Fixed(|_| UiAction::ToggleFindingMarkers),
    },
    Command {
        id: CommandId::AddTableToCanvas,
        label: "Add table to canvas…",
        detail: "Pick a table to add to this focus, path or viewpoint",
        shortcuts: &[],
        in_palette: true,
        availability: add_table_reason,
        factory: Factory::Fixed(|_| UiAction::PickTableToAdd),
    },
    Command {
        id: CommandId::FocusSelected,
        label: "Focus on selected table",
        detail: "Show the selected table and its foreign-key neighbours on their own canvas",
        shortcuts: &[],
        in_palette: true,
        availability: focus_selected_reason,
        factory: Factory::Fixed(|_| UiAction::FocusSelected),
    },
    Command {
        id: CommandId::FocusOnTable,
        label: "Focus on table…",
        detail: "Pick a table to show with its foreign-key neighbours",
        shortcuts: &[],
        in_palette: true,
        availability: needs_diagram,
        factory: Factory::Fixed(|_| UiAction::PickFocusTable),
    },
    Command {
        id: CommandId::OpenViewpoint,
        label: "Open viewpoint",
        detail: "Show a saved table subset with its own arrangement",
        shortcuts: &[],
        in_palette: true,
        availability: needs_diagram,
        factory: Factory::PerViewpoint(UiAction::OpenViewpoint),
    },
    Command {
        id: CommandId::ShowWholeDiagram,
        label: canvas_surface::BACK_TO_WHOLE,
        detail: "Leave the focus, path or viewpoint",
        shortcuts: &[],
        in_palette: true,
        availability: show_whole_reason,
        factory: Factory::Fixed(|_| UiAction::ShowWholeDiagram),
    },
    Command {
        id: CommandId::SaveAsViewpoint,
        label: viewpoints::SAVE_AS_VIEWPOINT,
        detail: "Keep the shown focus or path as a named viewpoint in schemahouse.toml",
        shortcuts: &[],
        in_palette: true,
        availability: save_as_viewpoint_reason,
        factory: Factory::Fixed(|_| UiAction::SaveSessionAsViewpoint),
    },
    Command {
        id: CommandId::NewViewpointFromSelection,
        label: "New viewpoint from selection…",
        detail: "Keep the selected tables as a named viewpoint in schemahouse.toml",
        shortcuts: &[],
        in_palette: true,
        availability: new_viewpoint_reason,
        factory: Factory::Fixed(|s| {
            UiAction::NewViewpointFromSelection(s.canvas_selection.iter().cloned().collect())
        }),
    },
    Command {
        id: CommandId::RenameViewpoint,
        label: "Rename viewpoint…",
        detail: "Give the shown viewpoint another name",
        shortcuts: &[],
        in_palette: true,
        availability: shown_viewpoint_reason,
        factory: Factory::Fixed(|s| {
            UiAction::RenameViewpoint(s.shown_viewpoint().unwrap_or_default().to_string())
        }),
    },
    Command {
        id: CommandId::DeleteViewpoint,
        label: "Delete viewpoint",
        detail: "Delete the shown viewpoint (Undo brings it back)",
        shortcuts: &[],
        in_palette: true,
        availability: shown_viewpoint_reason,
        factory: Factory::Fixed(|s| {
            UiAction::DeleteViewpoint(s.shown_viewpoint().unwrap_or_default().to_string())
        }),
    },
    Command {
        id: CommandId::OpenHistory,
        label: "Open schema history",
        detail: "Show the diagram as it stood after each migration, read-only",
        shortcuts: &[],
        in_palette: true,
        availability: open_history_reason,
        factory: Factory::Fixed(|_| UiAction::OpenHistoryAtEnd),
    },
    Command {
        id: CommandId::PreviousMigration,
        label: "Previous migration",
        detail: "Show the diagram one migration earlier",
        shortcuts: &[PREVIOUS_MIGRATION],
        in_palette: true,
        availability: previous_migration_reason,
        factory: Factory::Fixed(|_| UiAction::PreviousMigration),
    },
    Command {
        id: CommandId::NextMigration,
        label: "Next migration",
        detail: "Show the diagram one migration later",
        shortcuts: &[NEXT_MIGRATION],
        in_palette: true,
        availability: next_migration_reason,
        factory: Factory::Fixed(|_| UiAction::NextMigration),
    },
    Command {
        id: CommandId::ExitHistory,
        label: "Exit history",
        detail: "Back to the live diagram",
        shortcuts: &[],
        in_palette: true,
        availability: exit_history_reason,
        factory: Factory::Fixed(|_| UiAction::ExitHistory),
    },
    Command {
        id: CommandId::StartReview,
        label: "Compare schema with…",
        detail: "Review what this branch changes in the schema, against a base commit, read-only",
        shortcuts: &[],
        in_palette: true,
        availability: start_review_reason,
        factory: Factory::Fixed(|_| UiAction::StartReview),
    },
    Command {
        id: CommandId::ChangeReviewBase,
        label: "Change review base…",
        detail: "Compare the schema with another branch, tag or commit",
        shortcuts: &[],
        in_palette: true,
        availability: in_review_reason,
        factory: Factory::Fixed(|_| UiAction::ChangeReviewBase),
    },
    Command {
        id: CommandId::ExitReview,
        label: "Exit review",
        detail: "Back to the diagram",
        shortcuts: &[],
        in_palette: true,
        availability: in_review_reason,
        factory: Factory::Fixed(|_| UiAction::ExitReview),
    },
    Command {
        id: CommandId::CopyReviewMarkdown,
        label: "Copy review as Markdown",
        detail: "Copy the schema review as Markdown, ready for a pull request",
        shortcuts: &[],
        in_palette: true,
        availability: review_output_reason,
        factory: Factory::Fixed(|_| UiAction::CopyReviewMarkdown),
    },
    Command {
        id: CommandId::SaveReviewMarkdown,
        label: "Save review as Markdown…",
        detail: "Save the schema review's Markdown to a .md file",
        shortcuts: &[],
        in_palette: true,
        availability: review_output_reason,
        factory: Factory::Fixed(|_| UiAction::SaveReviewMarkdown),
    },
];

/// The registry row of `id`.
pub fn command(id: CommandId) -> &'static Command {
    COMMANDS
        .iter()
        .find(|c| c.id == id)
        .expect("every CommandId has a registry row")
}

/// Every (shortcut, command), most specific first: `consume_shortcut`
/// ignores extra Shift, so Cmd+Shift+Z must be checked before Cmd+Z.
pub fn shortcut_table() -> &'static [(KeyboardShortcut, CommandId)] {
    static TABLE: LazyLock<Vec<(KeyboardShortcut, CommandId)>> = LazyLock::new(|| {
        let mut t: Vec<(KeyboardShortcut, CommandId)> = COMMANDS
            .iter()
            .flat_map(|c| c.shortcuts.iter().map(move |s| (*s, c.id)))
            .collect();
        t.sort_by_key(|(s, _)| std::cmp::Reverse(modifier_count(s.modifiers)));
        t
    });
    &TABLE
}

fn modifier_count(m: Modifiers) -> u8 {
    u8::from(m.alt)
        + u8::from(m.ctrl)
        + u8::from(m.shift)
        + u8::from(m.mac_cmd)
        + u8::from(m.command)
}

/// The palette's action list for the current state: every single command
/// marked `in_palette`, plus the expanded families.
pub fn entries(state: &AppState) -> Vec<Entry> {
    let mut out = Vec::new();
    for c in COMMANDS.iter().filter(|c| c.in_palette) {
        let disabled = c.disabled_reason(state);
        let entry = |title: String, action: UiAction| Entry {
            id: c.id,
            title,
            label: c.label,
            detail: c.detail.to_string(),
            shortcut: c.shortcut(),
            disabled: disabled.clone(),
            action,
        };
        match c.factory {
            Factory::Fixed(f) => out.push(entry(c.title(state).into_owned(), f(state))),
            Factory::PerSchema(f) => {
                for s in arrange_schemas(state) {
                    out.push(entry(format!("Arrange schema {s}"), f(s)));
                }
            }
            Factory::PerDialect(f) => {
                let Some(source) = project_dialect(state) else {
                    continue;
                };
                for d in Dialect::ALL.into_iter().filter(|d| *d != source) {
                    out.push(entry(
                        format!("Convert DDL to {} with AI…", d.display_name()),
                        f(d),
                    ));
                }
            }
            Factory::PerViewpoint(f) => {
                let Some(ws) = state.workspace.as_ref() else {
                    continue;
                };
                for (id, v) in ws.listed_viewpoints() {
                    out.push(entry(format!("Open viewpoint {}", v.name), f(id.clone())));
                }
            }
        }
    }
    out
}

/// The schemas the Arrange menu offers one by one (only when there is more
/// than one named schema).
pub fn arrange_schemas(state: &AppState) -> Vec<String> {
    let schemas: Vec<String> = state
        .workspace
        .as_ref()
        .and_then(|w| w.schema.as_ref())
        .map(|s| {
            s.schemas
                .iter()
                .filter(|n| !n.is_empty())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if schemas.len() > 1 {
        schemas
    } else {
        Vec::new()
    }
}

fn project_dialect(state: &AppState) -> Option<Dialect> {
    state.workspace.as_ref()?.doc.as_ref()?.source.dialect
}

// ------------------------------------------------------------ availability

fn always(_: &AppState) -> Option<String> {
    None
}

fn needs_workspace(state: &AppState) -> Option<String> {
    state
        .workspace
        .is_none()
        .then(|| OPEN_PROJECT_FIRST.to_string())
}

fn needs_diagram(state: &AppState) -> Option<String> {
    let Some(ws) = state.workspace.as_ref() else {
        return Some(OPEN_PROJECT_FIRST.into());
    };
    (!ws.has_diagram()).then(|| NO_DIAGRAM.to_string())
}

/// Unavailable with `reason` when `blocked`.
fn unless(blocked: bool, reason: &str) -> Option<String> {
    blocked.then(|| reason.to_string())
}

/// Copy report needs the findings of the shown schema and its dialect.
fn checks_report_reason(state: &AppState) -> Option<String> {
    needs_diagram(state).or_else(|| {
        state
            .workspace
            .as_ref()
            .filter(|w| w.findings().is_none() || w.dialect().is_none())
            .map(|_| CHECKS_PENDING.to_string())
    })
}

fn rebuild_reason(state: &AppState) -> Option<String> {
    needs_workspace(state).or_else(|| {
        state
            .workspace
            .as_ref()
            .filter(|w| w.build.is_busy())
            .map(|_| BUILD_RUNNING.to_string())
    })
}

fn rebuild_action(state: &AppState) -> UiAction {
    match state.workspace.as_ref().map(|w| &w.source) {
        Some(Source::Scratch(_)) => UiAction::BuildParseOnly,
        _ => UiAction::Rebuild,
    }
}

/// Why the layout of the shown canvas can't be edited now.
pub const NOT_EDITABLE: &str = "The layout can't be edited right now.";

/// Schema history is a read-only view (history R4, A7): edits, saves,
/// exports, arranges and AI requests wait for its end.
/// A schema review is read-only the same way (review R12).
fn history_reason(state: &AppState) -> Option<String> {
    unless(state.in_history(), super::history::READ_ONLY)
        .or_else(|| unless(state.in_review(), super::review::READ_ONLY))
}

/// A command that acts on the live diagram (arrange, export).
fn live_diagram_reason(state: &AppState) -> Option<String> {
    needs_diagram(state).or_else(|| history_reason(state))
}

fn save_reason(state: &AppState) -> Option<String> {
    needs_workspace(state).or_else(|| history_reason(state))
}

fn needs_editable_diagram(state: &AppState) -> Option<String> {
    live_diagram_reason(state).or_else(|| {
        state
            .workspace
            .as_ref()
            .filter(|w| w.read_only())
            .map(|_| NOT_EDITABLE.to_string())
    })
}

/// Notes are off in sessions and viewpoints (focus-views KTD9, R16).
fn add_note_reason(state: &AppState) -> Option<String> {
    needs_editable_diagram(state).or_else(|| state.annotation_reason().map(str::to_string))
}

/// Schema arranges and AI arrange work on the whole diagram only.
fn whole_diagram_reason(state: &AppState) -> Option<String> {
    live_diagram_reason(state).or_else(|| {
        unless(
            !state.surface_is_whole(),
            canvas_surface::WHOLE_ONLY_ARRANGE,
        )
    })
}

/// "Add table to canvas…" needs an editable subset canvas.
fn add_table_reason(state: &AppState) -> Option<String> {
    needs_diagram(state)
        .or_else(|| unless(state.surface_is_whole(), canvas_surface::SUBSET_ONLY))
        .or_else(|| unless(state.surface_read_only(), NOT_EDITABLE))
}

/// "Focus on selected table" needs a table open in the inspector.
fn focus_selected_reason(state: &AppState) -> Option<String> {
    needs_diagram(state).or_else(|| {
        unless(
            state.sidebar.selected.is_none(),
            super::focus::SELECT_A_TABLE,
        )
    })
}

/// "Back to whole diagram" needs a subset canvas.
fn show_whole_reason(state: &AppState) -> Option<String> {
    needs_diagram(state).or_else(|| unless(state.surface_is_whole(), viewpoints::ALREADY_WHOLE))
}

/// "Save as viewpoint…" needs a shown focus or path and an editable
/// layout.
fn save_as_viewpoint_reason(state: &AppState) -> Option<String> {
    needs_diagram(state)
        .or_else(|| {
            unless(
                state.surface_mode() != crate::canvas::CanvasMode::Session,
                viewpoints::SESSION_FIRST,
            )
        })
        .or_else(|| needs_editable_diagram(state))
}

/// "New viewpoint from selection…" needs selected tables and an editable
/// layout.
fn new_viewpoint_reason(state: &AppState) -> Option<String> {
    needs_diagram(state)
        .or_else(|| unless(state.canvas_selection.is_empty(), viewpoints::SELECT_TABLES))
        .or_else(|| needs_editable_diagram(state))
}

/// Rename and delete act on the shown viewpoint.
fn shown_viewpoint_reason(state: &AppState) -> Option<String> {
    needs_diagram(state)
        .or_else(|| {
            unless(
                state.shown_viewpoint().is_none(),
                viewpoints::VIEWPOINT_FIRST,
            )
        })
        .or_else(|| needs_editable_diagram(state))
}

/// "Open schema history" (opens at the last step, or jumps there).
fn open_history_reason(state: &AppState) -> Option<String> {
    needs_workspace(state).or_else(|| state.history_entry_reason().map(str::to_string))
}

/// The shown history step, or why the step commands are off (KTD11).
fn history_step(state: &AppState) -> Result<(usize, usize), String> {
    state
        .history_session()
        .map(|h| (h.step(), h.step_count()))
        .ok_or_else(|| super::history::HISTORY_FIRST.to_string())
}

fn previous_migration_reason(state: &AppState) -> Option<String> {
    match history_step(state) {
        Err(reason) => Some(reason),
        Ok((step, _)) => unless(step == 0, super::history::FIRST_STEP),
    }
}

fn next_migration_reason(state: &AppState) -> Option<String> {
    match history_step(state) {
        Err(reason) => Some(reason),
        Ok((step, count)) => unless(step + 1 >= count, super::history::LAST_STEP),
    }
}

/// R4, KTD15: the review's own availability reason.
fn start_review_reason(state: &AppState) -> Option<String> {
    if state.in_review() {
        return None;
    }
    state.review_entry_reason()
}

/// "Export…": the live diagram, or during a review the review image once
/// copy and export are allowed (review U10, R23).
fn export_reason(state: &AppState) -> Option<String> {
    if state.in_review() {
        return review_output_reason(state);
    }
    live_diagram_reason(state)
}

/// Review copy and export (R20, R23): off outside a review, and until the
/// comparison and its staleness are known (KTD8, KTD15).
fn review_output_reason(state: &AppState) -> Option<String> {
    state.review_output_reason().map(str::to_string)
}

fn in_review_reason(state: &AppState) -> Option<String> {
    unless(!state.in_review(), super::review::NOT_IN_REVIEW)
}

fn exit_history_reason(state: &AppState) -> Option<String> {
    unless(!state.in_history(), super::history::NOT_IN_HISTORY)
}

fn run_new_reason(state: &AppState) -> Option<String> {
    let Some(ws) = state.workspace.as_ref() else {
        return Some(OPEN_PROJECT_FIRST.into());
    };
    if ws.pending_new.is_none() {
        Some(NO_NEW_MIGRATIONS.into())
    } else if ws.build.is_busy() {
        Some(BUILD_RUNNING.into())
    } else {
        None
    }
}

/// Enabled for a project whose migrations carry placeholders (KTD7).
fn placeholder_values_reason(state: &AppState) -> Option<String> {
    let Some(ws) = state.workspace.as_ref() else {
        return Some(OPEN_PROJECT_FIRST.into());
    };
    let uses = ws
        .project()
        .is_some_and(|p| sh_sources::uses_substitution(&p.status.units));
    if !uses {
        Some(NO_PLACEHOLDERS.into())
    } else if ws.build.is_busy() {
        Some(BUILD_RUNNING.into())
    } else {
        None
    }
}

/// Undo and redo wait for an arrangement preview or a running AI request
/// ([`AppState::history_locked`]).
fn history_lock_reason(state: &AppState) -> Option<String> {
    if state.arrange.is_some() {
        Some(PREVIEW_OPEN.into())
    } else if state.ai_panel.is_running() {
        Some(AI_RUNNING.into())
    } else {
        None
    }
}

fn undo_reason(state: &AppState) -> Option<String> {
    needs_workspace(state)
        .or_else(|| history_reason(state))
        .or_else(|| history_lock_reason(state))
        .or_else(|| {
            state
                .workspace
                .as_ref()
                .filter(|_| !state.can_step_history(true))
                .map(|_| "Nothing to undo.".to_string())
        })
}

fn redo_reason(state: &AppState) -> Option<String> {
    needs_workspace(state)
        .or_else(|| history_reason(state))
        .or_else(|| history_lock_reason(state))
        .or_else(|| {
            state
                .workspace
                .as_ref()
                .filter(|_| !state.can_step_history(false))
                .map(|_| "Nothing to redo.".to_string())
        })
}

/// Why AI requests can't start now (same order and text as the Arrange
/// menu's AI entry): CLIs not probed yet, no usable provider (the
/// [`sh_ai::AiMenuState`] explanation), or a request already running.
pub fn ai_reason(state: &AppState) -> Option<String> {
    match ai_panel::menu_state(state) {
        None => Some(AI_PROBING.into()),
        Some(m) if !m.enabled => Some(
            m.explanation
                .unwrap_or_else(|| ai_panel::state::NO_PROVIDER.into()),
        ),
        Some(_) if state.ai_panel.is_running() => Some(AI_RUNNING.into()),
        Some(_) => None,
    }
}

fn ai_arrange_reason(state: &AppState) -> Option<String> {
    live_diagram_reason(state)
        .or_else(|| unless(!state.surface_is_whole(), crate::canvas::AI_ARRANGE_REASON))
        .or_else(|| ai_reason(state))
}

fn ai_convert_reason(state: &AppState) -> Option<String> {
    live_diagram_reason(state)
        .or_else(|| {
            unless(
                project_dialect(state).is_none(),
                ai_panel::state::NO_DIALECT,
            )
        })
        .or_else(|| ai_reason(state))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use eframe::egui;

    use super::*;

    /// Runs one frame with `sc` pressed (as Windows reports Ctrl: both
    /// `ctrl` and `command`) and returns the collected commands.
    fn press(sc: KeyboardShortcut) -> Vec<CommandId> {
        let ctx = egui::Context::default();
        let mut modifiers = sc.modifiers;
        if modifiers.command {
            modifiers.ctrl = true;
        }
        let input = egui::RawInput {
            events: vec![
                egui::Event::ModifiersChanged(modifiers),
                egui::Event::Key {
                    key: sc.logical_key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
            ],
            ..Default::default()
        };
        let mut out = Vec::new();
        let mut full = ctx.run_pass(input, |ctx| {
            out = super::super::shortcuts::collect_commands(ctx)
        });
        full.textures_delta.clear();
        out
    }

    #[test]
    fn every_registry_shortcut_is_collected_as_its_command() {
        for c in COMMANDS {
            for sc in c.shortcuts {
                assert_eq!(press(*sc), vec![c.id], "{sc:?} of {:?}", c.id);
            }
        }
    }

    #[test]
    fn no_shortcut_is_defined_twice() {
        let mut seen = BTreeSet::new();
        for (sc, id) in shortcut_table() {
            let key = (
                format!("{:?}", sc.modifiers),
                format!("{:?}", sc.logical_key),
            );
            assert!(
                seen.insert(key),
                "{sc:?} is defined twice (again for {id:?})"
            );
        }
        let total: usize = COMMANDS.iter().map(|c| c.shortcuts.len()).sum();
        assert_eq!(shortcut_table().len(), total);
    }

    #[test]
    fn every_command_id_has_one_row() {
        let ids: BTreeSet<CommandId> = COMMANDS.iter().map(|c| c.id).collect();
        assert_eq!(ids.len(), COMMANDS.len());
        assert_eq!(command(CommandId::Palette).shortcut(), Some(PALETTE));
    }

    #[test]
    fn toolbar_labels_are_unchanged() {
        assert_eq!(command(CommandId::Open).label, "Open…");
        assert_eq!(command(CommandId::CloseProject).label, "Close project");
        assert_eq!(command(CommandId::Rebuild).label, "Rebuild");
        assert_eq!(command(CommandId::Export).label, "Export…");
        assert_eq!(command(CommandId::Undo).label, "Undo");
        assert_eq!(command(CommandId::Redo).label, "Redo");
        assert_eq!(command(CommandId::FitView).label, "Fit");
        assert_eq!(command(CommandId::Settings).label, "Settings");
        assert_eq!(command(CommandId::AiArrange).label, "AI arrange…");
    }

    #[test]
    fn redo_is_matched_before_undo() {
        let t = shortcut_table();
        let redo = t.iter().position(|(s, _)| *s == REDO).unwrap();
        let undo = t.iter().position(|(s, _)| *s == UNDO).unwrap();
        assert!(redo < undo);
    }
}
