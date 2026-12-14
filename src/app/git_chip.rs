//! The read-only git chip of the top bar (U9, R8, KTD8): the branch (or
//! detached short id) of the open project's repository, a dot when a
//! SchemaHouse file is not committed, and a popover listing each file's
//! state with a copyable `git add` command. SchemaHouse reads git but never
//! commits, pulls or pushes.
//!
//! The status comes from a background job (`sh_project::git_status` through
//! [`super::services::GitProbe`]) tagged with the workspace id. It runs on
//! project open, when the window gains focus, when the popover opens, after
//! a build saved its files and after a layout save: never per frame, and at
//! most one at a time (a request while one runs reruns it once afterwards).

use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Id, Layout, Margin, Popup, PopupCloseBehavior, Rect,
    RichText, Sense, Stroke, Ui, WidgetInfo, accesskit::Role, pos2, vec2,
};
use sh_model::{DBML_MIRROR_FILE_NAME, DIAGRAM_FILE_NAME, SNAPSHOT_FILE_NAME};
use sh_project::{FileState, GitHead, GitStatus, RepoStatus};

use super::actions::UiAction;
use super::command_registry::CommandId;
use super::events::AppEvent;
use super::fonts;
use super::prefs::display_path;
use super::state::{AppState, Workspace};
use super::theme::Tokens;
use super::toolbar::{FrameButton, Icon, Look, paint_focus_ring, registry_button};

/// The SchemaHouse files the chip reports, in popover order: the layout,
/// the snapshot and its DBML mirror.
pub const SCHEMAHOUSE_FILES: [&str; 3] =
    [DIAGRAM_FILE_NAME, SNAPSHOT_FILE_NAME, DBML_MIRROR_FILE_NAME];

/// Accessible name of the popover.
pub const POPOVER_LABEL: &str = "Git status";
/// Accessible label of the popover's close button.
pub const CLOSE_LABEL: &str = "Close git status";
/// The "Copy command" button.
pub const COPY_COMMAND: &str = "Copy command";
/// The explanation under the file list.
pub const READ_ONLY_NOTE: &str = "SchemaHouse reads git but never commits, pulls or pushes. \
Commit these files with your usual git tool and your team gets the same diagram.";
/// The popover footer.
pub const BRANCH_NOTE: &str = "Switching branch or pulling changes the files on disk. \
SchemaHouse reloads the diagram and asks before replacing a layout you haven't saved.";
/// Branch names longer than this are shortened in the chip (the popover
/// shows the whole name).
const MAX_CHIP_CHARS: usize = 28;

/// A finished git status job, tagged with the workspace it ran for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitResult {
    pub workspace: u64,
    pub status: GitStatus,
}

/// The git chip's state in [`AppState::git`].
#[derive(Debug, Default)]
pub struct GitChipState {
    /// The last status of the open workspace (cleared by `close_workspace`).
    pub status: Option<GitResult>,
    /// The workspace whose job is running.
    running: Option<u64>,
    /// A refresh was asked for while the job ran: run once more after it.
    again: bool,
    /// Jobs started in this process (tests check nothing runs per frame).
    jobs_started: u64,
    /// The window's focus last frame (a gain refreshes the status).
    window_focused: Option<bool>,
}

impl GitChipState {
    /// Forgets the workspace's status and any job in flight (its late result
    /// is dropped by the workspace id). Window focus is kept.
    pub fn clear(&mut self) {
        self.status = None;
        self.running = None;
        self.again = false;
    }

    /// A git job is running.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// How many git jobs were started so far.
    pub fn jobs_started(&self) -> u64 {
        self.jobs_started
    }
}

impl AppState {
    /// The git status of the open workspace, once known.
    pub fn git_status(&self) -> Option<&GitStatus> {
        let ws = self.workspace.as_ref()?;
        self.git
            .status
            .as_ref()
            .filter(|r| r.workspace == ws.id)
            .map(|r| &r.status)
    }

    /// The repository state the chip shows (`None` hides the chip: no
    /// project, not known yet, git missing or failing, not a repository).
    pub fn git_repo(&self) -> Option<&RepoStatus> {
        self.git_status().and_then(GitStatus::repo)
    }

    /// Reads the SchemaHouse files' git state off the UI thread
    /// ([`super::events::AppEvent::Git`]). Does nothing without an open
    /// project; while a job runs for this workspace, it runs once more
    /// afterwards instead of starting a second one.
    pub fn refresh_git(&mut self) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let Some(p) = ws.project() else {
            return;
        };
        if self.git.running == Some(ws.id) {
            self.git.again = true;
            return;
        }
        let workspace = ws.id;
        let bound = std::path::PathBuf::from(&p.project.key().repo);
        let dir = p.project.files().dir().to_path_buf();
        let probe = self.services.git.clone();
        self.git.running = Some(workspace);
        self.git.again = false;
        self.git.jobs_started += 1;
        self.spawn_job(move || AppEvent::Git {
            workspace,
            status: probe.status(&bound, &dir, &SCHEMAHOUSE_FILES),
        });
    }

    /// A git job finished for the open workspace (results for another
    /// workspace never get here: `handle_event` drops them).
    pub(crate) fn on_git_status(&mut self, workspace: u64, status: GitStatus) {
        if self.git.running == Some(workspace) {
            self.git.running = None;
        }
        tracing::debug!(?status, "git status");
        self.git.status = Some(GitResult { workspace, status });
        // A new HEAD (or a repository appearing or going) reruns or hides
        // the migrations' commit context (history U8).
        self.refresh_commits();
        if std::mem::take(&mut self.git.again) {
            self.refresh_git();
        }
    }

    /// Records the window's focus for this frame. True when the window just
    /// gained focus (the git status is read again then).
    pub fn note_window_focus(&mut self, focused: Option<bool>) -> bool {
        let Some(now) = focused else {
            return false;
        };
        let before = self.git.window_focused.replace(now);
        now && before == Some(false)
    }
}

/// The chip's text: the branch, or the short commit id when detached.
pub fn head_text(head: &GitHead) -> String {
    let name = head.name();
    if name.chars().count() > MAX_CHIP_CHARS {
        let short: String = name.chars().take(MAX_CHIP_CHARS - 1).collect();
        format!("{short}…")
    } else {
        name.to_string()
    }
}

/// Files that are not [`FileState::Committed`].
pub fn not_committed(repo: &RepoStatus) -> usize {
    repo.files
        .iter()
        .filter(|f| f.state != FileState::Committed)
        .count()
}

/// The chip's accessible label: "Git branch main, 2 SchemaHouse files not
/// committed" / "Git detached at 1a2b3c4, SchemaHouse files committed".
pub fn chip_label(repo: &RepoStatus) -> String {
    let head = match &repo.head {
        GitHead::Branch(b) => format!("Git branch {b}"),
        GitHead::Detached(id) => format!("Git detached at {id}"),
    };
    match not_committed(repo) {
        0 => format!("{head}, SchemaHouse files committed"),
        1 => format!("{head}, 1 SchemaHouse file not committed"),
        n => format!("{head}, {n} SchemaHouse files not committed"),
    }
}

/// The state pill's text.
pub fn state_label(state: FileState) -> &'static str {
    match state {
        FileState::Committed => "Committed",
        FileState::Modified => "Changed since last commit",
        FileState::Staged => "Staged, not committed",
        FileState::Untracked => "Not committed",
        FileState::Ignored => "Ignored by git",
        FileState::Missing => "Missing",
    }
}

/// The state pill's tooltip.
pub fn state_hint(state: FileState) -> &'static str {
    match state {
        FileState::Committed => "The file matches the last commit.",
        FileState::Modified => "The file on disk differs from what git has. Commit it to share it.",
        FileState::Staged => "The change is staged with git add but not committed yet.",
        FileState::Untracked => "Git does not track this file yet. Add and commit it to share it.",
        FileState::Ignored => "A .gitignore rule matches this file, so your team never gets it.",
        FileState::Missing => "The file does not exist yet. The next build creates it.",
    }
}

/// What a SchemaHouse file holds (popover rows).
pub fn file_description(file_name: &str) -> &'static str {
    match file_name {
        DIAGRAM_FILE_NAME => "Layout, colours, areas and notes",
        SNAPSHOT_FILE_NAME => "The schema from the last build",
        DBML_MIRROR_FILE_NAME => "The same schema as DBML, for other tools",
        _ => "",
    }
}

/// "Git repository at <path>" for the popover header.
fn repo_location(ws: &Workspace) -> Option<String> {
    let p = ws.project()?;
    let root = p
        .project
        .folder()
        .repo_root()
        .map(|r| r.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from(&p.project.key().repo));
    Some(display_path(&root).display().to_string())
}

/// Draws the chip and its popover into the top bar (nothing when the
/// status is not a repository). Opening the popover asks for a refresh.
pub fn show(ui: &mut Ui, state: &AppState, t: &Tokens, out: &mut Vec<UiAction>) {
    let (Some(ws), Some(repo)) = (state.workspace.as_ref(), state.git_repo()) else {
        return;
    };
    let label = chip_label(repo);
    let text = head_text(&repo.head);
    let warn = !repo.all_committed();
    let font = fonts::regular(fonts::BODY_SIZE);
    let galley = ui.painter().layout_no_wrap(text, font, t.muted);
    let width = 9.0 + 14.0 + 6.0 + galley.size().x + if warn { 12.0 } else { 0.0 } + 9.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
    let resp = ui.interact(rect, Id::unique("sh-git-chip"), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
    let popup_id = Popup::default_response_id(&resp);
    let was_open = Popup::is_id_open(ui.ctx(), popup_id);
    if resp.clicked() && !was_open {
        out.push(UiAction::RefreshGit);
        ui.data_mut(|d| d.remove::<bool>(popup_id.with("copied")));
    }
    Popup::from_toggle_button_response(&resp)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .accessible_name(POPOVER_LABEL)
        .gap(6.0)
        .width(410.0)
        .frame(
            Frame::new()
                .fill(t.cards)
                .stroke(Stroke::new(1.0, t.lines))
                .corner_radius(12)
                .shadow(t.float_shadow),
        )
        .show(|ui| popover(ui, state, ws, repo, t, popup_id))
        .map(|r| r.inner)
        .into_iter()
        .for_each(|actions| out.extend(actions));
    let open = Popup::is_id_open(ui.ctx(), popup_id);
    let resp = if open {
        resp
    } else {
        resp.on_hover_text(&label)
    };
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hot = resp.hovered() || resp.has_focus();
        let (fill, ink) = if open {
            (t.soft, t.accent)
        } else if hot {
            (t.panels.lerp_to_gamma(t.text, 0.06), t.text)
        } else {
            (t.panels, t.muted)
        };
        p.rect_filled(rect, 6, fill);
        if resp.has_focus() {
            paint_focus_ring(p, rect, 8, t);
        }
        let icon = Rect::from_min_size(
            pos2(rect.left() + 9.0, rect.center().y - 7.0),
            vec2(14.0, 14.0),
        );
        paint_branch_icon(p, icon, ink);
        let text_pos = pos2(icon.right() + 6.0, rect.center().y - galley.size().y / 2.0);
        let text_right = text_pos.x + galley.size().x;
        p.galley_with_override_text_color(text_pos, galley, ink);
        if warn {
            p.circle_filled(pos2(text_right + 9.0, rect.center().y), 3.0, t.related);
        }
    }
}

/// The popover body (design: `Main.dc.html`, `gitOpen`), with the schema
/// review's entry point ("Compare schema with…", migration review U8).
fn popover(
    ui: &mut Ui,
    state: &AppState,
    ws: &Workspace,
    repo: &RepoStatus,
    t: &Tokens,
    popup_id: Id,
) -> Vec<UiAction> {
    let mut out = Vec::new();
    ui.set_width(410.0);
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    // Header: branch, repository, close.
    Frame::new()
        .inner_margin(Margin {
            left: 16,
            right: 12,
            top: 14,
            bottom: 12,
        })
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                paint_branch_icon(ui.painter(), r, t.accent);
                ui.vertical(|ui| {
                    ui.set_max_width(310.0);
                    let title = match &repo.head {
                        GitHead::Branch(b) => b.clone(),
                        GitHead::Detached(id) => format!("Detached at {id}"),
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(title)
                                .font(fonts::semibold(fonts::HEADING_SIZE))
                                .color(t.text),
                        )
                        .truncate(),
                    );
                    if let Some(at) = repo_location(ws) {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("Git repository at {at}"))
                                    .font(fonts::regular(12.0))
                                    .color(t.muted),
                            )
                            .truncate(),
                        );
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let close = FrameButton::icon(CLOSE_LABEL, Icon::Close, 28.0).show(ui, t);
                    if close.on_hover_text("Close").clicked() {
                        Popup::close_id(ui.ctx(), popup_id);
                    }
                });
            });
        });
    // The two files.
    Frame::new()
        .inner_margin(Margin {
            left: 16,
            right: 16,
            top: 4,
            bottom: 12,
        })
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(
                RichText::new("SchemaHouse files")
                    .font(fonts::semibold(12.0))
                    .color(t.muted),
            );
            for f in &repo.files {
                let name = f
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| f.repo_path.clone());
                Frame::new()
                    .fill(t.panels)
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(
                                    RichText::new(&name)
                                        .font(fonts::medium(fonts::BODY_SIZE))
                                        .color(t.text),
                                )
                                .on_hover_text(&f.repo_path);
                                let desc = file_description(&name);
                                if !desc.is_empty() {
                                    ui.label(
                                        RichText::new(desc)
                                            .font(fonts::regular(12.0))
                                            .color(t.muted),
                                    );
                                }
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                state_pill(ui, f.state, t);
                            });
                        });
                    });
            }
        });
    // Explanation and the copyable command.
    let top = ui.cursor().top();
    ui.painter()
        .hline(ui.max_rect().x_range(), top, Stroke::new(1.0, t.lines));
    Frame::new()
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.add(egui::Label::new(RichText::new(READ_ONLY_NOTE).color(t.text)).wrap());
            if let Some(cmd) = repo.add_command() {
                Frame::new()
                    .fill(t.panels)
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(&cmd).font(fonts::mono(11.5)).color(t.text),
                            )
                            .wrap(),
                        );
                    });
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let copied_id = popup_id.with("copied");
                    let b = FrameButton::text(COPY_COMMAND, None, Look::Primary).show(ui, t);
                    if b.on_hover_text("Copy the git add command to the clipboard")
                        .clicked()
                    {
                        ui.ctx().copy_text(cmd.clone());
                        ui.data_mut(|d| d.insert_temp(copied_id, true));
                    }
                    if ui.data(|d| d.get_temp::<bool>(copied_id)).unwrap_or(false) {
                        ui.label(RichText::new("Copied").color(t.muted));
                    }
                });
            }
            // The schema review starts here too; disabled with its reason.
            if let Some(a) = registry_button(ui, state, t, CommandId::StartReview, |title| {
                FrameButton::text(title, None, Look::Outline)
            }) {
                out.push(a);
                Popup::close_id(ui.ctx(), popup_id);
            }
        });
    Frame::new()
        .fill(t.panels)
        .corner_radius(CornerRadius {
            nw: 0,
            ne: 0,
            sw: 12,
            se: 12,
        })
        .inner_margin(Margin::symmetric(16, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(
                    RichText::new(BRANCH_NOTE)
                        .font(fonts::regular(12.0))
                        .color(t.muted),
                )
                .wrap(),
            );
        });
    out
}

/// A file's state: dot plus text, tinted when the file is not committed.
fn state_pill(ui: &mut Ui, state: FileState, t: &Tokens) {
    let text = state_label(state);
    let (fill, ink, dot) = match state {
        FileState::Committed => (Color32::TRANSPARENT, t.muted, t.good),
        FileState::Missing => (Color32::TRANSPARENT, t.muted, t.muted),
        _ => (t.related_soft, t.related_ink, t.related),
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), fonts::medium(12.0), ink);
    let size = vec2(8.0 + 6.0 + 6.0 + galley.size().x + 8.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, 5, fill);
        p.circle_filled(pos2(rect.left() + 11.0, rect.center().y), 3.0, dot);
        p.galley(
            pos2(rect.left() + 20.0, rect.center().y - galley.size().y / 2.0),
            galley,
            ink,
        );
    }
    resp.on_hover_text(state_hint(state));
}

/// The branch mark (16-unit design from `Main.dc.html`): three commits and
/// a merge curve ([`Icon::Branch`]).
pub fn paint_branch_icon(p: &egui::Painter, r: Rect, color: Color32) {
    super::toolbar::paint_icon(p, Icon::Branch, r, color);
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use sh_project::FileStatus;

    use super::*;

    fn repo(head: GitHead, states: &[FileState]) -> RepoStatus {
        RepoStatus {
            head,
            head_commit: Some("1a2b3c4".into()),
            prefix: String::new(),
            files: states
                .iter()
                .zip(SCHEMAHOUSE_FILES)
                .map(|(s, n)| FileStatus {
                    path: PathBuf::from(n),
                    repo_path: n.to_string(),
                    state: *s,
                })
                .collect(),
        }
    }

    #[test]
    fn chip_label_counts_files_not_committed() {
        let r = repo(
            GitHead::Branch("main".into()),
            &[FileState::Untracked, FileState::Modified],
        );
        assert_eq!(
            chip_label(&r),
            "Git branch main, 2 SchemaHouse files not committed"
        );
        let r = repo(
            GitHead::Detached("1a2b3c4".into()),
            &[FileState::Committed, FileState::Staged],
        );
        assert_eq!(
            chip_label(&r),
            "Git detached at 1a2b3c4, 1 SchemaHouse file not committed"
        );
        let r = repo(
            GitHead::Branch("main".into()),
            &[FileState::Committed, FileState::Committed],
        );
        assert_eq!(
            chip_label(&r),
            "Git branch main, SchemaHouse files committed"
        );
    }

    #[test]
    fn long_branch_names_are_shortened_in_the_chip() {
        let long = "feature/a-very-long-branch-name-for-the-chip";
        let text = head_text(&GitHead::Branch(long.into()));
        assert_eq!(text.chars().count(), MAX_CHIP_CHARS);
        assert!(text.ends_with('…'));
        assert_eq!(head_text(&GitHead::Branch("main".into())), "main");
    }

    #[test]
    fn every_state_has_its_own_wording() {
        let all = [
            FileState::Committed,
            FileState::Modified,
            FileState::Staged,
            FileState::Untracked,
            FileState::Ignored,
            FileState::Missing,
        ];
        let labels: std::collections::BTreeSet<_> = all.iter().map(|s| state_label(*s)).collect();
        assert_eq!(labels.len(), all.len());
    }
}
