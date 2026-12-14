//! The change panel (migration review U13; R17-R19, KTD17): next to the
//! review canvas, keyboard-usable.
//!
//! - The counts (`Review::count_lines`, the Markdown summary's lines), or
//!   "No schema changes".
//! - "Changed only" (R19): hides every table outside the changed tables and
//!   their direct neighbours through the scene doc's `hidden` flags; a
//!   selected table that becomes hidden is deselected.
//! - The rename checkboxes (R17), worded like the diff preview's.
//! - The changes grouped by table in change-list order (R18): one heading
//!   row per table (`ChangeEntry::heading`, the Markdown section heading)
//!   and its summary lines, drawn with `show_rows`. Clicking a heading or
//!   pressing Enter on it pans to and selects its table; Up and Down move
//!   between headings; Space ticks or unticks the table's rename.

use std::collections::BTreeSet;
use std::ops::Range;

use eframe::egui::{self, EventFilter, Key, RichText, Sense, Ui, WidgetInfo, pos2, vec2};
use egui::accesskit::Role;
use sh_model::{QualifiedName, RenameCandidate};
use sh_review::{NO_SCHEMA_CHANGES, Review, display_value, plain_text};

use crate::app::actions::UiAction;
use crate::app::fonts;
use crate::app::sidebar::{elided, row_frame};
use crate::app::state::{AppState, plural};
use crate::app::toolbar;

/// The panel's title.
pub const TITLE: &str = "Changes";
/// The "changed only" filter's checkbox (R19).
pub const CHANGED_ONLY: &str = "Changed only";
/// The heading over the rename checkboxes.
pub const RENAMES: &str = "Renames";
/// Default width of the panel.
pub const WIDTH: f32 = 300.0;
const ROW_HEIGHT: f32 = 24.0;

/// A rename checkbox's text, worded like the diff preview's: "Rename users
/// → accounts (explicit)" or "(suggested: 92% of columns match)". Names go
/// through `display_value` (KTD12).
pub fn rename_label(c: &RenameCandidate) -> String {
    format!(
        "Rename {} → {} ({})",
        display_value(&c.from.to_string()),
        display_value(&c.to.to_string()),
        c.how()
    )
}

/// What the Tables search says about matches "changed only" hides
/// (KTD17): "1 match hidden by the filter".
pub fn hidden_matches_text(count: usize) -> String {
    format!("{} hidden by the filter", plural(count, "match", "matches"))
}

/// The rename candidate a change-list table belongs to (either side).
fn rename_of<'r>(review: &'r Review, table: &QualifiedName) -> Option<&'r RenameCandidate> {
    review
        .changes()
        .rename_candidates
        .iter()
        .find(|c| &c.to == table || &c.from == table)
}

/// Ticks (`accepted`) or unticks the rename `c`.
fn rename_action(c: &RenameCandidate, accepted: bool) -> UiAction {
    UiAction::SetReviewRename {
        from: c.from.clone(),
        to: c.to.clone(),
        accepted,
    }
}

/// One line of the change list.
#[derive(Debug, Clone)]
enum Row {
    /// An entry's heading: index into `Review::entries`, its text.
    Entry(usize, String),
    /// One of its summary lines.
    Line(String),
}

/// The panel's keyboard state, kept in the review session.
#[derive(Debug, Default)]
pub(crate) struct PanelState {
    /// An entry to focus (and scroll to) on the next frame.
    focus: Option<usize>,
    /// The rows drawn last frame.
    drawn: Range<usize>,
    /// The flattened list, the count lines and the rename checkboxes'
    /// texts, and the view generation they were built for.
    rows: Vec<Row>,
    count_lines: Vec<String>,
    rename_labels: Vec<String>,
    rows_for: Option<u64>,
}

impl PanelState {
    fn refresh(&mut self, review: &Review, generation: u64) {
        if self.rows_for == Some(generation) {
            return;
        }
        self.rows = review
            .entries()
            .iter()
            .enumerate()
            .flat_map(|(i, e)| {
                std::iter::once(Row::Entry(i, plain_text(&e.heading())))
                    .chain(e.lines.iter().map(|l| Row::Line(l.clone())))
            })
            .collect();
        self.count_lines = review.count_lines();
        self.rename_labels = review
            .changes()
            .rename_candidates
            .iter()
            .map(rename_label)
            .collect();
        self.rows_for = Some(generation);
    }

    /// The row index of entry `entry`.
    fn row_of(&self, entry: usize) -> Option<usize> {
        self.rows
            .iter()
            .position(|r| matches!(r, Row::Entry(i, _) if *i == entry))
    }
}

/// Draws the panel (only while a comparison is shown); returns its
/// actions. `selection`: the canvas selection (highlighted headings).
pub fn show(
    ui: &mut Ui,
    state: &mut AppState,
    selection: &BTreeSet<QualifiedName>,
) -> Vec<UiAction> {
    let Some(mut panel) = state.review_mut().map(|r| std::mem::take(&mut r.panel)) else {
        return Vec::new();
    };
    let out = contents(ui, state, selection, &mut panel);
    if let Some(r) = state.review_mut() {
        r.panel = panel;
    }
    out
}

fn contents(
    ui: &mut Ui,
    state: &AppState,
    selection: &BTreeSet<QualifiedName>,
    panel: &mut PanelState,
) -> Vec<UiAction> {
    let mut out = Vec::new();
    let Some(c) = state.review_session().and_then(|r| r.comparison()) else {
        return out;
    };
    let review = c.review();
    panel.refresh(review, c.view_generation());
    let t = toolbar::tokens(ui, state);

    ui.add_space(8.0);
    ui.label(
        RichText::new(TITLE)
            .font(fonts::semibold(14.0))
            .color(t.text),
    );
    if review.is_empty() {
        ui.label(RichText::new(NO_SCHEMA_CHANGES).color(t.text));
    } else {
        for line in &panel.count_lines {
            ui.label(RichText::new(line).color(t.muted));
        }
    }
    ui.add_space(4.0);
    let mut changed_only = review.changed_only();
    if ui.checkbox(&mut changed_only, CHANGED_ONLY).changed() {
        out.push(UiAction::SetReviewChangedOnly(changed_only));
    }
    let candidates = &review.changes().rename_candidates;
    if !candidates.is_empty() {
        ui.add_space(4.0);
        ui.label(
            RichText::new(RENAMES)
                .font(fonts::semibold(12.0))
                .color(t.muted),
        );
        for (c, label) in candidates.iter().zip(&panel.rename_labels) {
            let mut on = review.accepted().is_rename_accepted(&c.from, &c.to);
            if ui.checkbox(&mut on, label).changed() {
                out.push(rename_action(c, on));
            }
        }
    }
    ui.separator();

    let entries = review.entries();
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt("sh-review-changes")
        .auto_shrink([false, false]);
    if let Some(row) = panel.focus.and_then(|e| panel.row_of(e))
        && !panel.drawn.contains(&row)
    {
        scroll = scroll.vertical_scroll_offset(row as f32 * ROW_HEIGHT);
    }
    let rows = std::mem::take(&mut panel.rows);
    scroll.show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        panel.drawn = range.clone();
        for row in &rows[range] {
            match row {
                Row::Entry(i, text) => {
                    let Some(entry) = entries.get(*i) else {
                        continue;
                    };
                    let on = selection.contains(&entry.table)
                        || state.sidebar.selected.as_ref() == Some(&entry.table);
                    let resp = row_frame(ui, t, ROW_HEIGHT, text, on);
                    let g = elided(
                        ui,
                        text,
                        fonts::semibold(12.0),
                        t.text,
                        resp.rect.width() - 12.0,
                    );
                    let y = resp.rect.center().y - g.size().y / 2.0;
                    ui.painter()
                        .galley(pos2(resp.rect.left() + 6.0, y), g, t.text);
                    if panel.focus == Some(*i) {
                        resp.request_focus();
                        resp.scroll_to_me(None);
                        panel.focus = None;
                    }
                    if resp.has_focus() {
                        // Up and Down move between entries, not focus.
                        ui.memory_mut(|m| {
                            m.set_focus_lock_filter(
                                resp.id,
                                EventFilter {
                                    vertical_arrows: true,
                                    ..Default::default()
                                },
                            )
                        });
                        let (down, up) = ui.input(|i| {
                            (i.key_pressed(Key::ArrowDown), i.key_pressed(Key::ArrowUp))
                        });
                        if down && *i + 1 < entries.len() {
                            panel.focus = Some(*i + 1);
                        } else if up && *i > 0 {
                            panel.focus = Some(*i - 1);
                        }
                    }
                    if resp.clicked() {
                        let space = resp.has_focus() && ui.input(|i| i.key_pressed(Key::Space));
                        if space {
                            if let Some(c) = rename_of(review, &entry.table) {
                                let on = review.accepted().is_rename_accepted(&c.from, &c.to);
                                out.push(rename_action(c, !on));
                            }
                        } else {
                            out.push(UiAction::SelectTable(entry.table.clone()));
                        }
                    }
                }
                Row::Line(line) => {
                    let (rect, resp) = ui.allocate_exact_size(
                        vec2(ui.available_width(), ROW_HEIGHT),
                        Sense::hover(),
                    );
                    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, line));
                    if ui.is_rect_visible(rect) {
                        let g =
                            elided(ui, line, fonts::regular(12.0), t.muted, rect.width() - 22.0);
                        ui.painter().galley(
                            pos2(rect.left() + 18.0, rect.center().y - g.size().y / 2.0),
                            g,
                            t.muted,
                        );
                    }
                }
            }
        }
    });
    panel.rows = rows;
    out
}
