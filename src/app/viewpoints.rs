//! Viewpoints in the app (focus-views U9, R13, R14, R17, R19): saving a
//! focus or a path as a viewpoint, creating one from the canvas selection,
//! renaming and deleting. Every change is one step on the workspace
//! history ([`AppState::apply_layout_step`]), refused while the layout is
//! read-only (R20). The Viewpoints tab lives in [`super::sidebar`], the
//! name prompt in [`super::dialogs::viewpoint_name`].

use std::collections::BTreeMap;
use std::hash::BuildHasher;
use std::sync::{Arc, PoisonError};

use sh_model::limits::MAX_VIEWPOINTS;
use sh_model::viewpoint::{check_name, new_id, suggest_name};
use sh_model::{DiagramDoc, QualifiedName, Viewpoint, ViewpointTable};

use super::actions::UiAction;
use super::canvas_surface::{SessionKind, Surface};
use super::dialogs::{Dialog, NamePurpose, ViewpointNameState};
use super::state::{AppState, Workspace, plural, short_name};
use crate::canvas::{CanvasTag, DocCommand, SESSION_REASON};

/// The focus bar's and the Paths panel's action (R13).
pub const SAVE_AS_VIEWPOINT: &str = "Save as viewpoint…";
/// The Viewpoints tab's button (R13).
pub const NEW_FROM_SELECTION: &str = "New viewpoint from selection";
/// A row menu item.
pub const RENAME: &str = "Rename…";
/// A row menu item.
pub const DELETE: &str = "Delete";
/// The button of the toast after a delete.
pub const UNDO: &str = "Undo delete";
/// "Undo delete" after another edit, or with the viewpoint back: the
/// button never undoes anything else.
pub const CANT_UNDO_DELETE: &str = "The delete can no longer be undone from here.";
/// The name prompt's field label.
pub const NAME_LABEL: &str = "Viewpoint name";
/// The name prompt's confirm.
pub const SAVE: &str = "Save";
/// The name prompt's cancel.
pub use super::dialogs::CANCEL;
/// The name prompt's title for a new viewpoint.
pub const NEW_TITLE: &str = "New viewpoint";
/// The name prompt's title when renaming.
pub const RENAME_TITLE: &str = "Rename viewpoint";
/// The name suggested for a viewpoint made from a selection.
pub const DEFAULT_NAME: &str = "Viewpoint";
/// "New viewpoint from selection" without selected tables.
pub const SELECT_TABLES: &str = "Select tables on the canvas first.";
/// "Save as viewpoint" outside a focus or path.
pub const SESSION_FIRST: &str = "Open a focus or a path first.";
/// "Rename viewpoint…" and "Delete viewpoint" without a shown viewpoint.
pub const VIEWPOINT_FIRST: &str = "Open a viewpoint first.";
/// "Back to whole diagram" on the whole diagram.
pub const ALREADY_WHOLE: &str = "The whole diagram is already shown.";
/// "Save as viewpoint" while a new focus is still being arranged.
pub const STILL_ARRANGING: &str = "Wait until the focus is arranged.";
/// The Viewpoints tab without viewpoints.
pub const NO_VIEWPOINTS: &str = "No viewpoints yet. Save a focus or a path as a viewpoint, or select tables and choose New viewpoint from selection.";

/// The toast after a delete (it offers [`UNDO`]).
pub fn deleted(name: &str) -> String {
    format!("Deleted viewpoint {name}")
}

/// The accessible label of a row's menu button.
pub fn menu_label(name: &str) -> String {
    format!("More actions for {name}")
}

/// "1 table", "3 tables".
pub fn count_text(n: usize) -> String {
    plural(n, "table", "tables")
}

/// Why a document can't hold another viewpoint.
pub fn too_many() -> String {
    format!("A diagram holds at most {MAX_VIEWPOINTS} viewpoints. Delete one first.")
}

/// The name suggested for a saved focus or path: "Focus: orders",
/// "Path: invoices → customers".
pub fn session_name(kind: &SessionKind, dialect: Option<sh_model::Dialect>) -> String {
    let short = |q: &QualifiedName| short_name(q, dialect);
    match kind {
        SessionKind::Focus(f) => format!("Focus: {}", short(&f.table)),
        SessionKind::Path(p) => format!("Path: {} → {}", short(&p.from), short(&p.to)),
    }
}

/// The viewpoints of `doc` as listed (tab and palette): by name ignoring
/// case, then by name, the id breaking ties.
pub fn list(doc: &DiagramDoc) -> Vec<(&String, &Viewpoint)> {
    let mut out: Vec<(&String, &Viewpoint)> = doc.viewpoints.iter().collect();
    out.sort_by_cached_key(|(id, v)| (v.name.to_lowercase(), v.name.clone(), (*id).clone()));
    out
}

impl Workspace {
    /// The document's viewpoints in [`list`] order, sorted once per
    /// generation (the tab and the palette ask every frame).
    pub fn listed_viewpoints(&self) -> Vec<(&String, &Viewpoint)> {
        let Some(doc) = self.doc.as_ref() else {
            return Vec::new();
        };
        let mut cache = self
            .derived
            .viewpoint_order
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let order = match cache.as_ref() {
            Some((generation, ids))
                if *generation == self.generation && ids.len() == doc.viewpoints.len() =>
            {
                ids.clone()
            }
            _ => {
                let ids: Arc<[String]> = list(doc).into_iter().map(|(id, _)| id.clone()).collect();
                *cache = Some((self.generation, ids.clone()));
                ids
            }
        };
        order
            .iter()
            .filter_map(|id| doc.viewpoints.get_key_value(id))
            .collect()
    }
}

/// A random suffix source for [`new_id`] (std's per-process random keys).
fn random() -> u32 {
    std::collections::hash_map::RandomState::new().hash_one(std::time::Instant::now()) as u32
}

impl AppState {
    /// The id of the shown viewpoint.
    pub fn shown_viewpoint(&self) -> Option<&str> {
        self.workspace.as_ref()?.surface.viewpoint()
    }

    fn viewpoints_doc(&self) -> Option<&DiagramDoc> {
        self.workspace.as_ref()?.doc.as_ref()
    }

    fn ask_name(&mut self, purpose: NamePurpose, name: String) {
        self.dialog = Some(Dialog::ViewpointName(Box::new(ViewpointNameState::new(
            purpose, name,
        ))));
    }

    /// "Save as viewpoint" (R13, R14): asks a name for a viewpoint holding
    /// the shown focus or path at its current arrangement.
    pub(crate) fn save_session_as_viewpoint(&mut self) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let Surface::Session(s) = &ws.surface else {
            return;
        };
        if s.layout_pending {
            self.toast(STILL_ARRANGING);
            return;
        }
        let (Some(doc), dialect) = (ws.doc.as_ref(), ws.dialect()) else {
            return;
        };
        let tables = s.members().clone();
        let name = suggest_name(&session_name(&s.kind, dialect), &doc.viewpoints);
        if self.layout_locked() {
            return;
        }
        self.ask_name(NamePurpose::Create { tables }, name);
    }

    /// "New viewpoint from selection" (R13, R14): asks a name for a
    /// viewpoint holding `tables` at their positions on the shown canvas
    /// (the whole diagram's, or the subset canvas's, Assumptions).
    pub(crate) fn new_viewpoint_from(&mut self, tables: Vec<QualifiedName>) {
        let Some(ws) = self.workspace.as_ref() else {
            return;
        };
        let (Some(schema), Some(doc)) = (ws.schema.as_ref(), ws.doc.as_ref()) else {
            return;
        };
        let positions: BTreeMap<QualifiedName, ViewpointTable> = match ws.surface_positions() {
            Some(shown) => tables
                .into_iter()
                .filter_map(|q| shown.get(&q).map(|p| (q, *p)))
                .collect(),
            None => tables
                .into_iter()
                .filter(|q| schema.tables.contains_key(q))
                .filter_map(|q| {
                    let l = doc.tables.get(&q)?;
                    Some((q, ViewpointTable::at(l.x, l.y)))
                })
                .collect(),
        };
        if positions.is_empty() {
            self.toast(SELECT_TABLES);
            return;
        }
        let name = suggest_name(DEFAULT_NAME, &doc.viewpoints);
        if self.layout_locked() {
            return;
        }
        self.ask_name(NamePurpose::Create { tables: positions }, name);
    }

    /// The name of viewpoint `id` when it can be renamed or deleted now:
    /// it exists, no focus or path is shown (says why otherwise, R8) and
    /// the layout is editable.
    fn editable_viewpoint(&mut self, id: &str) -> Option<String> {
        let name = self.workspace.as_ref()?.viewpoint(id)?.name.clone();
        if self.committed_edit_reason().is_some() {
            self.toast(SESSION_REASON);
            return None;
        }
        if self.layout_locked() {
            return None;
        }
        Some(name)
    }

    /// "Rename…": asks a new name for viewpoint `id`.
    pub(crate) fn ask_rename_viewpoint(&mut self, id: String) {
        let Some(name) = self.editable_viewpoint(&id) else {
            return;
        };
        self.ask_name(NamePurpose::Rename { id }, name);
    }

    /// Deletes viewpoint `id` as one undoable step; a toast offers Undo
    /// (no confirmation, Assumptions). The shown viewpoint goes back to
    /// the whole diagram first.
    pub(crate) fn delete_viewpoint(&mut self, id: String) {
        let Some(name) = self.editable_viewpoint(&id) else {
            return;
        };
        if self.shown_viewpoint() == Some(id.as_str()) {
            self.show_whole();
        }
        let canvas = CanvasTag::Viewpoint(id.clone());
        if self.apply_layout_step(DocCommand::DeleteViewpoint { id: id.clone() }, canvas) {
            self.toast_with(deleted(&name), UNDO, UiAction::UndoDeleteViewpoint(id));
        }
    }

    /// The delete toast's "Undo delete": undoes the newest step only while
    /// it is still the delete of viewpoint `id` and the viewpoint is absent,
    /// so the button never reverts a later edit. The shown canvas stays.
    pub(crate) fn undo_delete_viewpoint(&mut self, id: String) {
        if self.history_locked() {
            return;
        }
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let delete = DocCommand::DeleteViewpoint { id: id.clone() };
        let undoable = !ws.read_only()
            && ws.viewpoint(&id).is_none()
            && ws.history.undo_label() == Some(delete.label())
            && ws.history.undo_canvas() == Some(&CanvasTag::Viewpoint(id));
        let Some(doc) = ws.doc.as_mut().filter(|_| undoable) else {
            self.toast(CANT_UNDO_DELETE);
            return;
        };
        if ws.history.undo(doc) {
            ws.bump();
            ws.autosave.touch(std::time::Instant::now());
        }
        self.sync_surface();
    }

    /// The name prompt's Save: a refused name keeps the prompt open with
    /// the reason (KTD5); a good one creates the viewpoint and shows it, or
    /// renames it.
    pub(crate) fn submit_viewpoint_name(&mut self, name: String) {
        let Some(Dialog::ViewpointName(mut prompt)) = self.dialog.take() else {
            return;
        };
        let Some(doc) = self.viewpoints_doc() else {
            return;
        };
        let renaming = match &prompt.purpose {
            NamePurpose::Rename { id } => Some(id.as_str()),
            NamePurpose::Create { .. } => None,
        };
        let checked = check_name(&name, &doc.viewpoints, renaming);
        let full = renaming.is_none() && doc.viewpoints.len() >= MAX_VIEWPOINTS;
        let checked = match checked {
            Ok(_) if full => Err(too_many()),
            other => other.map_err(|e| e.to_string()),
        };
        let name = match checked {
            Ok(name) => name,
            Err(reason) => {
                prompt.name = name;
                prompt.error = Some(reason);
                self.dialog = Some(Dialog::ViewpointName(prompt));
                return;
            }
        };
        match prompt.purpose {
            NamePurpose::Create { tables } => {
                let id = new_id(&name, &doc.viewpoints, random);
                let cmd = DocCommand::CreateViewpoint {
                    id: id.clone(),
                    viewpoint: Viewpoint { name, tables },
                };
                if self.apply_layout_step(cmd, CanvasTag::Viewpoint(id.clone())) {
                    self.open_viewpoint(id);
                }
            }
            NamePurpose::Rename { id } => {
                if doc.viewpoints.get(&id).is_some_and(|v| v.name != name) {
                    self.apply_command_on(
                        DocCommand::RenameViewpoint {
                            id: id.clone(),
                            name,
                        },
                        CanvasTag::Viewpoint(id),
                    );
                }
            }
        }
    }
}
