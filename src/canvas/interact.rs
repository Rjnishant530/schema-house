//! Interaction: gesture state, pure helpers (snap, box select, drop
//! commands) and the context menus.
//!
//! Every document edit leaves the canvas as one [`DocCommand`] per user
//! gesture (a multi-table drag that also changes area membership is one
//! [`DocCommand::Batch`]), so each gesture is one undo step.

use std::collections::BTreeSet;

use eframe::egui;
use egui::{Color32, Pos2, Rect, Vec2};
use sh_geometry::DiagramGeometry;
use sh_model::{Area, DiagramDoc, Note, QualifiedName};

use super::areas::{
    SWATCHES, area_rect, membership_after_area_change, membership_changes, new_area_command,
    new_note_command, note_with_rect, with_rect,
};
use super::commands::DocCommand;
use super::render::{parse_color, to_egui, to_geo};
use super::{
    AI_ARRANGE_REASON, AVOID_IN_PATH, CanvasAction, CanvasMode, CanvasOutput, FIND_PATH_FROM,
    FOCUS_ON, FOLLOW_RELATIONS, REMOVE_FROM_CANVAS, REMOVE_FROM_VIEWPOINT, SESSION_REASON,
    VIEWPOINT_ANNOTATION_REASON,
};

/// Default grid size for snap-to-grid (diagram units).
pub const DEFAULT_GRID: f32 = 20.0;

/// One table being dragged: geometry index, name, top-left at drag start.
#[derive(Debug, Clone, PartialEq)]
pub struct DraggedTable {
    pub index: usize,
    pub name: QualifiedName,
    pub origin: Pos2,
}

impl DraggedTable {
    /// `name`'s table at its current position, when it is laid out.
    pub fn of(geom: &DiagramGeometry, name: &QualifiedName) -> Option<DraggedTable> {
        let index = geom.table_index(name)?;
        Some(DraggedTable {
            index,
            name: name.clone(),
            origin: to_egui(geom.tables[index].rect).min,
        })
    }
}

/// An in-progress pointer gesture.
#[derive(Debug, Clone, PartialEq)]
pub enum Gesture {
    /// Tables being moved. `lead` is the table under the pointer (snapping
    /// aligns it); `applied` is the offset already applied to the cached
    /// geometry.
    Tables {
        tables: Vec<DraggedTable>,
        lead: usize,
        total: Vec2,
        applied: Vec2,
    },
    /// An area moved by its label bar, carrying its member tables.
    MoveArea {
        id: String,
        origin: Area,
        members: Vec<DraggedTable>,
        total: Vec2,
        applied: Vec2,
    },
    ResizeArea {
        id: String,
        origin: Area,
        total: Vec2,
    },
    MoveNote {
        id: String,
        origin: Note,
        total: Vec2,
    },
    ResizeNote {
        id: String,
        origin: Note,
        total: Vec2,
    },
    /// Shift-drag on empty canvas.
    BoxSelect { start: Pos2, current: Pos2 },
}

impl Gesture {
    /// Whether the gesture holds geometry indexes (invalid after a rebuild).
    pub fn uses_geometry(&self) -> bool {
        matches!(self, Gesture::Tables { .. } | Gesture::MoveArea { .. })
    }
}

/// Rounds `v` to the grid (`None` = no snapping).
pub fn snap(v: f32, grid: Option<f32>) -> f32 {
    match grid {
        Some(g) if g > 0.0 => (v / g).round() * g,
        _ => v,
    }
}

/// The offset to apply so `origin + total` lands on the grid.
pub fn snapped_offset(origin: Pos2, total: Vec2, grid: Option<f32>) -> Vec2 {
    let target = origin + total;
    Vec2::new(
        snap(target.x, grid) - origin.x,
        snap(target.y, grid) - origin.y,
    )
}

/// Final positions of dragged tables (whole units).
pub fn drag_moves(tables: &[DraggedTable], offset: Vec2) -> Vec<(QualifiedName, i32, i32)> {
    tables
        .iter()
        .map(|t| {
            (
                t.name.clone(),
                (t.origin.x + offset.x).round() as i32,
                (t.origin.y + offset.y).round() as i32,
            )
        })
        .collect()
}

/// The command for dropping dragged tables: `MoveTables`, plus area
/// membership changes (tables whose center entered or left an area) in one
/// `Batch` so the drop is one undo step. `None` when nothing moved.
pub fn drop_command(
    doc: &DiagramDoc,
    geom: &DiagramGeometry,
    tables: &[DraggedTable],
    offset: Vec2,
) -> Option<DocCommand> {
    let Some(DocCommand::MoveTables { moves }) = move_command(tables, offset) else {
        return None;
    };
    let rects: Vec<(QualifiedName, Rect)> = tables
        .iter()
        .zip(&moves)
        .filter_map(|(t, (q, x, y))| {
            let g = geom.tables.get(t.index)?;
            let size = to_egui(g.rect).size();
            Some((
                q.clone(),
                Rect::from_min_size(Pos2::new(*x as f32, *y as f32), size),
            ))
        })
        .collect();
    let mut cmds = vec![DocCommand::MoveTables { moves }];
    cmds.extend(membership_changes(doc, &rects));
    Some(one_step(cmds))
}

/// The command for dropping dragged tables on a subset canvas: just the
/// `MoveTables`, never area membership (focus-views KTD11). `None` when
/// nothing moved.
pub fn move_command(tables: &[DraggedTable], offset: Vec2) -> Option<DocCommand> {
    let moves = drag_moves(tables, offset);
    let moved = tables
        .iter()
        .zip(&moves)
        .any(|(t, (_, x, y))| t.origin.x.round() as i32 != *x || t.origin.y.round() as i32 != *y);
    moved.then_some(DocCommand::MoveTables { moves })
}

/// One undo step: the command itself when there is just one, else a `Batch`.
fn one_step(mut cmds: Vec<DocCommand>) -> DocCommand {
    if cmds.len() == 1 {
        cmds.pop().expect("one command")
    } else {
        DocCommand::Batch(cmds)
    }
}

/// The command for dropping a moved area: `UpdateArea` plus `MoveTables`
/// for its members (one `Batch`).
pub fn area_move_command(
    id: &str,
    origin: &Area,
    members: &[DraggedTable],
    offset: Vec2,
) -> Option<DocCommand> {
    let dx = offset.x.round() as i32;
    let dy = offset.y.round() as i32;
    if dx == 0 && dy == 0 {
        return None;
    }
    let area = Area {
        x: origin.x + dx,
        y: origin.y + dy,
        ..origin.clone()
    };
    let mut cmds = vec![DocCommand::UpdateArea {
        id: id.to_string(),
        area,
    }];
    if !members.is_empty() {
        cmds.push(DocCommand::MoveTables {
            moves: drag_moves(members, offset),
        });
    }
    Some(one_step(cmds))
}

/// The command for a finished area resize: `UpdateArea` plus membership
/// changes (one `Batch`).
pub fn area_resize_command(
    doc: &DiagramDoc,
    geom: &DiagramGeometry,
    id: &str,
    origin: &Area,
    new_rect: Rect,
) -> Option<DocCommand> {
    let area = with_rect(origin, new_rect);
    if &area == origin {
        return None;
    }
    let mut cmds = vec![DocCommand::UpdateArea {
        id: id.to_string(),
        area,
    }];
    cmds.extend(membership_after_area_change(doc, geom, id, new_rect));
    Some(one_step(cmds))
}

/// The command for a moved or resized note.
pub fn note_command(id: &str, origin: &Note, new_rect: Rect) -> Option<DocCommand> {
    let note = note_with_rect(origin, new_rect);
    (&note != origin).then(|| DocCommand::UpdateNote {
        id: id.to_string(),
        note,
    })
}

/// Tables whose rect intersects `rect` (diagram coordinates).
pub fn box_select(geom: &DiagramGeometry, rect: Rect) -> BTreeSet<QualifiedName> {
    geom.visible_tables(to_geo(rect))
        .into_iter()
        .map(|i| geom.tables[i].name.clone())
        .collect()
}

/// The selection after clicking `table` (Shift toggles).
pub fn click_selection(
    current: &BTreeSet<QualifiedName>,
    table: &QualifiedName,
    shift: bool,
) -> BTreeSet<QualifiedName> {
    if shift {
        let mut s = current.clone();
        if !s.remove(table) {
            s.insert(table.clone());
        }
        s
    } else {
        [table.clone()].into()
    }
}

/// The tables a table-level edit applies to: the selection when `table` is
/// part of it, else just `table`.
pub fn targets(selection: &BTreeSet<QualifiedName>, table: &QualifiedName) -> Vec<QualifiedName> {
    if selection.contains(table) {
        selection.iter().cloned().collect()
    } else {
        vec![table.clone()]
    }
}

/// Canvas-local effects requested from menus and gestures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    RenameArea(String),
    EditNote(String),
    SelectArea(String),
    Fit,
}

/// Where menu items write their results.
pub struct Sink<'a> {
    pub out: &'a mut CanvasOutput,
    pub effects: &'a mut Vec<Effect>,
    pub read_only: bool,
    pub mode: CanvasMode,
}

impl Sink<'_> {
    fn command(&mut self, c: DocCommand) {
        if !self.read_only {
            self.out.commands.push(c);
        }
    }
}

/// A menu button with a color chip on the left.
fn swatch_button(ui: &mut egui::Ui, name: &str, color: Option<Color32>) -> egui::Response {
    let resp = ui.button(format!("      {name}"));
    let chip = Rect::from_center_size(
        Pos2::new(resp.rect.left() + 14.0, resp.rect.center().y),
        Vec2::splat(12.0),
    );
    let painter = ui.painter();
    match color {
        Some(c) => {
            painter.rect_filled(chip, 3.0, c);
        }
        None => {
            painter.rect_stroke(
                chip,
                3.0,
                egui::Stroke::new(1.0, ui.visuals().weak_text_color()),
                egui::StrokeKind::Inside,
            );
        }
    }
    resp
}

/// Color submenu items; returns the chosen color (`Some(None)` = default).
fn color_items(ui: &mut egui::Ui) -> Option<Option<String>> {
    let mut chosen = None;
    for (name, hex) in SWATCHES {
        if swatch_button(ui, name, parse_color(hex)).clicked() {
            chosen = Some(Some(hex.to_string()));
        }
    }
    ui.separator();
    if swatch_button(ui, "Default", None).clicked() {
        chosen = Some(None);
    }
    chosen
}

/// A weak, wrapped line explaining why the items above are disabled.
fn reason(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .small()
            .color(ui.visuals().weak_text_color()),
    );
}

/// Right-click menu of a table. Every canvas offers "Focus on table" and
/// "Find path from here" (focus-views R1, R5). Outside the whole diagram
/// (KTD11) it drops Hide and the area items and offers follow and remove;
/// in a focus or path session colour and collapse are disabled with the
/// KTD9 reason. `avoid` offers "Avoid in path" (R6).
pub fn table_menu(
    ui: &mut egui::Ui,
    sink: &mut Sink<'_>,
    doc: &DiagramDoc,
    geom: &DiagramGeometry,
    selection: &BTreeSet<QualifiedName>,
    table: &QualifiedName,
    avoid: bool,
) {
    let targets = targets(selection, table);
    let layout = doc.table(table);
    let collapsed = layout.is_some_and(|l| l.collapsed);
    let area = layout.and_then(|l| l.area.clone());
    if targets.len() > 1 {
        ui.label(
            egui::RichText::new(format!("{} tables", targets.len()))
                .color(ui.visuals().weak_text_color()),
        );
    }
    if ui.button("Show details").clicked() {
        sink.out
            .actions
            .push(CanvasAction::OpenDetail(table.clone()));
        ui.close();
    }
    let mode = sink.mode;
    let shared_edits = mode != CanvasMode::Session;
    let why = |r: egui::Response| {
        if shared_edits {
            r
        } else {
            r.on_disabled_hover_text(SESSION_REASON)
        }
    };
    ui.add_enabled_ui(!sink.read_only && shared_edits, |ui| {
        let color = ui.menu_button("Color", |ui| {
            if let Some(color) = color_items(ui) {
                sink.command(DocCommand::SetColor {
                    tables: targets.clone(),
                    color,
                });
                ui.close();
            }
        });
        why(color.response);
        let label = if collapsed { "Expand" } else { "Collapse" };
        if why(ui.button(label)).clicked() {
            sink.command(DocCommand::SetCollapsed {
                tables: targets.clone(),
                collapsed: !collapsed,
            });
            ui.close();
        }
    });
    if !shared_edits {
        reason(ui, SESSION_REASON);
    }
    ui.separator();
    menu_action(ui, sink, FOCUS_ON, || CanvasAction::FocusOn(table.clone()));
    menu_action(ui, sink, FIND_PATH_FROM, || {
        CanvasAction::FindPathFrom(table.clone())
    });
    if avoid {
        menu_action(ui, sink, AVOID_IN_PATH, || {
            CanvasAction::AvoidInPath(table.clone())
        });
    }
    if mode != CanvasMode::Whole {
        subset_table_items(ui, sink, &targets, table);
        return;
    }
    ui.add_enabled_ui(!sink.read_only, |ui| {
        ui.menu_button("Area", |ui| {
            if ui.radio(area.is_none(), "None").clicked() {
                sink.command(DocCommand::SetAreaMembership {
                    tables: targets.clone(),
                    area: None,
                });
                ui.close();
            }
            for (id, a) in &doc.areas {
                let name = if a.label.is_empty() { id } else { &a.label };
                if ui
                    .radio(area.as_deref() == Some(id.as_str()), name)
                    .clicked()
                {
                    sink.command(DocCommand::SetAreaMembership {
                        tables: targets.clone(),
                        area: Some(id.clone()),
                    });
                    ui.close();
                }
            }
            ui.separator();
            if ui.button("New area around selection").clicked() {
                let sel: BTreeSet<QualifiedName> = targets.iter().cloned().collect();
                sink.command(new_area_command(doc, geom, &sel, Pos2::ZERO));
                ui.close();
            }
        });
        if ui.button("Hide").clicked() {
            sink.command(DocCommand::SetTableHidden {
                tables: targets.clone(),
                hidden: true,
            });
            ui.close();
        }
    });
    ui.separator();
    if let Some(id) = area.filter(|id| doc.areas.contains_key(id))
        && ui.button("Arrange area").clicked()
    {
        sink.out.actions.push(CanvasAction::ArrangeArea(id));
        ui.close();
    }
    if !table.schema.is_empty()
        && ui
            .button(format!("Arrange schema {}", table.schema))
            .clicked()
    {
        sink.out
            .actions
            .push(CanvasAction::ArrangeSchema(table.schema.clone()));
        ui.close();
    }
}

/// The subset-canvas actions of a table: follow relations and removal
/// (both edits, so they follow `read_only`).
fn subset_table_items(
    ui: &mut egui::Ui,
    sink: &mut Sink<'_>,
    targets: &[QualifiedName],
    table: &QualifiedName,
) {
    let read_only = sink.read_only;
    let remove = if sink.mode == CanvasMode::Viewpoint {
        REMOVE_FROM_VIEWPOINT
    } else {
        REMOVE_FROM_CANVAS
    };
    ui.add_enabled_ui(!read_only, |ui| {
        menu_action(ui, sink, FOLLOW_RELATIONS, || {
            CanvasAction::FollowRelations(table.clone())
        });
        menu_action(ui, sink, remove, || {
            CanvasAction::RemoveFromCanvas(targets.to_vec())
        });
    });
}

/// A menu button that queues `action` and closes the menu when clicked.
fn menu_action(
    ui: &mut egui::Ui,
    sink: &mut Sink<'_>,
    label: &str,
    action: impl FnOnce() -> CanvasAction,
) {
    if ui.button(label).clicked() {
        sink.out.actions.push(action());
        ui.close();
    }
}

/// Items for one area (used by the background menu and the label bar).
pub fn area_items(ui: &mut egui::Ui, sink: &mut Sink<'_>, id: &str, area: &Area) {
    ui.add_enabled_ui(!sink.read_only, |ui| {
        if ui.button("Rename…").clicked() {
            sink.effects.push(Effect::RenameArea(id.to_string()));
            ui.close();
        }
        ui.menu_button("Color", |ui| {
            if let Some(color) = color_items(ui) {
                sink.command(DocCommand::UpdateArea {
                    id: id.to_string(),
                    area: Area {
                        color,
                        ..area.clone()
                    },
                });
                ui.close();
            }
        });
    });
    if ui.button("Arrange area").clicked() {
        sink.out
            .actions
            .push(CanvasAction::ArrangeArea(id.to_string()));
        ui.close();
    }
    ui.add_enabled_ui(!sink.read_only, |ui| {
        if ui.button("Delete area").clicked() {
            sink.command(DocCommand::DeleteArea { id: id.to_string() });
            ui.close();
        }
    });
}

/// Right-click menu of a note.
pub fn note_menu(ui: &mut egui::Ui, sink: &mut Sink<'_>, id: &str, note: &Note) {
    ui.add_enabled_ui(!sink.read_only, |ui| {
        if ui.button("Edit").clicked() {
            sink.effects.push(Effect::EditNote(id.to_string()));
            ui.close();
        }
        ui.menu_button("Color", |ui| {
            if let Some(color) = color_items(ui) {
                sink.command(DocCommand::UpdateNote {
                    id: id.to_string(),
                    note: Note {
                        color,
                        ..note.clone()
                    },
                });
                ui.close();
            }
        });
        if ui.button("Delete note").clicked() {
            sink.command(DocCommand::DeleteNote { id: id.to_string() });
            ui.close();
        }
    });
}

/// Right-click menu of the empty canvas at diagram point `at`.
pub fn background_menu(
    ui: &mut egui::Ui,
    sink: &mut Sink<'_>,
    doc: &DiagramDoc,
    geom: &DiagramGeometry,
    selection: &BTreeSet<QualifiedName>,
    at: Pos2,
) {
    let annotations = match sink.mode {
        CanvasMode::Whole => None,
        CanvasMode::Session => Some(SESSION_REASON),
        CanvasMode::Viewpoint => Some(VIEWPOINT_ANNOTATION_REASON),
    };
    ui.add_enabled_ui(!sink.read_only && annotations.is_none(), |ui| {
        let wrap = selection.iter().any(|q| geom.table(q).is_some());
        let label = if wrap {
            "New area around selection"
        } else {
            "New area"
        };
        if ui.button(label).clicked() {
            let cmd = new_area_command(doc, geom, selection, at);
            if let DocCommand::CreateArea { id, .. } = &cmd {
                sink.effects.push(Effect::SelectArea(id.clone()));
            }
            sink.command(cmd);
            ui.close();
        }
        if ui.button("New note").clicked() {
            let cmd = new_note_command(doc, selection, at);
            if let DocCommand::CreateNote { id, .. } = &cmd {
                sink.effects.push(Effect::EditNote(id.clone()));
            }
            sink.command(cmd);
            ui.close();
        }
    });
    if let Some(why) = annotations {
        reason(ui, why);
    }
    if let Some((id, area)) = doc
        .areas
        .iter()
        .filter(|(_, a)| area_rect(a).contains(at))
        .min_by(|a, b| area_rect(a.1).area().total_cmp(&area_rect(b.1).area()))
    {
        ui.separator();
        let name = if area.label.is_empty() {
            id.as_str()
        } else {
            area.label.as_str()
        };
        ui.label(egui::RichText::new(name).color(ui.visuals().weak_text_color()));
        area_items(ui, sink, id, area);
    }
    ui.separator();
    if ui.button("Fit view").clicked() {
        sink.effects.push(Effect::Fit);
        ui.close();
    }
    let whole = sink.mode == CanvasMode::Whole;
    if ui
        .add_enabled(whole, egui::Button::new("AI arrange…"))
        .clicked()
    {
        sink.out.actions.push(CanvasAction::RequestAiArrange);
        ui.close();
    }
    if !whole {
        reason(ui, AI_ARRANGE_REASON);
    }
}
