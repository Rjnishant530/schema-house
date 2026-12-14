//! The status bar at the bottom of an open project (R11): the migration
//! format the project is read as, table, view and relationship counts, areas and notes, then right-aligned the save state
//! of the layout file and the zoom level. A running AI request shows its
//! progress on the left with Cancel (KTD12), as does the Ask AI panel.

use eframe::egui::{self, Align, Frame, Layout, Margin, Rect, RichText, Stroke, Ui};
use sh_model::{DiagramDoc, SchemaModel, TableKind};

use super::actions::UiAction;
use super::fonts;
use super::services::REGISTRY;
use super::state::{AppState, Source, Workspace, plural};
use super::toolbar::tokens;

/// Height of the status bar.
pub const STATUS_BAR_HEIGHT: f32 = 26.0;

/// What the diagram contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    pub tables: usize,
    /// Views and materialized views.
    pub views: usize,
    /// Foreign keys.
    pub relationships: usize,
    pub areas: usize,
    pub notes: usize,
}

impl Counts {
    /// "5 tables · 2 views · 4 relationships".
    pub fn schema_summary(&self) -> String {
        format!(
            "{} · {} · {}",
            plural(self.tables, "table", "tables"),
            plural(self.views, "view", "views"),
            plural(self.relationships, "relationship", "relationships")
        )
    }

    /// "1 area · 1 note".
    pub fn annotation_summary(&self) -> String {
        format!(
            "{} · {}",
            plural(self.areas, "area", "areas"),
            plural(self.notes, "note", "notes")
        )
    }
}

/// Counts of `schema` and `doc` (hidden tables included).
pub fn counts(schema: &SchemaModel, doc: &DiagramDoc) -> Counts {
    let mut c = Counts {
        areas: doc.areas.len(),
        notes: doc.notes.len(),
        ..Counts::default()
    };
    for t in schema.tables.values() {
        match t.kind {
            TableKind::Table => c.tables += 1,
            TableKind::View | TableKind::MaterializedView => c.views += 1,
        }
        c.relationships += t.foreign_keys.len();
    }
    c
}

/// The status bar's counts with their summaries, cached in the workspace's
/// derived data so a large schema isn't walked every frame (R14).
pub(crate) struct CountsCache {
    /// `(generation, tables, areas, notes)` the counts were taken at.
    key: (u64, usize, usize, usize),
    schema_summary: String,
    annotation_summary: String,
}

/// [`Counts::schema_summary`] and [`Counts::annotation_summary`] of the
/// workspace's diagram, recounted only when the diagram changed.
fn summaries(ws: &Workspace, schema: &SchemaModel, doc: &DiagramDoc) -> (String, String) {
    let key = (
        ws.shown_generation(),
        schema.tables.len(),
        doc.areas.len(),
        doc.notes.len(),
    );
    let mut cache = ws
        .derived
        .status_counts
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let cached = match cache.take() {
        Some(c) if c.key == key => c,
        _ => {
            let c = counts(schema, doc);
            CountsCache {
                key,
                schema_summary: c.schema_summary(),
                annotation_summary: c.annotation_summary(),
            }
        }
    };
    let out = (
        cached.schema_summary.clone(),
        cached.annotation_summary.clone(),
    );
    *cache = Some(cached);
    out
}

/// The save state of the layout file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveState {
    /// "Layout saved to schemahouse.toml".
    Saved(String),
    Saving,
    /// A parse-only result that is shown but not saved yet.
    NotSaved,
    /// The last save failed (the message bar has the details).
    Failed,
}

impl SaveState {
    pub fn label(&self) -> String {
        match self {
            SaveState::Saved(file) => format!("Layout saved to {file}"),
            SaveState::Saving => "Saving…".into(),
            SaveState::NotSaved => "Parse-only diagram not saved".into(),
            SaveState::Failed => "Layout not saved".into(),
        }
    }
}

/// The save state of `ws` (`None` before there is a layout).
pub fn save_state(ws: &Workspace) -> Option<SaveState> {
    ws.doc.as_ref()?;
    Some(if ws.save_error.is_some() {
        SaveState::Failed
    } else if ws.autosave.is_dirty() {
        SaveState::Saving
    } else if ws.unsaved_parse_only.is_some() {
        SaveState::NotSaved
    } else {
        let file = match &ws.source {
            Source::Project(_) => sh_model::DIAGRAM_FILE_NAME.to_string(),
            Source::Scratch(s) => s
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        SaveState::Saved(file)
    })
}

/// "Format: dbmate": the migration format the open project is read as
/// (R1). `None` for pasted SQL and DBML documents.
pub fn format_label(ws: &Workspace) -> Option<String> {
    let p = ws.project()?;
    let name = REGISTRY.display_name_of(p.project.adapter_id());
    Some(format!("Format: {name}"))
}

/// "100%" (the floating toolbar's zoom button).
pub fn zoom_percent(zoom: f32) -> String {
    format!("{}%", (zoom * 100.0).round() as i64)
}

/// "Zoom 100%".
pub fn zoom_label(zoom: f32) -> String {
    format!("Zoom {}", zoom_percent(zoom))
}

/// What the status bar says about a running AI request (also while the
/// Ask AI panel is closed, R22).
pub fn ai_progress_text(state: &AppState) -> Option<String> {
    let run = state.ai_panel.running()?;
    Some(format!(
        "{} ({} s)",
        run.task.running_text(run.provider),
        run.started.elapsed().as_secs()
    ))
}

/// Draws the status bar; `zoom` is the canvas zoom when a diagram is on
/// screen. Returns its actions and rect.
pub fn show(ui: &mut Ui, state: &AppState, zoom: Option<f32>) -> (Vec<UiAction>, Option<Rect>) {
    let mut out = Vec::new();
    let Some(ws) = state.workspace.as_ref() else {
        return (out, None);
    };
    let t = tokens(ui, state);
    let resp = egui::Panel::bottom("sh-status-bar")
        .exact_size(STATUS_BAR_HEIGHT)
        .resizable(false)
        .frame(
            Frame::new()
                .fill(t.panels)
                .stroke(Stroke::new(1.0, t.lines))
                .inner_margin(Margin::symmetric(12, 0)),
        )
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 18.0;
                let text = |s: String| RichText::new(s).font(fonts::regular(12.0)).color(t.muted);
                if let Some(progress) = ai_progress_text(state) {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.add(egui::Spinner::new().size(12.0).color(t.accent));
                    ui.label(text(progress));
                    if ui.small_button("Cancel").clicked() {
                        out.push(UiAction::CancelAi);
                    }
                    ui.spacing_mut().item_spacing.x = 18.0;
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(500));
                }
                if let Some(format) = format_label(ws) {
                    ui.label(text(format));
                }
                if let Some((schema, doc)) = ws.shown() {
                    let (schema_summary, annotation_summary) = summaries(ws, schema, doc);
                    ui.label(text(schema_summary));
                    ui.label(text(annotation_summary));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 18.0;
                    if let Some(z) = zoom {
                        ui.label(text(zoom_label(z)));
                    }
                    if let Some(s) = save_state(ws) {
                        let color = if s == SaveState::Failed {
                            t.error
                        } else {
                            t.muted
                        };
                        ui.label(
                            RichText::new(s.label())
                                .font(fonts::regular(12.0))
                                .color(color),
                        );
                    }
                });
            });
        });
    (out, Some(resp.response.rect))
}
