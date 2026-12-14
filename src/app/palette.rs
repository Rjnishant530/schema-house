//! The Ctrl K command palette (R17, KTD4): a modal near the top of the
//! window with one search field and results grouped as Tables, Columns and
//! Actions. Actions come from the command registry with the same title,
//! shortcut, enabled state and disabled reason as the toolbar; Enter on a
//! disabled action does nothing. Enter on a table or column selects the
//! table and centres it. The palette only emits [`UiAction`]s.
//!
//! Keys: ArrowUp/ArrowDown/Enter are consumed by [`take_keys`] at the start
//! of the frame, before any widget runs, so the search field (and the
//! sidebar search behind the modal) never sees them. Esc or a click on the
//! backdrop closes the palette and focus returns to the widget that had it.

use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Id, Key, Layout, Margin, Modifiers,
    RichText, Sense, Stroke, Ui, UiBuilder, vec2,
};
use sh_model::QualifiedName;

use super::actions::UiAction;
use super::command_registry::{self, Entry};
use super::state::{AppState, plural};
use super::theme;

/// The footer hint.
pub const FOOTER: &str = "Up and down to move · Enter to open · Esc to close";
/// Rows shown per group of Tables and Columns.
pub const MAX_ROWS: usize = 8;
/// The search field's hint while picking a table to add to the canvas.
pub const PICK_HINT: &str = "Pick a table to add to the canvas";

/// A table-picking mode: only tables are listed, hidden ones included
/// (focus-views Assumptions), and Enter hands the table to the mode's
/// action instead of going to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// "Add table to canvas…" (focus-views U6, R9).
    AddToCanvas,
    /// "Focus on table…" (focus-views U7, R1).
    FocusOn,
    /// "Find path from here": the target of a path from this table
    /// (focus-views U8, R5).
    PathTarget(QualifiedName),
}

impl Pick {
    /// The search field's hint.
    fn hint(&self) -> &'static str {
        match self {
            Pick::AddToCanvas => PICK_HINT,
            Pick::FocusOn => super::focus::PICK_HINT,
            Pick::PathTarget(_) => super::path_panel::PICK_HINT,
        }
    }

    /// The hint on the right of a table row.
    fn row_hint(&self) -> &'static str {
        match self {
            Pick::AddToCanvas => super::canvas_surface::ADD_TO_CANVAS,
            Pick::FocusOn => crate::canvas::FOCUS_ON,
            Pick::PathTarget(_) => super::path_panel::PICK_ROW,
        }
    }

    /// What Enter on `table` does.
    fn action(self, table: QualifiedName) -> UiAction {
        match self {
            Pick::AddToCanvas => UiAction::AddToCanvas(vec![table]),
            Pick::FocusOn => UiAction::FocusOn(table),
            Pick::PathTarget(from) => UiAction::FindPath { from, to: table },
        }
    }
}

/// Palette state (in [`AppState::palette`]).
#[derive(Debug, Default)]
pub struct PaletteState {
    pub open: bool,
    pub query: String,
    /// Picking a table instead of searching everything.
    pub pick: Option<Pick>,
    /// Index into the flat result list (Tables, then Columns, then Actions).
    pub cursor: usize,
    /// The palette opened this frame: remember the focus and focus the field.
    just_opened: bool,
    prev_focus: Option<Id>,
    /// Focus to give back on the next frame after closing.
    restore_focus: Option<Id>,
    /// ArrowDown minus ArrowUp presses taken this frame.
    pending_move: i64,
    pending_enter: bool,
    /// Table and column hits per (workspace, generation, query).
    cache: Mutex<Option<HitCache>>,
}

#[derive(Debug)]
struct HitCache {
    workspace: u64,
    generation: u64,
    query: String,
    /// Hidden tables were included (a pick mode).
    hidden: bool,
    tables: Arc<Vec<Hit>>,
    columns: Arc<Vec<Hit>>,
}

impl PaletteState {
    /// Opens with an empty query.
    pub fn open(&mut self) {
        self.open = true;
        self.pick = None;
        self.query.clear();
        self.cursor = 0;
        self.just_opened = true;
        self.prev_focus = None;
        self.pending_move = 0;
        self.pending_enter = false;
    }

    /// Opens in a table-picking mode.
    pub fn open_pick(&mut self, pick: Pick) {
        self.open();
        self.pick = Some(pick);
    }

    /// Closes; focus goes back to where it was on the next frame.
    pub fn close(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        self.just_opened = false;
        self.restore_focus = self.prev_focus.take();
        self.pending_move = 0;
        self.pending_enter = false;
    }
}

/// One result row.
#[derive(Debug, Clone, PartialEq)]
pub enum Hit {
    Table {
        name: QualifiedName,
        columns: usize,
        color: Option<String>,
    },
    Column {
        table: QualifiedName,
        column: String,
        data_type: String,
    },
    Action(Entry),
}

/// The palette's results for the current query.
#[derive(Debug, Clone, Default)]
pub struct Results {
    pub tables: Arc<Vec<Hit>>,
    pub columns: Arc<Vec<Hit>>,
    pub actions: Vec<Hit>,
}

impl Results {
    pub fn len(&self) -> usize {
        self.tables.len() + self.columns.len() + self.actions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The row at a flat index (Tables, then Columns, then Actions).
    pub fn get(&self, i: usize) -> Option<&Hit> {
        self.tables
            .iter()
            .chain(self.columns.iter())
            .chain(self.actions.iter())
            .nth(i)
    }
}

/// 0 = prefix match, 1 = substring match.
fn rank(text: &str, query: &str) -> Option<u8> {
    if text.starts_with(query) {
        Some(0)
    } else if text.contains(query) {
        Some(1)
    } else {
        None
    }
}

/// Searches tables, columns and actions. Ordering is stable: prefix
/// matches before substring matches, then shorter names (the closer
/// match), then alphabetical. Tables hidden on the canvas (their own flag
/// or their schema's) are skipped, since they can't be centred. With an
/// empty query only actions are listed.
pub fn results(state: &AppState) -> Results {
    let query = state.palette.query.trim().to_lowercase();
    if state.palette.pick.is_some() {
        return Results {
            tables: table_hits(state, &query, true).0,
            ..Results::default()
        };
    }
    let (tables, columns) = table_hits(state, &query, false);
    let mut actions: Vec<(u8, String, Entry)> = command_registry::entries(state)
        .into_iter()
        .filter_map(|e| {
            let title = e.title.to_lowercase();
            let r = if query.is_empty() {
                Some(0)
            } else {
                [rank(&title, &query), rank(&e.label.to_lowercase(), &query)]
                    .into_iter()
                    .flatten()
                    .min()
            }?;
            Some((r, title, e))
        })
        .collect();
    actions.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    Results {
        tables,
        columns,
        actions: actions
            .into_iter()
            .map(|(_, _, e)| Hit::Action(e))
            .collect(),
    }
}

/// `hidden`: include tables hidden on the whole diagram (pick modes).
fn table_hits(state: &AppState, query: &str, hidden: bool) -> (Arc<Vec<Hit>>, Arc<Vec<Hit>>) {
    let Some(ws) = state.workspace.as_ref() else {
        return Default::default();
    };
    let Some((schema, doc)) = ws.shown() else {
        return Default::default();
    };
    if query.is_empty() {
        return Default::default();
    }
    let mut cache = state
        .palette
        .cache
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(c) = cache.as_ref()
        && c.workspace == ws.id
        && c.generation == ws.shown_generation()
        && c.query == query
        && c.hidden == hidden
    {
        return (c.tables.clone(), c.columns.clone());
    }
    let mut tables: Vec<(u8, usize, String, Hit)> = Vec::new();
    let mut columns: Vec<(u8, usize, String, String, Hit)> = Vec::new();
    for t in schema
        .tables
        .values()
        .filter(|t| hidden || !doc.is_hidden(&t.name))
    {
        let full = t.name.to_string();
        let r = [
            rank(&t.name.name.to_lowercase(), query),
            rank(&full.to_lowercase(), query),
        ]
        .into_iter()
        .flatten()
        .min();
        if let Some(r) = r {
            tables.push((
                r,
                t.name.name.len(),
                full.clone(),
                Hit::Table {
                    name: t.name.clone(),
                    columns: t.columns.len(),
                    color: doc.tables.get(&t.name).and_then(|l| l.color.clone()),
                },
            ));
        }
        for c in &t.columns {
            if let Some(r) = rank(&c.name.to_lowercase(), query) {
                columns.push((
                    r,
                    c.name.len(),
                    c.name.clone(),
                    full.clone(),
                    Hit::Column {
                        table: t.name.clone(),
                        column: c.name.clone(),
                        data_type: c.data_type.clone(),
                    },
                ));
            }
        }
    }
    tables.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    columns.sort_by(|a, b| (a.0, a.1, &a.2, &a.3).cmp(&(b.0, b.1, &b.2, &b.3)));
    let tables: Arc<Vec<Hit>> =
        Arc::new(tables.into_iter().take(MAX_ROWS).map(|(.., h)| h).collect());
    let columns: Arc<Vec<Hit>> = Arc::new(
        columns
            .into_iter()
            .take(MAX_ROWS)
            .map(|(.., h)| h)
            .collect(),
    );
    *cache = Some(HitCache {
        workspace: ws.id,
        generation: ws.shown_generation(),
        query: query.to_string(),
        hidden,
        tables: tables.clone(),
        columns: columns.clone(),
    });
    (tables, columns)
}

/// Takes the palette's keys before any widget runs (call right after the
/// shortcuts each frame). Closes the palette when another modal appeared.
pub fn take_keys(ctx: &egui::Context, state: &mut AppState) {
    if !state.palette.open {
        return;
    }
    if state.modal_open() {
        state.palette.close();
        return;
    }
    let p = &mut state.palette;
    if p.just_opened {
        p.prev_focus = ctx.memory(|m| m.focused());
    }
    ctx.input_mut(|i| {
        let down = i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown);
        let up = i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp);
        p.pending_move += down as i64 - up as i64;
        if i.consume_key(Modifiers::NONE, Key::Enter) {
            p.pending_enter = true;
        }
    });
}

/// Draws the palette (call once per frame, after the other dialogs).
pub fn show(ctx: &egui::Context, state: &mut AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    if !state.palette.open {
        if let Some(id) = state.palette.restore_focus.take() {
            ctx.memory_mut(|m| m.request_focus(id));
        }
        return out;
    }
    let dark = ctx.global_style().visuals.dark_mode;
    let t = theme::tokens(state.prefs.color_theme, dark);
    let id = Id::unique("sh-palette");
    let width = 640f32.min(ctx.content_rect().width() - 32.0).max(200.0);
    let modal = egui::Modal::new(id)
        .area(egui::Modal::default_area(id).anchor(Align2::CENTER_TOP, vec2(0.0, 96.0)))
        .backdrop_color(Color32::from_rgba_unmultiplied(16, 19, 26, 82))
        .frame(
            Frame::new()
                .fill(t.cards)
                .stroke(Stroke::new(1.0, t.lines))
                .corner_radius(CornerRadius::same(12))
                .shadow(t.float_shadow),
        );
    let resp = modal.show(ctx, |ui| body(ui, state, t, width));
    let close = resp.should_close();
    let activated = resp.inner;
    let pick = state.palette.pick.clone();
    if let Some(hit) = activated {
        match (hit, pick) {
            (Hit::Table { name, .. }, Some(pick)) => {
                out.push(UiAction::ClosePalette);
                out.push(pick.action(name));
            }
            (Hit::Table { name, .. } | Hit::Column { table: name, .. }, _) => {
                out.push(UiAction::ClosePalette);
                out.push(UiAction::SelectTable(name));
            }
            (Hit::Action(e), _) if e.disabled.is_none() => {
                out.push(UiAction::ClosePalette);
                out.push(e.action);
            }
            // Enter on a disabled action does nothing.
            (Hit::Action(_), _) => {}
        }
    } else if close {
        out.push(UiAction::ClosePalette);
    }
    out
}

/// The palette's content. Returns the row chosen with Enter or a click.
fn body(ui: &mut Ui, state: &mut AppState, t: &theme::Tokens, width: f32) -> Option<Hit> {
    ui.set_width(width);
    ui.style_mut().interaction.selectable_labels = false;
    ui.spacing_mut().item_spacing.y = 0.0;

    // Search field.
    let field_id = Id::unique("sh-palette-query");
    let edit = Frame::new()
        .inner_margin(Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                Frame::new()
                    .stroke(Stroke::new(1.0, t.lines))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::symmetric(6, 1))
                    .show(ui, |ui| {
                        ui.label(RichText::new("Esc").size(11.0).color(t.muted));
                    });
                ui.add_space(10.0);
                ui.add(
                    egui::TextEdit::singleline(&mut state.palette.query)
                        .id(field_id)
                        .frame(egui::Frame::NONE)
                        .font(egui::FontId::proportional(16.0))
                        .text_color(t.text)
                        .hint_text(
                            state
                                .palette
                                .pick
                                .as_ref()
                                .map_or("Search tables, columns or actions", Pick::hint),
                        )
                        .desired_width(f32::INFINITY),
                )
            })
            .inner
        })
        .inner;
    let p = &mut state.palette;
    if std::mem::take(&mut p.just_opened) || ui.memory(|m| m.focused().is_none()) {
        edit.request_focus();
    }
    if edit.changed() {
        p.cursor = 0;
    }
    super::toolbar::hairline(ui, t);

    // Results.
    let results = results(state);
    let n = results.len();
    let p = &mut state.palette;
    let moved = p.pending_move != 0;
    p.cursor = if n == 0 {
        0
    } else {
        (p.cursor as i64 + p.pending_move).clamp(0, n as i64 - 1) as usize
    };
    p.pending_move = 0;
    let cursor = p.cursor;
    let mut chosen = std::mem::take(&mut p.pending_enter)
        .then_some(cursor)
        .filter(|_| n > 0);

    Frame::new().inner_margin(Margin::same(6)).show(ui, |ui| {
        egui::ScrollArea::vertical()
            .max_height(420.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                if n == 0 {
                    ui.add_space(8.0);
                    ui.label(RichText::new("No matches").color(t.muted));
                    ui.add_space(8.0);
                    return;
                }
                let mut i = 0;
                let groups: [(&str, &[Hit]); 3] = [
                    ("Tables", &results.tables),
                    ("Columns", &results.columns),
                    ("Actions", &results.actions),
                ];
                for (title, hits) in groups {
                    if hits.is_empty() {
                        continue;
                    }
                    Frame::new()
                        .inner_margin(Margin {
                            left: 10,
                            right: 10,
                            top: 10,
                            bottom: 4,
                        })
                        .show(ui, |ui| {
                            ui.label(RichText::new(title).size(12.0).strong().color(t.muted));
                        });
                    for hit in hits {
                        let selected = i == cursor;
                        let resp = row(ui, t, hit, selected, state.palette.pick.as_ref());
                        if selected && moved {
                            resp.scroll_to_me(None);
                        }
                        if resp.clicked() {
                            chosen = Some(i);
                        }
                        i += 1;
                    }
                }
            });
    });

    super::toolbar::hairline(ui, t);
    Frame::new()
        .fill(t.panels)
        .inner_margin(Margin::symmetric(16, 10))
        .corner_radius(CornerRadius {
            nw: 0,
            ne: 0,
            sw: 12,
            se: 12,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(FOOTER).size(12.0).color(t.muted));
        });

    chosen.and_then(|i| results.get(i).cloned())
}

/// One result row: swatch, label, detail, and a hint on the right
/// (shortcut, column type or "Go to table"). A disabled action shows its
/// reason on a second line.
fn row(
    ui: &mut Ui,
    t: &theme::Tokens,
    hit: &Hit,
    selected: bool,
    pick: Option<&Pick>,
) -> egui::Response {
    let (label, detail, hint, swatch, mono_hint, reason) = match hit {
        Hit::Table {
            name,
            columns,
            color,
        } => (
            name.to_string(),
            plural(*columns, "column", "columns"),
            pick.map_or("Go to table", Pick::row_hint).to_string(),
            color
                .as_deref()
                .and_then(crate::canvas::render::parse_color)
                .unwrap_or(t.accent),
            false,
            None,
        ),
        Hit::Column {
            table,
            column,
            data_type,
        } => (
            column.clone(),
            format!("in {table}"),
            data_type.clone(),
            t.lines,
            true,
            None,
        ),
        Hit::Action(e) => (
            e.title.clone(),
            if e.disabled.is_some() {
                String::new()
            } else {
                e.detail.clone()
            },
            e.shortcut
                .map(|s| ui.ctx().format_shortcut(&s))
                .unwrap_or_default(),
            t.accent,
            false,
            e.disabled.clone(),
        ),
    };
    let disabled = reason.is_some();
    let fg = if disabled {
        t.muted
    } else if selected {
        t.accent
    } else {
        t.text
    };
    let bg = if selected {
        t.soft
    } else {
        Color32::TRANSPARENT
    };
    let resp = ui
        .scope_builder(UiBuilder::new().sense(Sense::click()), |ui| {
            Frame::new()
                .fill(bg)
                .corner_radius(CornerRadius::same(7))
                .inner_margin(Margin::symmetric(10, 9))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                        let swatch = if disabled {
                            swatch.gamma_multiply(0.4)
                        } else {
                            swatch
                        };
                        ui.painter().rect_filled(r, 3.0, swatch);
                        let mut text = RichText::new(label).color(fg);
                        if selected {
                            text = text.strong();
                        }
                        ui.label(text);
                        if !detail.is_empty() {
                            ui.label(RichText::new(detail).color(t.muted));
                        }
                        if !hint.is_empty() {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mut h = RichText::new(hint).size(12.0).color(t.muted);
                                if mono_hint {
                                    h = h.monospace();
                                }
                                ui.label(h);
                            });
                        }
                    });
                    if let Some(reason) = reason {
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.add_space(20.0);
                            ui.add(
                                egui::Label::new(RichText::new(reason).size(12.0).color(t.muted))
                                    .wrap(),
                            );
                        });
                    }
                });
        })
        .response;
    if disabled {
        resp
    } else {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    }
}
