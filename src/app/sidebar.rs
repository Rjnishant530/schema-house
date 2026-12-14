//! The left side of the window (U7, R12, R14): the icon rail and the
//! sidebar with its Tables, Relationships, Migrations, Viewpoints and
//! Checks tabs. The
//! table details live in the inspector on the right ([`super::inspector`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, FontId, Rect, Response, Sense, Stroke, StrokeKind, Ui, WidgetInfo,
    accesskit::Role, pos2, text::LayoutJob, vec2,
};
use sh_lint::{FixHint, Partition, Rule, Severity};
use sh_model::{
    DiagramDoc, Dialect, FkAction, QualifiedName, SchemaModel, Suppression, SuppressionKey, Table,
    TableKind,
};

use super::actions::UiAction;
use super::command_registry::CommandId;
use super::fonts;
use super::services::REGISTRY;
use super::state::{
    AppState, MigrationFile, ProvenanceStatus, SidebarTab, Source, SuppressDraft, Workspace,
    plural, short_name,
};
use super::theme::{self, Tokens};
use super::toolbar::{self, FrameButton, Icon};
use crate::canvas::DocCommand;
use crate::canvas::render::{marker_text, table_color};

/// Width of the icon rail.
pub const RAIL_WIDTH: f32 = 48.0;
/// Hint (and accessible label) of the Tables search field.
pub const SEARCH_HINT: &str = "Search tables and columns";
/// The Migrations tab while the provenance job runs.
pub const MIGRATIONS_LOADING: &str = "Reading the migration files…";
/// The Migrations tab of pasted SQL.
pub const NO_MIGRATIONS_PASTED: &str = "Pasted SQL has no migration files.";
/// The Migrations tab of a project without migration files.
pub const NO_MIGRATIONS: &str = "This project has no migration files yet.";
/// The Migrations tab before the first build.
pub const MIGRATIONS_NOT_READ: &str = "The migrations are listed after the first build.";
/// The Migrations tab when the files could not be read.
pub const MIGRATIONS_FAILED: &str = "The migration files could not be read.";
/// Marks a migration with a statement the replay could not parse.
pub const PARSE_FAILED: &str = "Some statements could not be parsed";
/// The hover text of the "May be incomplete" prefix of a row after a
/// partly unparsed migration (history R18).
const INCOMPLETE_HOVER: &str = "An earlier migration has statements that could not be parsed, \
     so the state after this one may be incomplete.";
/// Hover text of a migration file the shown diagram was not built from.
pub const NOT_RUN_YET_HOVER: &str = "Not run yet: the diagram does not include this file";
/// The schema group of schemaless dialects (SQLite, MySQL).
const ALL_TABLES: &str = "All tables";

/// One-line rows (Tables tab).
const ROW_HEIGHT: f32 = 30.0;
/// Two-line rows (Relationships tab).
const RELATIONSHIP_ROW_HEIGHT: f32 = 48.0;
/// Three-line rows (Migrations tab).
const MIGRATION_ROW_HEIGHT: f32 = 62.0;
/// Extra height of a migration row with a commit line (history U8).
const COMMIT_LINE_HEIGHT: f32 = 16.0;
/// Two-line rows (Checks tab): group headings and findings alike, so the
/// list can use `show_rows`.
const CHECK_ROW_HEIGHT: f32 = 52.0;

// ------------------------------------------------------------------ rail

fn rail_icon(tab: SidebarTab) -> Icon {
    match tab {
        SidebarTab::Tables => Icon::Table,
        SidebarTab::Relationships => Icon::Relationship,
        SidebarTab::Migrations => Icon::File,
        SidebarTab::Viewpoints => Icon::Viewpoints,
        SidebarTab::Checks => Icon::Checks,
    }
}

/// The open findings: their count and highest severity, `None` while the
/// schema is being checked or there is no diagram.
fn open_summary(state: &AppState) -> Option<(usize, Option<Severity>)> {
    state.workspace.as_ref()?.open_summary()
}

/// The Checks rail button's accessible label: "Checks (3 open)", or
/// "Checks" while the schema is being checked (R8).
pub fn checks_rail_label(open: Option<usize>) -> String {
    match open {
        Some(n) => format!("Checks ({n} open)"),
        None => SidebarTab::Checks.label().to_string(),
    }
}

/// The open count over the Checks rail button, in the colour of the
/// highest severity (like the git chip's dot).
fn paint_count(ui: &Ui, t: &Tokens, button: Rect, n: usize, severity: Option<Severity>) {
    let fill = severity_color(t, severity.unwrap_or(Severity::Info));
    let p = ui.painter();
    let g = p.layout_no_wrap(marker_text(n), fonts::semibold(10.0), t.accent_ink);
    let size = vec2((g.size().x + 8.0).max(16.0), 16.0);
    let pill = Rect::from_center_size(button.right_top() + vec2(-6.0, 6.0), size);
    p.rect_filled(pill, 8.0, fill);
    p.galley(pill.center() - g.size() / 2.0, g, t.accent_ink);
}

/// The icon rail left of the sidebar: one button per tab (pressed while
/// its tab is shown) and Settings at the bottom. Clicking the shown tab
/// hides the sidebar; clicking another tab shows it.
pub fn rail(ui: &mut Ui, state: &AppState) -> Vec<UiAction> {
    let t = toolbar::tokens(ui, state);
    let mut out = Vec::new();
    let open = state.prefs.sidebar_open;
    ui.add_space(10.0);
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        let summary = open_summary(state);
        for tab in SidebarTab::ALL {
            let pressed = open && state.sidebar.tab == tab;
            let label = match tab {
                SidebarTab::Checks => checks_rail_label(summary.map(|(n, _)| n)),
                _ => tab.label().to_string(),
            };
            let resp = FrameButton::icon(&label, rail_icon(tab), 36.0)
                .pressed(pressed)
                .show(ui, t)
                .on_hover_text(&label);
            if tab == SidebarTab::Checks
                && let Some((n, severity)) = summary
                && n > 0
            {
                paint_count(ui, t, resp.rect, n, severity);
            }
            if resp.clicked() {
                out.push(if pressed {
                    UiAction::ToggleSidebar
                } else {
                    UiAction::SetSidebarTab(tab)
                });
            }
        }
    });
    ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
        ui.add_space(10.0);
        out.extend(toolbar::registry_button(
            ui,
            state,
            t,
            CommandId::Settings,
            |l| FrameButton::icon(l, Icon::Gear, 36.0),
        ));
    });
    out
}

// ------------------------------------------------------------------ sidebar

/// The sidebar: the tab picked on the rail. `matches` is the search result
/// (`None` = no search); `selection` the canvas selection (highlighted
/// rows).
pub fn show(
    ui: &mut Ui,
    state: &mut AppState,
    matches: Option<&Arc<BTreeSet<QualifiedName>>>,
    selection: &BTreeSet<QualifiedName>,
) -> Vec<UiAction> {
    match state.sidebar.tab {
        SidebarTab::Tables => tables_tab(ui, state, matches, selection),
        SidebarTab::Relationships => relationships_tab(ui, state, selection),
        SidebarTab::Migrations => migrations_tab(ui, state),
        SidebarTab::Viewpoints => viewpoints_tab(ui, state, selection),
        SidebarTab::Checks => checks_tab(ui, state),
    }
}

/// The tab title with a muted detail on the right. Painted: the pressed
/// rail button already names the tab for screen readers.
fn header(ui: &mut Ui, t: &Tokens, title: &str, detail: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    let p = ui.painter();
    p.text(
        pos2(rect.left() + 4.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        fonts::semibold(14.0),
        t.text,
    );
    p.text(
        pos2(rect.right() - 4.0, rect.center().y),
        Align2::RIGHT_CENTER,
        detail,
        fonts::regular(12.0),
        t.muted,
    );
}

/// A one-line galley no wider than `width` ("…" when cut).
pub(super) fn elided(
    ui: &Ui,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap.max_width = width.max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    ui.painter().layout_job(job)
}

/// A clickable full-width row: background when selected or hovered, an
/// accessible button named `label` with its selected state.
pub(super) fn row_frame(
    ui: &mut Ui,
    t: &Tokens,
    height: f32,
    label: &str,
    selected: bool,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, label));
    if ui.is_rect_visible(rect) {
        let fill = if selected {
            theme::over(t.panels, t.soft)
        } else if resp.hovered() || resp.has_focus() {
            t.text.gamma_multiply(0.06)
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, 6.0, fill);
        if resp.has_focus() {
            ui.painter().rect_stroke(
                rect.shrink(1.0),
                6.0,
                Stroke::new(1.5, t.accent),
                StrokeKind::Inside,
            );
        }
    }
    resp
}

fn muted_note(ui: &mut Ui, t: &Tokens, text: &str) {
    ui.add_space(4.0);
    ui.label(super::theme::muted(text, t));
}

// ------------------------------------------------------------------ Tables tab

/// One line of the table list.
pub(crate) enum SidebarRow {
    /// A schema header with its visibility checkbox.
    Schema {
        schema: String,
        /// The schema name ("All tables" for schemaless dialects).
        label: String,
        /// Tables and views in the schema.
        count: usize,
        hidden: bool,
    },
    /// The heading of the views group.
    Views { count: usize },
    Table {
        name: QualifiedName,
        /// The accessible label: the table name; views add their schema.
        text: String,
        /// Right-aligned: the column count, or "materialized".
        detail: String,
        color: Color32,
        view: bool,
        hidden: bool,
    },
}

/// The flat table list, rebuilt only when the document (generation) or the
/// search result changes. It is drawn with `ScrollArea::show_rows`, so a
/// frame lays out only the rows on screen (R14).
pub(crate) struct SidebarRows {
    generation: u64,
    matches: Option<Arc<BTreeSet<QualifiedName>>>,
    tables: usize,
    views: usize,
    rows: Vec<SidebarRow>,
}

impl SidebarRows {
    fn is_current(&self, generation: u64, matches: Option<&Arc<BTreeSet<QualifiedName>>>) -> bool {
        self.generation == generation
            && match (&self.matches, matches) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    fn build(
        schema: &SchemaModel,
        doc: &DiagramDoc,
        dialect: Option<Dialect>,
        generation: u64,
        matches: Option<&Arc<BTreeSet<QualifiedName>>>,
    ) -> Self {
        let keep = |q: &QualifiedName| matches.is_none_or(|m| m.contains(q));
        // Per schema: (tables and views in it, matching tables).
        let mut groups: BTreeMap<&str, (usize, Vec<&Table>)> = BTreeMap::new();
        let mut views: Vec<&Table> = Vec::new();
        let (mut n_tables, mut n_views) = (0, 0);
        for t in schema.tables.values() {
            let g = groups.entry(t.name.schema.as_str()).or_default();
            g.0 += 1;
            if t.kind == TableKind::Table {
                n_tables += 1;
            } else {
                n_views += 1;
            }
            if !keep(&t.name) {
                continue;
            }
            if t.kind == TableKind::Table {
                g.1.push(t);
            } else {
                views.push(t);
            }
        }
        let row = |t: &Table, text: String, detail: String| SidebarRow::Table {
            name: t.name.clone(),
            text,
            detail,
            color: table_color(
                doc.tables.get(&t.name).and_then(|l| l.color.as_deref()),
                &t.name.schema,
            ),
            view: t.is_view(),
            hidden: doc.is_hidden(&t.name),
        };
        let mut rows = Vec::new();
        for (schema_name, (count, tables)) in &groups {
            if tables.is_empty() && matches.is_some() {
                continue;
            }
            rows.push(SidebarRow::Schema {
                schema: (*schema_name).to_string(),
                label: if schema_name.is_empty() {
                    ALL_TABLES.to_string()
                } else {
                    (*schema_name).to_string()
                },
                count: *count,
                hidden: doc.schemas.get(*schema_name).is_some_and(|s| s.hidden),
            });
            for t in tables {
                rows.push(row(t, t.name.name.clone(), t.columns.len().to_string()));
            }
        }
        if !views.is_empty() {
            rows.push(SidebarRow::Views { count: views.len() });
            for v in views {
                let detail = if v.kind == TableKind::MaterializedView {
                    "materialized"
                } else {
                    ""
                };
                rows.push(row(v, short_name(&v.name, dialect), detail.to_string()));
            }
        }
        SidebarRows {
            generation,
            matches: matches.cloned(),
            tables: n_tables,
            views: n_views,
            rows,
        }
    }
}

/// "5 tables, 2 views".
fn count_text(tables: usize, views: usize) -> String {
    let mut s = plural(tables, "table", "tables");
    if views > 0 {
        s.push_str(", ");
        s.push_str(&plural(views, "view", "views"));
    }
    s
}

/// The Tables tab: search, schema groups with visibility checkboxes, the
/// tables with their colour and column count, then the views.
fn tables_tab(
    ui: &mut Ui,
    state: &mut AppState,
    matches: Option<&Arc<BTreeSet<QualifiedName>>>,
    selection: &BTreeSet<QualifiedName>,
) -> Vec<UiAction> {
    let mut out = Vec::new();
    let t = toolbar::tokens(ui, state);
    // On a subset canvas each row says whether its table is on the canvas
    // or offers to add it (focus-views R9); hiding is off in a session.
    let members = state.canvas_member_set();
    let can_add = !state.surface_read_only();
    let hide_reason = state.committed_edit_reason();
    // Matches a review's "changed only" hides (KTD17).
    let filtered = matches.map_or(0, |m| {
        state
            .workspace
            .as_ref()
            .and_then(Workspace::shown_review)
            .map_or(0, |r| m.iter().filter(|q| r.hidden_by_filter(q)).count())
    });
    let Some(ws) = state.workspace.as_mut() else {
        return out;
    };
    let dialect = ws.dialect();
    // The history step while history is open (KTD5).
    let (shown, generation, derived) = ws.shown_with_derived();
    let Some((schema, doc)) = shown else {
        header(ui, t, "Tables", "");
        muted_note(ui, t, "No diagram yet.");
        return out;
    };
    if !derived
        .sidebar_rows
        .as_ref()
        .is_some_and(|r| r.is_current(generation, matches))
    {
        derived.sidebar_rows = Some(SidebarRows::build(
            schema, doc, dialect, generation, matches,
        ));
    }
    let Some(cached) = derived.sidebar_rows.as_ref() else {
        return out;
    };
    header(ui, t, "Tables", &count_text(cached.tables, cached.views));

    let search = ui.add(
        egui::TextEdit::singleline(&mut state.sidebar.search)
            .hint_text(SEARCH_HINT)
            .desired_width(f32::INFINITY),
    );
    if std::mem::take(&mut state.sidebar.focus_search) {
        search.request_focus();
    }
    if search.changed() {
        state.sidebar.match_cursor = 0;
    }
    let enter = search.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if let Some(m) = matches {
        if m.is_empty() {
            ui.label("No tables match");
        } else {
            let shown = m.len() - filtered;
            ui.label(egui::RichText::new(format!("{shown} matching")).color(t.muted));
            if filtered > 0 {
                ui.label(
                    egui::RichText::new(super::review::panel::hidden_matches_text(filtered))
                        .color(t.muted),
                );
            }
            if enter && shown > 0 {
                // Enter pans to the next match the filter does not hide.
                let i = state.sidebar.match_cursor % shown;
                let mut visible = m.iter().filter(|q| filtered == 0 || !doc.is_hidden(q));
                if let Some(q) = visible.nth(i) {
                    out.push(UiAction::SelectTable(q.clone()));
                }
                state.sidebar.match_cursor = i + 1;
                search.request_focus();
            }
        }
    }
    ui.add_space(4.0);

    let rows = &cached.rows[..];
    let selected = state.sidebar.selected.as_ref();
    let unrepresented_h = if schema.unrepresented.is_empty() {
        0.0
    } else {
        40.0
    };
    egui::ScrollArea::vertical()
        .id_salt("sh-table-list")
        .auto_shrink([false, false])
        .max_height((ui.available_height() - unrepresented_h).max(120.0))
        .show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for row in &rows[range] {
                match row {
                    SidebarRow::Schema {
                        schema,
                        label,
                        count,
                        hidden,
                    } => {
                        // The count sits at the row's right edge; the
                        // checkbox gets the rest, its name cut ("…") before
                        // it reaches the count.
                        let count = ui.painter().layout_no_wrap(
                            count.to_string(),
                            fonts::regular(12.0),
                            t.muted,
                        );
                        let count_size = count.size();
                        let row = Rect::from_min_size(
                            ui.cursor().min,
                            vec2(ui.available_width(), ROW_HEIGHT),
                        );
                        ui.painter().galley(
                            pos2(
                                row.right() - 8.0 - count_size.x,
                                row.center().y - count_size.y / 2.0,
                            ),
                            count,
                            t.muted,
                        );
                        let r = ui.allocate_ui_with_layout(
                            vec2((row.width() - count_size.x - 16.0).max(0.0), ROW_HEIGHT),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.set_min_height(ROW_HEIGHT);
                                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                                let mut shown = !hidden;
                                let text = egui::RichText::new(label)
                                    .font(fonts::semibold(12.0))
                                    .color(t.muted);
                                let resp = ui
                                    .add_enabled(
                                        hide_reason.is_none(),
                                        egui::Checkbox::new(&mut shown, text),
                                    )
                                    .on_hover_text("Show or hide this schema on the canvas");
                                toolbar::with_disabled_reason(resp, hide_reason)
                                    .changed()
                                    .then_some(!shown)
                            },
                        );
                        if let Some(hidden) = r.inner {
                            out.push(UiAction::Doc(DocCommand::SetSchemaHidden {
                                schema: schema.clone(),
                                hidden,
                            }));
                        }
                    }
                    SidebarRow::Views { count } => {
                        let (rect, _) = ui.allocate_exact_size(
                            vec2(ui.available_width(), ROW_HEIGHT),
                            Sense::hover(),
                        );
                        let p = ui.painter();
                        p.text(
                            pos2(rect.left() + 6.0, rect.bottom() - 9.0),
                            Align2::LEFT_CENTER,
                            "Views",
                            fonts::semibold(12.0),
                            t.muted,
                        );
                        p.text(
                            pos2(rect.right() - 8.0, rect.bottom() - 9.0),
                            Align2::RIGHT_CENTER,
                            count.to_string(),
                            fonts::regular(12.0),
                            t.muted,
                        );
                    }
                    SidebarRow::Table {
                        name,
                        text,
                        detail,
                        color,
                        view,
                        hidden,
                    } => {
                        let on = selected == Some(name) || selection.contains(name);
                        let resp = row_frame(ui, t, ROW_HEIGHT, text, on);
                        let mut rect = resp.rect;
                        if let Some(members) = &members {
                            let slot = Rect::from_min_size(
                                pos2(rect.right() - CANVAS_SLOT, rect.top()),
                                vec2(CANVAS_SLOT, ROW_HEIGHT),
                            );
                            rect.max.x -= CANVAS_SLOT;
                            if members.contains(name) {
                                on_canvas_mark(ui, t, slot, name);
                            } else if add_button(ui, t, slot, name, can_add) {
                                out.push(UiAction::AddToCanvas(vec![name.clone()]));
                            }
                        }
                        paint_table_row(ui, t, rect, text, detail, *color, *view, *hidden, on);
                        if resp.clicked() {
                            out.push(UiAction::SelectTable(name.clone()));
                        }
                    }
                }
            }
        });

    unrepresented(ui, schema);
    out
}

/// Width of a Tables row's on-canvas slot on subset canvases.
const CANVAS_SLOT: f32 = 24.0;

/// The on-canvas marker of a Tables row: an accent dot with an accessible
/// label.
fn on_canvas_mark(ui: &mut Ui, t: &Tokens, slot: Rect, name: &QualifiedName) {
    let resp = ui.interact(
        slot,
        ui.scope_id().with(("on-canvas", name)),
        Sense::hover(),
    );
    let label = super::canvas_surface::on_canvas_label(name);
    resp.widget_info(|| WidgetInfo::labeled(Role::Image, true, &label));
    if ui.is_rect_visible(slot) {
        toolbar::paint_dot(ui.painter(), slot.center(), t.accent);
    }
    resp.on_hover_text("On this canvas");
}

/// A Tables row's "Add to canvas" button; true when clicked.
fn add_button(ui: &mut Ui, t: &Tokens, slot: Rect, name: &QualifiedName, enabled: bool) -> bool {
    let label = super::canvas_surface::add_label(name);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(slot.shrink2(vec2(2.0, 3.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child
        .add_enabled_ui(enabled, |ui| {
            FrameButton::icon(&label, Icon::Plus, 18.0).show(ui, t)
        })
        .inner
        .on_hover_text(super::canvas_surface::ADD_TO_CANVAS)
        .clicked()
}

#[allow(clippy::too_many_arguments)]
fn paint_table_row(
    ui: &Ui,
    t: &Tokens,
    rect: Rect,
    text: &str,
    detail: &str,
    color: Color32,
    view: bool,
    hidden: bool,
    on: bool,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    let swatch = Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(9.0, 9.0));
    if view {
        p.rect_stroke(swatch, 2.0, Stroke::new(1.5, t.edge), StrokeKind::Inside);
    } else {
        p.rect_filled(swatch, 2.0, color);
    }
    let detail_w = if detail.is_empty() {
        0.0
    } else {
        let g = p.layout_no_wrap(detail.to_string(), fonts::regular(12.0), t.muted);
        let w = g.size().x;
        p.galley(
            pos2(rect.right() - 8.0 - w, rect.center().y - g.size().y / 2.0),
            g,
            t.muted,
        );
        w + 8.0
    };
    let ink = if on {
        t.accent
    } else if hidden || view {
        t.muted
    } else {
        t.text
    };
    let font = if on {
        fonts::semibold(fonts::BODY_SIZE)
    } else {
        fonts::regular(fonts::BODY_SIZE)
    };
    let left = rect.left() + 27.0;
    let g = elided(ui, text, font, ink, rect.right() - 8.0 - detail_w - left);
    p.galley(pos2(left, rect.center().y - g.size().y / 2.0), g, ink);
}

fn unrepresented(ui: &mut Ui, schema: &SchemaModel) {
    let n = schema.unrepresented.len();
    if n == 0 {
        return;
    }
    ui.collapsing(format!("Unrepresented objects ({n})"), |ui| {
        egui::ScrollArea::vertical()
            .id_salt("sh-unrepresented")
            .max_height(120.0)
            .show(ui, |ui| {
                for o in &schema.unrepresented {
                    let mut line = format!("{} {}", o.kind, qualified(&o.schema, &o.name));
                    if let Some(t) = &o.table {
                        line.push_str(&format!(" on {t}"));
                    }
                    ui.label(line)
                        .on_hover_text(o.detail.clone().unwrap_or_default());
                }
            });
    });
}

pub(crate) fn qualified(schema: &str, name: &str) -> String {
    if schema.is_empty() {
        name.to_string()
    } else {
        format!("{schema}.{name}")
    }
}

// ------------------------------------------------------------------ Relationships tab

/// One foreign key of the Relationships tab.
pub(crate) struct RelationshipRow {
    /// "users → sales.orders" (referenced → referencing).
    label: String,
    /// "user_id references id, cascade"; composite keys list every column.
    columns: String,
    /// The referenced and the referencing table.
    tables: [QualifiedName; 2],
}

/// Every foreign key of the schema in schema order (tables by name, keys
/// in declaration order), rebuilt per generation.
pub(crate) struct RelationshipRows {
    generation: u64,
    rows: Vec<RelationshipRow>,
}

impl RelationshipRows {
    fn build(schema: &SchemaModel, dialect: Option<Dialect>, generation: u64) -> Self {
        let mut rows = Vec::new();
        for t in schema.tables.values() {
            for fk in &t.foreign_keys {
                let list = |cols: &[String]| {
                    if cols.len() > 1 {
                        format!("({})", cols.join(", "))
                    } else {
                        cols.join(", ")
                    }
                };
                let mut columns = format!(
                    "{} references {}",
                    list(&fk.columns),
                    list(&fk.referenced_columns)
                );
                let optional = fk
                    .columns
                    .iter()
                    .any(|c| t.columns.iter().any(|col| &col.name == c && col.nullable));
                if optional {
                    columns.push_str(", optional");
                }
                match fk.on_delete {
                    FkAction::Cascade => columns.push_str(", cascade"),
                    FkAction::SetNull => columns.push_str(", set null"),
                    _ => {}
                }
                rows.push(RelationshipRow {
                    label: format!(
                        "{} → {}",
                        short_name(&fk.referenced_table, dialect),
                        short_name(&t.name, dialect)
                    ),
                    columns,
                    tables: [fk.referenced_table.clone(), t.name.clone()],
                });
            }
        }
        RelationshipRows { generation, rows }
    }
}

/// The Relationships tab: every foreign key; a click selects the pair's
/// tables that are visible on the canvas and centres the first.
fn relationships_tab(
    ui: &mut Ui,
    state: &mut AppState,
    selection: &BTreeSet<QualifiedName>,
) -> Vec<UiAction> {
    let mut out = Vec::new();
    let t = toolbar::tokens(ui, state);
    let Some(ws) = state.workspace.as_mut() else {
        return out;
    };
    let dialect = ws.dialect();
    let (shown, generation, derived) = ws.shown_with_derived();
    let Some((schema, doc)) = shown else {
        header(ui, t, "Relationships", "");
        muted_note(ui, t, "No diagram yet.");
        return out;
    };
    if derived
        .relationship_rows
        .as_ref()
        .is_none_or(|r| r.generation != generation)
    {
        derived.relationship_rows = Some(RelationshipRows::build(schema, dialect, generation));
    }
    let Some(cached) = derived.relationship_rows.as_ref() else {
        return out;
    };
    let rows = &cached.rows[..];
    header(ui, t, "Relationships", &rows.len().to_string());
    if rows.is_empty() {
        muted_note(ui, t, "This schema has no foreign keys.");
        return out;
    }
    egui::ScrollArea::vertical()
        .id_salt("sh-relationship-list")
        .auto_shrink([false, false])
        .show_rows(ui, RELATIONSHIP_ROW_HEIGHT, rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for row in &rows[range] {
                let unique: BTreeSet<&QualifiedName> = row.tables.iter().collect();
                let on = selection.len() == unique.len()
                    && unique.iter().all(|q| selection.contains(*q));
                let resp = row_frame(ui, t, RELATIONSHIP_ROW_HEIGHT, &row.label, on)
                    .on_hover_text(&row.columns);
                if ui.is_rect_visible(resp.rect) {
                    let r = resp.rect.shrink2(vec2(8.0, 7.0));
                    let p = ui.painter();
                    let g = elided(
                        ui,
                        &row.label,
                        fonts::medium(fonts::BODY_SIZE),
                        t.text,
                        r.width(),
                    );
                    p.galley(r.left_top(), g, t.text);
                    let g = elided(ui, &row.columns, fonts::regular(12.0), t.muted, r.width());
                    p.galley(pos2(r.left(), r.bottom() - g.size().y), g, t.muted);
                }
                if resp.clicked() {
                    let visible: Vec<QualifiedName> = unique
                        .into_iter()
                        .filter(|q| schema.tables.contains_key(*q) && !doc.is_hidden(q))
                        .cloned()
                        .collect();
                    // The referencing table is centred: it is the one the
                    // key belongs to.
                    let mut tables = visible;
                    tables.sort_by_key(|q| q != &row.tables[1]);
                    out.push(UiAction::SelectTables(tables));
                }
            }
        });
    out
}

// ------------------------------------------------------------------ Viewpoints tab

/// Two-line rows (Viewpoints tab).
const VIEWPOINT_ROW_HEIGHT: f32 = 44.0;
/// Width of a Viewpoints row's menu button slot.
const MENU_SLOT: f32 = 30.0;

/// The Viewpoints tab (focus-views U9, R13): "New viewpoint from
/// selection", then every viewpoint by name with its table count. A click
/// opens it; the row menu renames or deletes it.
fn viewpoints_tab(
    ui: &mut Ui,
    state: &AppState,
    selection: &BTreeSet<QualifiedName>,
) -> Vec<UiAction> {
    use super::viewpoints::{self, DELETE, NEW_FROM_SELECTION, NO_VIEWPOINTS, RENAME};

    let mut out = Vec::new();
    let t = toolbar::tokens(ui, state);
    let Some(ws) = state.workspace.as_ref() else {
        return out;
    };
    if ws.doc.is_none() || !ws.has_diagram() {
        header(ui, t, SidebarTab::Viewpoints.label(), "");
        muted_note(ui, t, "No diagram yet.");
        return out;
    }
    let rows = ws.listed_viewpoints();
    header(
        ui,
        t,
        SidebarTab::Viewpoints.label(),
        &rows.len().to_string(),
    );
    let new_reason = if selection.is_empty() {
        Some(viewpoints::SELECT_TABLES)
    } else if ws.read_only() {
        Some(READ_ONLY_REASON)
    } else {
        None
    };
    let resp = ui
        .add_enabled_ui(new_reason.is_none(), |ui| {
            FrameButton::text(NEW_FROM_SELECTION, Some(Icon::Plus), toolbar::Look::Outline)
                .height(28.0)
                .show(ui, t)
        })
        .inner;
    if toolbar::with_disabled_reason(resp, new_reason).clicked() {
        out.push(UiAction::NewViewpointFromSelection(
            selection.iter().cloned().collect(),
        ));
    }
    ui.add_space(6.0);
    if rows.is_empty() {
        muted_note(ui, t, NO_VIEWPOINTS);
        return out;
    }
    // Renaming and deleting are workspace edits: off in a focus or path
    // (R8) and while the layout is read-only (R20).
    let edit_reason = state
        .committed_edit_reason()
        .or_else(|| ws.read_only().then_some(READ_ONLY_REASON));
    let shown = ws.surface.viewpoint();
    egui::ScrollArea::vertical()
        .id_salt("sh-viewpoint-list")
        .auto_shrink([false, false])
        .show_rows(ui, VIEWPOINT_ROW_HEIGHT, rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (id, v) in &rows[range] {
                let on = shown == Some(id.as_str());
                let resp = row_frame(ui, t, VIEWPOINT_ROW_HEIGHT, &v.name, on);
                let count = viewpoints::count_text(v.tables.len());
                let text = resp.rect.shrink2(vec2(8.0, 5.0));
                let text = Rect::from_min_max(text.min, pos2(text.max.x - MENU_SLOT, text.max.y));
                if ui.is_rect_visible(resp.rect) {
                    let p = ui.painter();
                    let g = elided(
                        ui,
                        &v.name,
                        fonts::medium(fonts::BODY_SIZE),
                        t.text,
                        text.width(),
                    );
                    p.galley(text.left_top(), g, t.text);
                    let g = elided(ui, &count, fonts::regular(12.0), t.muted, text.width());
                    p.galley(pos2(text.left(), text.bottom() - g.size().y), g, t.muted);
                }
                let resp = resp.on_hover_text(format!("{} · {count}", v.name));
                if resp.clicked() && !on {
                    out.push(UiAction::OpenViewpoint((*id).clone()));
                }
                let slot = Rect::from_min_max(
                    pos2(resp.rect.right() - MENU_SLOT, resp.rect.top()),
                    resp.rect.right_bottom(),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(slot.shrink2(vec2(2.0, 8.0)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                let label = viewpoints::menu_label(&v.name);
                let more = FrameButton::icon(&label, Icon::More, 26.0)
                    .show(&mut child, t)
                    .on_hover_text(&label);
                egui::Popup::menu(&more).show(|ui| {
                    ui.set_min_width(140.0);
                    for (text, action) in [
                        (RENAME, UiAction::RenameViewpoint((*id).clone())),
                        (DELETE, UiAction::DeleteViewpoint((*id).clone())),
                    ] {
                        let b = ui.add_enabled(edit_reason.is_none(), egui::Button::new(text));
                        if toolbar::with_disabled_reason(b, edit_reason).clicked() {
                            out.push(action);
                            ui.close();
                        }
                    }
                });
            }
        });
    out
}

// ------------------------------------------------------------------ Migrations tab

/// "7 files · dbmate".
fn files_text(ws: &Workspace, n: usize) -> String {
    let files = plural(n, "file", "files");
    match ws
        .project()
        .and_then(|p| REGISTRY.get(p.project.adapter_id()))
    {
        Some(a) => format!("{files} · {}", a.display_name()),
        None => files,
    }
}

/// The Migrations tab: each migration file with what it did to the
/// tables; a click selects the tables it created or altered (R14). New
/// files the shown diagram was not built from follow, marked "Not run yet".
fn migrations_tab(ui: &mut Ui, state: &mut AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let t = toolbar::tokens(ui, state);
    let picked = state.sidebar.migration;
    let Some(ws) = state.workspace.as_ref() else {
        return out;
    };
    // A reveal ("Defined in" link) waits while the provenance job runs and
    // is consumed by the first frame that can scroll to its row.
    let reveal = match &ws.provenance {
        ProvenanceStatus::Ready(data) => state
            .sidebar
            .reveal_migration
            .take()
            .filter(|&i| i < data.files.len()),
        ProvenanceStatus::Idle | ProvenanceStatus::Loading => None,
        ProvenanceStatus::Failed(_) | ProvenanceStatus::NotApplicable => {
            state.sidebar.reveal_migration = None;
            None
        }
    };
    let data = match &ws.provenance {
        ProvenanceStatus::Ready(data) => data.clone(),
        other => {
            header(ui, t, "Migrations", "");
            match other {
                ProvenanceStatus::Loading => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(egui::RichText::new(MIGRATIONS_LOADING).color(t.muted));
                    });
                }
                ProvenanceStatus::Failed(e) => {
                    muted_note(ui, t, MIGRATIONS_FAILED);
                    ui.label(egui::RichText::new(e).small().color(t.muted));
                }
                ProvenanceStatus::NotApplicable => match ws.source {
                    Source::Scratch(_) => {
                        muted_note(ui, t, NO_MIGRATIONS_PASTED);
                        // Why there is no schema history (history R2).
                        muted_note(ui, t, super::history::NO_HISTORY_PASTED);
                    }
                    Source::Project(_) => muted_note(ui, t, NO_MIGRATIONS),
                },
                _ => muted_note(ui, t, MIGRATIONS_NOT_READ),
            }
            return out;
        }
    };
    header(ui, t, "Migrations", &files_text(ws, data.file_count()));
    // In history the shown step is the highlighted row and a click jumps
    // there; outside it each row offers "Open at this step" (history U6).
    let step = state.history_session().map(|h| h.step());
    let entry_reason = state.history_entry_reason();
    let first_failed = data.provenance.units.iter().position(|u| u.parse_failed);
    // With commit context each replayed row gains a commit line (U8, R15).
    let has_commits = ws.commits.has_any();
    let row_height = if has_commits {
        MIGRATION_ROW_HEIGHT + COMMIT_LINE_HEIGHT
    } else {
        MIGRATION_ROW_HEIGHT
    };
    let mut area = egui::ScrollArea::vertical()
        .id_salt("sh-migration-list")
        .auto_shrink([false, false]);
    if let Some(i) = reveal {
        area = area.vertical_scroll_offset((i as f32 * row_height - 40.0).max(0.0));
    }
    area.show_rows(ui, row_height, data.file_count(), |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for i in range {
            let Some(unit) = data.provenance.units.get(i) else {
                if let Some(file) = data.pending.get(i - data.files.len()) {
                    pending_row(ui, t, file, row_height);
                }
                continue;
            };
            let file = &data.files[i];
            let on = match step {
                Some(step) => step == i,
                None => picked == Some(i) || reveal == Some(i),
            };
            let resp = row_frame(ui, t, row_height, &file.name, on);
            let resp = resp.on_hover_text(migration_hover(file, unit));
            // R18: a row after a partly unparsed one.
            let incomplete = first_failed.is_some_and(|f| f < i);
            if ui.is_rect_visible(resp.rect) {
                let mut r = resp.rect.shrink2(vec2(8.0, 6.0));
                if has_commits {
                    r.max.y -= COMMIT_LINE_HEIGHT;
                }
                if let Some(c) = ws.unit_commit_text(&data, i) {
                    commit_line(ui, t, resp.rect, resp.id, &file.name, c);
                }
                let p = ui.painter();
                let small = fonts::regular(12.0);
                if let Some(ts) = &file.timestamp {
                    p.text(r.left_top(), Align2::LEFT_TOP, ts, small.clone(), t.muted);
                }
                let g = elided(
                    ui,
                    &file.name,
                    fonts::medium(fonts::BODY_SIZE),
                    t.text,
                    r.width() - 14.0,
                );
                let name_y = r.center().y - g.size().y / 2.0;
                p.galley(pos2(r.left(), name_y), g, t.text);
                let (summary, ink) = if unit.parse_failed {
                    (format!("{PARSE_FAILED} · {}", file.summary), t.error)
                } else if incomplete {
                    (
                        format!("{} · {}", super::history::MAY_BE_INCOMPLETE, file.summary),
                        t.warning,
                    )
                } else {
                    (file.summary.clone(), t.muted)
                };
                if unit.parse_failed {
                    toolbar::paint_dot(p, pos2(r.right() - 4.0, r.center().y), t.error);
                }
                let g = elided(ui, &summary, small, ink, r.width());
                let summary_rect =
                    Rect::from_min_size(pos2(r.left(), r.bottom() - g.size().y), g.size());
                p.galley(summary_rect.min, g, ink);
                if incomplete {
                    let resp =
                        ui.interact(summary_rect, resp.id.with("incomplete"), Sense::hover());
                    let label = incomplete_label(&file.name);
                    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, &label));
                    resp.on_hover_text(INCOMPLETE_HOVER);
                }
            }
            if step.is_none() && open_at_step(ui, t, resp.rect, &file.name, entry_reason) {
                out.push(UiAction::OpenHistory(i));
            } else if resp.clicked() {
                out.push(match step {
                    Some(_) => UiAction::OpenHistory(i),
                    None => UiAction::SelectMigration(i),
                });
            }
        }
    });
    out
}

/// The accessible label of a migration row's commit line (history U8,
/// R15): "add_mail: a1b2c3d · Jane Doe · 5 Jan 2024 · Add mail".
pub fn commit_label(name: &str, text: &str) -> String {
    format!("{name}: {text}")
}

/// The commit line at the bottom of the migration row at `row`: muted,
/// elided, with its own accessible label and the full text on hover.
fn commit_line(ui: &mut Ui, t: &Tokens, row: Rect, id: egui::Id, name: &str, text: &str) {
    let r = row.shrink2(vec2(8.0, 6.0));
    let g = elided(ui, text, fonts::regular(11.5), t.muted, r.width());
    let rect = Rect::from_min_size(pos2(r.left(), r.bottom() - g.size().y), g.size());
    ui.painter().galley(rect.min, g, t.muted);
    let resp = ui.interact(rect, id.with("commit"), Sense::hover());
    let label = commit_label(name, text);
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, &label));
    resp.on_hover_text(format!("{text}\n{}", super::history::COMMIT_HOVER));
}

/// The accessible label of a migration row's "Open at this step" button
/// (history U6): "Open history at create_users".
pub fn open_at_step_label(name: &str) -> String {
    format!("Open history at {name}")
}

/// The accessible label of the R18 mark on a migration row after a partly
/// unparsed one: "create_orders: may be incomplete".
pub fn incomplete_label(name: &str) -> String {
    format!("{name}: may be incomplete")
}

/// The "Open at this step" button in the top-right corner of a migration
/// row at `row`, disabled with `reason`; true when clicked. Registered after
/// the row, so it takes the click.
fn open_at_step(ui: &mut Ui, t: &Tokens, row: Rect, name: &str, reason: Option<&str>) -> bool {
    let rect = Rect::from_min_size(pos2(row.right() - 28.0, row.top() + 4.0), vec2(22.0, 22.0));
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let label = open_at_step_label(name);
    // A child that takes no room in the row list.
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    let resp = child
        .add_enabled_ui(reason.is_none(), |ui| {
            FrameButton::icon(&label, Icon::History, 22.0).show(ui, t)
        })
        .inner;
    let resp = match reason {
        Some(r) => resp.on_disabled_hover_text(r),
        None => {
            resp.on_hover_text("Open at this step: the diagram as it stood after this migration")
        }
    };
    resp.clicked()
}

/// The hover text of a migration row: its file name, and the first
/// statement the replay could not parse (not merely the first warning).
pub fn migration_hover(file: &MigrationFile, unit: &sh_ddl::UnitProvenance) -> String {
    match unit.parse_errors.first() {
        Some(w) => format!("{}\n{PARSE_FAILED}: {}", file.file_name, w.message),
        None => file.file_name.clone(),
    }
}

/// The accessible label of a migration file not run yet: "add_audit (Not
/// run yet)".
pub fn pending_label(name: &str) -> String {
    format!("{name} ({})", super::state::NOT_RUN_YET)
}

/// A migration file the shown diagram was not built from: listed, muted,
/// "Not run yet"; it selects nothing.
fn pending_row(ui: &mut Ui, t: &Tokens, file: &MigrationFile, height: f32) {
    let label = pending_label(&file.name);
    let resp = row_frame(ui, t, height, &label, false)
        .on_hover_text(format!("{}\n{NOT_RUN_YET_HOVER}", file.file_name));
    if ui.is_rect_visible(resp.rect) {
        let r = resp.rect.shrink2(vec2(8.0, 6.0));
        let p = ui.painter();
        let small = fonts::regular(12.0);
        if let Some(ts) = &file.timestamp {
            p.text(r.left_top(), Align2::LEFT_TOP, ts, small.clone(), t.muted);
        }
        let g = elided(
            ui,
            &file.name,
            fonts::medium(fonts::BODY_SIZE),
            t.muted,
            r.width() - 14.0,
        );
        let name_y = r.center().y - g.size().y / 2.0;
        p.galley(pos2(r.left(), name_y), g, t.muted);
        let g = elided(ui, &file.summary, small, t.warning, r.width());
        p.galley(pos2(r.left(), r.bottom() - g.size().y), g, t.warning);
    }
}

// ------------------------------------------------------------------ Checks tab

/// Shown while the parse-only diagram is the one checked (R7, AE8).
pub const PARSE_ONLY_NOTE: &str =
    "Parse-only diagram: the findings may differ from the real database.";
/// The Checks tab when nothing is open (and nothing suppressed is listed).
pub const NO_FINDINGS: &str = "No open findings.";
/// The Checks tab while the background check runs.
pub const CHECKING: &str = "Checking the schema…";
/// The checkbox that lists suppressed findings too (R17).
pub const SHOW_SUPPRESSED: &str = "Show suppressed";
/// Hint and accessible name of the inline suppression reason field.
pub const REASON_HINT: &str = "Reason (optional)";
/// Heads the switched-off rules at the bottom of the tab.
pub const DISABLED_RULES: &str = "Disabled rules";
/// The button that copies the Markdown report (R20).
pub const COPY_REPORT: &str = "Copy report";
/// Hover text of the edit buttons while the layout can't be edited.
const READ_ONLY_REASON: &str = "The diagram can't be edited right now.";

/// The accessible label of a finding row: "orders: Foreign key (user_id)
/// has no index", with " (hidden)" when its table is hidden on the canvas.
pub fn finding_label(f: &sh_lint::Finding, dialect: Option<Dialect>, hidden: bool) -> String {
    let mut s = format!("{}: {}", short_name(&f.table, dialect), f.message);
    if hidden {
        s.push_str(" (hidden)");
    }
    s
}

/// The label of a stale suppression (its finding is gone): "orders:
/// redundant-index on index idx_x (no longer found)".
fn stale_label(table: &QualifiedName, key: &SuppressionKey, dialect: Option<Dialect>) -> String {
    format!("{}: {key} (no longer found)", short_name(table, dialect))
}

/// The Suppress button of the row labelled `row`.
pub fn suppress_label(row: &str) -> String {
    format!("Suppress {row}")
}

/// The Unsuppress button of the suppressed row labelled `row`.
pub fn unsuppress_label(row: &str) -> String {
    format!("Unsuppress {row}")
}

/// The Copy SQL button of the row labelled `row` (R19).
pub fn copy_sql_label(row: &str) -> String {
    format!("Copy SQL for {row}")
}

/// The "Turn off" button of a rule group.
pub fn rule_off_label(rule: Rule) -> String {
    format!("Turn off {}", rule.id())
}

/// The "Turn on" button of a switched-off rule.
pub fn rule_on_label(rule: Rule) -> String {
    format!("Turn on {}", rule.id())
}

/// One line of the Checks tab.
pub(crate) enum CheckRow {
    /// A rule's heading with its open count and "Turn off".
    Group { rule: Rule, count: usize },
    Finding {
        finding: sh_lint::Finding,
        /// The accessible label ([`finding_label`]).
        label: String,
        /// The first line: the table, " · hidden" when hidden.
        title: String,
        hidden: bool,
    },
    /// The heading of the suppressed list.
    SuppressedHeader { count: usize },
    /// A suppressed finding, or a stale suppression (its finding is gone).
    Suppressed {
        table: QualifiedName,
        key: SuppressionKey,
        label: String,
        reason: String,
    },
}

/// The Checks tab's rows, rebuilt when the partition (document or schema)
/// or "show suppressed" changes.
pub(crate) struct CheckRows {
    partition: Arc<Partition>,
    show_suppressed: bool,
    rows: Vec<CheckRow>,
}

impl CheckRows {
    fn is_current(&self, partition: &Arc<Partition>, show_suppressed: bool) -> bool {
        Arc::ptr_eq(&self.partition, partition) && self.show_suppressed == show_suppressed
    }

    fn build(
        partition: Arc<Partition>,
        doc: &DiagramDoc,
        dialect: Option<Dialect>,
        show_suppressed: bool,
    ) -> Self {
        let mut rows = Vec::new();
        for rule in Rule::ALL {
            let group: Vec<&sh_lint::Finding> =
                partition.open.iter().filter(|f| f.rule == rule).collect();
            if group.is_empty() {
                continue;
            }
            rows.push(CheckRow::Group {
                rule,
                count: group.len(),
            });
            for f in group {
                let hidden = doc.is_hidden(&f.table);
                let mut title = short_name(&f.table, dialect);
                if hidden {
                    title.push_str(" · hidden");
                }
                rows.push(CheckRow::Finding {
                    finding: f.clone(),
                    label: finding_label(f, dialect, hidden),
                    title,
                    hidden,
                });
            }
        }
        let count = partition.suppressed.len() + partition.stale.len();
        if show_suppressed && count > 0 {
            rows.push(CheckRow::SuppressedHeader { count });
            for s in &partition.suppressed {
                let hidden = doc.is_hidden(&s.finding.table);
                rows.push(CheckRow::Suppressed {
                    table: s.finding.table.clone(),
                    key: s.finding.key(),
                    label: finding_label(&s.finding, dialect, hidden),
                    reason: s.reason.clone(),
                });
            }
            for s in &partition.stale {
                rows.push(CheckRow::Suppressed {
                    table: s.table.clone(),
                    key: s.key.clone(),
                    label: stale_label(&s.table, &s.key, dialect),
                    reason: s.reason.clone(),
                });
            }
        }
        CheckRows {
            partition,
            show_suppressed,
            rows,
        }
    }
}

/// A small button that is disabled, with a reason, while `read_only`.
pub(crate) fn edit_button(
    ui: &mut Ui,
    t: &Tokens,
    read_only: bool,
    button: FrameButton<'_>,
    hover: &str,
) -> bool {
    let resp = ui.add_enabled_ui(!read_only, |ui| button.show(ui, t)).inner;
    let resp = if read_only {
        resp.on_disabled_hover_text(READ_ONLY_REASON)
    } else {
        resp.on_hover_text(hover)
    };
    resp.clicked()
}

/// A text button with its own accessible label.
fn labelled_text_button<'a>(label: &'a str, text: &'a str) -> FrameButton<'a> {
    FrameButton {
        text: Some(text),
        ..FrameButton::text(label, None, toolbar::Look::Ghost)
    }
    .height(24.0)
}

/// The Checks tab (schema-lint U6): open findings grouped by rule, each
/// with Suppress and, for index findings, Copy SQL; suppressed findings on
/// request; switched-off rules at the bottom; Copy report.
fn checks_tab(ui: &mut Ui, state: &mut AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let t = toolbar::tokens(ui, state);
    let Some(ws) = state.workspace.as_mut() else {
        return out;
    };
    let dialect = ws.dialect();
    let read_only = ws.read_only();
    let not_executed = ws.not_executed;
    if !ws.has_diagram() {
        header(ui, t, "Checks", "");
        muted_note(ui, t, "No diagram yet.");
        return out;
    }
    let Some(partition) = ws.findings() else {
        header(ui, t, "Checks", "");
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(egui::RichText::new(CHECKING).color(t.muted));
        });
        return out;
    };
    let show_suppressed = state.sidebar.show_suppressed;
    let (Some(schema), Some(doc)) = (ws.schema.as_ref(), ws.doc.as_ref()) else {
        return out;
    };
    if !ws
        .derived
        .check_rows
        .as_ref()
        .is_some_and(|r| r.is_current(&partition, show_suppressed))
    {
        ws.derived.check_rows = Some(CheckRows::build(
            partition.clone(),
            doc,
            dialect,
            show_suppressed,
        ));
    }
    let Some(cached) = ws.derived.check_rows.as_ref() else {
        return out;
    };
    header(ui, t, "Checks", &format!("{} open", partition.open.len()));
    if not_executed {
        ui.label(
            egui::RichText::new(PARSE_ONLY_NOTE)
                .small()
                .color(t.warning),
        );
        ui.add_space(4.0);
    }
    ui.horizontal(|ui| {
        let suppressed_count = partition.suppressed.len() + partition.stale.len();
        ui.checkbox(&mut state.sidebar.show_suppressed, SHOW_SUPPRESSED)
            .on_hover_text(format!("{} suppressed", suppressed_count));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let copy = FrameButton::text(COPY_REPORT, Some(Icon::Clipboard), toolbar::Look::Ghost)
                .height(26.0)
                .show(ui, t)
                .on_hover_text("Copy every open finding as Markdown, ready for a pull request");
            if copy.clicked() {
                out.push(UiAction::CopyChecksReport);
            }
        });
    });
    ui.add_space(4.0);

    let disabled: Vec<Rule> = doc
        .lint
        .disabled_rules
        .iter()
        .filter_map(|id| Rule::from_id(id))
        .collect();
    let rows = &cached.rows[..];
    if rows.is_empty() {
        muted_note(ui, t, NO_FINDINGS);
    } else {
        let strip_h = if disabled.is_empty() {
            0.0
        } else {
            40.0 + 28.0 * disabled.len() as f32
        };
        let mut list = CheckList {
            t,
            schema,
            dialect,
            read_only,
            selected: state.sidebar.selected.as_ref(),
            draft: &mut state.sidebar.suppress_draft,
            out: &mut out,
        };
        egui::ScrollArea::vertical()
            .id_salt("sh-check-list")
            .auto_shrink([false, false])
            .max_height((ui.available_height() - strip_h).max(120.0))
            .show_rows(ui, CHECK_ROW_HEIGHT, rows.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for row in &rows[range] {
                    list.row(ui, row);
                }
            });
    }

    if !disabled.is_empty() {
        ui.add_space(8.0);
        toolbar::hairline(ui, t);
        ui.label(
            egui::RichText::new(DISABLED_RULES)
                .font(fonts::semibold(12.0))
                .color(t.muted),
        );
        for rule in disabled {
            ui.horizontal(|ui| {
                ui.label(rule.title()).on_hover_text(rule.id());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = rule_on_label(rule);
                    if edit_button(
                        ui,
                        t,
                        read_only,
                        labelled_text_button(&label, "Turn on"),
                        "Check this rule again for the whole project",
                    ) {
                        out.push(UiAction::Doc(DocCommand::SetRuleEnabled {
                            rule: rule.id().to_string(),
                            enabled: true,
                        }));
                    }
                });
            });
        }
    }
    out
}

/// A rule's heading: severity dot, title, open count and "Turn off".
fn group_row(
    ui: &mut Ui,
    t: &Tokens,
    rule: Rule,
    count: usize,
    read_only: bool,
    out: &mut Vec<UiAction>,
) {
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), CHECK_ROW_HEIGHT), Sense::hover());
    let line = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 26.0), rect.right_bottom());
    let label = rule_off_label(rule);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(line)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    let off = edit_button(
        &mut child,
        t,
        read_only,
        labelled_text_button(&label, "Turn off"),
        "Stop checking this rule for the whole project (saved to schemahouse.toml)",
    );
    if off {
        out.push(UiAction::Doc(DocCommand::SetRuleEnabled {
            rule: rule.id().to_string(),
            enabled: false,
        }));
    }
    let text_right = child.min_rect().left() - 6.0;
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        toolbar::paint_dot(
            p,
            pos2(line.left() + 8.0, line.center().y),
            severity_color(t, rule.severity()),
        );
        let g = elided(
            ui,
            &format!("{} ({count})", rule.title()),
            fonts::semibold(12.0),
            t.muted,
            text_right - line.left() - 18.0,
        );
        p.galley(
            pos2(line.left() + 18.0, line.center().y - g.size().y / 2.0),
            g,
            t.muted,
        );
    }
}

pub(crate) fn severity_color(t: &Tokens, severity: Severity) -> Color32 {
    match severity {
        Severity::Warning => t.warning,
        Severity::Info => t.accent,
    }
}

/// What the Checks tab's rows share in one frame.
struct CheckList<'a> {
    t: &'a Tokens,
    schema: &'a SchemaModel,
    dialect: Option<Dialect>,
    read_only: bool,
    /// The table selected in the sidebar (its finding rows are pressed).
    selected: Option<&'a QualifiedName>,
    draft: &'a mut Option<SuppressDraft>,
    out: &'a mut Vec<UiAction>,
}

impl CheckList<'_> {
    /// One row of the Checks tab.
    fn row(&mut self, ui: &mut Ui, row: &CheckRow) {
        match row {
            CheckRow::Group { rule, count } => {
                group_row(ui, self.t, *rule, *count, self.read_only, self.out);
            }
            CheckRow::Finding {
                finding,
                label,
                title,
                hidden,
            } => self.finding(ui, finding, label, title, *hidden),
            CheckRow::SuppressedHeader { count } => {
                let (rect, _) = ui.allocate_exact_size(
                    vec2(ui.available_width(), CHECK_ROW_HEIGHT),
                    Sense::hover(),
                );
                ui.painter().text(
                    pos2(rect.left() + 6.0, rect.bottom() - 12.0),
                    Align2::LEFT_CENTER,
                    format!("Suppressed ({count})"),
                    fonts::semibold(12.0),
                    self.t.muted,
                );
            }
            CheckRow::Suppressed {
                table,
                key,
                label,
                reason,
            } => self.suppressed(ui, table, key, label, reason),
        }
    }

    /// The fix SQL of `f` in the project's dialect (R19), if it has one.
    fn fix_sql(&self, f: &sh_lint::Finding) -> Option<String> {
        let dialect = self.dialect?;
        match f.fix.as_ref()? {
            FixHint::CreateIndex { columns } => Some(sh_export::create_index_sql(
                dialect,
                self.schema.table(&f.table)?,
                columns,
            )),
            FixHint::DropIndex { name } => Some(sh_export::drop_index_sql(dialect, &f.table, name)),
        }
    }

    /// One finding: click to select its table; Suppress (an inline reason
    /// field) and Copy SQL on the right.
    fn finding(
        &mut self,
        ui: &mut Ui,
        f: &sh_lint::Finding,
        label: &str,
        title: &str,
        hidden: bool,
    ) {
        let t = self.t;
        let on = self.selected == Some(&f.table);
        let resp = row_frame(ui, t, CHECK_ROW_HEIGHT, label, on).on_hover_text(&f.message);
        if resp.clicked() {
            self.out.push(UiAction::SelectFinding(f.table.clone()));
        }
        let r = resp.rect.shrink2(vec2(8.0, 6.0));
        let key = f.key();
        let editing = self
            .draft
            .as_ref()
            .is_some_and(|d| d.table == f.table && d.key == key);
        // Buttons first so the text knows how much room is left.
        let mut buttons = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_max(
                    pos2(r.left(), r.top()),
                    pos2(r.right(), r.top() + 22.0),
                ))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        buttons.spacing_mut().item_spacing.x = 2.0;
        if !editing {
            let suppress = suppress_label(label);
            if edit_button(
                &mut buttons,
                t,
                self.read_only,
                FrameButton::icon(&suppress, Icon::Close, 22.0),
                "Suppress this finding: it describes an intended design",
            ) {
                *self.draft = Some(suppress_draft(f));
            }
            if let Some(sql) = self.fix_sql(f) {
                let copy = copy_sql_label(label);
                let b = FrameButton::icon(&copy, Icon::Clipboard, 22.0)
                    .show(&mut buttons, t)
                    .on_hover_text(format!(
                        "Copy the fix to paste into a new migration:\n{sql}"
                    ));
                if b.clicked() {
                    self.out.push(UiAction::CopyText(sql));
                }
            }
        }
        let title_right = buttons.min_rect().left() - 4.0;
        if ui.is_rect_visible(resp.rect) {
            let p = ui.painter();
            toolbar::paint_dot(
                p,
                pos2(r.left() + 3.0, r.top() + 9.0),
                severity_color(t, f.severity()),
            );
            let ink = if hidden { t.muted } else { t.text };
            let g = elided(
                ui,
                title,
                fonts::medium(fonts::BODY_SIZE),
                ink,
                title_right - r.left() - 14.0,
            );
            p.galley(
                pos2(r.left() + 14.0, r.top() + 9.0 - g.size().y / 2.0),
                g,
                ink,
            );
            if !editing {
                let g = elided(
                    ui,
                    &f.message,
                    fonts::regular(12.0),
                    t.muted,
                    r.width() - 14.0,
                );
                p.galley(pos2(r.left() + 14.0, r.bottom() - g.size().y), g, t.muted);
            }
        }
        if editing {
            let line =
                Rect::from_min_max(pos2(r.left() + 14.0, r.bottom() - 22.0), r.right_bottom());
            let mut field_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(line)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            self.out.extend(reason_field(&mut field_ui, self.draft, f));
        }
    }

    /// A suppressed finding or a stale suppression, with its reason and
    /// Unsuppress.
    fn suppressed(
        &mut self,
        ui: &mut Ui,
        table: &QualifiedName,
        key: &SuppressionKey,
        label: &str,
        reason: &str,
    ) {
        let t = self.t;
        let resp = row_frame(ui, t, CHECK_ROW_HEIGHT, label, false);
        if resp.clicked() {
            self.out.push(UiAction::SelectFinding(table.clone()));
        }
        let r = resp.rect.shrink2(vec2(8.0, 6.0));
        let mut buttons = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_max(
                    r.left_top(),
                    pos2(r.right(), r.top() + 24.0),
                ))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        let unsuppress = unsuppress_label(label);
        if edit_button(
            &mut buttons,
            t,
            self.read_only,
            labelled_text_button(&unsuppress, "Unsuppress"),
            "List this finding as open again",
        ) {
            self.out.push(UiAction::Doc(DocCommand::SetSuppression {
                table: table.clone(),
                key: key.clone(),
                value: None,
            }));
        }
        let title_right = buttons.min_rect().left() - 4.0;
        if ui.is_rect_visible(resp.rect) {
            let g = elided(
                ui,
                label,
                fonts::medium(fonts::BODY_SIZE),
                t.muted,
                title_right - r.left(),
            );
            ui.painter().galley(
                pos2(r.left(), r.top() + 12.0 - g.size().y / 2.0),
                g,
                t.muted,
            );
        }
        // The reason is a real label so screen readers (and tests) find it.
        let line = Rect::from_min_max(pos2(r.left(), r.bottom() - 18.0), r.right_bottom());
        let mut reason_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(line)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let text = if reason.is_empty() {
            "No reason given".to_string()
        } else {
            format!("Reason: {reason}")
        };
        reason_ui.add(
            egui::Label::new(
                egui::RichText::new(text)
                    .font(fonts::regular(12.0))
                    .color(t.muted),
            )
            .truncate(),
        );
    }
}

/// A new suppression draft for `f` (its reason field takes the focus).
pub(crate) fn suppress_draft(f: &sh_lint::Finding) -> SuppressDraft {
    SuppressDraft {
        table: f.table.clone(),
        key: f.key(),
        reason: String::new(),
        focus: true,
    }
}

/// The inline reason field of the suppression `draft` of `f`, filling
/// `ui`'s width: Enter suppresses `f` with the trimmed reason (one undo
/// step), Esc cancels. Shared by the Checks tab and the inspector, so both
/// make the same change.
pub(crate) fn reason_field(
    ui: &mut Ui,
    draft: &mut Option<SuppressDraft>,
    f: &sh_lint::Finding,
) -> Option<UiAction> {
    let d = draft.as_mut()?;
    let field = ui
        .add(
            egui::TextEdit::singleline(&mut d.reason)
                .hint_text(REASON_HINT)
                .desired_width(f32::INFINITY),
        )
        .accessible_name(REASON_HINT)
        .on_hover_text("Enter to suppress, Esc to cancel");
    if std::mem::take(&mut d.focus) {
        field.request_focus();
    }
    let (enter, escape) = ui.input(|i| {
        (
            i.key_pressed(egui::Key::Enter),
            i.key_pressed(egui::Key::Escape),
        )
    });
    if escape {
        *draft = None;
        None
    } else if enter && field.lost_focus() {
        let reason = d.reason.trim().to_string();
        *draft = None;
        Some(UiAction::Doc(DocCommand::SetSuppression {
            table: f.table.clone(),
            key: f.key(),
            value: Some(Suppression { reason }),
        }))
    } else {
        None
    }
}
