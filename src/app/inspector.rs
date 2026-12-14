//! The inspector (U7, R13): the right-hand panel for the selected table.
//! It starts with the migration file that created the table, then lists
//! the table's open schema-check findings with Suppress (schema-lint R10),
//! columns, keys, checks, indexes, triggers and other database objects. A
//! foreign key or index a finding names carries a severity mark. Each
//! column row carries its origin line (schema history R11); every file in
//! an origin opens schema history at that migration (R13). While history
//! is open it shows the step's table, what the step changed in it (R9) and
//! its identity's origin. With commit context (history U8, R15) the
//! defining migration and each column's adding migration name their commit.
//! While Ask AI holds the right panel the inspector is not drawn (R18).

use eframe::egui::{self, RichText, Sense, Stroke, Ui, WidgetInfo, accesskit::Role, pos2, vec2};
use sh_lint::{Finding, Subject};
use sh_model::{FkAction, QualifiedName, SchemaModel, Table, TableKind};

use super::actions::UiAction;
use super::canvas_surface::{ADD_TO_CANVAS, NOT_ON_CANVAS};
use super::fonts;
use super::history::{COMMIT_HOVER, HistorySession, StepChange};
use super::sidebar::{
    edit_button, finding_label, reason_field, severity_color, suppress_draft, suppress_label,
};
use super::state::{AppState, ProvenanceData, ProvenanceStatus, SuppressDraft, Workspace};
use super::theme::Tokens;
use super::toolbar::{self, FrameButton, Icon, Look};
use crate::canvas::render::{key_icon, link_icon, table_color};
use crate::canvas::{FIND_PATH_FROM, FOCUS_ON};

/// Projects without migration files (pasted SQL).
pub const NO_MIGRATION_SOURCE: &str = "No migration source";
/// A migrations project whose replay could not attribute the table.
pub const SOURCE_UNKNOWN: &str = "Migration source unknown";
/// Before the provenance job answered.
pub const SOURCE_PENDING: &str = "Finding the migration file…";
/// Heads the list of files the replay could not fully parse.
pub const FAILED_FILES: &str = "Files that could not be parsed:";
/// Accessible label of the close button.
pub const CLOSE_LABEL: &str = "Close inspector";
/// A table hidden on the canvas, opened from the Checks tab.
pub const HIDDEN_TABLE: &str = "This table is hidden on the canvas.";
/// Default width of the panel.
pub const WIDTH: f32 = 288.0;
/// The narrowest the developer can drag the panel.
pub const MIN_WIDTH: f32 = 240.0;
/// The widest the developer can drag the panel.
pub const MAX_WIDTH: f32 = 720.0;
/// Heads the table's open findings (schema-lint R10).
pub const FINDINGS: &str = "Findings";
/// Heads what the shown history step changed in the table (history R9).
pub const CHANGED_IN_STEP: &str = "Changed in this step";
/// The history inspector of a table the shown step created.
pub const CREATED_IN_STEP: &str = "Created in this step";

/// The accessible label of the severity mark on a foreign key or index row
/// that `message`'s finding names.
pub fn row_mark_label(message: &str) -> String {
    format!("Finding: {message}")
}

/// Hover text of every origin link (R13).
const OPEN_STEP_HOVER: &str = "Open schema history after this migration";

/// One entry of a column's origin line (R11): what one migration did to
/// the column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginEntry {
    /// The unit (an index into the replayed units).
    pub unit: usize,
    /// "added", "renamed", "type changed", "nullability changed" or
    /// "default changed".
    pub verb: &'static str,
    /// The unit's file name.
    pub file: String,
    /// "(as mail)" after the added entry of a column renamed since.
    pub note: Option<String>,
}

impl OriginEntry {
    /// "added in 0007_add_mail.sql", "renamed in 0012_rename.sql", ...
    pub fn text(&self) -> String {
        format!("{} in {}", self.verb, self.file)
    }

    /// The entry as the origin line shows it: capitalized when it comes
    /// first ("Added in 0007_add_mail.sql").
    fn shown(&self, first: bool) -> String {
        if first {
            format!("{} in {}", capitalized(self.verb), self.file)
        } else {
            self.text()
        }
    }
}

/// Where a column of the live diagram came from (R11, R14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnSource {
    /// Added, then renamed or changed, in unit order.
    Known(Vec<OriginEntry>),
    /// The replay could not attribute the column (or its table).
    Unknown,
}

/// The origin of column `column` of the live table `table`, followed
/// through table and column renames and rebuilds. `None` draws no line:
/// provenance not ready, no migration files, views (table-level origin
/// only) and history (whose inspector shows the step's changes instead).
pub fn column_source(ws: &Workspace, table: &QualifiedName, column: &str) -> Option<ColumnSource> {
    if ws.in_history() {
        return None;
    }
    let ProvenanceStatus::Ready(data) = &ws.provenance else {
        return None;
    };
    if ws.schema.as_ref()?.table(table)?.kind != TableKind::Table {
        return None;
    }
    let file = |unit: usize| data.files.get(unit).map(|f| f.file_name.as_str());
    let origin = data
        .created_in(table)
        .and_then(|_| data.provenance.column_origin(table, column));
    let Some((o, added)) = origin.and_then(|o| Some((o, file(o.added_in)?))) else {
        return Some(ColumnSource::Unknown);
    };
    let mut entries = vec![OriginEntry {
        unit: o.added_in,
        verb: "added",
        file: added.to_string(),
        note: (o.added_as != column).then(|| format!("(as {})", o.added_as)),
    }];
    for c in &o.changes {
        let Some(f) = file(c.unit) else {
            continue;
        };
        for (on, verb) in [
            (c.renamed_from.is_some(), "renamed"),
            (c.type_changed, "type changed"),
            (c.nullability_changed, "nullability changed"),
            (c.default_changed, "default changed"),
        ] {
            if on {
                entries.push(OriginEntry {
                    unit: c.unit,
                    verb,
                    file: f.to_string(),
                    note: None,
                });
            }
        }
    }
    Some(ColumnSource::Known(entries))
}

/// The origin line of a column as the inspector shows it: "Added in 0007…
/// (as mail) · renamed in 0012…", or "Migration source unknown".
pub fn column_origin_text(ws: &Workspace, table: &QualifiedName, column: &str) -> Option<String> {
    Some(match column_source(ws, table, column)? {
        ColumnSource::Known(entries) => entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let text = e.shown(i == 0);
                match &e.note {
                    Some(n) => format!("{text} {n}"),
                    None => text,
                }
            })
            .collect::<Vec<_>>()
            .join(" · "),
        ColumnSource::Unknown => SOURCE_UNKNOWN.to_string(),
    })
}

/// The accessible label of one part of a column's origin line, unique per
/// column: "email: added in 0007_add_mail.sql".
pub fn column_link_label(column: &str, text: &str) -> String {
    format!("{column}: {text}")
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// "Defined in 20240105090100_create_users.sql".
pub fn defined_in(file: &str) -> String {
    format!("Defined in {file}")
}

/// Where the inspected table came from (R13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// The migration file (unit index and file name) that created the
    /// table, and the later files (unit index and file name) that changed
    /// it.
    DefinedIn {
        unit: usize,
        file: String,
        altered: Vec<(usize, String)>,
    },
    /// The project has no migration files (pasted SQL).
    NoSource,
    /// The replay could not attribute the table; `failed` names the files
    /// with statements it could not parse.
    Unknown { failed: Vec<String> },
    /// The provenance job has not answered yet.
    Pending,
}

/// The origin of `table` in the open workspace. While history is open,
/// `table` is a name at the shown step and its identity's origin is
/// returned (history KTD8).
pub fn origin(ws: &Workspace, table: &QualifiedName) -> Origin {
    if let Some(h) = ws.schema_history.as_deref() {
        return history_origin(h, table);
    }
    match &ws.provenance {
        ProvenanceStatus::NotApplicable => Origin::NoSource,
        ProvenanceStatus::Idle | ProvenanceStatus::Loading => Origin::Pending,
        ProvenanceStatus::Failed(_) => Origin::Unknown { failed: Vec::new() },
        ProvenanceStatus::Ready(data) => match data.created_in(table) {
            Some((unit, file)) => Origin::DefinedIn {
                unit,
                file: file.file_name.clone(),
                altered: data
                    .provenance
                    .tables
                    .get(table)
                    .map(|o| files_of(data, &o.altered_in))
                    .unwrap_or_default(),
            },
            None => unknown(data),
        },
    }
}

/// The origin of the identity shown as `table` at the history step.
fn history_origin(h: &HistorySession, table: &QualifiedName) -> Origin {
    let data = h.data();
    let identity = h
        .view()
        .identities
        .get(table)
        .and_then(|&i| data.provenance.identities.get(i));
    match identity.and_then(|i| Some((i, data.files.get(i.created_in)?))) {
        Some((i, file)) => Origin::DefinedIn {
            unit: i.created_in,
            file: file.file_name.clone(),
            altered: files_of(data, &i.altered_in),
        },
        None => unknown(data),
    }
}

/// `units` with their file names.
fn files_of(data: &ProvenanceData, units: &[usize]) -> Vec<(usize, String)> {
    units
        .iter()
        .filter_map(|&i| data.files.get(i).map(|f| (i, f.file_name.clone())))
        .collect()
}

fn unknown(data: &ProvenanceData) -> Origin {
    Origin::Unknown {
        failed: data
            .failed_files()
            .into_iter()
            .map(str::to_string)
            .collect(),
    }
}

/// Draws the inspector for `table`. `draft` is the suppression being typed
/// in its Findings section (dropped when it belongs to another table).
/// Returns the actions and whether the developer closed it.
pub fn show(
    ui: &mut Ui,
    state: &AppState,
    draft: &mut Option<SuppressDraft>,
    table: &QualifiedName,
) -> (Vec<UiAction>, bool) {
    let mut out = Vec::new();
    if draft.as_ref().is_some_and(|d| &d.table != table) {
        *draft = None;
    }
    let mut close = false;
    let t = toolbar::tokens(ui, state);
    let Some(ws) = state.workspace.as_ref() else {
        return (out, true);
    };
    // The history step's table while history is open (KTD5).
    let Some((schema, doc)) = ws.shown() else {
        return (out, true);
    };
    let Some(tbl) = schema.table(table) else {
        return (out, true);
    };
    let color = table_color(
        doc.tables.get(table).and_then(|l| l.color.as_deref()),
        &table.schema,
    );
    let kind = match tbl.kind {
        TableKind::Table => "Table",
        TableKind::View => "View",
        TableKind::MaterializedView => "Materialized view",
    };

    // Heading: colour, name, kind, close.
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (sw, _) = ui.allocate_exact_size(vec2(11.0, 11.0), Sense::hover());
        if tbl.kind == TableKind::Table {
            ui.painter().rect_filled(sw, 3.0, color);
        } else {
            ui.painter()
                .rect_stroke(sw, 3.0, Stroke::new(1.5, t.edge), egui::StrokeKind::Inside);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let resp = FrameButton::icon(CLOSE_LABEL, Icon::Close, 24.0).show(ui, t);
            if resp.on_hover_text("Close").clicked() {
                close = true;
            }
            let kind_g =
                ui.painter()
                    .layout_no_wrap(kind.to_string(), fonts::regular(12.0), t.muted);
            let (kr, _) = ui.allocate_exact_size(kind_g.size(), Sense::hover());
            ui.painter().galley(kr.min, kind_g, t.muted);
            // The title is painted with its own accessible name ("Table
            // public.users"), so it never duplicates the sidebar row.
            let name = tbl.name.to_string();
            let (tr, resp) =
                ui.allocate_exact_size(vec2(ui.available_width().max(0.0), 22.0), Sense::hover());
            let label = format!("{kind} {name}");
            resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, &label));
            let g = super::sidebar::elided(
                ui,
                &name,
                fonts::semibold(fonts::HEADING_SIZE),
                t.text,
                tr.width(),
            );
            ui.painter()
                .galley(pos2(tr.left(), tr.center().y - g.size().y / 2.0), g, t.text);
            resp.on_hover_text(name);
        });
    });

    // A review's ghost: the base definition, read-only (review KTD15).
    if ws.shown_review().is_some_and(|r| r.is_ghost(table)) {
        ui.add_space(4.0);
        ui.label(RichText::new(super::review::GHOST_NOTE).color(t.muted));
    }
    // Where it came from (R13), with the commits behind it (R15).
    ui.add_space(4.0);
    let history = ws.schema_history.as_deref();
    let data = match (history, &ws.provenance) {
        (Some(h), _) => Some(h.data()),
        (None, ProvenanceStatus::Ready(data)) => Some(data),
        (None, _) => None,
    };
    let commit = |unit: usize| data.and_then(|d| ws.unit_commit_text(d, unit));
    origin_ui(ui, t, &origin(ws, table), &commit, &mut out);
    if state
        .canvas_member_set()
        .is_some_and(|members| !members.contains(table))
    {
        // Picked in the sidebar, palette or a tab while a focus, path or
        // viewpoint is shown (focus-views R9): the canvas stays.
        ui.add_space(4.0);
        ui.label(RichText::new(NOT_ON_CANVAS).color(t.muted));
        let resp = ui
            .add_enabled_ui(!state.surface_read_only(), |ui| {
                FrameButton::text(ADD_TO_CANVAS, Some(Icon::Plus), Look::Outline).show(ui, t)
            })
            .inner;
        if resp.clicked() {
            out.push(UiAction::AddToCanvas(vec![table.clone()]));
        }
    } else if doc.is_hidden(table) {
        ui.add_space(4.0);
        ui.label(RichText::new(HIDDEN_TABLE).color(t.muted));
    }
    // Focus and path entry points (focus-views R1, R5); a history step
    // opens neither.
    ui.add_space(6.0);
    if history.is_none() {
        // Wrapped: in a narrow panel the second button goes under the first.
        ui.horizontal_wrapped(|ui| {
            if FrameButton::text(FOCUS_ON, None, Look::Outline)
                .height(26.0)
                .show(ui, t)
                .clicked()
            {
                out.push(UiAction::FocusOn(table.clone()));
            }
            if FrameButton::text(FIND_PATH_FROM, None, Look::Outline)
                .height(26.0)
                .show(ui, t)
                .clicked()
            {
                out.push(UiAction::FindPathFrom(table.clone()));
            }
        });
    }
    if let Some(c) = &tbl.comment {
        ui.add_space(4.0);
        ui.label(RichText::new(c).color(t.muted));
    }
    ui.add_space(8.0);
    toolbar::hairline(ui, t);

    // This table's open findings, in the partition's stable order. They
    // describe the live schema, so a history step shows none.
    let table_open = ws.table_open_findings(table).filter(|_| !ws.in_history());
    let open: Vec<&Finding> = table_open
        .as_deref()
        .map(|f| f.iter().collect())
        .unwrap_or_default();
    let sources: Vec<Option<ColumnSource>> = tbl
        .columns
        .iter()
        .map(|c| column_source(ws, table, &c.name))
        .collect();
    // The commit of each column's adding migration (R15).
    let commits: Vec<Option<&str>> = sources
        .iter()
        .map(|s| match s {
            Some(ColumnSource::Known(entries)) => entries.first().and_then(|e| commit(e.unit)),
            _ => None,
        })
        .collect();
    egui::ScrollArea::vertical()
        .id_salt("sh-detail")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if !open.is_empty() {
                let hidden = ws.doc.as_ref().is_some_and(|d| d.is_hidden(table));
                let row = FindingsSection {
                    t,
                    dialect: ws.dialect(),
                    hidden,
                    // Suppressions are committed edits: off in a session
                    // (focus-views KTD9).
                    read_only: ws.read_only() || state.committed_edit_reason().is_some(),
                };
                section(ui, t, FINDINGS, |ui| {
                    for f in &open {
                        row.show(ui, f, draft, &mut out);
                    }
                });
            }
            if let Some(h) = history {
                step_change_ui(ui, t, &h.step_change(table));
            }
            columns(ui, t, tbl, &sources, &commits, &mut out);
            keys(ui, t, tbl, &open);
            if !tbl.check_constraints.is_empty() {
                section(ui, t, "Checks", |ui| {
                    for c in &tbl.check_constraints {
                        line(ui, &named(c.name.as_deref(), &c.expression));
                    }
                });
            }
            if !tbl.indexes.is_empty() {
                section(ui, t, "Indexes", |ui| {
                    for i in &tbl.indexes {
                        let named_by = |f: &&&Finding| {
                            matches!(&f.subject, Some(Subject::Index(n)) if *n == i.name)
                        };
                        let mut s = format!(
                            "{}{} ({})",
                            if i.unique { "unique " } else { "" },
                            i.name,
                            i.columns.join(", ")
                        );
                        if let Some(m) = &i.method {
                            s.push_str(&format!(" using {m}"));
                        }
                        if let Some(p) = &i.predicate {
                            s.push_str(&format!(" where {p}"));
                        }
                        marked_line(ui, t, &s, open.iter().filter(named_by));
                    }
                });
            }
            objects(ui, t, schema, table);
            if let Some(v) = &tbl.view_definition {
                ui.add_space(8.0);
                ui.collapsing("Definition", |ui| {
                    ui.label(RichText::new(v).font(fonts::mono(fonts::MONO_SIZE)));
                });
            }
        });
    (out, close)
}

/// The table's origin. Every file is a link that opens history at its
/// step and shows its row in the Migrations tab (R13). `commit` gives the
/// commit text of a unit (R15): a line under "Defined in", and the hover
/// text of each "Changed in" link.
fn origin_ui<'a>(
    ui: &mut Ui,
    t: &Tokens,
    origin: &Origin,
    commit: &dyn Fn(usize) -> Option<&'a str>,
    out: &mut Vec<UiAction>,
) {
    match origin {
        Origin::DefinedIn {
            unit,
            file,
            altered,
        } => {
            ui.horizontal(|ui| {
                // Cut ("…") rather than widen the panel past its width.
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                ui.spacing_mut().item_spacing.x = 6.0;
                let (r, _) = ui.allocate_exact_size(vec2(13.0, 13.0), Sense::hover());
                toolbar::paint_icon(ui.painter(), Icon::File, r, t.accent);
                let link =
                    egui::Link::new(RichText::new(defined_in(file)).color(t.accent).size(12.0));
                if ui.add(link).on_hover_text(OPEN_STEP_HOVER).clicked() {
                    out.push(UiAction::OpenHistory(*unit));
                }
            });
            if let Some(c) = commit(*unit) {
                ui.horizontal(|ui| {
                    ui.add_space(19.0);
                    ui.add(egui::Label::new(RichText::new(c).size(11.5).color(t.muted)).truncate())
                        .on_hover_text(COMMIT_HOVER);
                });
            }
            if !altered.is_empty() {
                const MAX: usize = 3;
                let more = altered.len().saturating_sub(MAX);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let muted = |s: &str| RichText::new(s).size(12.0).color(t.muted);
                    ui.label(muted("Changed in "));
                    for (i, (unit, file)) in altered.iter().take(MAX).enumerate() {
                        if i > 0 {
                            ui.label(muted(", "));
                        }
                        let link = egui::Link::new(RichText::new(file).color(t.accent).size(12.0));
                        let hover = match commit(*unit) {
                            Some(c) => format!("{OPEN_STEP_HOVER}\n{c}"),
                            None => OPEN_STEP_HOVER.to_string(),
                        };
                        if ui.add(link).on_hover_text(hover).clicked() {
                            out.push(UiAction::OpenHistory(*unit));
                        }
                    }
                    if more > 0 {
                        ui.label(muted(&format!(" and {more} more")));
                    }
                });
            }
        }
        Origin::NoSource => {
            ui.label(RichText::new(NO_MIGRATION_SOURCE).size(12.0).color(t.muted));
        }
        Origin::Pending => {
            // No spinner: the result repaints the window when it arrives.
            ui.label(RichText::new(SOURCE_PENDING).size(12.0).color(t.muted));
        }
        Origin::Unknown { failed } => {
            ui.label(RichText::new(SOURCE_UNKNOWN).size(12.0).color(t.muted))
                .on_hover_text(
                    "No migration file creates this table in a form SchemaHouse can read.",
                );
            if !failed.is_empty() {
                ui.label(RichText::new(FAILED_FILES).size(12.0).color(t.error));
                for f in failed {
                    ui.label(RichText::new(f).size(12.0).color(t.muted));
                }
            }
        }
    }
}

/// What the shown history step did to the table (R9), in the rebuild
/// diff preview's wording.
fn step_change_ui(ui: &mut Ui, t: &Tokens, change: &StepChange) {
    match change {
        StepChange::Created => {
            ui.add_space(10.0);
            ui.label(
                RichText::new(CREATED_IN_STEP)
                    .font(fonts::semibold(12.0))
                    .color(t.accent),
            );
            ui.add_space(8.0);
            toolbar::hairline(ui, t);
        }
        StepChange::Altered(lines) => section(ui, t, CHANGED_IN_STEP, |ui| {
            for l in lines {
                line(ui, l);
            }
        }),
        StepChange::Unchanged => {}
    }
}

/// A titled block followed by a hairline.
fn section(ui: &mut Ui, t: &Tokens, title: &str, add: impl FnOnce(&mut Ui)) {
    ui.add_space(10.0);
    ui.label(
        RichText::new(title)
            .font(fonts::semibold(12.0))
            .color(t.muted),
    );
    ui.add_space(2.0);
    add(ui);
    ui.add_space(8.0);
    toolbar::hairline(ui, t);
}

fn line(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(12.5)).wrap());
}

/// [`line`] after a severity mark per finding that names the row (R10).
fn marked_line<'a>(
    ui: &mut Ui,
    t: &Tokens,
    text: &str,
    findings: impl Iterator<Item = &'a &'a Finding>,
) {
    let mut findings = findings.peekable();
    if findings.peek().is_none() {
        line(ui, text);
        return;
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for f in findings {
            let (r, resp) = ui.allocate_exact_size(vec2(8.0, 16.0), Sense::hover());
            toolbar::paint_dot(ui.painter(), r.center(), severity_color(t, f.severity()));
            let label = row_mark_label(&f.message);
            resp.widget_info(|| WidgetInfo::labeled(Role::Image, true, &label));
            resp.on_hover_text(&f.message);
        }
        line(ui, text);
    });
}

/// The rows of the Findings section.
struct FindingsSection<'a> {
    t: &'a Tokens,
    dialect: Option<sh_model::Dialect>,
    /// The table is hidden on the canvas (part of the row labels, like the
    /// Checks tab's).
    hidden: bool,
    read_only: bool,
}

impl FindingsSection<'_> {
    /// One finding: a severity dot, the message and Suppress; Suppress
    /// opens the same inline reason field as the Checks tab.
    fn show(
        &self,
        ui: &mut Ui,
        f: &Finding,
        draft: &mut Option<SuppressDraft>,
        out: &mut Vec<UiAction>,
    ) {
        let t = self.t;
        let key = f.key();
        let editing = draft
            .as_ref()
            .is_some_and(|d| d.table == f.table && d.key == key);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (r, _) = ui.allocate_exact_size(vec2(8.0, 22.0), Sense::hover());
            toolbar::paint_dot(ui.painter(), r.center(), severity_color(t, f.severity()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if !editing {
                    let label = finding_label(f, self.dialect, self.hidden);
                    if edit_button(
                        ui,
                        t,
                        self.read_only,
                        FrameButton::icon(&suppress_label(&label), Icon::Close, 22.0),
                        "Suppress this finding: it describes an intended design",
                    ) {
                        *draft = Some(suppress_draft(f));
                    }
                }
                ui.add(egui::Label::new(RichText::new(&f.message).size(12.5)).wrap());
            });
        });
        if editing {
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                out.extend(reason_field(ui, draft, f));
            });
        }
    }
}

fn named(name: Option<&str>, rest: &str) -> String {
    match name {
        Some(n) => format!("{n}: {rest}"),
        None => rest.to_string(),
    }
}

/// Columns: key icon (primary key) or link icon (foreign key), the name,
/// and the type in mono with `?` when nullable. Defaults, identity,
/// generation and comments are in the hover text. Under each row, its
/// origin line (`sources`, one per column, R11) and the commit of the
/// migration that added it (`commits`, R15).
fn columns(
    ui: &mut Ui,
    t: &Tokens,
    tbl: &Table,
    sources: &[Option<ColumnSource>],
    commits: &[Option<&str>],
    out: &mut Vec<UiAction>,
) {
    section(ui, t, "Columns", |ui| {
        for ((c, source), commit) in tbl.columns.iter().zip(sources).zip(commits) {
            let pk = tbl.is_primary_key_column(&c.name);
            let fk = tbl.foreign_keys.iter().any(|f| f.columns.contains(&c.name));
            let resp = ui
                .horizontal(|ui| {
                    ui.set_min_height(22.0);
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                    let icon = if pk {
                        Some(key_icon(r.center(), Stroke::new(1.5, t.pk)))
                    } else if fk {
                        Some(link_icon(r.center(), Stroke::new(1.5, t.accent)))
                    } else {
                        None
                    };
                    if let Some(shapes) = icon {
                        ui.painter().extend(shapes);
                    }
                    let mut name = RichText::new(&c.name).font(if pk || fk {
                        fonts::semibold(fonts::BODY_SIZE)
                    } else {
                        fonts::regular(fonts::BODY_SIZE)
                    });
                    if c.generated.is_some() {
                        name = name.italics();
                    }
                    // The type on the right, then the name in what is left;
                    // both cut ("…") rather than widen the panel.
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        if c.nullable {
                            ui.label(
                                RichText::new("?")
                                    .font(fonts::semibold(12.0))
                                    .color(t.related),
                            );
                        }
                        ui.label(
                            RichText::new(&c.data_type)
                                .font(fonts::mono(11.5))
                                .color(t.muted),
                        );
                        ui.add_space(6.0);
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.label(name);
                        });
                    });
                })
                .response;
            let mut extra = Vec::new();
            extra.push(if c.nullable { "nullable" } else { "not null" }.to_string());
            if let Some(d) = &c.default {
                extra.push(format!("default {d}"));
            }
            if c.identity.is_some() {
                extra.push("identity".into());
            }
            if let Some(g) = &c.generated {
                extra.push(format!("generated {g}"));
            }
            let mut hover = extra.join(", ");
            if let Some(cm) = &c.comment {
                hover.push('\n');
                hover.push_str(cm);
            }
            resp.on_hover_text(hover);
            if let Some(source) = source {
                column_origin_ui(ui, t, &c.name, source, out);
            }
            if let Some(commit) = *commit {
                ui.horizontal(|ui| {
                    ui.add_space(20.0);
                    let label = column_link_label(&c.name, commit);
                    origin_part(ui, t, commit, &label, false, COMMIT_HOVER);
                });
            }
        }
    });
}

/// A column's origin line, muted and indented under its row; every file
/// is a link that opens history at its step (R11, R13).
fn column_origin_ui(
    ui: &mut Ui,
    t: &Tokens,
    column: &str,
    source: &ColumnSource,
    out: &mut Vec<UiAction>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(20.0);
        let muted = |s: &str| RichText::new(s).size(11.5).color(t.muted);
        match source {
            ColumnSource::Unknown => {
                origin_part(
                    ui,
                    t,
                    SOURCE_UNKNOWN,
                    &column_link_label(column, SOURCE_UNKNOWN),
                    false,
                    "No migration adds this column in a form SchemaHouse can read.",
                );
            }
            ColumnSource::Known(entries) => {
                for (i, e) in entries.iter().enumerate() {
                    if i > 0 {
                        ui.label(muted(" · "));
                    }
                    let text = e.shown(i == 0);
                    let label = column_link_label(column, &e.text());
                    if origin_part(ui, t, &text, &label, true, OPEN_STEP_HOVER).clicked() {
                        out.push(UiAction::OpenHistory(e.unit));
                    }
                    if let Some(n) = &e.note {
                        ui.label(muted(&format!(" {n}")));
                    }
                }
            }
        }
    });
}

/// One part of a column's origin line, painted with its own accessible
/// `label` (column names repeat file names on every row) and `hover`: a
/// link when `link`.
fn origin_part(
    ui: &mut Ui,
    t: &Tokens,
    text: &str,
    label: &str,
    link: bool,
    hover: &str,
) -> egui::Response {
    // No wider than the line ("…" when cut; a wrapping line moves a part
    // that does not fit to the next line), so a long file name never
    // widens the panel.
    let width = if ui.layout().main_wrap {
        ui.max_rect().width()
    } else {
        ui.available_width()
    };
    let galley = super::sidebar::elided(ui, text, fonts::regular(11.5), t.muted, width);
    let sense = if link { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(galley.size(), sense);
    let role = if link { Role::Link } else { Role::Label };
    resp.widget_info(|| WidgetInfo::labeled(role, true, label));
    let hot = link && (resp.hovered() || resp.has_focus());
    let ink = if hot { t.accent } else { t.muted };
    if ui.is_rect_visible(rect) {
        ui.painter()
            .galley_with_override_text_color(rect.min, galley, ink);
        if hot {
            ui.painter().line_segment(
                [rect.left_bottom(), rect.right_bottom()],
                Stroke::new(1.0, ink),
            );
        }
    }
    let resp = resp.on_hover_text(hover);
    if link {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Primary key, unique constraints and foreign keys. A foreign key that
/// one of the `open` findings names carries its mark.
fn keys(ui: &mut Ui, t: &Tokens, tbl: &Table, open: &[&Finding]) {
    if tbl.primary_key.is_none() && tbl.unique_constraints.is_empty() && tbl.foreign_keys.is_empty()
    {
        return;
    }
    section(ui, t, "Keys", |ui| {
        if let Some(pk) = &tbl.primary_key {
            line(
                ui,
                &named(
                    pk.name.as_deref(),
                    &format!("primary key ({})", pk.columns.join(", ")),
                ),
            );
        }
        for u in &tbl.unique_constraints {
            line(
                ui,
                &named(
                    u.name.as_deref(),
                    &format!("unique ({})", u.columns.join(", ")),
                ),
            );
        }
        for fk in &tbl.foreign_keys {
            let mut s = format!(
                "({}) → {} ({})",
                fk.columns.join(", "),
                fk.referenced_table,
                fk.referenced_columns.join(", ")
            );
            match fk.on_delete {
                FkAction::Cascade => s.push_str(", on delete cascade"),
                FkAction::SetNull => s.push_str(", on delete set null"),
                FkAction::SetDefault => s.push_str(", on delete set default"),
                FkAction::Restrict => s.push_str(", on delete restrict"),
                FkAction::NoAction => {}
            }
            let named_by = |f: &&&Finding| {
                matches!(&f.subject, Some(Subject::ForeignKey { columns, referenced_table })
                    if *columns == fk.columns && *referenced_table == fk.referenced_table)
            };
            marked_line(
                ui,
                t,
                &named(fk.name.as_deref(), &s),
                open.iter().filter(named_by),
            );
        }
    });
}

/// Triggers, then every other object attached to the table that the
/// diagram does not draw (partitions, policies, ...).
fn objects(ui: &mut Ui, t: &Tokens, schema: &SchemaModel, table: &QualifiedName) {
    let (triggers, others): (Vec<_>, Vec<_>) = schema
        .unrepresented_for(table)
        .partition(|o| o.kind == "trigger");
    if !triggers.is_empty() {
        section(ui, t, "Triggers", |ui| {
            for o in triggers {
                ui.add(egui::Label::new(RichText::new(&o.name).size(12.5)).wrap())
                    .on_hover_text(o.detail.clone().unwrap_or_default());
            }
        });
    }
    if !others.is_empty() {
        section(
            ui,
            t,
            &format!("Unrepresented objects ({})", others.len()),
            |ui| {
                for o in others {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{} {}", o.kind, o.name)).size(12.5),
                        )
                        .wrap(),
                    )
                    .on_hover_text(o.detail.clone().unwrap_or_default());
                }
            },
        );
    }
}
