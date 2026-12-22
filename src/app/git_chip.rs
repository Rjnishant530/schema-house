//! The git chip of the top bar (U9, R8, KTD8): the branch (or detached
//! short id) of the open project's repository, a dot when a SchemaHouse
//! file is not committed, and a popover listing each file's state with a
//! copyable `git add` command, then the repository's worktrees and local
//! branches. Clicking a branch switches this worktree to it; a branch
//! another worktree has checked out (git refuses to switch to it) and any
//! other worktree open that worktree's diagram instead. Switching is the
//! one write: SchemaHouse never commits, fetches, pulls or pushes, and the
//! switch runs through the hardened reader with hooks off
//! (`sh_project::GitReader::switch_branch`).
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
use std::path::{Path, PathBuf};

use sh_project::{
    CancelToken, Checkout, FileState, GitHead, GitReadError, GitStatus, LocalBranch, RepoStatus,
    Worktree, WorktreeHead,
};

use super::actions::UiAction;
use super::command_registry::CommandId;
use super::events::AppEvent;
use super::fonts;
use super::prefs::display_path;
use super::services::ReviewTarget;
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
/// The heading of the worktree list.
pub const WORKTREES_HEADING: &str = "Worktrees";
/// The heading of the branch list.
pub const SWITCH_HEADING: &str = "Switch branch";
/// The explanation under the lists.
pub const SWITCH_NOTE: &str = "Click a branch to switch this worktree to it. A branch \
checked out in another worktree opens that worktree instead.";
/// The command that forgets worktrees whose folder is gone.
pub const PRUNE_COMMAND: &str = "git worktree prune";
/// Branch names longer than this are shortened in the chip (the popover
/// shows the whole name).
const MAX_CHIP_CHARS: usize = 28;

/// A finished git status job, tagged with the workspace it ran for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitResult {
    pub workspace: u64,
    pub status: GitStatus,
}

/// The worktrees and local branches of the open workspace's repository, or
/// why the branches could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchList {
    Loading,
    Ready(Places),
    Failed(String),
}

/// What the popover lists under the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    /// Every worktree, the main one first, or why they could not be read
    /// (the branches are still listed).
    pub worktrees: Result<Vec<WorktreeRow>, String>,
    pub branches: Vec<BranchRow>,
}

/// A worktree in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeRow {
    pub path: PathBuf,
    pub head: WorktreeHead,
    /// The worktree this project was opened from.
    pub here: bool,
    /// Its folder is gone: copy `git worktree prune`.
    pub gone: bool,
}

/// A local branch in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRow {
    pub name: String,
    pub place: BranchPlace,
}

/// Where a branch is checked out, as the list acts on it. Git refuses to
/// switch to a branch another worktree holds, so only
/// [`BranchPlace::Free`] switches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchPlace {
    /// This worktree's branch.
    Here,
    /// In no worktree: switch this worktree to it.
    Free,
    /// In another worktree, whose root is this: open its diagram.
    Worktree(PathBuf),
    /// In a worktree whose folder is gone: copy `git worktree prune`.
    Gone(PathBuf),
    /// In a worktree on a network path: nothing is offered.
    Network,
}

impl Places {
    /// Places each branch and worktree relative to `root`, this worktree's
    /// root. Runs on the job thread: it touches the disk (only local paths;
    /// network ones never get here, see [`Checkout::Network`] and
    /// `GitReader::worktrees`).
    fn new(
        branches: Vec<LocalBranch>,
        worktrees: Result<Vec<Worktree>, GitReadError>,
        root: &Path,
    ) -> Self {
        // Git prints worktree paths resolved, while the repository bound
        // may not be (a symlinked home, `/tmp` on macOS).
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let is_root = |p: &Path| std::fs::canonicalize(p).is_ok_and(|p| p == root);
        let branches = branches
            .into_iter()
            .map(|b| BranchRow {
                place: match b.checkout {
                    Checkout::Free => BranchPlace::Free,
                    Checkout::Network => BranchPlace::Network,
                    Checkout::Local(p) if is_root(&p) => BranchPlace::Here,
                    Checkout::Local(p) if p.is_dir() => BranchPlace::Worktree(p),
                    Checkout::Local(p) => BranchPlace::Gone(p),
                },
                name: b.name,
            })
            .collect();
        let worktrees = worktrees
            .map(|list| {
                list.into_iter()
                    .map(|w| WorktreeRow {
                        here: is_root(&w.path),
                        gone: w.prunable,
                        path: w.path,
                        head: w.head,
                    })
                    .collect()
            })
            .map_err(|e| format!("The worktrees could not be read: {e}"));
        Places {
            worktrees,
            branches,
        }
    }
}

/// The git chip's state in [`AppState::git`].
#[derive(Debug, Default)]
pub struct GitChipState {
    /// The last status of the open workspace (cleared by `close_workspace`).
    pub status: Option<GitResult>,
    /// The branch list, tagged with its workspace (read when the popover
    /// opens; cleared with the status).
    branches: Option<(u64, BranchList)>,
    /// Cancels the branch job in flight (a newer one or `clear` replaces it).
    branches_cancel: Option<CancelToken>,
    /// The branch being switched to, with its workspace.
    switching: Option<(u64, String)>,
    /// Why the last switch did not happen, with its workspace (cleared when
    /// the lists are read again).
    switch_error: Option<(u64, String)>,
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
        self.branches = None;
        if let Some(c) = self.branches_cancel.take() {
            c.cancel();
        }
        self.switching = None;
        self.switch_error = None;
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

    /// The branch list of the open workspace, once asked for.
    pub fn git_branches(&self) -> Option<&BranchList> {
        let ws = self.workspace.as_ref()?;
        self.git
            .branches
            .as_ref()
            .filter(|(w, _)| *w == ws.id)
            .map(|(_, list)| list)
    }

    /// The branch being switched to in the open workspace.
    pub fn git_switching(&self) -> Option<&str> {
        let ws = self.workspace.as_ref()?;
        self.git
            .switching
            .as_ref()
            .filter(|(w, _)| *w == ws.id)
            .map(|(_, b)| b.as_str())
    }

    /// Why the last switch in the open workspace did not happen.
    pub fn git_switch_error(&self) -> Option<&str> {
        let ws = self.workspace.as_ref()?;
        self.git
            .switch_error
            .as_ref()
            .filter(|(w, _)| *w == ws.id)
            .map(|(_, e)| e.as_str())
    }

    /// Where the open project's git calls run: its repository bound and
    /// its folder.
    fn git_target(&self) -> Option<(u64, ReviewTarget)> {
        let ws = self.workspace.as_ref()?;
        let p = ws.project()?;
        Some((
            ws.id,
            ReviewTarget {
                repo_bound: PathBuf::from(&p.project.key().repo),
                project_root: p.project.files().dir().to_path_buf(),
            },
        ))
    }

    /// Reads the worktrees and local branches off the UI thread through
    /// the hardened reader the schema review uses
    /// ([`super::events::AppEvent::GitBranches`]). A job still running is
    /// cancelled, and the last lists stay shown until the new ones arrive.
    pub fn list_branches(&mut self) {
        let Some((workspace, target)) = self.git_target() else {
            return;
        };
        let git = self.services.review_git.clone();
        let cancel = CancelToken::new();
        if let Some(old) = self.git.branches_cancel.replace(cancel.clone()) {
            old.cancel();
        }
        self.git.switch_error = None;
        if !matches!(&self.git.branches, Some((w, BranchList::Ready(_))) if *w == workspace) {
            self.git.branches = Some((workspace, BranchList::Loading));
        }
        self.spawn_job(move || AppEvent::GitBranches {
            workspace,
            places: git.branches(&target, &cancel).and_then(|branches| {
                match git.worktrees(&target, &cancel) {
                    Err(GitReadError::Cancelled) => Err(GitReadError::Cancelled),
                    worktrees => Ok(Places::new(branches, worktrees, &target.repo_bound)),
                }
            }),
        });
    }

    /// A branch job finished for the open workspace. A cancelled job's
    /// result is dropped: the job that replaced it reports instead.
    pub(crate) fn on_git_branches(&mut self, workspace: u64, places: Result<Places, GitReadError>) {
        let list = match places {
            Err(GitReadError::Cancelled) => return,
            Ok(places) => BranchList::Ready(places),
            Err(e) => BranchList::Failed(format!("The branches could not be read: {e}")),
        };
        self.git.branches_cancel = None;
        self.git.branches = Some((workspace, list));
    }

    /// Switches this worktree to `branch` off the UI thread
    /// ([`super::events::AppEvent::BranchSwitched`]). Pending layout edits
    /// are saved first, so the switch neither loses them nor runs under
    /// them (git refuses if they conflict with the branch). Refused while a
    /// build reads the migrations, or while another switch runs.
    pub fn switch_branch(&mut self, branch: String) {
        let Some((workspace, target)) = self.git_target() else {
            return;
        };
        if self.git.switching.is_some() {
            return;
        }
        let building = self
            .workspace
            .as_ref()
            .is_some_and(|w| w.build.running.is_some());
        if building {
            self.git.switch_error = Some((
                workspace,
                "Wait for the build to finish, then switch.".into(),
            ));
            return;
        }
        if let Err(e) = self.flush_blocking() {
            self.git.switch_error = Some((
                workspace,
                format!(
                    "Your layout edits could not be saved, so the branch was not switched: {e}"
                ),
            ));
            return;
        }
        let probe = self.services.git.clone();
        self.git.switch_error = None;
        self.git.switching = Some((workspace, branch.clone()));
        self.spawn_job(move || AppEvent::BranchSwitched {
            workspace,
            result: probe.switch_branch(&target.repo_bound, &target.project_root, &branch),
            branch,
        });
    }

    /// A switch finished for the open workspace. The files on disk changed:
    /// the watcher reloads the diagram; the chip and its lists are read
    /// again here.
    pub(crate) fn on_branch_switched(
        &mut self,
        workspace: u64,
        branch: String,
        result: Result<(), GitReadError>,
    ) {
        self.git.switching = None;
        match result {
            Ok(()) => {
                self.toast(format!("Switched to {branch}"));
                self.refresh_git();
                self.list_branches();
            }
            Err(e) => {
                self.git.switch_error =
                    Some((workspace, format!("Could not switch to {branch}: {e}")));
            }
        }
    }

    /// Records the window's focus for this frame.    /// Records the window's focus for this frame. True when the window just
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
        out.push(UiAction::ListBranches);
        ui.data_mut(|d| {
            d.remove::<bool>(popup_id.with("copied"));
            d.remove::<String>(popup_id.with("copied-row"));
        });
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
    branch_section(ui, state, repo, t, popup_id, &mut out);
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

/// The worktrees, then "Switch branch" with the local branches; see
/// [`worktree_row`] and [`branch_row`] for what a click does.
fn branch_section(
    ui: &mut Ui,
    state: &AppState,
    repo: &RepoStatus,
    t: &Tokens,
    popup_id: Id,
    out: &mut Vec<UiAction>,
) {
    let top = ui.cursor().top();
    ui.painter()
        .hline(ui.max_rect().x_range(), top, Stroke::new(1.0, t.lines));
    Frame::new()
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let heading = |ui: &mut Ui, text: &str| {
                ui.label(
                    RichText::new(text)
                        .font(fonts::semibold(12.0))
                        .color(t.muted),
                );
            };
            let muted = |ui: &mut Ui, text: &str| {
                ui.add(egui::Label::new(RichText::new(text).color(t.muted)).wrap());
            };
            let places = match state.git_branches() {
                None | Some(BranchList::Loading) => {
                    heading(ui, SWITCH_HEADING);
                    return muted(ui, "Reading branches…");
                }
                Some(BranchList::Failed(e)) => {
                    heading(ui, SWITCH_HEADING);
                    return muted(ui, e);
                }
                Some(BranchList::Ready(places)) => places,
            };
            let ctx = RowCtx {
                prefix: &repo.prefix,
                copied_id: popup_id.with("copied-row"),
                popup_id,
                switching: state.git_switching(),
            };
            egui::ScrollArea::vertical()
                .id_salt("sh-git-places")
                .max_height(260.0)
                .show(ui, |ui| {
                    heading(ui, WORKTREES_HEADING);
                    match &places.worktrees {
                        Ok(rows) => {
                            for row in rows {
                                out.extend(show_row(ui, worktree_row(row, &ctx), t, &ctx));
                            }
                        }
                        Err(e) => muted(ui, e),
                    }
                    ui.add_space(6.0);
                    heading(ui, SWITCH_HEADING);
                    if places.branches.is_empty() {
                        muted(ui, "This repository has no local branches yet.");
                    }
                    for row in &places.branches {
                        out.extend(show_row(ui, branch_row(row, &ctx), t, &ctx));
                    }
                });
            if let Some(e) = state.git_switch_error() {
                ui.add(egui::Label::new(RichText::new(e).color(t.related_ink)).wrap());
            }
            muted(ui, SWITCH_NOTE);
        });
}

/// What every row needs from the popover.
struct RowCtx<'a> {
    /// The project folder relative to the repository root (`db/migrations/`):
    /// the same folder is opened in another worktree.
    prefix: &'a str,
    /// The key of the row whose command was copied last.
    copied_id: Id,
    popup_id: Id,
    /// The branch a switch is running for: every switch waits for it.
    switching: Option<&'a str>,
}

impl RowCtx<'_> {
    fn copied(&self, ui: &Ui, key: &str) -> bool {
        ui.data(|d| d.get_temp::<String>(self.copied_id))
            .is_some_and(|c| c == key)
    }
}

/// What a click on a row does.
enum RowAct {
    Switch(String),
    Open(PathBuf),
    /// Copy this command; the row's key marks it "Copied".
    Copy(&'static str),
}

/// One row of the worktree or branch list.
struct RowSpec {
    /// The painted text (a path or branch name) and the copied-state key.
    text: String,
    /// The accessible label.
    label: String,
    hint: Option<String>,
    /// Shown on the right; `Copied` replaces it after a copy.
    tag: Option<String>,
    current: bool,
    act: Option<RowAct>,
}

/// A worktree: this one is marked; another opens its copy of this project
/// (the usual open flow, which asks before leaving unsaved edits); a gone
/// one copies `git worktree prune`.
fn worktree_row(row: &WorktreeRow, ctx: &RowCtx<'_>) -> RowSpec {
    let path = display_path(&row.path).display().to_string();
    let head = match &row.head {
        WorktreeHead::Branch(b) => b.clone(),
        WorktreeHead::Detached(id) => format!("detached at {id}"),
        WorktreeHead::Bare => "bare".into(),
    };
    let (label, hint, act) = if row.here {
        (format!("{path}, current worktree, {head}"), None, None)
    } else if row.gone {
        (
            format!("Copy git worktree prune for {path}"),
            Some(format!(
                "This worktree's folder no longer exists. Copy \"{PRUNE_COMMAND}\" and run it \
                 to forget it."
            )),
            Some(RowAct::Copy(PRUNE_COMMAND)),
        )
    } else if row.head == WorktreeHead::Bare {
        (format!("{path}, bare repository"), None, None)
    } else {
        (
            format!("Open worktree {path}, {head}"),
            Some("Open this worktree's diagram".into()),
            Some(RowAct::Open(row.path.join(ctx.prefix))),
        )
    };
    RowSpec {
        tag: Some(if row.gone { "Missing".into() } else { head }),
        current: row.here,
        text: path,
        label,
        hint,
        act,
    }
}

/// A branch: a free one switches this worktree to it; one in another
/// worktree opens that worktree; one in a worktree whose folder is gone
/// copies `git worktree prune`.
fn branch_row(row: &BranchRow, ctx: &RowCtx<'_>) -> RowSpec {
    let name = row.name.clone();
    let (label, hint, tag, act) = match &row.place {
        BranchPlace::Here => (
            format!("{name}, current branch"),
            None,
            Some("Current".into()),
            None,
        ),
        BranchPlace::Free if ctx.switching == Some(name.as_str()) => (
            format!("Switching to {name}"),
            None,
            Some("Switching…".into()),
            None,
        ),
        BranchPlace::Free => (
            format!("Switch to {name}"),
            Some(format!("Check out {name} in this worktree")),
            None,
            ctx.switching
                .is_none()
                .then(|| RowAct::Switch(name.clone())),
        ),
        BranchPlace::Worktree(root) => (
            format!("Open the worktree of {name}"),
            Some(format!(
                "Checked out in the worktree at {}. Git cannot switch this worktree to it; \
                 click to open that worktree's diagram.",
                display_path(root).display()
            )),
            Some("Open worktree".into()),
            Some(RowAct::Open(root.join(ctx.prefix))),
        ),
        BranchPlace::Gone(root) => (
            format!("Copy git worktree prune for {name}"),
            Some(format!(
                "Git still lists {name} as checked out at {}, which no longer exists. \
                 Copy \"{PRUNE_COMMAND}\", run it, then pick the branch again.",
                display_path(root).display()
            )),
            Some("Missing worktree".into()),
            Some(RowAct::Copy(PRUNE_COMMAND)),
        ),
        BranchPlace::Network => (
            format!("{name}, checked out in another worktree"),
            Some(
                "Checked out in a worktree on a network path, which SchemaHouse does not open."
                    .into(),
            ),
            Some("Other worktree".into()),
            None,
        ),
    };
    RowSpec {
        current: row.place == BranchPlace::Here,
        text: name,
        label,
        hint,
        tag,
        act,
    }
}

/// Lays out, paints and handles one row: the text, truncated to leave room
/// for the tag (accent on the current row).
fn show_row(ui: &mut Ui, spec: RowSpec, t: &Tokens, ctx: &RowCtx<'_>) -> Option<UiAction> {
    let copied = ctx.copied(ui, &spec.text);
    let (label, tag) = if copied {
        (
            spec.label.replacen("Copy ", "Copied ", 1),
            Some("Copied".to_string()),
        )
    } else {
        (spec.label, spec.tag)
    };
    let enabled = spec.act.is_some();
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
    let resp = ui.interact(
        rect,
        ctx.copied_id.with(&spec.text),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, &label));
    let resp = match &spec.hint {
        Some(h) => resp.on_hover_text(h),
        None => resp,
    };
    let mut action = None;
    if resp.clicked() {
        match spec.act {
            Some(RowAct::Switch(branch)) => action = Some(UiAction::SwitchBranch(branch)),
            Some(RowAct::Open(dir)) => {
                Popup::close_id(ui.ctx(), ctx.popup_id);
                action = Some(UiAction::OpenPath(dir));
            }
            Some(RowAct::Copy(cmd)) => {
                ui.ctx().copy_text(cmd.to_string());
                ui.data_mut(|d| d.insert_temp(ctx.copied_id, spec.text.clone()));
            }
            None => {}
        }
    }
    if !ui.is_rect_visible(rect) {
        return action;
    }
    let p = ui.painter();
    if enabled && (resp.hovered() || resp.has_focus()) {
        p.rect_filled(rect, 6, t.panels);
    }
    if resp.has_focus() {
        paint_focus_ring(p, rect, 6, t);
    }
    let ink = if spec.current || enabled {
        t.text
    } else {
        t.muted
    };
    let font = if spec.current {
        fonts::semibold(fonts::BODY_SIZE)
    } else {
        fonts::regular(fonts::BODY_SIZE)
    };
    let mut text_right = rect.right() - 8.0;
    if let Some(text) = tag {
        let color = if spec.current { t.accent } else { t.muted };
        let g = p.layout_no_wrap(text, fonts::medium(12.0), color);
        text_right -= g.size().x + 8.0;
        p.galley(
            pos2(
                rect.right() - 8.0 - g.size().x,
                rect.center().y - g.size().y / 2.0,
            ),
            g,
            color,
        );
    }
    let job = egui::text::LayoutJob {
        wrap: egui::text::TextWrapping::truncate_at_width(text_right - rect.left() - 8.0),
        ..egui::text::LayoutJob::simple_singleline(spec.text, font, ink)
    };
    let g = p.layout_job(job);
    p.galley(
        pos2(rect.left() + 8.0, rect.center().y - g.size().y / 2.0),
        g,
        ink,
    );
    action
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
