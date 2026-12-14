//! The path finder (focus-views U8, R5-R7, AE2): "Find path from here"
//! picks a target in the palette, the shortest foreign-key paths are
//! searched at once (KTD2), and the "Paths" section of the right panel
//! lists up to 10 of them with their join columns, one shown at a time on
//! the path canvas (KTD8's chain layout). Tables can be avoided from the
//! list, from the canvas menu, and brought back with a chip.

use eframe::egui::{self, RichText, Ui};
use sh_model::{Dialect, PathSearch, PathStep, QualifiedName};

use super::actions::UiAction;
use super::canvas_surface::{PathSettings, SessionKind, Surface};
use super::command_registry::CommandId;
use super::state::{AppState, plural, short_name};
use super::theme::Tokens;
use super::toolbar::{FrameButton, Look};

/// The heading of the right panel's section.
pub const PATHS: &str = "Paths";
/// Runs the search again with the current avoided tables.
pub const SEARCH_AGAIN: &str = "Search again";
/// Picking the source table as the target.
pub const SAME_TABLE: &str = "Pick another table: a path joins two different tables.";
/// The palette's hint while picking a path's target.
pub const PICK_HINT: &str = "Pick the table to find a path to";
/// The hint on the right of a table row while picking a path's target.
pub const PICK_ROW: &str = "Find path";

/// The toast when two tables are not joined by foreign keys (R7).
pub fn no_path(from: &str, to: &str) -> String {
    format!("There is no foreign-key path from {from} to {to}.")
}

/// "No foreign-key path avoids accounts and orders" (R7).
pub fn no_path_avoiding(avoided: &[String]) -> String {
    format!("No foreign-key path avoids {}", and_list(avoided))
}

/// "2 shortest paths", or "10 of 37 shortest paths" when the list is cut.
pub fn count_text(shown: usize, total: u64) -> String {
    if total > shown as u64 {
        format!("{shown} of {total} shortest paths")
    } else {
        plural(shown, "shortest path", "shortest paths")
    }
}

/// The accessible label of the row that shows path `index` (0-based).
pub fn path_label(index: usize) -> String {
    format!("Path {}", index + 1)
}

/// The button that avoids a middle table of a listed path.
pub fn avoid_label(table: &str) -> String {
    format!("Avoid {table}")
}

/// The chip of an avoided table: clicking it brings the table back.
pub fn stop_avoiding_label(table: &str) -> String {
    format!("Stop avoiding {table}")
}

/// One join of a path, always referencing → referenced (R6):
/// `orders.customer_id → customers.id`, composite keys in parentheses.
pub fn step_text(step: &PathStep, dialect: Option<Dialect>) -> String {
    let from = short_name(&step.edge.referencing, dialect);
    let to = short_name(&step.edge.referenced, dialect);
    let side = |table: &str, cols: Vec<&str>| match cols.as_slice() {
        [] => table.to_string(),
        [one] => format!("{table}.{one}"),
        many => format!("{table}.({})", many.join(", ")),
    };
    format!(
        "{} → {}",
        side(&from, step.joins.iter().map(|j| j.0.as_str()).collect()),
        side(&to, step.joins.iter().map(|j| j.1.as_str()).collect())
    )
}

/// "a", "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

impl AppState {
    /// The settings of the shown path, if a path is shown.
    pub fn path_settings(&self) -> Option<&PathSettings> {
        match &self.workspace.as_ref()?.surface {
            Surface::Session(s) => match &s.kind {
                SessionKind::Path(p) => Some(p),
                SessionKind::Focus(_) => None,
            },
            _ => None,
        }
    }

    /// The shown path's latest search.
    pub fn path_search(&self) -> Option<&PathSearch> {
        self.workspace.as_ref()?.surface.session()?.search.as_ref()
    }

    /// Opens the shortest paths between two tables (R5). The same table
    /// twice, or a view at either end, says why instead.
    pub(crate) fn find_path(&mut self, from: QualifiedName, to: QualifiedName) {
        if from == to {
            self.toast(SAME_TABLE);
            return;
        }
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let dialect = ws.dialect();
        let view = [&from, &to].into_iter().any(|q| {
            ws.schema
                .as_ref()
                .and_then(|s| s.table(q))
                .is_some_and(|t| t.is_view())
        });
        if view {
            let text = format!(
                "{} {}",
                no_path(&short_name(&from, dialect), &short_name(&to, dialect)),
                super::focus::VIEW_NO_KEYS
            );
            self.toast(text);
            return;
        }
        self.open_path_session(PathSettings::new(from, to));
    }

    /// Avoids `table` in the shown path and searches again at once (R6).
    /// The ends can't be avoided.
    pub(crate) fn avoid_in_path(&mut self, table: QualifiedName) {
        let Some(p) = self.path_settings() else {
            return;
        };
        if table == p.from || table == p.to || p.avoid.contains(&table) {
            return;
        }
        let mut next = p.clone();
        next.avoid.insert(table);
        next.index = 0;
        self.update_path(next);
    }
}

/// The note of the Paths section when the search found nothing to show:
/// which avoided tables no path gets around (R7).
pub fn message(state: &AppState) -> Option<String> {
    let dialect = state.workspace.as_ref().and_then(|w| w.dialect());
    match state.path_search()? {
        PathSearch::NoPath { avoided } => Some(no_path_avoiding(
            &avoided
                .iter()
                .map(|q| short_name(q, dialect))
                .collect::<Vec<_>>(),
        )),
        _ => None,
    }
}

/// The "Paths" section above the inspector while a path is shown: the
/// count, every listed path with its steps (click one to show it) and
/// "Avoid" buttons on its middle tables, the avoided tables as chips,
/// "Search again" and "Save as viewpoint…" (R13).
pub fn show(ui: &mut Ui, state: &AppState, t: &Tokens) -> Vec<UiAction> {
    let mut out = Vec::new();
    let Some(p) = state.path_settings() else {
        return out;
    };
    let dialect = state.workspace.as_ref().and_then(|w| w.dialect());
    let short = |q: &QualifiedName| short_name(q, dialect);
    ui.add_space(10.0);
    ui.label(
        RichText::new(PATHS)
            .font(super::fonts::semibold(14.0))
            .color(t.text),
    );
    ui.add_space(4.0);
    if let Some(note) = message(state) {
        ui.label(RichText::new(note).color(t.muted));
    }
    if let Some(PathSearch::Found { paths, total }) = state.path_search() {
        ui.label(RichText::new(count_text(paths.len(), *total)).color(t.muted));
        egui::ScrollArea::vertical()
            .id_salt("sh-paths")
            .max_height(ui.available_height() * 0.5)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (i, path) in paths.iter().enumerate() {
                    ui.add_space(4.0);
                    let label = path_label(i);
                    if ui.selectable_label(i == p.index, &label).clicked() && i != p.index {
                        out.push(UiAction::SetPath(PathSettings {
                            index: i,
                            ..p.clone()
                        }));
                    }
                    for step in &path.steps {
                        ui.label(
                            RichText::new(step_text(step, dialect))
                                .monospace()
                                .size(12.0),
                        );
                    }
                    let middle = path.tables.len().saturating_sub(1);
                    if middle > 1 {
                        ui.horizontal_wrapped(|ui| {
                            for q in &path.tables[1..middle] {
                                if ui.small_button(avoid_label(&short(q))).clicked() {
                                    out.push(UiAction::AvoidInPath(q.clone()));
                                }
                            }
                        });
                    }
                }
            });
    }
    if !p.avoid.is_empty() {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Avoiding:").color(t.muted));
            for q in &p.avoid {
                let name = short(q);
                if super::toolbar::chip(ui, t, &name, &stop_avoiding_label(&name)).clicked() {
                    let mut next = p.clone();
                    next.avoid.remove(q);
                    next.index = 0;
                    out.push(UiAction::SetPath(next));
                }
            }
        });
    }
    ui.add_space(6.0);
    if FrameButton::text(SEARCH_AGAIN, None, Look::Outline)
        .height(26.0)
        .show(ui, t)
        .clicked()
    {
        out.push(UiAction::SetPath(p.clone()));
    }
    ui.add_space(4.0);
    out.extend(super::toolbar::registry_button(
        ui,
        state,
        t,
        CommandId::SaveAsViewpoint,
        |l| FrameButton::text(l, None, Look::Outline).height(26.0),
    ));
    ui.add_space(8.0);
    super::toolbar::hairline(ui, t);
    out
}
