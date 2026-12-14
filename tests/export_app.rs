//! U16 app side: the export dialog writes SVG / PNG / SQL through scripted
//! file dialogs, honors "selected tables only", blocks oversized PNGs with
//! a clear message, and routes other SQL dialects to AI. Focus-views U10
//! (R11): on a focus, path or viewpoint canvas, SVG and PNG also offer the
//! current canvas (the projection), preselected there. Viewer/CLI
//! (R15, KTD7): the dialog's bytes come from `sh_pipeline::export_bytes`,
//! and for an opened project equal what `schemahouse-cli export` writes
//! from the committed view. Viewer/CLI (R14, R15): HTML is the viewer
//! of the whole diagram, with the same bytes as the CLI's committed-view
//! export; a DBML document or pasted SQL gets a title-and-dialect header.

mod support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use schemahouse::app::actions::UiAction;
use schemahouse::app::canvas_surface::PathSettings;
use schemahouse::app::export_dialog::{ExportDialog, ExportFormat, ExportScope};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{RecordingBuildRunner, ScriptedDialogs, Services};
use schemahouse::app::state::{AppState, Source, Workspace};
use sh_engine::EngineStatus;
use sh_export::PngScale;
use sh_model::viewpoint::project;
use sh_model::{
    Area, Column, DiagramDoc, Dialect, ForeignKey, Note, QualifiedName, SchemaModel, Table,
    TableLayout, Viewpoint, ViewpointTable,
};
use sh_project::ScratchSession;

const WAIT: Duration = Duration::from_secs(60);

/// The version the viewer's footer names: the app's package version.
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn schema() -> SchemaModel {
    let mut s = SchemaModel::new();
    for n in ["alpha_table", "beta_table"] {
        let mut t = Table::new(qn(n));
        t.columns.push(Column::new("id", "integer"));
        s.insert_table(t);
    }
    s
}

fn doc(beta_x: i32) -> DiagramDoc {
    let mut d = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    d.tables.insert(qn("alpha_table"), TableLayout::at(0, 0));
    d.tables
        .insert(qn("beta_table"), TableLayout::at(beta_x, 0));
    d
}

struct Env {
    _rt: tokio::runtime::Runtime,
    tmp: tempfile::TempDir,
    state: AppState,
}

fn env(beta_x: i32) -> Env {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let services = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "test".into(),
        },
        Arc::new(RecordingBuildRunner::default()),
    );
    let mut state = AppState::new(services, Prefs::default());
    let mut ws = Workspace::new(Source::Scratch(Box::new(ScratchSession {
        path: tmp.path().join("shop.schemahouse.toml"),
        doc: doc(beta_x),
    })));
    ws.schema = Some(schema());
    ws.doc = Some(doc(beta_x));
    state.workspace = Some(ws);
    state.dispatch(UiAction::OpenExport);
    Env {
        _rt: rt,
        tmp,
        state,
    }
}

fn script_save(s: &mut AppState, path: &Path) {
    s.services.dialogs = Box::new(ScriptedDialogs {
        saves: Mutex::new(vec![path.to_path_buf()].into()),
        ..Default::default()
    });
}

fn export_to(s: &mut AppState, path: &Path, selection: &BTreeSet<QualifiedName>) {
    script_save(s, path);
    ExportDialog::export(s, selection);
    assert!(s.export.busy, "export started: {:?}", s.export.error);
    assert!(s.run_until(WAIT, |s| !s.export.busy));
    assert_eq!(s.export.error, None);
    assert!(!s.export.open, "a successful export closes the dialog");
    assert!(s.toasts.iter().any(|t| t.text.starts_with("Exported")));
}

fn png_size(bytes: &[u8]) -> (u32, u32) {
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    (w, h)
}

#[test]
fn svg_whole_diagram_and_selection() {
    let mut e = env(400);
    let none = BTreeSet::new();
    let out: PathBuf = e.tmp.path().join("diagram.svg");
    e.state.export.format = ExportFormat::Svg;
    export_to(&mut e.state, &out, &none);
    let svg = std::fs::read_to_string(&out).unwrap();
    assert!(svg.starts_with("<svg") || svg.starts_with("<?xml"));
    assert!(svg.contains("alpha_table") && svg.contains("beta_table"));

    let sel: BTreeSet<_> = [qn("beta_table")].into();
    let out2 = e.tmp.path().join("selection.svg");
    e.state.dispatch(UiAction::OpenExport);
    e.state.export.scope = ExportScope::Selection;
    export_to(&mut e.state, &out2, &sel);
    let svg = std::fs::read_to_string(&out2).unwrap();
    assert!(svg.contains("beta_table") && !svg.contains("alpha_table"));
}

#[test]
fn png_scales_and_transparency() {
    let mut e = env(400);
    let none = BTreeSet::new();
    e.state.export.format = ExportFormat::Png;

    let one = e.tmp.path().join("one.png");
    e.state.export.scale = PngScale::X1;
    export_to(&mut e.state, &one, &none);
    let two = e.tmp.path().join("two.png");
    e.state.dispatch(UiAction::OpenExport);
    e.state.export.scale = PngScale::X2;
    e.state.export.transparent = true;
    export_to(&mut e.state, &two, &none);

    let (w1, h1) = png_size(&std::fs::read(&one).unwrap());
    let (w2, h2) = png_size(&std::fs::read(&two).unwrap());
    assert_eq!((w2, h2), (w1 * 2, h1 * 2));
}

#[test]
fn sql_for_the_project_dialect_is_deterministic() {
    let mut e = env(400);
    e.state.export.format = ExportFormat::Sql;
    let out = e.tmp.path().join("schema.sql");
    export_to(&mut e.state, &out, &BTreeSet::new());
    let sql = std::fs::read_to_string(&out).unwrap();
    let expected = sh_export::export_sql(&schema(), Dialect::PostgreSql);
    assert_eq!(sql, expected);
    assert!(sql.contains("CREATE TABLE"));
}

#[test]
fn oversized_png_is_blocked_with_a_clear_message() {
    // Two tables 1,000,000 units apart: ~1M px wide at 1x.
    let mut e = env(1_000_000);
    let none = BTreeSet::new();
    let s = &mut e.state;
    s.export.format = ExportFormat::Png;
    ExportDialog::check_size(s, &none);
    assert!(s.run_until(WAIT, |s| {
        s.export.size.as_ref().is_some_and(|c| c.result.is_some())
    }));
    let msg = s
        .export
        .size
        .as_ref()
        .unwrap()
        .result
        .clone()
        .unwrap()
        .unwrap_err();
    assert!(msg.contains("PNG too large"), "{msg}");
    assert!(msg.contains("16384"), "{msg}");

    let out = e.tmp.path().join("huge.png");
    script_save(s, &out);
    ExportDialog::export(s, &none);
    assert!(!s.export.busy, "blocked before asking for a file");
    assert_eq!(s.export.error.as_deref(), Some(msg.as_str()));
    assert!(!out.exists());
    // The file dialog was not consumed.
    assert!(
        s.services
            .dialogs
            .save_file("x", "y", "png")
            .is_some_and(|p| p == out)
    );

    // A selection that fits is allowed.
    let sel: BTreeSet<_> = [qn("alpha_table")].into();
    s.export.scope = ExportScope::Selection;
    s.export.error = None;
    ExportDialog::check_size(s, &sel);
    assert!(s.run_until(WAIT, |s| {
        s.export.size.as_ref().is_some_and(|c| c.result.is_some())
    }));
    assert!(
        s.export
            .size
            .as_ref()
            .unwrap()
            .result
            .clone()
            .unwrap()
            .is_ok()
    );
}

#[test]
fn sql_for_another_dialect_goes_through_ai() {
    let mut e = env(400);
    let s = &mut e.state;
    s.export.format = ExportFormat::Sql;
    s.export.sql_dialect = Some(Dialect::MySql);
    let out = e.tmp.path().join("other.sql");
    script_save(s, &out);
    ExportDialog::export(s, &BTreeSet::new());
    assert!(!s.export.busy, "no deterministic file for another dialect");
    assert_eq!(
        s.action_log().last(),
        Some(&UiAction::AiExportDdl(Dialect::MySql))
    );
    // Ask AI takes over with the target chosen; the export dialog closes.
    assert!(!s.export.open);
    assert_eq!(s.right_panel, schemahouse::app::RightPanel::Ai);
    assert_eq!(s.ai_panel.convert_target, Some(Dialect::MySql));
    // No AI CLI in the fake services: Send explains why in the panel;
    // nothing is written.
    assert!(s.run_until(WAIT, |s| s.ai_providers.is_some() && !s.ai_panel.probing));
    s.dispatch(UiAction::AiPanel(schemahouse::app::ai_panel::Intent::Send));
    assert!(s.ai_panel.status.is_some());
    assert!(!s.ai_panel.is_running());
    assert!(!out.exists());
}

#[test]
fn dbml_is_offered_and_matches_emit_for_the_workspace() {
    assert_eq!(ExportFormat::Dbml.extension(), "dbml");
    let mut e = env(400);
    // An area and a colour, so the layout part of the output is exercised.
    if let Some(doc) = e.state.workspace.as_mut().and_then(|w| w.doc.as_mut()) {
        doc.tables.get_mut(&qn("alpha_table")).unwrap().color = Some("#3498db".into());
    }
    e.state.export.format = ExportFormat::Dbml;
    let out = e.tmp.path().join("schema.dbml");
    export_to(&mut e.state, &out, &BTreeSet::new());
    let dbml = std::fs::read_to_string(&out).unwrap();
    let ws = e.state.workspace.as_ref().unwrap();
    let expected = sh_dbml::emit(
        ws.schema.as_ref().unwrap(),
        Dialect::PostgreSql,
        ws.doc.as_ref(),
        Some("shop"),
    );
    assert_eq!(dbml, expected);
    assert!(dbml.contains("Table alpha_table"), "{dbml}");
    assert!(dbml.contains("#3498db"), "{dbml}");
}

#[test]
fn the_export_dialog_lists_dbml() {
    let e = env(400);
    let mut h = egui_kittest::Harness::builder()
        .with_size(eframe::egui::vec2(800.0, 600.0))
        .build_ui_state(
            |ui, s: &mut AppState| ExportDialog::ui(&ui.ctx().clone(), s, &BTreeSet::new(), 0),
            e.state,
        );
    h.run_steps(2);
    use egui_kittest::kittest::Queryable;
    h.get_by_label("DBML").click();
    h.run_steps(2);
    assert_eq!(h.state().export.format, ExportFormat::Dbml);
}

/// AE9 / R12: no export format carries findings, markers or suppressions.
/// The diagram has open findings (no primary keys, no relationships), a
/// suppression and a switched-off rule; every format is byte-identical to
/// the same diagram without lint data.
#[test]
fn exports_are_identical_with_and_without_lint_data() {
    use sh_model::{Suppression, SuppressionKey, SuppressionObject};
    let formats = [
        ExportFormat::Svg,
        ExportFormat::Png,
        ExportFormat::Sql,
        ExportFormat::Dbml,
    ];
    let export_all = |e: &mut Env, tag: &str| -> Vec<Vec<u8>> {
        formats
            .iter()
            .map(|&format| {
                e.state.dispatch(UiAction::OpenExport);
                e.state.export.format = format;
                let out = e.tmp.path().join(format!("{tag}.{}", format.extension()));
                export_to(&mut e.state, &out, &BTreeSet::new());
                std::fs::read(&out).unwrap()
            })
            .collect()
    };

    let mut plain = env(400);
    let without = export_all(&mut plain, "plain");

    let mut linted = env(400);
    if let Some(doc) = linted.state.workspace.as_mut().and_then(|w| w.doc.as_mut()) {
        doc.tables
            .get_mut(&qn("alpha_table"))
            .unwrap()
            .suppress
            .insert(
                SuppressionKey {
                    rule: "no-primary-key".into(),
                    object: SuppressionObject::Table,
                },
                Suppression {
                    reason: "log table".into(),
                },
            );
        doc.lint.disabled_rules.insert("isolated-table".into());
    }
    linted.state.refresh_lint();
    assert!(linted.state.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .and_then(Workspace::findings)
            .is_some_and(|p| !p.open.is_empty() && !p.suppressed.is_empty())
    }));
    linted.state.prefs.finding_markers = true;
    linted.state.findings_filter = true;
    let with = export_all(&mut linted, "linted");

    for ((format, a), b) in formats.iter().zip(&without).zip(&with) {
        assert!(a == b, "{format:?} differs with lint data");
    }
}

// ---- Focus-views U10: export of the current canvas (R11) ----

const BILLING: &str = "billing-0001";

/// gamma_table → beta_table → alpha_table, plus delta_table; the whole
/// diagram has an area and a canvas note, and viewpoint "Billing" holds
/// alpha and beta at positions of its own.
fn canvas_schema() -> SchemaModel {
    let mut s = SchemaModel::new();
    for (n, target) in [
        ("alpha_table", None),
        ("beta_table", Some("alpha_table")),
        ("gamma_table", Some("beta_table")),
        ("delta_table", None),
    ] {
        let mut t = Table::new(qn(n));
        t.columns.push(Column::new("id", "integer"));
        t.primary_key = Some(sh_model::PrimaryKey {
            name: None,
            columns: vec!["id".into()],
        });
        if let Some(target) = target {
            t.columns.push(Column::new("parent_id", "integer"));
            t.foreign_keys.push(ForeignKey {
                name: None,
                columns: vec!["parent_id".into()],
                referenced_table: qn(target),
                referenced_columns: vec!["id".into()],
                on_delete: Default::default(),
                on_update: Default::default(),
            });
        }
        s.insert_table(t);
    }
    s
}

fn canvas_doc(schema: &SchemaModel, far: i32) -> DiagramDoc {
    let mut d = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    for (i, q) in schema.tables.keys().enumerate() {
        d.tables
            .insert(q.clone(), TableLayout::at(i as i32 * far, i as i32 * 50));
    }
    d.areas.insert(
        "ledger".into(),
        Area {
            x: -40,
            y: -40,
            w: 900,
            h: 400,
            label: "Ledger area".into(),
            color: None,
        },
    );
    d.notes.insert(
        "n1".into(),
        Note {
            x: 0,
            y: 300,
            w: 200,
            h: 80,
            color: None,
            tables: [qn("alpha_table")].into(),
            text: "Remember the ledger".into(),
        },
    );
    d.viewpoints.insert(
        BILLING.into(),
        Viewpoint {
            name: "Billing".into(),
            tables: [
                (qn("alpha_table"), ViewpointTable::at(10, 20)),
                (qn("beta_table"), ViewpointTable::at(510, 20)),
            ]
            .into(),
        },
    );
    d
}

fn canvas_env(far: i32) -> Env {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let services = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "test".into(),
        },
        Arc::new(RecordingBuildRunner::default()),
    );
    let mut state = AppState::new(services, Prefs::default());
    let schema = canvas_schema();
    let doc = canvas_doc(&schema, far);
    let mut ws = Workspace::new(Source::Scratch(Box::new(ScratchSession {
        path: tmp.path().join("shop.schemahouse.toml"),
        doc: doc.clone(),
    })));
    ws.schema = Some(schema);
    ws.doc = Some(doc);
    state.workspace = Some(ws);
    Env {
        _rt: rt,
        tmp,
        state,
    }
}

fn export_svg_file(e: &mut Env, tag: &str, selection: &BTreeSet<QualifiedName>) -> String {
    let out = e.tmp.path().join(format!("{tag}.svg"));
    export_to(&mut e.state, &out, selection);
    std::fs::read_to_string(&out).unwrap()
}

#[test]
fn a_viewpoint_exports_its_tables_at_viewpoint_positions_without_areas_or_notes() {
    let mut e = canvas_env(400);
    e.state.open_viewpoint(BILLING.into());
    e.state.dispatch(UiAction::OpenExport);
    assert_eq!(
        e.state.export.scope,
        ExportScope::Canvas,
        "the current canvas is preselected on a subset canvas"
    );
    e.state.export.format = ExportFormat::Svg;
    let svg = export_svg_file(&mut e, "billing", &BTreeSet::new());

    let ws = e.state.workspace.as_ref().unwrap();
    let (schema, doc) = (ws.schema.as_ref().unwrap(), ws.doc.as_ref().unwrap());
    let p = project(schema, doc, &doc.viewpoints[BILLING].tables);
    let expected = sh_export::export_svg(&p.schema, &p.doc, &Default::default());
    assert_eq!(svg, expected, "the projection at viewpoint positions");
    assert!(svg.contains("alpha_table") && svg.contains("beta_table"));
    for absent in [
        "gamma_table",
        "delta_table",
        "Ledger area",
        "Remember the ledger",
    ] {
        assert!(!svg.contains(absent), "{absent} must not be exported");
    }
    // The same tables at their whole-diagram positions draw differently.
    let at_whole = sh_export::export_svg(
        schema,
        doc,
        &sh_export::SvgOptions {
            selection: Some([qn("alpha_table"), qn("beta_table")].into()),
            ..Default::default()
        },
    );
    assert_ne!(svg, at_whole);

    // "Whole diagram" still exports the whole diagram from a viewpoint.
    e.state.dispatch(UiAction::OpenExport);
    e.state.export.scope = ExportScope::Whole;
    let whole = export_svg_file(&mut e, "whole-from-viewpoint", &BTreeSet::new());
    let ws = e.state.workspace.as_ref().unwrap();
    let expected = sh_export::export_svg(
        ws.schema.as_ref().unwrap(),
        ws.doc.as_ref().unwrap(),
        &Default::default(),
    );
    assert_eq!(whole, expected);
    assert!(whole.contains("Ledger area") && whole.contains("delta_table"));
}

#[test]
fn on_the_whole_diagram_the_current_canvas_is_not_offered_and_exports_are_unchanged() {
    let mut e = canvas_env(400);
    e.state.dispatch(UiAction::OpenExport);
    assert_eq!(e.state.export.scope, ExportScope::Whole);
    // A stale "current canvas" scope falls back to the whole diagram.
    e.state.export.scope = ExportScope::Canvas;
    e.state.export.format = ExportFormat::Svg;
    let svg = export_svg_file(&mut e, "whole", &BTreeSet::new());
    let ws = e.state.workspace.as_ref().unwrap();
    let expected = sh_export::export_svg(
        ws.schema.as_ref().unwrap(),
        ws.doc.as_ref().unwrap(),
        &Default::default(),
    );
    assert_eq!(svg, expected);

    let mut h = egui_kittest::Harness::builder()
        .with_size(eframe::egui::vec2(800.0, 600.0))
        .build_ui_state(
            |ui, s: &mut AppState| ExportDialog::ui(&ui.ctx().clone(), s, &BTreeSet::new(), 0),
            e.state,
        );
    h.state_mut().export.open = true;
    h.state_mut().export.format = ExportFormat::Svg;
    h.run_steps(2);
    use egui_kittest::kittest::Queryable;
    assert!(h.query_by_label("Whole diagram").is_some());
    assert!(
        h.query_by_label_contains("Current canvas").is_none(),
        "no current-canvas option on the whole diagram"
    );
}

#[test]
fn the_dialog_offers_the_current_canvas_by_its_header_name() {
    let mut e = canvas_env(400);
    e.state.open_viewpoint(BILLING.into());
    e.state.dispatch(UiAction::OpenExport);
    let mut h = egui_kittest::Harness::builder()
        .with_size(eframe::egui::vec2(800.0, 600.0))
        .build_ui_state(
            |ui, s: &mut AppState| ExportDialog::ui(&ui.ctx().clone(), s, &BTreeSet::new(), 0),
            e.state,
        );
    h.run_steps(2);
    use egui_kittest::kittest::Queryable;
    h.get_by_label("Current canvas: Billing");
    h.get_by_label("Whole diagram").click();
    h.run_steps(2);
    assert_eq!(h.state().export.scope, ExportScope::Whole);
}

#[test]
fn selected_tables_on_a_path_use_the_path_positions() {
    let mut e = canvas_env(400);
    e.state
        .open_path_session(PathSettings::new(qn("gamma_table"), qn("alpha_table")));
    assert!(!e.state.surface_is_whole(), "the path session is shown");
    let projection = e.state.surface_projection().unwrap();
    let sel: BTreeSet<_> = [qn("gamma_table"), qn("beta_table")].into();

    e.state.dispatch(UiAction::OpenExport);
    e.state.export.format = ExportFormat::Svg;
    e.state.export.scope = ExportScope::Selection;
    let svg = export_svg_file(&mut e, "path-selection", &sel);
    let expected = sh_export::export_svg(
        &projection.schema,
        &projection.doc,
        &sh_export::SvgOptions {
            selection: Some(sel.clone()),
            ..Default::default()
        },
    );
    assert_eq!(svg, expected, "the selection at path positions");
    assert!(svg.contains("gamma_table") && svg.contains("beta_table"));
    assert!(!svg.contains("alpha_table") && !svg.contains("Ledger area"));

    // The whole path.
    e.state.dispatch(UiAction::OpenExport);
    assert_eq!(e.state.export.scope, ExportScope::Canvas);
    let svg = export_svg_file(&mut e, "path", &BTreeSet::new());
    let expected = sh_export::export_svg(&projection.schema, &projection.doc, &Default::default());
    assert_eq!(svg, expected);
}

#[test]
fn sql_and_dbml_from_a_viewpoint_are_the_whole_schema() {
    let mut e = canvas_env(400);
    e.state.open_viewpoint(BILLING.into());
    e.state.dispatch(UiAction::OpenExport);
    e.state.export.format = ExportFormat::Sql;
    let out = e.tmp.path().join("schema.sql");
    export_to(&mut e.state, &out, &BTreeSet::new());
    let sql = std::fs::read_to_string(&out).unwrap();
    assert_eq!(
        sql,
        sh_export::export_sql(&canvas_schema(), Dialect::PostgreSql)
    );
    assert!(sql.contains("delta_table"));

    e.state.dispatch(UiAction::OpenExport);
    e.state.export.format = ExportFormat::Dbml;
    let out = e.tmp.path().join("schema.dbml");
    export_to(&mut e.state, &out, &BTreeSet::new());
    let dbml = std::fs::read_to_string(&out).unwrap();
    assert!(dbml.contains("delta_table") && dbml.contains("gamma_table"));
}

#[test]
fn the_png_size_check_follows_the_scope() {
    // The whole diagram is ~3M px wide; the viewpoint fits.
    let mut e = canvas_env(1_000_000);
    let none = BTreeSet::new();
    e.state.open_viewpoint(BILLING.into());
    e.state.dispatch(UiAction::OpenExport);
    let s = &mut e.state;
    s.export.format = ExportFormat::Png;
    let measure = |s: &mut AppState| {
        ExportDialog::check_size(s, &none);
        assert!(s.run_until(WAIT, |s| {
            s.export.size.as_ref().is_some_and(|c| c.result.is_some())
        }));
        s.export.size.clone().unwrap()
    };
    let canvas = measure(s);
    assert!(canvas.result.as_ref().unwrap().is_ok(), "{canvas:?}");
    s.export.scope = ExportScope::Whole;
    let whole = measure(s);
    assert_ne!(whole.key, canvas.key);
    let msg = whole.result.unwrap().unwrap_err();
    assert!(msg.contains("PNG too large"), "{msg}");

    // The viewpoint exports as PNG.
    s.export.scope = ExportScope::Canvas;
    let again = measure(s);
    assert_eq!(again.key, canvas.key);
    let out = e.tmp.path().join("billing.png");
    export_to(&mut e.state, &out, &none);
    let (w, _) = png_size(&std::fs::read(&out).unwrap());
    assert!(w < 4000, "{w}");
}

/// Review U10: outside a schema review the dialog keeps its own scopes and
/// formats; the review scopes are not offered.
#[test]
fn outside_a_review_the_dialog_offers_no_review_scope() {
    let e = env(400);
    let mut h = egui_kittest::Harness::builder()
        .with_size(eframe::egui::vec2(800.0, 600.0))
        .build_ui_state(
            |ui, s: &mut AppState| ExportDialog::ui(&ui.ctx().clone(), s, &BTreeSet::new(), 0),
            e.state,
        );
    h.run_steps(2);
    use egui_kittest::kittest::Queryable;
    assert!(
        h.query_by_label(schemahouse::app::review::export::SCOPE_CHANGED)
            .is_none()
    );
    h.get_by_label("Whole diagram");
    h.get_by_label("Selected tables (0)");
    h.get_by_label("SQL");
    h.get_by_label("DBML");
}

// ---- Viewer/CLI: one export dispatch (KTD7, R15) ----

/// Every format and option the dialog offers equals `export_bytes` on the
/// same inputs: the dialog is a front-end over the pipeline.
#[test]
fn the_dialog_writes_the_pipeline_dispatch_bytes() {
    let mut e = env(400);
    let cases = [
        (ExportFormat::Svg, false, PngScale::X1, false),
        (ExportFormat::Svg, true, PngScale::X1, false),
        (ExportFormat::Png, false, PngScale::X1, false),
        (ExportFormat::Png, true, PngScale::X2, true),
        (ExportFormat::Png, false, PngScale::X4, true),
        (ExportFormat::Sql, false, PngScale::X1, false),
        (ExportFormat::Dbml, false, PngScale::X1, false),
        (ExportFormat::Html, false, PngScale::X1, false),
    ];
    for (i, (format, dark, scale, transparent)) in cases.into_iter().enumerate() {
        e.state.dispatch(UiAction::OpenExport);
        let d = &mut e.state.export;
        (d.format, d.scale, d.transparent) = (format, scale, transparent);
        let out = e.tmp.path().join(format!("case{i}.{}", format.extension()));
        e.state.export.dark = dark;
        export_to(&mut e.state, &out, &BTreeSet::new());
        let ws = e.state.workspace.as_ref().unwrap();
        let input = sh_pipeline::ExportInput {
            schema: ws.schema.as_ref().unwrap(),
            doc: ws.doc.as_ref().unwrap(),
            title: "shop",
            dialect: ws.dialect(),
            build: None,
        };
        let options = sh_pipeline::ExportOptions {
            theme: if dark {
                sh_export::Theme::Dark
            } else {
                sh_export::Theme::Light
            },
            scale,
            transparent,
            selection: None,
            version: VERSION.into(),
        };
        let expected = sh_pipeline::export_bytes(&input, format, &options).unwrap();
        assert!(
            std::fs::read(&out).unwrap() == expected,
            "{format:?} dark={dark} {scale:?} transparent={transparent}"
        );
    }
}

/// R15, R16: for an opened project, the app's export equals the CLI's
/// export from the committed view, also with a table the layout lacks
/// and migrations the snapshot does not include. HTML too: the app
/// maps its workspace status to the viewer header as the view does.
#[test]
fn an_opened_project_exports_the_committed_view_bytes() {
    use schemahouse::app::services::RecordingBuildRunner;
    use sh_pipeline::{ExportOptions, ReadStatus, read_status};

    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = support::fixture("dbmate-sqlite");
    let migrations = root.join("db/migrations");
    // The first build: SQLite runs in-process.
    {
        let runner = Arc::new(schemahouse::app::services::RealBuildRunner {
            session_id: uuid::Uuid::nil(),
        });
        let mut s = AppState::new(
            support::fake_services(&rt, tmp.path(), runner),
            Prefs::default(),
        );
        s.dispatch(UiAction::OpenPath(migrations.clone()));
        assert!(s.run_until(WAIT, |s| s.dialog.is_some()));
        s.dispatch(UiAction::TrustFolder);
        assert!(s.run_until(WAIT, |s| {
            matches!(
                support::project_state(s),
                Some(sh_project::ProjectState::InSync)
            )
        }));
    }
    let toml_path = migrations.join("schemahouse.toml");
    let mut doc = DiagramDoc::from_toml_str(&std::fs::read_to_string(&toml_path).unwrap()).unwrap();
    let authors = QualifiedName::unqualified("authors");
    assert!(doc.tables.remove(&authors).is_some());
    std::fs::write(&toml_path, doc.to_toml_string()).unwrap();
    std::fs::write(
        migrations.join("20240301080500_create_audit_log.sql"),
        "-- migrate:up\nCREATE TABLE audit_log (id INTEGER PRIMARY KEY);\n\n-- migrate:down\nSELECT 1;\n",
    )
    .unwrap();

    // The CLI side: the committed view, read before the app opens anything.
    let options = sh_project::OpenOptions {
        home: Some(tmp.path().to_path_buf()),
    };
    let ReadStatus::Opened(status) =
        read_status(&migrations, &sh_sources::default_registry(), &options).unwrap()
    else {
        panic!("expected an opened project")
    };
    let view = status.view().unwrap();
    assert_eq!(view.meta.build.stale_count, 1);
    assert!(view.doc.tables.contains_key(&authors));
    let formats = [
        ExportFormat::Svg,
        ExportFormat::Png,
        ExportFormat::Sql,
        ExportFormat::Dbml,
        ExportFormat::Html,
    ];
    let options = ExportOptions {
        version: VERSION.into(),
        ..ExportOptions::default()
    };
    let cli: Vec<Vec<u8>> = formats
        .iter()
        .map(|&f| sh_pipeline::export_bytes(&view.input(), f, &options).unwrap())
        .collect();
    let html = String::from_utf8(cli[4].clone()).unwrap();
    assert!(html.contains("1 migration not included"), "stale header");

    // The app side: open the project and export through the dialog.
    let services =
        support::fake_services(&rt, tmp.path(), Arc::new(RecordingBuildRunner::default()));
    let mut s = AppState::new(services, Prefs::default());
    s.dispatch(UiAction::OpenPath(migrations.clone()));
    assert!(s.run_until(WAIT, |s| s.busy.is_none()
        && s.workspace.as_ref().is_some_and(Workspace::has_diagram)));
    s.dialog = None;
    let out_dir = tempfile::tempdir().unwrap();
    for (format, expected) in formats.iter().zip(&cli) {
        s.dispatch(UiAction::OpenExport);
        s.export.format = *format;
        s.export.dark = false;
        let out = out_dir.path().join(format!("app.{}", format.extension()));
        export_to(&mut s, &out, &BTreeSet::new());
        assert!(
            &std::fs::read(&out).unwrap() == expected,
            "{format:?}: the app and the CLI differ"
        );
    }
}

// ---- Viewer/CLI: HTML in the Export dialog (R14, R15) ----

/// The whole diagram as the pipeline exports it to HTML, without build
/// information (the test workspaces are pasted-SQL sessions).
fn whole_html(state: &AppState) -> Vec<u8> {
    let ws = state.workspace.as_ref().unwrap();
    let input = sh_pipeline::ExportInput {
        schema: ws.schema.as_ref().unwrap(),
        doc: ws.doc.as_ref().unwrap(),
        title: "shop",
        dialect: ws.dialect(),
        build: None,
    };
    let options = sh_pipeline::ExportOptions {
        version: VERSION.into(),
        ..Default::default()
    };
    sh_pipeline::export_bytes(&input, ExportFormat::Html, &options).unwrap()
}

#[test]
fn the_export_dialog_offers_html_without_scope_or_theme() {
    let e = env(400);
    let selection: BTreeSet<_> = [qn("alpha_table")].into();
    let mut h = egui_kittest::Harness::builder()
        .with_size(eframe::egui::vec2(800.0, 600.0))
        .build_ui_state(
            move |ui, s: &mut AppState| ExportDialog::ui(&ui.ctx().clone(), s, &selection, 0),
            e.state,
        );
    h.run_steps(2);
    use egui_kittest::kittest::Queryable;
    assert!(h.query_by_label_contains("Selected tables").is_some());
    assert!(h.query_by_label("Dark").is_some());
    h.get_by_label("HTML").click();
    h.run_steps(2);
    assert_eq!(h.state().export.format, ExportFormat::Html);
    assert!(
        h.query_by_label_contains("Selected tables").is_none(),
        "HTML is the whole diagram"
    );
    assert!(
        h.query_by_label("Dark").is_none(),
        "the viewer follows the system theme"
    );
    h.get_by_label_contains("interactive viewer");
}

/// HTML ignores the scope and the theme: a selection, the dark theme and a
/// viewpoint canvas all export the whole diagram's viewer.
#[test]
fn html_is_the_whole_diagram_whatever_the_scope_and_theme() {
    let mut e = env(400);
    let selection: BTreeSet<_> = [qn("alpha_table")].into();
    e.state.export.format = ExportFormat::Html;
    e.state.export.scope = ExportScope::Selection;
    e.state.export.dark = true;
    let out = e.tmp.path().join("shop.html");
    export_to(&mut e.state, &out, &selection);
    let bytes = std::fs::read(&out).unwrap();
    assert!(bytes == whole_html(&e.state), "the whole diagram's viewer");
    assert!(String::from_utf8(bytes).unwrap().contains("beta_table"));

    let mut e = canvas_env(400);
    e.state.open_viewpoint(BILLING.into());
    e.state.dispatch(UiAction::OpenExport);
    assert_eq!(e.state.export.scope, ExportScope::Canvas);
    e.state.export.format = ExportFormat::Html;
    let out = e.tmp.path().join("viewpoint.html");
    export_to(&mut e.state, &out, &BTreeSet::new());
    let bytes = std::fs::read(&out).unwrap();
    assert!(bytes == whole_html(&e.state));
    let html = String::from_utf8(bytes).unwrap();
    assert!(html.contains("delta_table") && html.contains("gamma_table"));
}

/// The default file name is `<title>.html`.
#[test]
fn html_is_saved_as_the_title_dot_html() {
    let mut e = env(400);
    e.state.export.format = ExportFormat::Html;
    let asked = Arc::new(Mutex::new(Vec::new()));
    e.state.services.dialogs = Box::new(SaveAs {
        path: e.tmp.path().join("out.html"),
        asked: asked.clone(),
    });
    ExportDialog::export(&mut e.state, &BTreeSet::new());
    assert!(e.state.run_until(WAIT, |s| !s.export.busy));
    assert_eq!(e.state.export.error, None);
    assert_eq!(
        *asked.lock().unwrap(),
        [("shop.html", "html")].map(|(n, x)| (n.to_string(), x.to_string()))
    );
}

/// Saves to `path` and records the default name and extension asked for.
struct SaveAs {
    path: PathBuf,
    asked: Arc<Mutex<Vec<(String, String)>>>,
}

impl schemahouse::app::services::FileDialogs for SaveAs {
    fn pick_folder(&self, _title: &str) -> Option<PathBuf> {
        None
    }

    fn pick_file(&self, _title: &str, _extension: &str) -> Option<PathBuf> {
        None
    }

    fn save_file(&self, _title: &str, name: &str, extension: &str) -> Option<PathBuf> {
        let entry = (name.to_string(), extension.to_string());
        self.asked.lock().unwrap().push(entry);
        Some(self.path.clone())
    }
}

/// AE7 through the app: a hidden schema is absent from the file.
#[test]
fn html_from_the_app_omits_a_hidden_schema() {
    let mut e = env(400);
    let ws = e.state.workspace.as_mut().unwrap();
    let secret = QualifiedName::new("internal", "secret_ledger");
    let mut t = Table::new(secret.clone());
    t.columns.push(Column::new("id", "integer"));
    ws.schema.as_mut().unwrap().insert_table(t);
    let doc = ws.doc.as_mut().unwrap();
    doc.tables.insert(secret, TableLayout::at(800, 0));
    doc.schemas.entry("internal".into()).or_default().hidden = true;
    ws.bump();
    e.state.export.format = ExportFormat::Html;
    let out = e.tmp.path().join("hidden.html");
    export_to(&mut e.state, &out, &BTreeSet::new());
    let html = std::fs::read_to_string(&out).unwrap();
    assert!(
        !html.contains("secret_ledger"),
        "the hidden table is in the file"
    );
    assert!(html.contains("alpha_table"));
}

/// A DBML document and a pasted-SQL session have no migrations: the
/// viewer's header holds only the title and the dialect.
#[test]
fn html_of_a_dbml_document_or_pasted_sql_shows_only_title_and_dialect() {
    for dbml in [true, false] {
        let mut e = env(400);
        let Some(Source::Scratch(session)) = e.state.workspace.as_mut().map(|w| &mut w.source)
        else {
            panic!("a scratch session")
        };
        if dbml {
            session.doc.source.adapter = sh_project::DBML_ADAPTER_ID.into();
            session.doc.source.dbml = Some("shop.dbml".into());
            assert!(session.is_dbml());
        } else {
            session.doc.source.ddl = Some("CREATE TABLE alpha_table (id integer);".into());
        }
        e.state.export.format = ExportFormat::Html;
        let out = e.tmp.path().join("doc.html");
        export_to(&mut e.state, &out, &BTreeSet::new());
        let bytes = std::fs::read(&out).unwrap();
        assert!(bytes == whole_html(&e.state), "dbml={dbml}");
        let html = String::from_utf8(bytes).unwrap();
        assert!(html.contains("\"build\":null"), "dbml={dbml}");
        assert!(!html.contains("Last migration"), "dbml={dbml}");
        assert!(html.contains("PostgreSQL"), "dbml={dbml}");
    }
}
