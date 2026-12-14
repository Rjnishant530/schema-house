//! The top bar of an open project (R7): house mark, project name and
//! folder, the git chip slot (U9), the search-or-command button that opens
//! the Ctrl K palette, the build status chip, Rebuild, Ask AI, Export and
//! an overflow menu with the commands that have no place of their own
//! (open, close, arrange, theme, sidebar, settings).
//!
//! Below [`COMPACT_WIDTH`] the folder path is hidden first, then the build
//! chip shrinks to its dot (the full text stays its tooltip and accessible
//! label).

use std::path::PathBuf;

use eframe::egui::{
    self, Align, Frame, Layout, Margin, Rect, Sense, Stroke, StrokeKind, Ui, WidgetInfo,
    accesskit::Role, pos2, vec2,
};
use sh_layout::LayoutScope;
use sh_model::Dialect;

use super::actions::UiAction;
use super::command_registry::{self, CommandId};
use super::fonts;
use super::prefs::display_path;
use super::shortcuts;
use super::state::{AppState, RightPanel, Source, Workspace, plural};
use super::theme::{self, Tokens};
use super::toolbar::{
    FrameButton, Icon, Look, paint_dot, paint_focus_ring, paint_icon, registry_button, tokens,
};

/// Height of the top bar.
pub const TOP_BAR_HEIGHT: f32 = 44.0;
/// Below this window width the folder path is hidden and the build chip
/// shows only its dot.
pub const COMPACT_WIDTH: f32 = 1200.0;
/// Text of the search-or-command button.
pub const SEARCH_TEXT: &str = "Search tables, columns or actions";
/// Accessible label of the overflow menu button.
pub const MORE_ACTIONS: &str = "More actions";

/// What the build status chip shows (R9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildChip {
    /// The diagram is current: "PostgreSQL · built from 7 migrations".
    Idle(String),
    Building,
    /// The last build failed; stays until a build succeeds.
    Failed,
    /// The diagram was parsed, not executed.
    NotExecuted,
    /// Nothing was built yet.
    NotBuilt,
}

impl BuildChip {
    /// The chip text (also its tooltip and accessible label).
    pub fn label(&self) -> String {
        match self {
            BuildChip::Idle(s) => s.clone(),
            BuildChip::Building => "Building…".into(),
            BuildChip::Failed => "Build failed".into(),
            BuildChip::NotExecuted => "Not executed".into(),
            BuildChip::NotBuilt => "Not built yet".into(),
        }
    }

    fn dot(&self, t: &Tokens) -> egui::Color32 {
        match self {
            BuildChip::Idle(_) => t.good,
            BuildChip::Building | BuildChip::NotExecuted => t.warning,
            BuildChip::Failed => t.error,
            BuildChip::NotBuilt => t.muted,
        }
    }
}

/// The build chip of `ws`: building > failed > not executed > idle.
pub fn build_chip(ws: &Workspace) -> BuildChip {
    if ws.build.is_busy() {
        return BuildChip::Building;
    }
    if ws.build_failure.is_some() {
        return BuildChip::Failed;
    }
    if ws.schema.is_none() {
        return BuildChip::NotBuilt;
    }
    if ws.not_executed {
        return BuildChip::NotExecuted;
    }
    let dialect: Option<Dialect> = ws
        .snapshot
        .as_ref()
        .map(|s| s.provenance.dialect)
        .or_else(|| ws.doc.as_ref().and_then(|d| d.source.dialect));
    let source = match &ws.source {
        Source::Project(p) => {
            let pending = ws.pending_new.as_ref().map_or(0, |n| n.added.len());
            let n = p.status.units.len().saturating_sub(pending);
            format!("built from {}", plural(n, "migration", "migrations"))
        }
        Source::Scratch(s) if s.is_dbml() => "DBML".to_string(),
        Source::Scratch(_) => "pasted SQL".to_string(),
    };
    BuildChip::Idle(match dialect {
        Some(d) => format!("{} · {source}", d.display_name()),
        None => source,
    })
}

/// Project name and folder for the top bar: the repository (or document)
/// name and the opened folder.
fn name_and_folder(ws: &Workspace) -> (String, String) {
    match &ws.source {
        Source::Project(p) => {
            let folder = p.project.folder();
            let name = folder
                .repo_root()
                .and_then(|r| r.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| ws.title());
            (name, display_path(folder.dir()).display().to_string())
        }
        Source::Scratch(s) => {
            let parent = s.path.parent().map(PathBuf::from).unwrap_or_default();
            (ws.title(), display_path(&parent).display().to_string())
        }
    }
}

/// The read-only git chip (U9, R8): branch plus a dot when a SchemaHouse
/// file is not committed, with its popover. Hidden unless the project is in
/// a git repository git could read.
pub fn git_slot(ui: &mut Ui, state: &AppState, out: &mut Vec<UiAction>) {
    let t = tokens(ui, state);
    super::git_chip::show(ui, state, t, out);
}

pub fn show(ui: &mut Ui, state: &AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let Some(ws) = state.workspace.as_ref() else {
        return out;
    };
    let t = tokens(ui, state);
    let compact = ui.ctx().content_rect().width() < COMPACT_WIDTH;
    egui::Panel::top("sh-top-bar")
        .exact_size(TOP_BAR_HEIGHT)
        .resizable(false)
        .frame(
            Frame::new()
                .fill(t.cards)
                .stroke(Stroke::new(1.0, t.lines))
                .inner_margin(Margin::symmetric(12, 0)),
        )
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                left_group(ui, state, ws, t, compact, &mut out);
                ui.add_space(4.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    overflow_menu(ui, state, ws, t, &mut out);
                    out.extend(registry_button(ui, state, t, CommandId::Export, |l| {
                        FrameButton::text(l, Some(Icon::Download), Look::Primary)
                    }));
                    let ai_open = state.right_panel == RightPanel::Ai;
                    out.extend(registry_button(ui, state, t, CommandId::AskAi, |l| {
                        FrameButton::text(l, Some(Icon::Chat), Look::Outline).pressed(ai_open)
                    }));
                    out.extend(registry_button(ui, state, t, CommandId::Rebuild, |l| {
                        FrameButton::text(l, None, Look::Ghost)
                    }));
                    build_chip_ui(ui, &build_chip(ws), t, compact);
                    search_button(ui, state, t, &mut out);
                });
            });
        });
    out
}

fn left_group(
    ui: &mut Ui,
    state: &AppState,
    ws: &Workspace,
    t: &Tokens,
    compact: bool,
    out: &mut Vec<UiAction>,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
    paint_icon(ui.painter(), Icon::House, rect, t.accent);
    let (name, folder) = name_and_folder(ws);
    ui.scope(|ui| {
        ui.set_max_width(220.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new(&name)
                    .font(fonts::semibold(14.0))
                    .color(t.text),
            )
            .truncate(),
        );
    });
    if !compact {
        ui.scope(|ui| {
            ui.set_max_width(260.0);
            ui.add(
                egui::Label::new(egui::RichText::new(&folder).color(t.muted))
                    .truncate()
                    .sense(Sense::hover()),
            )
            .on_hover_text(&folder);
        });
    }
    git_slot(ui, state, out);
}

/// The search-or-command button, centred in the bar when there is room.
fn search_button(ui: &mut Ui, state: &AppState, t: &Tokens, out: &mut Vec<UiAction>) {
    let avail = ui.available_rect_before_wrap();
    let bar = ui.max_rect();
    let width = 360f32
        .min(ui.ctx().content_rect().width() * 0.4)
        .min(avail.width() - 16.0);
    if width < 120.0 {
        return;
    }
    let half = width / 2.0;
    let cx = ui
        .ctx()
        .content_rect()
        .center()
        .x
        .clamp(avail.left() + 8.0 + half, avail.right() - 8.0 - half);
    let rect = Rect::from_center_size(pos2(cx, bar.center().y), vec2(width, 30.0));
    let resp = ui.allocate_rect(rect, Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, SEARCH_TEXT));
    let cmd = command_registry::command(CommandId::Palette);
    let shortcut = cmd
        .shortcut()
        .map(|sc| shortcuts::label(ui.ctx(), &sc))
        .unwrap_or_default();
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hot = resp.hovered() || resp.has_focus();
        let border = if hot { t.edge } else { t.lines };
        p.rect(
            rect,
            theme::WIDGET_RADIUS,
            t.panels,
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        if resp.has_focus() {
            paint_focus_ring(p, rect, theme::WIDGET_RADIUS + 2, t);
        }
        let icon = Rect::from_min_size(
            pos2(rect.left() + 10.0, rect.center().y - 7.5),
            vec2(15.0, 15.0),
        );
        paint_icon(p, Icon::Search, icon, t.muted);
        // Key cap on the right.
        let cap_font = fonts::regular(11.0);
        let cap = p.layout_no_wrap(shortcut.clone(), cap_font, t.muted);
        let cap_rect = Rect::from_min_size(
            pos2(
                rect.right() - 8.0 - cap.size().x - 12.0,
                rect.center().y - 9.0,
            ),
            vec2(cap.size().x + 12.0, 18.0),
        );
        if !shortcut.is_empty() {
            p.rect(
                cap_rect,
                4,
                t.cards,
                Stroke::new(1.0, t.lines),
                StrokeKind::Inside,
            );
            p.galley(
                pos2(
                    cap_rect.left() + 6.0,
                    cap_rect.center().y - cap.size().y / 2.0,
                ),
                cap,
                t.muted,
            );
        }
        let text_left = icon.right() + 8.0;
        let text_right = if shortcut.is_empty() {
            rect.right() - 8.0
        } else {
            cap_rect.left() - 8.0
        };
        let galley = p.layout(
            SEARCH_TEXT.to_string(),
            fonts::regular(fonts::BODY_SIZE),
            t.muted,
            f32::INFINITY,
        );
        let clip = Rect::from_x_y_ranges(text_left..=text_right, rect.y_range());
        p.with_clip_rect(clip).galley(
            pos2(text_left, rect.center().y - galley.size().y / 2.0),
            galley,
            t.muted,
        );
    }
    let resp = resp.on_hover_text(format!("{} ({shortcut})", cmd.detail));
    if resp.clicked() {
        out.extend(cmd.action(state));
    }
}

fn build_chip_ui(ui: &mut Ui, chip: &BuildChip, t: &Tokens, compact: bool) {
    let label = chip.label();
    let font = fonts::regular(fonts::BODY_SIZE);
    let galley = (!compact).then(|| ui.painter().layout_no_wrap(label.clone(), font, t.muted));
    let lead = if *chip == BuildChip::Building {
        12.0
    } else {
        7.0
    };
    let width = 9.0 * 2.0 + lead + galley.as_ref().map_or(0.0, |g| 7.0 + g.size().x);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 26.0), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Status, true, &label));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, 6, t.panels);
        let lead_center = pos2(rect.left() + 9.0 + lead / 2.0, rect.center().y);
        if *chip == BuildChip::Building {
            let r = Rect::from_center_size(lead_center, vec2(12.0, 12.0));
            ui.put(r, egui::Spinner::new().size(12.0).color(chip.dot(t)));
        } else {
            paint_dot(ui.painter(), lead_center, chip.dot(t));
        }
        if let Some(g) = galley {
            ui.painter().galley(
                pos2(
                    rect.left() + 9.0 + lead + 7.0,
                    rect.center().y - g.size().y / 2.0,
                ),
                g,
                t.muted,
            );
        }
    }
    resp.on_hover_text(label);
}

/// "⋯": the commands that have no button in the top bar. Labels are the
/// registry titles (and "Arrange").
fn overflow_menu(
    ui: &mut Ui,
    state: &AppState,
    ws: &Workspace,
    t: &Tokens,
    out: &mut Vec<UiAction>,
) {
    let resp = FrameButton::icon(MORE_ACTIONS, Icon::More, 30.0).show(ui, t);
    let resp = resp.on_hover_text(MORE_ACTIONS);
    egui::Popup::menu(&resp).show(|ui| {
        ui.set_min_width(200.0);
        let cmd = |ui: &mut Ui, id: CommandId, out: &mut Vec<UiAction>| {
            super::toolbar::command_button(ui, state, id, out);
        };
        cmd(ui, CommandId::Open, out);
        cmd(ui, CommandId::CloseProject, out);
        // DBML documents are parse-only (no Verify in database).
        if matches!(ws.source, Source::Scratch(_))
            && !ws.source.is_dbml()
            && ui
                .add_enabled(!ws.build.is_busy(), egui::Button::new("Verify in database"))
                .clicked()
        {
            out.push(UiAction::VerifyInDatabase);
            ui.close();
        }
        cmd(ui, CommandId::Save, out);
        ui.separator();
        arrange_menu(ui, state, out);
        ui.separator();
        cmd(ui, CommandId::ToggleTheme, out);
        cmd(ui, CommandId::ToggleSidebar, out);
        cmd(ui, CommandId::Settings, out);
    });
}

/// The Arrange submenu: whole diagram, one schema, and the AI entries.
fn arrange_menu(ui: &mut Ui, state: &AppState, out: &mut Vec<UiAction>) {
    let arrange = command_registry::command(CommandId::ArrangeAll);
    let reason = arrange.disabled_reason(state);
    ui.add_enabled_ui(reason.is_none(), |ui| {
        let menu = ui.menu_button("Arrange", |ui| {
            if ui.button("Whole diagram").clicked() {
                out.extend(arrange.action(state));
                ui.close();
            }
            let schemas = command_registry::arrange_schemas(state);
            if !schemas.is_empty() {
                ui.menu_button("One schema", |ui| {
                    for s in schemas {
                        if ui.button(&s).clicked() {
                            out.push(UiAction::Arrange(LayoutScope::Schema(s)));
                            ui.close();
                        }
                    }
                });
            }
            ui.separator();
            super::ai_panel::menu_entries(ui, state, out);
        });
        if let Some(r) = &reason {
            menu.response.on_disabled_hover_text(r.as_str());
        }
    });
}
