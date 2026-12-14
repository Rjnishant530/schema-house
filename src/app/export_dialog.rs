//! Export dialog (R19, KTD14): SVG, PNG (1x/2x/4x,
//! transparent or with the theme's background), SQL, DBML and the HTML
//! viewer, for the whole
//! diagram, the canvas selection or the shown focus, path or viewpoint, in
//! the light or dark export theme. Files are written off the UI thread;
//! errors are shown inline.
//!
//! - Scope (focus-views U10, R11): SVG and PNG draw the whole diagram, the
//!   selected tables, or the current canvas ([`ExportScope`]). The current
//!   canvas is offered only on a focus, path or viewpoint canvas, labelled
//!   with the canvas header's name and preselected there; it exports the
//!   canvas's projection (`sh_model::viewpoint::project`: its tables at
//!   its positions, no areas or canvas notes). Selected tables on such a
//!   canvas export that projection filtered to the selection. SQL, DBML
//!   and HTML ignore the scope and are always the whole diagram.
//! - PNG size is pre-checked with `sh_export::png_dimensions` against
//!   `MAX_PNG_DIMENSION` (on a blocking thread, re-run when the inputs,
//!   scope and shown canvas included, change); an oversized export is
//!   blocked with the reason.
//! - SQL for the project's own dialect is deterministic (`export_sql`);
//!   another dialect goes through AI: "Convert with AI…" closes the dialog
//!   and opens Ask AI with that target chosen (`UiAction::AiExportDdl`),
//!   where Send asks for consent, runs it, and shows the result for Copy /
//!   "Save as…" only (see `ai_panel/`).
//! - DBML (KTD8 of the DBML plan) is `sh_dbml::emit` of the whole schema
//!   with the diagram's colours, areas and notes, in the workspace's
//!   dialect (PostgreSQL when it has none).
//! - HTML (viewer/CLI plan, R14) is the interactive viewer of the whole
//!   diagram (`sh_export::export_html`): no scope and no theme (the viewer
//!   follows the system theme). Its header names the project, the dialect
//!   and, for a migrations project, the build information mapped from the
//!   workspace's status by `sh_pipeline::build_info`, as the CLI's
//!   committed view maps it; a DBML document or pasted SQL shows only the
//!   title and dialect. Not offered in review mode.
//!
//! - Review mode (migration review U10, R23): during a schema review the
//!   dialog exports the review image (`sh_review::review_svg` /
//!   `review_png`) as SVG or PNG only. Its scope is "Changed tables and
//!   neighbours" (the default) or "Whole diagram" ([`ImageScope`]), drawn
//!   from the review scene with "changed only" ignored (KTD17); theme,
//!   scale, background and the PNG size check work as above. Exporting
//!   waits for the review's staleness check (R8).
//!
//! The bytes of every format come from `sh_pipeline::export_bytes`
//! (viewer/CLI KTD7), the function `schemahouse-cli export` calls with the
//! committed view, so both write the same bytes for the same inputs (R15).
//!
//! The "Export…" command (`UiAction::OpenExport`) calls [`ExportDialog::open`]
//! ([`ExportDialog::open_review`] in a review); [`ExportDialog::ui`] draws it
//! each frame with the canvas selection.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{self, RichText};
use sh_export::{ExportError, MAX_PNG_DIMENSION, PngScale, SvgOptions, Theme};
use sh_model::viewpoint::Projection;
use sh_model::{DiagramDoc, Dialect, QualifiedName, SchemaModel};
pub use sh_pipeline::ExportFormat;
use sh_pipeline::{ExportFailure, ExportInput, ExportOptions};
use sh_review::ImageScope;

use super::actions::UiAction;
use super::events::AppEvent;
use super::review::export::{SCOPE_CHANGED, SCOPE_WHOLE};
use super::state::AppState;

/// What "SQL in another dialect" does.
pub const AI_CONVERT_NOTE: &str = "Opens Ask AI to convert the SQL with your AI CLI. The result \
     is shown for copying or saving; it is never run or saved automatically.";

/// What the HTML format writes (shown in place of the scope and theme).
pub const HTML_NOTE: &str = "An interactive viewer of the whole diagram in one offline HTML \
     file: search, table details and links to tables. It follows the system's light or dark \
     theme.";

/// What SVG and PNG draw (R11). SQL, DBML and HTML always export the whole
/// diagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ExportScope {
    #[default]
    Whole,
    /// The canvas selection; on a focus, path or viewpoint canvas, at that
    /// canvas's positions.
    Selection,
    /// The shown focus, path or viewpoint (offered only there).
    Canvas,
}

impl ExportScope {
    /// The scope that applies: "Current canvas" only on a subset canvas,
    /// "Selected tables" only with a selection (otherwise the default of
    /// the canvas shown).
    fn effective(self, subset: bool, has_selection: bool) -> ExportScope {
        match self {
            ExportScope::Selection if has_selection => ExportScope::Selection,
            ExportScope::Selection | ExportScope::Canvas if subset => ExportScope::Canvas,
            _ => ExportScope::Whole,
        }
    }
}

/// The PNG size for the current options (`result` is `None` while the
/// check runs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeCheck {
    pub key: u64,
    pub result: Option<Result<(u32, u32), String>>,
}

/// Results of export jobs, sent as `AppEvent::Export`.
#[derive(Debug)]
pub enum ExportEvent {
    Size {
        key: u64,
        result: Result<(u32, u32), String>,
    },
    Written {
        result: Result<PathBuf, String>,
    },
}

#[derive(Debug, Default)]
pub struct ExportDialog {
    pub open: bool,
    pub format: ExportFormat,
    pub scale: PngScale,
    pub transparent: bool,
    /// Export theme (defaults to the app's theme when the dialog opens).
    pub dark: bool,
    /// What SVG and PNG draw (SQL, DBML and HTML are always the whole
    /// diagram).
    pub scope: ExportScope,
    /// What the review image draws (review mode).
    pub review_scope: ImageScope,
    /// SQL target dialect; `None` = the project's own (deterministic).
    pub sql_dialect: Option<Dialect>,
    /// The last failure, shown inline.
    pub error: Option<String>,
    /// A file is being written.
    pub busy: bool,
    pub size: Option<SizeCheck>,
    fresh: bool,
    /// `(selection version, hash of the selected names)`: the selection is
    /// hashed again only when the canvas reports a new version.
    selection_hash: Option<(u64, u64)>,
}

impl ExportDialog {
    /// Opens the dialog. On a focus, path or viewpoint canvas (`subset`)
    /// the current canvas is preselected; elsewhere it is not offered.
    pub fn open(&mut self, subset: bool) {
        self.open = true;
        if subset {
            self.scope = ExportScope::Canvas;
        } else if self.scope == ExportScope::Canvas {
            self.scope = ExportScope::Whole;
        }
        self.fresh = true;
        self.error = None;
    }

    /// Opens the dialog in review mode: SVG or PNG of the review image.
    pub fn open_review(&mut self) {
        self.open = true;
        if !matches!(self.format, ExportFormat::Svg | ExportFormat::Png) {
            self.format = ExportFormat::Svg;
        }
        self.fresh = true;
        self.error = None;
    }

    /// The export theme chosen.
    fn theme(&self) -> Theme {
        if self.dark { Theme::Dark } else { Theme::Light }
    }

    /// The chosen theme, scale and background, drawing `selection`; the
    /// viewer's footer names the app's version.
    fn options(&self, selection: Option<BTreeSet<QualifiedName>>) -> ExportOptions {
        ExportOptions {
            theme: self.theme(),
            scale: self.scale,
            transparent: self.transparent,
            selection,
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }

    /// Draws the dialog. `selection` is the canvas selection (for "selected
    /// tables only") and `selection_version` its
    /// [`crate::canvas::Canvas::selection_version`].
    pub fn ui(
        ctx: &egui::Context,
        state: &mut AppState,
        selection: &BTreeSet<QualifiedName>,
        selection_version: u64,
    ) {
        if !state.export.open {
            return;
        }
        if state.export.fresh {
            state.export.fresh = false;
            state.export.dark = ctx.theme() == egui::Theme::Dark;
        }
        let review = state.in_review();
        let review_blocked = state.review_output_reason().filter(|_| review);
        let subset = !state.surface_is_whole();
        state.export.scope = state.export.scope.effective(subset, !selection.is_empty());
        let canvas_label = subset.then(|| format!("Current canvas: {}", state.surface_title()));
        Self::check_size_with(state, selection, Some(selection_version));
        let own = state
            .workspace
            .as_ref()
            .and_then(|w| w.doc.as_ref())
            .and_then(|d| d.source.dialect);
        let mut open = true;
        let mut go = false;
        let d = &mut state.export;
        egui::Window::new("Export")
            .id(egui::Id::unique("sh-export"))
            .open(&mut open)
            .resizable(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Format");
                    ui.radio_value(&mut d.format, ExportFormat::Svg, "SVG");
                    ui.radio_value(&mut d.format, ExportFormat::Png, "PNG");
                    if !review {
                        ui.radio_value(&mut d.format, ExportFormat::Sql, "SQL");
                        ui.radio_value(&mut d.format, ExportFormat::Dbml, "DBML");
                        ui.radio_value(&mut d.format, ExportFormat::Html, "HTML");
                    }
                });
                let mut ai_needed = false;
                if review {
                    ui.horizontal(|ui| {
                        ui.label("Content");
                        ui.radio_value(
                            &mut d.review_scope,
                            ImageScope::ChangedAndNeighbours,
                            SCOPE_CHANGED,
                        );
                        ui.radio_value(&mut d.review_scope, ImageScope::Whole, SCOPE_WHOLE);
                    });
                } else if d.format == ExportFormat::Sql {
                    ai_needed = sql_options(ui, d, own);
                    if ai_needed {
                        ui.label(AI_CONVERT_NOTE);
                    }
                } else if d.format == ExportFormat::Dbml {
                    ui.label(
                        RichText::new("The whole schema with table colours, areas and notes.")
                            .weak(),
                    );
                } else if d.format == ExportFormat::Html {
                    ui.label(RichText::new(HTML_NOTE).weak());
                } else {
                    ui.horizontal(|ui| {
                        ui.label("Content");
                        if let Some(label) = canvas_label {
                            ui.radio_value(&mut d.scope, ExportScope::Canvas, label);
                        }
                        ui.radio_value(&mut d.scope, ExportScope::Whole, "Whole diagram");
                        ui.add_enabled_ui(!selection.is_empty(), |ui| {
                            ui.radio_value(
                                &mut d.scope,
                                ExportScope::Selection,
                                format!("Selected tables ({})", selection.len()),
                            )
                        })
                        .response
                        .on_disabled_hover_text("Select tables on the canvas first.");
                    });
                }
                // SVG and PNG, and the review image, take a theme.
                if review || matches!(d.format, ExportFormat::Svg | ExportFormat::Png) {
                    ui.horizontal(|ui| {
                        ui.label("Theme");
                        ui.radio_value(&mut d.dark, false, "Light");
                        ui.radio_value(&mut d.dark, true, "Dark");
                    });
                }
                let mut blocked = false;
                if d.format == ExportFormat::Png {
                    ui.horizontal(|ui| {
                        ui.label("Scale");
                        ui.radio_value(&mut d.scale, PngScale::X1, "1x");
                        ui.radio_value(&mut d.scale, PngScale::X2, "2x");
                        ui.radio_value(&mut d.scale, PngScale::X4, "4x");
                    });
                    ui.checkbox(&mut d.transparent, "Transparent background");
                    match d.size.as_ref().and_then(|s| s.result.as_ref()) {
                        None => {
                            ui.label(RichText::new("Measuring…").weak());
                        }
                        Some(Ok((w, h))) => {
                            ui.label(
                                RichText::new(format!(
                                    "{w} × {h} px (limit {MAX_PNG_DIMENSION} px per side)"
                                ))
                                .weak(),
                            );
                        }
                        Some(Err(e)) => {
                            blocked = true;
                            ui.label(RichText::new(e).color(ui.visuals().error_fg_color));
                        }
                    }
                }
                if let Some(e) = &d.error {
                    ui.label(RichText::new(e).color(ui.visuals().error_fg_color));
                }
                if let Some(reason) = review_blocked {
                    blocked = true;
                    ui.label(RichText::new(reason).weak());
                }
                ui.add_space(6.0);
                let label = if ai_needed {
                    "Convert with AI…"
                } else {
                    "Export…"
                };
                let enabled = !d.busy && !blocked;
                ui.horizontal(|ui| {
                    go = ui.add_enabled(enabled, egui::Button::new(label)).clicked();
                    if d.busy {
                        ui.spinner();
                    }
                });
            });
        if !open {
            state.export.open = false;
        }
        if go {
            Self::export(state, selection);
        }
    }

    /// Starts the PNG size check when the inputs changed (PNG format only).
    pub fn check_size(state: &mut AppState, selection: &BTreeSet<QualifiedName>) {
        Self::check_size_with(state, selection, None);
    }

    /// [`ExportDialog::check_size`]; with a `selection_version` the
    /// selection is re-hashed only when the version changes (the dialog
    /// calls this every frame while open).
    fn check_size_with(
        state: &mut AppState,
        selection: &BTreeSet<QualifiedName>,
        selection_version: Option<u64>,
    ) {
        if state.export.format != ExportFormat::Png {
            return;
        }
        if state.in_review() {
            Self::check_review_size(state);
            return;
        }
        let Some(Scoped {
            scope,
            generation,
            selected,
            ..
        }) = scoped(state, selection)
        else {
            return;
        };
        let d = &mut state.export;
        let mut h = DefaultHasher::new();
        scope.hash(&mut h);
        generation.hash(&mut h);
        d.scale.factor().hash(&mut h);
        if selected {
            let names = match (selection_version, d.selection_hash) {
                (Some(v), Some((cached_v, hash))) if v == cached_v => hash,
                _ => {
                    let mut sh = DefaultHasher::new();
                    for q in selection {
                        q.schema.hash(&mut sh);
                        q.name.hash(&mut sh);
                    }
                    let hash = sh.finish();
                    d.selection_hash = selection_version.map(|v| (v, hash));
                    hash
                }
            };
            names.hash(&mut h);
        }
        let key = h.finish();
        if d.size.as_ref().is_some_and(|s| s.key == key) {
            return;
        }
        let scale = d.scale;
        let Some(Drawn {
            schema,
            doc,
            selection,
        }) = drawn(state, selection)
        else {
            return;
        };
        let opts = SvgOptions {
            selection,
            ..SvgOptions::default()
        };
        state.export.size = Some(SizeCheck { key, result: None });
        let tx = state.sender();
        state.services.runtime.spawn_blocking(move || {
            let svg = sh_export::export_svg(&schema, &doc, &opts);
            let result = sh_export::png_dimensions(&svg, scale).map_err(png_error);
            tx.send(AppEvent::Export(ExportEvent::Size { key, result }));
        });
    }

    /// "Export…": asks for a file and writes it off the UI thread (SQL for
    /// another dialect starts the AI conversion instead).
    pub fn export(state: &mut AppState, selection: &BTreeSet<QualifiedName>) {
        if state.export.busy {
            return;
        }
        if state.in_review() {
            Self::export_review(state);
            return;
        }
        let Some(ws) = state.workspace.as_ref() else {
            return;
        };
        let Some((whole_schema, whole_doc)) = ws.diagram() else {
            state.export.error = Some("Nothing to export yet.".into());
            return;
        };
        let own = whole_doc.source.dialect;
        let title = ws.title();
        let title = title
            .strip_suffix(sh_project::SCRATCH_SUFFIX)
            .map(str::to_string)
            .unwrap_or(title);
        let dialect = ws.dialect();
        // A migrations project's viewer header; DBML documents and pasted
        // SQL have no migrations.
        let build = ws
            .project()
            .map(|p| sh_pipeline::build_info(&p.project, &p.status));
        let d = &state.export;
        let format = d.format;
        match format {
            ExportFormat::Png => {
                if let Some(Some(Err(e))) = d.size.as_ref().map(|s| &s.result) {
                    state.export.error = Some(e.clone());
                    return;
                }
            }
            ExportFormat::Sql => {
                let Some(target) = d.sql_dialect.or(own) else {
                    state.export.error = Some("The project has no dialect yet.".into());
                    return;
                };
                if Some(target) != own {
                    // Ask AI takes over: the panel shows availability,
                    // consent, progress and the result.
                    state.export.error = None;
                    state.export.open = false;
                    state.dispatch(UiAction::AiExportDdl(target));
                    return;
                }
            }
            ExportFormat::Svg | ExportFormat::Dbml | ExportFormat::Html => {}
        }
        // SVG and PNG draw the scope; SQL, DBML and HTML are the whole
        // diagram.
        let (schema, doc, export_selection) = match format {
            ExportFormat::Svg | ExportFormat::Png => {
                let Some(drawn) = drawn(state, selection) else {
                    return;
                };
                (drawn.schema, drawn.doc, drawn.selection)
            }
            ExportFormat::Sql | ExportFormat::Dbml | ExportFormat::Html => {
                (whole_schema.clone(), whole_doc.clone(), None)
            }
        };
        let name = format!("{title}.{}", format.extension());
        let Some(path) =
            state
                .services
                .dialogs
                .save_file("Export diagram", &name, format.extension())
        else {
            return;
        };
        let d = &mut state.export;
        d.busy = true;
        d.error = None;
        let options = d.options(export_selection);
        let tx = state.sender();
        state.services.runtime.spawn_blocking(move || {
            let input = ExportInput {
                schema: &schema,
                doc: &doc,
                title: &title,
                dialect,
                build,
            };
            let bytes = sh_pipeline::export_bytes(&input, format, &options).map_err(export_error);
            let result = bytes.and_then(|b| write_file(path, b));
            tx.send(AppEvent::Export(ExportEvent::Written { result }));
        });
    }
}

/// Review mode (migration review U10, R23).
impl ExportDialog {
    /// The PNG size check for the review image: keyed on the review's view
    /// generation, the scope and the scale.
    fn check_review_size(state: &mut AppState) {
        let Some(generation) = state
            .review_session()
            .and_then(|r| r.comparison())
            .map(|c| c.view_generation())
        else {
            return;
        };
        let d = &state.export;
        let scope = d.review_scope;
        let scale = d.scale;
        let mut h = DefaultHasher::new();
        "review".hash(&mut h);
        generation.hash(&mut h);
        (scope == ImageScope::Whole).hash(&mut h);
        scale.factor().hash(&mut h);
        let key = h.finish();
        if d.size.as_ref().is_some_and(|s| s.key == key) {
            return;
        }
        let Some(review) = state
            .workspace
            .as_ref()
            .and_then(|w| w.shown_review())
            .cloned()
        else {
            return;
        };
        state.export.size = Some(SizeCheck { key, result: None });
        let tx = state.sender();
        state.services.runtime.spawn_blocking(move || {
            let svg = sh_review::review_svg(&review, scope, &SvgOptions::default());
            let result = sh_export::png_dimensions(&svg, scale).map_err(png_error);
            tx.send(AppEvent::Export(ExportEvent::Size { key, result }));
        });
    }

    /// "Export…" in review mode: the review image as SVG or PNG, written
    /// off the UI thread. Refused while the review can't be exported and
    /// for an oversized PNG, before a file is asked for.
    fn export_review(state: &mut AppState) {
        if let Some(reason) = state.review_output_reason() {
            state.export.error = Some(reason.into());
            return;
        }
        let d = &state.export;
        let format = d.format;
        if !matches!(format, ExportFormat::Svg | ExportFormat::Png) {
            return;
        }
        if format == ExportFormat::Png
            && let Some(Some(Err(e))) = d.size.as_ref().map(|s| &s.result)
        {
            state.export.error = Some(e.clone());
            return;
        }
        let Some(ws) = state.workspace.as_ref() else {
            return;
        };
        let Some(review) = ws.shown_review().cloned() else {
            return;
        };
        let title = ws.title();
        let name = format!("{title}-review.{}", format.extension());
        let Some(path) =
            state
                .services
                .dialogs
                .save_file("Export review image", &name, format.extension())
        else {
            return;
        };
        let d = &mut state.export;
        d.busy = true;
        d.error = None;
        let scope = d.review_scope;
        let options = d.options(None);
        let (svg_opts, png_opts) = (options.svg_options(), options.png_options());
        let tx = state.sender();
        state.services.runtime.spawn_blocking(move || {
            let bytes = match format {
                ExportFormat::Png => {
                    sh_review::review_png(&review, scope, &svg_opts, &png_opts).map_err(png_error)
                }
                _ => Ok(sh_review::review_svg(&review, scope, &svg_opts).into_bytes()),
            };
            let result = bytes.and_then(|b| write_file(path, b));
            tx.send(AppEvent::Export(ExportEvent::Written { result }));
        });
    }
}

impl AppState {
    pub(crate) fn on_export_event(&mut self, event: ExportEvent) {
        match event {
            ExportEvent::Size { key, result } => {
                if let Some(s) = self.export.size.as_mut().filter(|s| s.key == key) {
                    s.result = Some(result);
                }
            }
            ExportEvent::Written { result } => {
                self.export.busy = false;
                match result {
                    Ok(p) => {
                        self.export.open = false;
                        self.toast(format!("Exported {}", p.display()));
                    }
                    Err(e) => self.export.error = Some(e),
                }
            }
        }
    }
}

/// What SVG and PNG draw for the dialog's scope.
struct Drawn {
    schema: SchemaModel,
    doc: DiagramDoc,
    /// The tables to keep, for "Selected tables".
    selection: Option<BTreeSet<QualifiedName>>,
}

/// Where [`Drawn`] comes from, before anything is copied (the size check
/// keys on it every frame).
struct Scoped<'a> {
    scope: ExportScope,
    /// Changes whenever the drawn schema or document does: the workspace
    /// generation, or the subset canvas's projection generation.
    generation: u64,
    source: Source<'a>,
    /// "Selected tables" applies.
    selected: bool,
}

enum Source<'a> {
    Canvas(Arc<Projection>),
    Whole(&'a SchemaModel, &'a DiagramDoc),
}

/// The scope and source of the diagram SVG and PNG draw (R11): the whole
/// diagram, or the shown focus, path or viewpoint's projection.
fn scoped<'a>(state: &'a AppState, selection: &BTreeSet<QualifiedName>) -> Option<Scoped<'a>> {
    let ws = state.workspace.as_ref()?;
    let view = ws.surface_view();
    let scope = state
        .export
        .scope
        .effective(view.is_some(), !selection.is_empty());
    let selected = scope == ExportScope::Selection;
    Some(match view.filter(|_| scope != ExportScope::Whole) {
        Some(view) => Scoped {
            scope,
            generation: view.generation,
            source: Source::Canvas(view.projection),
            selected,
        },
        None => {
            let (schema, doc) = ws.diagram()?;
            Scoped {
                scope,
                generation: ws.generation,
                source: Source::Whole(schema, doc),
                selected,
            }
        }
    })
}

/// The diagram SVG and PNG draw: [`scoped`], filtered to `selection` when
/// "Selected tables" applies.
fn drawn(state: &AppState, selection: &BTreeSet<QualifiedName>) -> Option<Drawn> {
    let s = scoped(state, selection)?;
    let (schema, doc) = match &s.source {
        Source::Canvas(p) => (p.schema.clone(), p.doc.clone()),
        Source::Whole(schema, doc) => ((*schema).clone(), (*doc).clone()),
    };
    Some(Drawn {
        schema,
        doc,
        selection: s.selected.then(|| selection.clone()),
    })
}

/// Writes an export to `path`; the error names the file.
pub(crate) fn write_file(path: PathBuf, bytes: impl AsRef<[u8]>) -> Result<PathBuf, String> {
    std::fs::write(&path, bytes)
        .map(|()| path.clone())
        .map_err(|e| format!("Could not write {}: {e}", path.display()))
}

fn export_error(e: ExportFailure) -> String {
    match e {
        ExportFailure::Png(e) => png_error(e),
        e => e.to_string(),
    }
}

fn png_error(e: ExportError) -> String {
    match e {
        ExportError::TooLarge { .. } => format!("PNG too large: {e}"),
        e => format!("PNG export failed: {e}"),
    }
}

/// The SQL dialect picker. Returns whether the chosen dialect needs AI.
fn sql_options(ui: &mut egui::Ui, d: &mut ExportDialog, own: Option<Dialect>) -> bool {
    let current = d.sql_dialect.or(own);
    ui.horizontal(|ui| {
        ui.label("Dialect");
        egui::ComboBox::from_id_salt("export-sql-dialect")
            .selected_text(current.map_or("—", Dialect::display_name))
            .show_ui(ui, |ui| {
                for dl in Dialect::ALL {
                    let text = if Some(dl) == own {
                        format!("{} (project)", dl.display_name())
                    } else {
                        format!("{} (via AI)", dl.display_name())
                    };
                    if ui.selectable_label(current == Some(dl), text).clicked() {
                        d.sql_dialect = (Some(dl) != own).then_some(dl);
                    }
                }
            });
    });
    let ai = current.is_some() && current != own;
    if !ai {
        ui.label(
            RichText::new("Deterministic SQL for the project's dialect (the whole schema).").weak(),
        );
    }
    ai
}
