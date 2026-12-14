//! Focus-views U8: the path finder (R5-R7, AE2). Picking a target from a
//! table, up to 10 shortest paths with their join columns, one shown at a
//! time on a chain-laid canvas, avoiding tables and the no-path messages.

use std::collections::BTreeSet;
use std::sync::Arc;

use eframe::egui::{self, Key, Modifiers, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use schemahouse::app::actions::UiAction;
use schemahouse::app::canvas_surface::{PathSettings, Surface};
use schemahouse::app::palette::{self, Hit, Pick};
use schemahouse::app::path_panel::{self, SAME_TABLE};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{RecordingBuildRunner, Services};
use schemahouse::app::state::{AppState, Source, Workspace};
use schemahouse::app::{SchemaHouseApp, focus};
use schemahouse::canvas::{AVOID_IN_PATH, FIND_PATH_FROM};
use sh_engine::EngineStatus;
use sh_model::{
    Column, DiagramDoc, Dialect, FkEdge, ForeignKey, PathSearch, PathStep, QualifiedName,
    SchemaLayout, SchemaModel, Table, TableKind, TableLayout,
};
use sh_project::ScratchSession;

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

/// AE2's `invoices → orders → customers` and `invoices → accounts →
/// customers`; `payments ← audit.events → users` with the `audit` schema
/// hidden (AE7); the view `v_sales`.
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
    let mut v = table("v_sales", &[]);
    v.kind = TableKind::View;
    s.insert_table(v);
    s
}

fn doc() -> DiagramDoc {
    let mut d = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    for (i, q) in schema().tables.keys().enumerate() {
        d.tables.insert(
            q.clone(),
            TableLayout::at((i % 4) as i32 * 400, (i / 4) as i32 * 300),
        );
    }
    d.schemas
        .insert("audit".into(), SchemaLayout { hidden: true });
    d
}

struct Env {
    _rt: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
    state: AppState,
}

fn env() -> Env {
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
    let session = ScratchSession {
        path: tmp.path().join("shop.schemahouse.toml"),
        doc: doc(),
    };
    let mut ws = Workspace::new(Source::Scratch(Box::new(session)));
    ws.set_schema(schema());
    ws.doc = Some(doc());
    ws.base = Some(doc());
    state.workspace = Some(ws);
    Env {
        _rt: rt,
        _tmp: tmp,
        state,
    }
}

fn names(list: &[&str]) -> BTreeSet<QualifiedName> {
    list.iter().map(|n| qn(n)).collect()
}

fn find(state: &mut AppState, from: &str, to: &str) {
    state.dispatch(UiAction::FindPath {
        from: qn(from),
        to: qn(to),
    });
}

fn members(state: &AppState) -> BTreeSet<QualifiedName> {
    state.canvas_members().expect("a subset canvas")
}

fn settings(state: &AppState) -> PathSettings {
    state.path_settings().expect("a path").clone()
}

/// The shown path's step texts, as the panel lists them.
fn shown_steps(state: &AppState) -> Vec<String> {
    let Some(PathSearch::Found { paths, .. }) = state.path_search() else {
        panic!("no paths: {:?}", state.path_search());
    };
    paths[settings(state).index]
        .steps
        .iter()
        .map(|s| path_panel::step_text(s, Some(Dialect::PostgreSql)))
        .collect()
}

fn x_of(state: &AppState, name: &str) -> i32 {
    state.surface_projection().unwrap().doc.tables[&qn(name)].x
}

#[test]
fn ae2_two_paths_with_join_columns_and_avoiding_tables() {
    let mut e = env();
    find(&mut e.state, "invoices", "customers");
    let Some(PathSearch::Found { paths, total }) = e.state.path_search() else {
        panic!("{:?}", e.state.path_search());
    };
    assert_eq!((paths.len(), *total), (2, 2));
    assert!(paths.iter().all(|p| p.steps.len() == 2));
    // The first path is shown, laid out left to right in path order.
    assert_eq!(
        members(&e.state),
        names(&["invoices", "accounts", "customers"])
    );
    assert_eq!(
        shown_steps(&e.state),
        [
            "invoices.account_id → accounts.id",
            "accounts.customer_id → customers.id"
        ]
    );
    assert!(x_of(&e.state, "invoices") < x_of(&e.state, "accounts"));
    assert!(x_of(&e.state, "accounts") < x_of(&e.state, "customers"));

    e.state.dispatch(UiAction::AvoidInPath(qn("orders")));
    assert_eq!(settings(&e.state).avoid, names(&["orders"]));
    assert!(matches!(
        e.state.path_search(),
        Some(PathSearch::Found { total: 1, .. })
    ));
    assert_eq!(
        members(&e.state),
        names(&["invoices", "accounts", "customers"])
    );

    e.state.dispatch(UiAction::AvoidInPath(qn("accounts")));
    assert_eq!(
        path_panel::message(&e.state).as_deref(),
        Some(path_panel::no_path_avoiding(&["accounts".into(), "orders".into()]).as_str())
    );
    assert_eq!(
        path_panel::no_path_avoiding(&["accounts".into(), "orders".into()]),
        "No foreign-key path avoids accounts and orders"
    );
    assert!(
        matches!(
            e.state.workspace.as_ref().unwrap().surface,
            Surface::Session(_)
        ),
        "the session stays, so a chip can bring a table back"
    );
    assert_eq!(members(&e.state), names(&["invoices", "customers"]));

    let mut s = settings(&e.state);
    s.avoid.clear();
    e.state.dispatch(UiAction::SetPath(s));
    assert!(matches!(
        e.state.path_search(),
        Some(PathSearch::Found { total: 2, .. })
    ));
}

#[test]
fn another_path_is_laid_out_in_the_same_session() {
    let mut e = env();
    find(&mut e.state, "invoices", "customers");
    let id = e
        .state
        .workspace
        .as_ref()
        .unwrap()
        .surface
        .session()
        .unwrap()
        .id;
    let mut s = settings(&e.state);
    s.index = 1;
    e.state.dispatch(UiAction::SetPath(s));
    assert_eq!(
        members(&e.state),
        names(&["invoices", "orders", "customers"])
    );
    assert_eq!(
        shown_steps(&e.state),
        [
            "invoices.order_id → orders.id",
            "orders.customer_id → customers.id"
        ]
    );
    assert!(x_of(&e.state, "invoices") < x_of(&e.state, "orders"));
    assert!(x_of(&e.state, "orders") < x_of(&e.state, "customers"));
    assert_eq!(
        e.state
            .workspace
            .as_ref()
            .unwrap()
            .surface
            .session()
            .unwrap()
            .id,
        id
    );
    // A step walked against its key still names referencing → referenced.
    find(&mut e.state, "customers", "invoices");
    assert_eq!(
        shown_steps(&e.state),
        [
            "accounts.customer_id → customers.id",
            "invoices.account_id → accounts.id"
        ]
    );
}

#[test]
fn the_ends_can_not_be_avoided_and_picking_the_source_says_why() {
    let mut e = env();
    find(&mut e.state, "invoices", "invoices");
    assert!(e.state.surface_is_whole());
    assert!(e.state.toasts.iter().any(|t| t.text == SAME_TABLE));

    find(&mut e.state, "invoices", "customers");
    assert_eq!(e.state.canvas_avoidable(), Some(names(&["accounts"])));
    e.state.dispatch(UiAction::AvoidInPath(qn("invoices")));
    e.state.dispatch(UiAction::AvoidInPath(qn("customers")));
    assert!(settings(&e.state).avoid.is_empty());
}

#[test]
fn a_path_through_a_hidden_table_is_shown() {
    let mut e = env();
    find(&mut e.state, "payments", "users");
    assert_eq!(
        members(&e.state),
        names(&["payments", "audit.events", "users"])
    );
    assert!(
        e.state
            .workspace
            .as_ref()
            .unwrap()
            .doc
            .as_ref()
            .unwrap()
            .is_hidden(&qn("audit.events")),
        "still hidden on the whole diagram"
    );
}

#[test]
fn no_path_and_views_say_so_without_opening_a_canvas() {
    let mut e = env();
    find(&mut e.state, "users", "customers");
    assert!(e.state.surface_is_whole());
    assert!(
        e.state
            .toasts
            .iter()
            .any(|t| t.text == path_panel::no_path("users", "customers")),
        "{:?}",
        e.state.toasts
    );
    find(&mut e.state, "v_sales", "customers");
    assert!(e.state.surface_is_whole());
    assert!(
        e.state
            .toasts
            .iter()
            .any(|t| t.text.contains(focus::VIEW_NO_KEYS)),
        "{:?}",
        e.state.toasts
    );
}

#[test]
fn composite_keys_are_listed_in_parentheses() {
    let step = PathStep {
        edge: FkEdge {
            referencing: qn("lines"),
            referenced: qn("sales.orders"),
            fk_index: 0,
        },
        along_key: false,
        joins: vec![
            ("order_id".into(), "id".into()),
            ("region".into(), "region".into()),
        ],
    };
    assert_eq!(
        path_panel::step_text(&step, Some(Dialect::PostgreSql)),
        "lines.(order_id, region) → sales.orders.(id, region)"
    );
}

// ------------------------------------------------------------------ kittest

fn harness(state: AppState) -> Harness<'static, SchemaHouseApp> {
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 860.0))
        .build_ui_state(
            |ui, app: &mut SchemaHouseApp| app.show(ui),
            SchemaHouseApp::with_state(state),
        );
    h.run_steps(3);
    h
}

/// Success Criteria: right-click, Find path, pick the target.
#[test]
fn three_actions_reach_a_shown_path() {
    let e = env();
    let mut h = harness(e.state);
    // 1. Right-click invoices on the whole diagram.
    let at = {
        let g = h.state().canvas.geometry().expect("geometry");
        let r = g.table(&qn("invoices")).expect("drawn").header_rect;
        h.state().canvas.to_screen(Pos2::new(
            (r.min.x + r.max.x) / 2.0,
            (r.min.y + r.max.y) / 2.0,
        ))
    };
    h.hover_at(at);
    h.step();
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        h.step();
    }
    h.run_steps(2);
    // 2. Find path from here.
    h.get_by_label(FIND_PATH_FROM).click();
    h.run_steps(3);
    assert_eq!(
        h.state().state.palette.pick,
        Some(Pick::PathTarget(qn("invoices")))
    );
    // 3. Pick the target.
    h.event(egui::Event::Text("customers".into()));
    h.run_steps(2);
    assert!(matches!(
        palette::results(&h.state().state).tables.first(),
        Some(Hit::Table { name, .. }) if *name == qn("customers")
    ));
    h.key_press(Key::Enter);
    h.run_steps(3);
    let s = &h.state().state;
    assert_eq!(s.surface_title(), "Path: invoices → customers");
    assert_eq!(members(s).len(), 3);
    h.get_by_label("invoices.account_id → accounts.id");
    h.get_by_label(path_panel::PATHS);
}

#[test]
fn the_paths_panel_selects_paths_and_manages_avoided_tables() {
    let mut e = env();
    find(&mut e.state, "invoices", "customers");
    let mut h = harness(e.state);
    h.get_by_label(&path_panel::count_text(2, 2));
    // Ask AI takes the whole right panel; closing it shows the paths again.
    h.state_mut().state.dispatch(UiAction::ToggleAiPanel);
    h.run_steps(2);
    assert!(h.query_by_label(path_panel::PATHS).is_none());
    h.state_mut().state.dispatch(UiAction::ToggleAiPanel);
    h.run_steps(2);
    h.get_by_label(path_panel::PATHS);
    h.get_by_label(&path_panel::path_label(1)).click();
    h.run_steps(2);
    assert_eq!(settings(&h.state().state).index, 1);
    assert_eq!(
        members(&h.state().state),
        names(&["invoices", "orders", "customers"])
    );
    // Avoid orders from the list: only the accounts path is left.
    h.get_by_label(&path_panel::avoid_label("orders")).click();
    h.run_steps(2);
    assert_eq!(settings(&h.state().state).avoid, names(&["orders"]));
    assert_eq!(
        members(&h.state().state),
        names(&["invoices", "accounts", "customers"])
    );
    // The chip brings both paths back; Search again keeps them.
    h.get_by_label(&path_panel::stop_avoiding_label("orders"))
        .click();
    h.run_steps(2);
    assert!(settings(&h.state().state).avoid.is_empty());
    h.get_by_label(path_panel::SEARCH_AGAIN).click();
    h.run_steps(2);
    assert!(matches!(
        h.state().state.path_search(),
        Some(PathSearch::Found { total: 2, .. })
    ));
    // The canvas menu of a middle table offers Avoid in path.
    let at = {
        let g = h.state().subset_canvas.geometry().expect("geometry");
        let r = g.table(&qn("accounts")).expect("drawn").header_rect;
        h.state().subset_canvas.to_screen(Pos2::new(
            (r.min.x + r.max.x) / 2.0,
            (r.min.y + r.max.y) / 2.0,
        ))
    };
    h.hover_at(at);
    h.step();
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        h.step();
    }
    h.run_steps(2);
    h.get_by_label(AVOID_IN_PATH).click();
    h.run_steps(3);
    assert_eq!(settings(&h.state().state).avoid, names(&["accounts"]));
}
