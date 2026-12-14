//! Focus-views U6: the app's canvas surfaces (whole diagram, a focus or
//! path session, a viewpoint), the canvas header, command routing per
//! surface, undo that switches canvas, and sessions kept correct through
//! schema changes and reloads (R8-R10, R12, R15, R16, R19, R20; AE3, AE4,
//! AE7, AE8; KTD9, KTD10, KTD13, KTD14).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use schemahouse::app::actions::UiAction;
use schemahouse::app::canvas_surface::{
    self, BACK_TO_WHOLE, CLOSE_SESSION, SessionKind, Surface, WHOLE_DIAGRAM,
};
use schemahouse::app::command_registry::{self, CommandId};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{RecordingBuildRunner, Services};
use schemahouse::app::state::{AppState, SaveError, Source, Workspace};
use schemahouse::app::{SchemaHouseApp, palette};
use schemahouse::canvas::{CanvasTag, DocCommand, SESSION_REASON, VIEWPOINT_ANNOTATION_REASON};
use sh_engine::EngineStatus;
use sh_geometry::{DiagramGeometry, GeometryStyle};
use sh_model::{
    Column, DiagramDoc, Dialect, ForeignKey, QualifiedName, SchemaLayout, SchemaModel, Table,
    TableLayout, Viewpoint, ViewpointTable,
};
use sh_project::ScratchSession;

const BILLING: &str = "billing-0001";

fn qn(name: &str) -> QualifiedName {
    match name.split_once('.') {
        Some((s, n)) => QualifiedName::new(s, n),
        None => QualifiedName::new("public", name),
    }
}

fn table(name: &str, refs: &[(&str, &str)]) -> Table {
    let mut t = Table::new(qn(name));
    t.columns.push(Column::new("id", "bigint"));
    t.primary_key = Some(sh_model::PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    for (col, target) in refs {
        t.columns.push(Column::new(*col, "bigint"));
        t.foreign_keys.push(ForeignKey {
            name: None,
            columns: vec![(*col).into()],
            referenced_table: qn(target),
            referenced_columns: vec!["id".into()],
            on_delete: Default::default(),
            on_update: Default::default(),
        });
    }
    t
}

/// invoices → orders → customers, invoices → accounts → customers, and
/// payments ← audit.events → users (the `audit` schema is hidden).
fn schema() -> SchemaModel {
    let mut s = SchemaModel::new();
    for t in [
        table("customers", &[]),
        table("orders", &[("customer_id", "customers")]),
        table("accounts", &[("customer_id", "customers")]),
        table(
            "invoices",
            &[("order_id", "orders"), ("account_id", "accounts")],
        ),
        table("users", &[]),
        table("payments", &[]),
        table(
            "audit.events",
            &[("payment_id", "payments"), ("user_id", "users")],
        ),
    ] {
        s.insert_table(t);
    }
    s
}

fn doc() -> DiagramDoc {
    let mut d = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    for (i, q) in schema().tables.keys().enumerate() {
        d.tables
            .insert(q.clone(), TableLayout::at(i as i32 * 400, 0));
    }
    d.schemas
        .insert("audit".into(), SchemaLayout { hidden: true });
    d.viewpoints.insert(
        BILLING.into(),
        Viewpoint {
            name: "Billing".into(),
            tables: [
                (qn("invoices"), ViewpointTable::at(0, 0)),
                (qn("orders"), ViewpointTable::at(400, 0)),
            ]
            .into(),
        },
    );
    d
}

struct Env {
    _rt: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
    path: PathBuf,
    state: AppState,
}

impl Env {
    fn new() -> Env {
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
        let path = tmp.path().join("shop.schemahouse.toml");
        let session = ScratchSession {
            path: path.clone(),
            doc: doc(),
        };
        session.save().unwrap();
        let mut ws = Workspace::new(Source::Scratch(Box::new(session)));
        ws.set_schema(schema());
        ws.doc = Some(doc());
        ws.base = Some(doc());
        state.workspace = Some(ws);
        Env {
            _rt: rt,
            _tmp: tmp,
            path,
            state,
        }
    }

    fn ws(&self) -> &Workspace {
        self.state.workspace.as_ref().unwrap()
    }

    fn ws_mut(&mut self) -> &mut Workspace {
        self.state.workspace.as_mut().unwrap()
    }

    fn whole(&self) -> &DiagramDoc {
        self.ws().doc.as_ref().unwrap()
    }

    fn surface(&self) -> &Surface {
        &self.ws().surface
    }

    fn members(&self) -> BTreeSet<QualifiedName> {
        self.state.canvas_members().expect("a subset canvas")
    }

    fn positions(&self) -> BTreeMap<QualifiedName, (i32, i32)> {
        self.state
            .surface_projection()
            .expect("a subset canvas")
            .doc
            .tables
            .iter()
            .map(|(q, l)| (q.clone(), (l.x, l.y)))
            .collect()
    }

    fn tick(&mut self) {
        self.state.tick(Instant::now());
    }

    /// Opens a focus on `name` and waits for its layout (off the UI
    /// thread, focus-views KTD8).
    fn focus(&mut self, name: &str) {
        self.state.dispatch(UiAction::FocusOn(qn(name)));
        while self.state.focus_pending() {
            assert!(
                self.state
                    .wait_for_event(std::time::Duration::from_secs(30))
            );
        }
    }
}

fn names(list: &[&str]) -> BTreeSet<QualifiedName> {
    list.iter().map(|n| qn(n)).collect()
}

fn move_cmd(name: &str, x: i32, y: i32) -> DocCommand {
    DocCommand::MoveTables {
        moves: vec![(qn(name), x, y)],
    }
}

/// No two tables of the shown subset overlap (sized like layout does).
fn assert_no_overlap(e: &Env) {
    let p = e.state.surface_projection().unwrap();
    let g = DiagramGeometry::build(
        &p.schema,
        &p.doc,
        sh_pipeline::layout_metrics(),
        &GeometryStyle::default(),
    );
    let rects: Vec<_> = p
        .schema
        .tables
        .keys()
        .map(|q| (q.clone(), g.table(q).expect("drawn").rect))
        .collect();
    for (i, (a, ra)) in rects.iter().enumerate() {
        for (b, rb) in &rects[i + 1..] {
            assert!(!ra.intersects(rb), "{a} overlaps {b}");
        }
    }
}

#[test]
fn ae3_a_rearranged_focus_closes_without_touching_the_file_or_history() {
    let mut e = Env::new();
    let bytes = std::fs::read(&e.path).unwrap();
    let before = e.whole().clone();
    e.focus("orders");
    assert!(matches!(e.surface(), Surface::Session(s) if matches!(s.kind, SessionKind::Focus(_))));
    assert_eq!(e.members(), names(&["orders", "customers", "invoices"]));
    assert_eq!(e.state.surface_title(), "Focus on orders");

    e.state
        .dispatch(UiAction::CanvasDoc(move_cmd("orders", 4000, 4000)));
    assert_eq!(e.positions()[&qn("orders")], (4000, 4000));
    e.state.dispatch(UiAction::Undo);
    assert_ne!(
        e.positions()[&qn("orders")],
        (4000, 4000),
        "undo works within the focus"
    );
    e.state.dispatch(UiAction::Redo);
    assert_eq!(e.positions()[&qn("orders")], (4000, 4000));
    e.state
        .dispatch(UiAction::Arrange(sh_layout::LayoutScope::All));
    assert_eq!(
        e.ws().history.undo_len(),
        0,
        "the workspace history is untouched"
    );
    assert_eq!(e.whole(), &before);

    e.state.dispatch(UiAction::CloseSession);
    assert_eq!(e.surface(), &Surface::Whole);
    e.state.flush_blocking().unwrap();
    assert_eq!(std::fs::read(&e.path).unwrap(), bytes);
    assert_eq!(e.ws().history.undo_len(), 0);
}

#[test]
fn closing_a_session_returns_to_the_viewpoint_it_was_opened_from() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    e.focus("invoices");
    // A new focus replaces the session; close still goes to the viewpoint.
    e.focus("orders");
    e.state.dispatch(UiAction::CloseSession);
    assert_eq!(e.surface(), &Surface::Viewpoint(BILLING.into()));
    e.focus("orders");
    e.state.dispatch(UiAction::ShowWholeDiagram);
    assert_eq!(e.surface(), &Surface::Whole);
}

#[test]
fn ae4_a_drag_in_a_viewpoint_stays_there_and_a_colour_is_shared() {
    let mut e = Env::new();
    let whole_pos = {
        let l = &e.whole().tables[&qn("invoices")];
        (l.x, l.y)
    };
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    assert_eq!(e.state.surface_title(), "Billing");
    assert_eq!(e.members(), names(&["invoices", "orders"]));
    e.state
        .dispatch(UiAction::CanvasDoc(move_cmd("invoices", 77, 88)));
    e.state.dispatch(UiAction::CanvasDoc(DocCommand::SetColor {
        tables: vec![qn("invoices")],
        color: Some("#22aa44".into()),
    }));
    let w = e.whole();
    assert_eq!(
        w.viewpoints[BILLING].tables[&qn("invoices")],
        ViewpointTable::at(77, 88)
    );
    let l = &w.tables[&qn("invoices")];
    assert_eq!((l.x, l.y), whole_pos, "the whole diagram did not move");
    assert_eq!(l.color.as_deref(), Some("#22aa44"));
    assert_eq!(e.positions()[&qn("invoices")], (77, 88));
    assert_eq!(
        e.ws().history.undo_canvas(),
        Some(&CanvasTag::Viewpoint(BILLING.into()))
    );
}

#[test]
fn hide_and_arrangement_map_to_viewpoint_membership_and_moves() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    e.state
        .dispatch(UiAction::CanvasDoc(DocCommand::ApplyArrangement {
            positions: [(qn("orders"), (5, 6))].into(),
            areas: Vec::new(),
        }));
    assert_eq!(e.positions()[&qn("orders")], (5, 6));
    e.state
        .dispatch(UiAction::CanvasDoc(DocCommand::SetTableHidden {
            tables: vec![qn("orders")],
            hidden: true,
        }));
    assert_eq!(e.members(), names(&["invoices"]));
    assert!(
        !e.whole().is_hidden(&qn("orders")),
        "never hidden on the whole diagram"
    );
    // Areas and notes have no place in a viewpoint.
    let len = e.ws().history.undo_len();
    e.state
        .dispatch(UiAction::CanvasDoc(DocCommand::DeleteNote {
            id: "n".into(),
        }));
    assert_eq!(e.ws().history.undo_len(), len);
}

#[test]
fn ae8_with_saving_blocked_viewpoints_open_and_focus_works_but_viewpoint_edits_are_refused() {
    let mut e = Env::new();
    e.ws_mut().save_error = Some(SaveError {
        message: "Not saving layout changes: conflict markers".into(),
        blocked: true,
    });
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    assert_eq!(e.surface(), &Surface::Viewpoint(BILLING.into()));
    let before = e.whole().clone();
    e.state
        .dispatch(UiAction::CanvasDoc(move_cmd("invoices", 9, 9)));
    assert_eq!(e.whole(), &before, "the viewpoint drag is refused");
    assert!(
        e.state
            .toasts
            .iter()
            .any(|t| t.text.contains("Edits are paused"))
    );
    assert!(e.state.surface_read_only());

    e.focus("orders");
    assert!(
        !e.state.surface_read_only(),
        "a focus is not read-only (KTD14)"
    );
    e.state
        .dispatch(UiAction::CanvasDoc(move_cmd("orders", 3210, 0)));
    assert_eq!(e.positions()[&qn("orders")], (3210, 0));
    assert_eq!(e.whole(), &before);
}

#[test]
fn ae7_a_session_draws_tables_the_whole_diagram_hides() {
    let mut e = Env::new();
    e.focus("payments");
    assert!(e.members().contains(&qn("audit.events")));
    let p = e.state.surface_projection().unwrap();
    assert!(!p.doc.is_hidden(&qn("audit.events")));
    assert!(
        e.whole().is_hidden(&qn("audit.events")),
        "still hidden on the whole diagram"
    );
}

#[test]
fn a_path_session_shows_one_shortest_path() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::FindPath {
        from: qn("invoices"),
        to: qn("customers"),
    });
    assert_eq!(e.state.surface_title(), "Path: invoices → customers");
    assert_eq!(e.members(), names(&["invoices", "accounts", "customers"]));
    assert_eq!(
        e.state.canvas_marked().unwrap(),
        names(&["invoices", "customers"])
    );
}

#[test]
fn undo_of_a_viewpoint_move_on_the_whole_diagram_switches_to_the_viewpoint() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    e.state
        .dispatch(UiAction::CanvasDoc(move_cmd("orders", 1, 2)));
    e.state.dispatch(UiAction::ShowWholeDiagram);
    e.state.dispatch(UiAction::Undo);
    assert_eq!(e.surface(), &Surface::Viewpoint(BILLING.into()));
    assert_eq!(e.positions()[&qn("orders")], (400, 0));
    // A whole-diagram step switches back first.
    e.state.dispatch(UiAction::ShowWholeDiagram);
    e.state.dispatch(UiAction::Doc(move_cmd("users", 5, 5)));
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    e.state.dispatch(UiAction::Undo);
    assert_eq!(e.surface(), &Surface::Whole);
}

#[test]
fn undo_of_create_viewpoint_while_it_is_shown_returns_to_the_whole_diagram() {
    let mut e = Env::new();
    let id = "auth-0002".to_string();
    e.state.apply_command_on(
        DocCommand::CreateViewpoint {
            id: id.clone(),
            viewpoint: Viewpoint {
                name: "Auth".into(),
                tables: [(qn("users"), ViewpointTable::at(0, 0))].into(),
            },
        },
        CanvasTag::Viewpoint(id.clone()),
    );
    e.state.dispatch(UiAction::OpenViewpoint(id.clone()));
    e.state.toasts.clear();
    e.state.dispatch(UiAction::Undo);
    assert_eq!(e.surface(), &Surface::Whole);
    assert!(!e.whole().viewpoints.contains_key(&id));
    // The undo removed it on purpose: no "no longer exists" toast.
    assert!(e.state.toasts.is_empty(), "{:?}", e.state.toasts);
    // Redo creates it again; undoing again leaves silently too.
    e.state.dispatch(UiAction::Redo);
    assert!(e.whole().viewpoints.contains_key(&id));
    e.state.dispatch(UiAction::OpenViewpoint(id.clone()));
    e.state.dispatch(UiAction::Undo);
    assert_eq!(e.surface(), &Surface::Whole);
    assert!(e.state.toasts.is_empty(), "{:?}", e.state.toasts);
}

#[test]
fn redo_of_a_viewpoint_delete_returns_to_the_whole_diagram_without_a_gone_toast() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::DeleteViewpoint(BILLING.into()));
    e.state.dispatch(UiAction::Undo);
    assert!(e.whole().viewpoints.contains_key(BILLING));
    e.state.toasts.clear();
    e.state.dispatch(UiAction::Redo);
    assert!(!e.whole().viewpoints.contains_key(BILLING));
    assert_eq!(e.surface(), &Surface::Whole);
    assert!(e.state.toasts.is_empty(), "{:?}", e.state.toasts);
}

#[test]
fn an_external_reload_that_deletes_the_shown_viewpoint_returns_to_the_whole_diagram() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    let ws = e.ws_mut();
    ws.doc.as_mut().unwrap().viewpoints.clear();
    ws.bump();
    e.tick();
    assert_eq!(e.surface(), &Surface::Whole);
    assert!(
        e.state
            .toasts
            .iter()
            .any(|t| t.text == canvas_surface::viewpoint_gone("Billing"))
    );
}

#[test]
fn a_rebuild_recomputes_the_focus_and_closes_it_when_the_table_is_gone() {
    let mut e = Env::new();
    e.focus("orders");
    e.state
        .dispatch(UiAction::CanvasDoc(move_cmd("customers", -900, 50)));
    let kept = e.positions();
    let mut s = schema();
    s.insert_table(table("refunds", &[("order_id", "orders")]));
    let ws = e.ws_mut();
    ws.set_schema(s.clone());
    ws.bump();
    e.tick();
    assert_eq!(
        e.members(),
        names(&["orders", "customers", "invoices", "refunds"])
    );
    for (q, p) in &kept {
        assert_eq!(&e.positions()[q], p, "{q} kept its place");
    }
    assert_no_overlap(&e);

    s.tables.remove(&qn("orders"));
    let ws = e.ws_mut();
    ws.set_schema(s);
    ws.bump();
    e.tick();
    assert_eq!(e.surface(), &Surface::Whole);
    assert!(
        e.state
            .toasts
            .iter()
            .any(|t| t.text == canvas_surface::focus_gone("orders"))
    );
}

#[test]
fn follow_relations_and_add_place_tables_next_to_members_and_remove_takes_them_off() {
    for viewpoint in [false, true] {
        let mut e = Env::new();
        if viewpoint {
            e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
        } else {
            e.focus("customers");
            e.state
                .dispatch(UiAction::RemoveFromCanvas(vec![qn("accounts")]));
            assert_eq!(e.members(), names(&["customers", "orders"]));
        }
        let len = e.ws().history.undo_len();
        e.state.dispatch(UiAction::FollowRelations(qn("invoices")));
        let expect = if viewpoint {
            names(&["invoices", "orders", "accounts"])
        } else {
            names(&["customers", "orders", "invoices", "accounts"])
        };
        if viewpoint {
            assert_eq!(e.members(), expect);
            assert_eq!(e.ws().history.undo_len(), len + 1, "one undoable step");
        } else {
            // The focus has no invoices yet: follow from orders instead.
            e.state.dispatch(UiAction::FollowRelations(qn("orders")));
            e.state
                .dispatch(UiAction::AddToCanvas(vec![qn("accounts")]));
            assert_eq!(e.members(), expect);
            assert_eq!(e.ws().history.undo_len(), len, "sessions never touch it");
        }
        assert_no_overlap(&e);
        e.state
            .dispatch(UiAction::AddToCanvas(vec![qn("audit.events")]));
        assert!(
            e.members().contains(&qn("audit.events")),
            "hidden tables can be added"
        );
        assert_no_overlap(&e);
        e.state
            .dispatch(UiAction::RemoveFromCanvas(vec![qn("audit.events")]));
        assert_eq!(e.members(), expect);
        if viewpoint {
            e.state.dispatch(UiAction::Undo);
            e.state.dispatch(UiAction::Undo);
            e.state.dispatch(UiAction::Undo);
            assert_eq!(e.members(), names(&["invoices", "orders"]));
        }
    }
}

#[test]
fn committed_edit_entry_points_say_why_they_are_off() {
    let mut e = Env::new();
    let reason = |s: &AppState, id| command_registry::command(id).disabled_reason(s);
    assert_eq!(reason(&e.state, CommandId::AddNote), None);
    e.focus("orders");
    assert_eq!(
        reason(&e.state, CommandId::AddNote).as_deref(),
        Some(SESSION_REASON)
    );
    assert_eq!(e.state.committed_edit_reason(), Some(SESSION_REASON));
    // A committed edit from outside the canvas is refused in a session.
    let before = e.whole().clone();
    e.state.dispatch(UiAction::Doc(DocCommand::SetSchemaHidden {
        schema: "audit".into(),
        hidden: false,
    }));
    assert_eq!(e.whole(), &before);
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    assert_eq!(
        reason(&e.state, CommandId::AddNote).as_deref(),
        Some(VIEWPOINT_ANNOTATION_REASON)
    );
    assert_eq!(e.state.committed_edit_reason(), None);
    assert_eq!(
        command_registry::command(CommandId::ArrangeAll).title(&e.state),
        "Arrange viewpoint"
    );
    e.focus("orders");
    assert_eq!(
        command_registry::command(CommandId::ArrangeAll).title(&e.state),
        "Arrange focus"
    );
}

#[test]
fn reopening_shows_the_whole_diagram() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    let session = ScratchSession {
        path: e.path.clone(),
        doc: doc(),
    };
    e.state.dispatch(UiAction::CloseProject);
    let mut ws = Workspace::new(Source::Scratch(Box::new(session)));
    ws.set_schema(schema());
    ws.doc = Some(doc());
    e.state.workspace = Some(ws);
    assert_eq!(e.surface(), &Surface::Whole);
    assert_eq!(e.state.surface_title(), WHOLE_DIAGRAM);
}

// ------------------------------------------------------------------ kittest

fn harness(state: AppState) -> Harness<'static, SchemaHouseApp> {
    let mut h = Harness::builder()
        .with_size(egui::vec2(1280.0, 800.0))
        .build_ui_state(
            |ui, app: &mut SchemaHouseApp| app.show(ui),
            SchemaHouseApp::with_state(state),
        );
    h.run_steps(2);
    h
}

fn dispatch(h: &mut Harness<'_, SchemaHouseApp>, a: UiAction) {
    h.state_mut().state.dispatch(a);
    h.run_steps(2);
}

#[test]
fn the_header_names_each_surface_and_goes_back_to_the_whole_diagram() {
    let e = Env::new();
    let mut h = harness(e.state);
    assert!(
        h.query_by_label(BACK_TO_WHOLE).is_none(),
        "no header on the whole diagram"
    );
    for (open, title) in [
        (UiAction::FocusOn(qn("orders")), "Focus on orders"),
        (
            UiAction::FindPath {
                from: qn("invoices"),
                to: qn("customers"),
            },
            "Path: invoices → customers",
        ),
        (UiAction::OpenViewpoint(BILLING.into()), "Billing"),
    ] {
        dispatch(&mut h, open);
        h.get_by_label(title);
        assert_eq!(
            h.query_by_label(CLOSE_SESSION).is_some(),
            title != "Billing",
            "{title}"
        );
        h.get_by_label(BACK_TO_WHOLE).click();
        h.run_steps(2);
        assert_eq!(
            h.state().state.workspace.as_ref().unwrap().surface,
            Surface::Whole
        );
    }
}

#[test]
fn the_sidebar_row_action_and_the_palette_picker_add_tables_to_the_canvas() {
    let e = Env::new();
    let mut h = harness(e.state);
    dispatch(&mut h, UiAction::OpenViewpoint(BILLING.into()));
    h.get_by_label(&canvas_surface::on_canvas_label(&qn("orders")));
    h.get_by_label(&canvas_surface::add_label(&qn("accounts")))
        .click();
    h.run_steps(2);
    assert!(
        h.state()
            .state
            .canvas_members()
            .unwrap()
            .contains(&qn("accounts"))
    );

    // The palette's picker lists a table hidden on the whole diagram.
    dispatch(&mut h, UiAction::PickTableToAdd);
    assert!(h.state().state.palette.open);
    h.event(egui::Event::Text("events".into()));
    h.run_steps(2);
    let results = palette::results(&h.state().state);
    assert!(matches!(
        results.get(0),
        Some(palette::Hit::Table { name, .. }) if name == &qn("audit.events")
    ));
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    let members = h.state().state.canvas_members().unwrap();
    assert!(members.contains(&qn("audit.events")), "{members:?}");
    assert!(!h.state().state.palette.open);
}

#[test]
fn the_inspector_offers_add_to_canvas_and_a_session_disables_schema_toggles() {
    let e = Env::new();
    let mut h = harness(e.state);
    dispatch(&mut h, UiAction::FocusOn(qn("orders")));
    while h.state().state.focus_pending() {
        std::thread::sleep(std::time::Duration::from_millis(10));
        h.run_steps(1);
    }
    // Selecting a table not on the canvas keeps the canvas.
    dispatch(&mut h, UiAction::SelectTable(qn("users")));
    assert!(matches!(
        h.state().state.workspace.as_ref().unwrap().surface,
        Surface::Session(_)
    ));
    h.get_by_label(canvas_surface::ADD_TO_CANVAS).click();
    h.run_steps(2);
    assert!(
        h.state()
            .state
            .canvas_members()
            .unwrap()
            .contains(&qn("users"))
    );
    let audit = h.get_by_label("audit");
    assert!(audit.accesskit_node().is_disabled());
}
