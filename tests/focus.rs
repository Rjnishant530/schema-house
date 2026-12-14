//! Focus-views U7: neighbourhood focus (R1-R4, AE1). Opening a focus from
//! the canvas, the inspector and the palette; hops, direction and
//! exclusions recompute it; the R4 prompt before a focus grows past 150
//! tables; the layout runs off the UI thread and a late result for an
//! older focus is ignored.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use schemahouse::app::actions::UiAction;
use schemahouse::app::canvas_surface::{FocusSettings, Surface};
use schemahouse::app::dialogs::Dialog;
use schemahouse::app::focus::{self, FocusAnswer, VIEW_NO_KEYS};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{RecordingBuildRunner, Services};
use schemahouse::app::state::{AppState, Source, Workspace};
use schemahouse::app::{AppEvent, SchemaHouseApp};
use schemahouse::canvas::FOCUS_ON;
use sh_engine::EngineStatus;
use sh_model::{
    Column, DiagramDoc, Dialect, Direction, ForeignKey, QualifiedName, SchemaModel, Table,
    TableKind, TableLayout, ViewpointTable,
};
use sh_project::ScratchSession;

const WAIT: Duration = Duration::from_secs(30);
/// Tables that reference `users` (AE1).
const HUB_REFS: usize = 300;

fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn table(name: &str, refs: &[(&str, &str)]) -> Table {
    let mut t = Table::new(qn(name));
    t.columns.push(Column::new("id", "bigint"));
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

fn r(i: usize) -> String {
    format!("r{i:03}")
}

/// `orders → customers`, `orders → users`, `order_items → orders`, 300
/// tables `rNNN → users` (AE1's hub), `r000 → customers` (another route),
/// and the view `v_orders`.
fn schema() -> SchemaModel {
    let mut s = SchemaModel::new();
    s.insert_table(table("customers", &[]));
    s.insert_table(table("users", &[]));
    s.insert_table(table(
        "orders",
        &[("customer_id", "customers"), ("user_id", "users")],
    ));
    s.insert_table(table("order_items", &[("order_id", "orders")]));
    s.insert_table(table(
        &r(0),
        &[("user_id", "users"), ("customer_id", "customers")],
    ));
    for i in 1..HUB_REFS {
        s.insert_table(table(&r(i), &[("user_id", "users")]));
    }
    let mut v = table("v_orders", &[]);
    v.kind = TableKind::View;
    s.insert_table(v);
    s
}

fn doc() -> DiagramDoc {
    let mut d = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    for (i, q) in schema().tables.keys().enumerate() {
        d.tables.insert(
            q.clone(),
            TableLayout::at((i % 20) as i32 * 400, (i / 20) as i32 * 300),
        );
    }
    d
}

struct Env {
    _rt: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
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

    /// Dispatches `a`, then waits for a focus layout it started.
    fn run(&mut self, a: UiAction) {
        self.state.dispatch(a);
        self.settle();
    }

    fn settle(&mut self) {
        while self.state.focus_pending() {
            assert!(self.state.wait_for_event(WAIT), "no focus layout arrived");
        }
    }

    fn members(&self) -> BTreeSet<QualifiedName> {
        self.state.canvas_members().expect("a subset canvas")
    }

    fn settings(&self) -> FocusSettings {
        self.state.focus_settings().expect("a focus").clone()
    }

    fn set(&mut self, f: impl FnOnce(&mut FocusSettings)) {
        let mut s = self.settings();
        f(&mut s);
        self.run(UiAction::SetFocus(s));
    }

    fn prompt(&self) -> &focus::FocusPrompt {
        match &self.state.dialog {
            Some(Dialog::FocusLimit(p)) => p,
            _ => panic!("no focus prompt"),
        }
    }

    fn position(&self, name: &str) -> (i32, i32) {
        let p = self.state.surface_projection().unwrap();
        let l = &p.doc.tables[&qn(name)];
        (l.x, l.y)
    }
}

fn names(list: &[&str]) -> BTreeSet<QualifiedName> {
    list.iter().map(|n| qn(n)).collect()
}

#[test]
fn a_small_focus_opens_directly_with_the_focus_table_marked() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::FocusOn(qn("customers")));
    assert!(e.state.dialog.is_none());
    assert!(
        e.state.focus_pending(),
        "laid out off the UI thread, with a placeholder"
    );
    assert!(e.state.surface_read_only(), "no edits before the layout");
    e.settle();
    assert_eq!(e.members(), names(&["customers", "orders", &r(0)]));
    assert_eq!(e.state.canvas_marked().unwrap(), names(&["customers"]));
    assert!(!e.state.surface_read_only());
    let s = e.settings();
    assert_eq!((s.hops, s.direction), (1, Direction::Both));
}

#[test]
fn ae1_a_focus_past_the_limit_names_the_hub_and_excluding_it_opens_the_focus() {
    let mut e = Env::new();
    let mut settings = FocusSettings::new(qn("orders"));
    settings.hops = 2;
    e.state.request_focus(settings, false);
    assert!(
        e.state.surface_is_whole(),
        "nothing opens before the answer"
    );
    let p = e.prompt();
    assert_eq!(p.count, 4 + HUB_REFS);
    assert_eq!(p.top[0].0, qn("users"), "{:?}", p.top);
    assert!(p.top.len() <= focus::TOP_CONTRIBUTORS);

    e.state
        .dispatch(UiAction::FocusPrompt(FocusAnswer::Exclude(vec![qn(
            "users",
        )])));
    e.settle();
    assert!(e.state.dialog.is_none());
    // r000 also reaches orders through customers within 2 hops; the other
    // tables that reference users do not.
    assert_eq!(
        e.members(),
        names(&["orders", "customers", "order_items", &r(0)])
    );
    assert_eq!(e.settings().excluded, names(&["users"]));
    assert_eq!(e.settings().hops, 2);
}

#[test]
fn the_prompt_offers_fewer_hops_open_anyway_and_cancel() {
    let mut e = Env::new();
    let mut settings = FocusSettings::new(qn("orders"));
    settings.hops = 2;
    e.state.request_focus(settings.clone(), false);
    e.run(UiAction::FocusPrompt(FocusAnswer::Hops(1)));
    assert_eq!(
        e.members(),
        names(&["orders", "customers", "users", "order_items"])
    );

    e.state.request_focus(settings.clone(), false);
    e.state.dispatch(UiAction::FocusPrompt(FocusAnswer::Cancel));
    assert!(e.state.dialog.is_none());
    assert_eq!(e.settings().hops, 1, "the shown focus is unchanged");

    // Focusing on the hub itself: nothing to exclude, open anyway.
    e.state
        .request_focus(FocusSettings::new(qn("users")), false);
    assert!(e.prompt().top.is_empty());
    e.run(UiAction::FocusPrompt(FocusAnswer::OpenAnyway));
    assert_eq!(e.members().len(), 2 + HUB_REFS);
}

#[test]
fn direction_and_hops_recompute_keeping_positions_and_past_the_limit_prompt_again() {
    let mut e = Env::new();
    e.run(UiAction::FocusOn(qn("orders")));
    assert_eq!(
        e.members(),
        names(&["orders", "customers", "users", "order_items"])
    );
    let at = e.position("customers");
    e.set(|s| s.direction = Direction::Outgoing);
    assert_eq!(e.members(), names(&["orders", "customers", "users"]));
    assert_eq!(e.position("customers"), at, "kept its place");
    e.set(|s| s.direction = Direction::Incoming);
    assert_eq!(e.members(), names(&["orders", "order_items"]));

    e.set(|s| {
        s.direction = Direction::Both;
        s.hops = 2;
    });
    assert!(e.prompt().update, "raising hops asks again");
    assert_eq!(e.settings().hops, 1, "not applied before the answer");
    e.run(UiAction::FocusPrompt(FocusAnswer::Exclude(vec![qn(
        "users",
    )])));
    assert_eq!(e.settings().hops, 2);
    assert!(!e.members().contains(&qn("users")));
}

#[test]
fn removing_an_exclusion_brings_the_table_back() {
    let mut e = Env::new();
    e.run(UiAction::FocusOn(qn("orders")));
    e.run(UiAction::RemoveFromCanvas(vec![qn("customers")]));
    assert_eq!(e.settings().excluded, names(&["customers"]));
    assert!(!e.members().contains(&qn("customers")));
    e.set(|s| {
        s.excluded.remove(&qn("customers"));
    });
    assert!(e.members().contains(&qn("customers")));
}

#[test]
fn removed_tables_stay_out_and_followed_tables_stay_through_hop_changes() {
    let mut e = Env::new();
    e.run(UiAction::FocusOn(qn("customers")));
    e.run(UiAction::RemoveFromCanvas(vec![qn("orders")]));
    e.run(UiAction::FollowRelations(qn(&r(0))));
    assert_eq!(e.members(), names(&["customers", &r(0), "users"]));
    assert_eq!(e.settings().pinned, names(&["users"]));

    e.set(|s| s.hops = 2);
    assert!(!e.members().contains(&qn("orders")), "still excluded");
    assert!(!e.members().contains(&qn("order_items")));
    assert_eq!(e.settings().excluded, names(&["orders"]));
    e.set(|s| s.hops = 1);
    assert!(e.members().contains(&qn("users")), "a followed table stays");
}

#[test]
fn a_focus_on_a_view_shows_the_view_alone_and_says_why() {
    let mut e = Env::new();
    e.run(UiAction::FocusOn(qn("v_orders")));
    assert_eq!(e.members(), names(&["v_orders"]));
    assert_eq!(e.state.focus_note(), Some(VIEW_NO_KEYS));
    e.run(UiAction::FocusOn(qn("orders")));
    assert_eq!(e.state.focus_note(), None);
}

#[test]
fn a_late_layout_result_for_an_older_focus_is_ignored() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::FocusOn(qn("customers")));
    let old = e
        .state
        .workspace
        .as_ref()
        .unwrap()
        .surface
        .session()
        .unwrap()
        .id;
    e.run(UiAction::FocusOn(qn("orders")));
    // Both jobs ran; only the newer one was shown.
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        e.state.wait_for_event(Duration::from_millis(50));
    }
    assert_eq!(
        e.members(),
        names(&["orders", "customers", "users", "order_items"])
    );
    let workspace = e.state.workspace.as_ref().unwrap().id;
    let before = e.state.surface_projection().unwrap();
    e.state.handle_event(AppEvent::FocusLaidOut {
        workspace,
        session: old,
        positions: [(qn("customers"), ViewpointTable::at(1, 1))].into(),
    });
    let after = e.state.surface_projection().unwrap();
    assert_eq!(before.doc, after.doc);
    // A result for the shown focus that was already laid out is dropped too.
    let shown = e
        .state
        .workspace
        .as_ref()
        .unwrap()
        .surface
        .session()
        .unwrap()
        .id;
    e.state.handle_event(AppEvent::FocusLaidOut {
        workspace,
        session: shown,
        positions: [(qn("customers"), ViewpointTable::at(1, 1))].into(),
    });
    assert_eq!(e.state.surface_projection().unwrap().doc, before.doc);
}

// ------------------------------------------------------------------ kittest

fn harness(state: AppState) -> Harness<'static, SchemaHouseApp> {
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 860.0))
        .build_ui_state(
            |ui, app: &mut SchemaHouseApp| app.show(ui),
            SchemaHouseApp::with_state(state),
        );
    h.run_steps(2);
    h
}

/// Runs frames until no focus layout is pending.
fn settle(h: &mut Harness<'_, SchemaHouseApp>) {
    let deadline = Instant::now() + WAIT;
    h.run_steps(2);
    while h.state().state.focus_pending() {
        assert!(Instant::now() < deadline, "no focus layout arrived");
        std::thread::sleep(Duration::from_millis(10));
        h.run_steps(1);
    }
    h.run_steps(2);
}

fn members(h: &Harness<'_, SchemaHouseApp>) -> BTreeSet<QualifiedName> {
    h.state().state.canvas_members().expect("a subset canvas")
}

#[test]
fn the_focus_controls_change_direction_hops_and_exclusions() {
    let e = Env::new();
    let mut h = harness(e.state);
    h.state_mut()
        .state
        .dispatch(UiAction::FocusOn(qn("orders")));
    settle(&mut h);
    h.get_by_label("Outgoing only").click();
    settle(&mut h);
    assert_eq!(members(&h), names(&["orders", "customers", "users"]));
    h.get_by_label("Both directions").click();
    settle(&mut h);
    h.get_by_label("2 hops").click();
    // The prompt's first frame only measures it.
    h.run_steps(3);
    // Past the limit: the prompt names the hub; exclude it there.
    h.get_by_label(&focus::exclude_label("users", HUB_REFS - 1))
        .click();
    settle(&mut h);
    assert!(!members(&h).contains(&qn("users")));
    h.get_by_label(&focus::chip_label("users")).click();
    h.run_steps(3);
    // Back over the limit: the prompt asks again; open anyway.
    h.get_by_label(focus::OPEN_ANYWAY).click();
    settle(&mut h);
    assert!(members(&h).contains(&qn("users")));
    assert_eq!(members(&h).len(), 4 + HUB_REFS);
}

#[test]
fn the_inspector_opens_a_focus() {
    let e = Env::new();
    let mut h = harness(e.state);
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(qn("customers")));
    h.run_steps(2);
    h.get_by_label(FOCUS_ON).click();
    settle(&mut h);
    assert!(matches!(
        h.state().state.workspace.as_ref().unwrap().surface,
        Surface::Session(_)
    ));
    assert_eq!(members(&h), names(&["customers", "orders", &r(0)]));
    h.get_by_label("Focus on customers");
}
