//! U5: the Ctrl K command palette (R17, KTD4). The palette searches
//! tables, columns and actions from the command registry and only ever
//! emits `UiAction`s.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use eframe::egui::{self, Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use schemahouse::app::actions::UiAction;
use schemahouse::app::ai_panel::{AiTask, Intent};
use schemahouse::app::command_registry::{self, CommandId};
use schemahouse::app::palette::{self, Hit};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{AiJob, AiProbe, RecordingBuildRunner, Services};
use schemahouse::app::state::{AppState, Source, Workspace};
use schemahouse::app::{RightPanel, SchemaHouseApp};
use sh_ai::{
    AiError, Arrangement, ArrangementPayload, Availability, DdlExportPayload, DdlExportResult,
    ProviderId, ProviderStatus,
};
use sh_engine::EngineStatus;
use sh_model::{
    Column, DiagramDoc, Dialect, QualifiedName, SchemaLayout, SchemaModel, Table, TableLayout,
};
use sh_project::ScratchSession;

const WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Windows and Linux report Ctrl as both `ctrl` and `command`.
fn ctrl() -> Modifiers {
    Modifiers::CTRL.plus(Modifiers::COMMAND)
}

fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

fn table(schema: &str, name: &str, cols: &[&str]) -> Table {
    let mut t = Table::new(qn(schema, name));
    for c in cols {
        t.columns.push(Column::new(*c, "bigint"));
    }
    t
}

fn schema() -> SchemaModel {
    let mut s = SchemaModel::new();
    s.insert_table(table("public", "users", &["id", "email"]));
    s.insert_table(table("sales", "orders", &["id", "user_id", "status"]));
    s.insert_table(table("sales", "order_items", &["id", "order_id", "sku"]));
    s.insert_table(table("sales", "shipments", &["id", "order_id"]));
    s.insert_table(table("archive", "old_orders", &["id", "order_ref"]));
    s
}

fn doc() -> DiagramDoc {
    let mut d = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    for (i, q) in schema().tables.keys().enumerate() {
        d.tables
            .insert(q.clone(), TableLayout::at(i as i32 * 300, 0));
    }
    d.schemas
        .insert("archive".into(), SchemaLayout { hidden: true });
    d
}

struct Env {
    _rt: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
    state: AppState,
}

fn env(with_project: bool) -> Env {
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
    if with_project {
        let path = tmp.path().join("shop.schemahouse.toml");
        let mut ws = Workspace::new(Source::Scratch(Box::new(ScratchSession {
            path,
            doc: doc(),
        })));
        ws.schema = Some(schema());
        ws.doc = Some(doc());
        state.workspace = Some(ws);
    }
    Env {
        _rt: rt,
        _tmp: tmp,
        state,
    }
}

fn harness(state: AppState) -> Harness<'static, SchemaHouseApp> {
    let mut h = Harness::builder()
        .with_size(egui::vec2(1200.0, 800.0))
        .build_ui_state(
            |ui, app: &mut SchemaHouseApp| app.show(ui),
            SchemaHouseApp::with_state(state),
        );
    h.run_steps(2);
    h
}

fn ctrl_k(h: &mut Harness<'_, SchemaHouseApp>) {
    h.key_press_modifiers(ctrl(), Key::K);
    h.run_steps(2);
}

fn type_text(h: &mut Harness<'_, SchemaHouseApp>, text: &str) {
    h.event(egui::Event::Text(text.into()));
    h.run_steps(2);
}

const FOOTER: &str = "Up and down to move · Enter to open · Esc to close";

#[test]
fn ctrl_k_toggles_one_palette() {
    let e = env(true);
    let mut h = harness(e.state);
    assert!(!h.state().state.palette.open);
    ctrl_k(&mut h);
    assert!(h.state().state.palette.open);
    assert_eq!(h.query_all_by_label(FOOTER).count(), 1);
    ctrl_k(&mut h);
    assert!(!h.state().state.palette.open);
    assert_eq!(h.query_all_by_label(FOOTER).count(), 0);
    ctrl_k(&mut h);
    assert!(h.state().state.palette.open);
    assert_eq!(h.query_all_by_label(FOOTER).count(), 1);
}

#[test]
fn ctrl_k_in_sidebar_search_opens_palette_without_editing_the_search() {
    let mut e = env(true);
    e.state.sidebar.search = "orders".into();
    e.state.dispatch(UiAction::FocusSearch);
    let mut h = harness(e.state);
    // Cursor to the start: a TextEdit would delete "orders" on Ctrl K.
    h.key_press(Key::Home);
    h.run_steps(2);
    // One frame, as a platform delivers it: the key press, and on some
    // platforms the letter as text too.
    h.input_mut().events.extend([
        egui::Event::ModifiersChanged(ctrl()),
        egui::Event::Key {
            key: Key::K,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: ctrl(),
        },
        egui::Event::Text("k".into()),
        egui::Event::ModifiersChanged(Modifiers::default()),
    ]);
    h.run_steps(2);
    assert!(h.state().state.palette.open);
    assert_eq!(h.state().state.sidebar.search, "orders");
    assert_eq!(h.state().state.palette.query, "");
}

#[test]
fn typing_ord_lists_sales_orders_first_and_enter_selects_it() {
    let e = env(true);
    let mut h = harness(e.state);
    ctrl_k(&mut h);
    type_text(&mut h, "ord");
    assert_eq!(h.state().state.palette.query, "ord");

    let hits = palette::results(&h.state().state);
    let tables: Vec<String> = hits
        .tables
        .iter()
        .map(|t| match t {
            Hit::Table { name, .. } => name.to_string(),
            other => panic!("not a table: {other:?}"),
        })
        .collect();
    assert_eq!(tables, ["sales.orders", "sales.order_items"]);
    // Columns name their table; hidden schemas are skipped.
    let columns: Vec<String> = hits
        .columns
        .iter()
        .map(|c| match c {
            Hit::Column { table, column, .. } => format!("{table}.{column}"),
            other => panic!("not a column: {other:?}"),
        })
        .collect();
    assert_eq!(
        columns,
        ["sales.order_items.order_id", "sales.shipments.order_id"]
    );
    h.get_by_label("sales.orders");
    // The palette's group headings (the icon rail has a "Tables" button).
    h.get_by_role_and_label(egui::accesskit::Role::Label, "Tables");
    h.get_by_label("Columns");

    h.key_press(Key::Enter);
    h.run_steps(2);
    let s = &h.state().state;
    assert!(!s.palette.open);
    let q = qn("sales", "orders");
    assert!(s.action_log().contains(&UiAction::SelectTable(q.clone())));
    assert_eq!(s.sidebar.selected.as_ref(), Some(&q));
}

#[test]
fn arrow_keys_move_the_cursor_and_text_edit_does_not_see_them() {
    let e = env(true);
    let mut h = harness(e.state);
    ctrl_k(&mut h);
    type_text(&mut h, "ord");
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(h.state().state.palette.cursor, 1);
    h.key_press(Key::ArrowUp);
    h.key_press(Key::ArrowUp);
    h.run_steps(2);
    assert_eq!(h.state().state.palette.cursor, 0);
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert!(
        h.state()
            .state
            .action_log()
            .contains(&UiAction::SelectTable(qn("sales", "order_items")))
    );
}

#[test]
fn esc_closes_the_palette() {
    let e = env(true);
    let mut h = harness(e.state);
    ctrl_k(&mut h);
    assert!(h.state().state.palette.open);
    h.key_press(Key::Escape);
    h.run_steps(2);
    assert!(!h.state().state.palette.open);
}

#[test]
fn without_a_project_tables_and_columns_are_empty_and_project_actions_say_why() {
    let e = env(false);
    let mut h = harness(e.state);
    ctrl_k(&mut h);
    assert!(h.state().state.palette.open);
    type_text(&mut h, "close");
    let hits = palette::results(&h.state().state);
    assert!(hits.tables.is_empty());
    assert!(hits.columns.is_empty());
    let close = hits
        .actions
        .iter()
        .find_map(|a| match a {
            Hit::Action(entry) if entry.id == CommandId::CloseProject => Some(entry),
            _ => None,
        })
        .expect("close project is listed");
    assert_eq!(close.disabled.as_deref(), Some("Open a project first."));
    h.get_by_label_contains("Open a project first");
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert!(
        !h.state()
            .state
            .action_log()
            .contains(&UiAction::CloseProject)
    );
    assert!(h.state().state.palette.open);
}

#[test]
fn ai_action_disabled_without_cli_shows_reason_and_enter_does_nothing() {
    let mut e = env(true);
    e.state.dispatch(UiAction::ProbeAi);
    assert!(
        e.state
            .run_until(WAIT, |s| s.ai_providers.is_some() && !s.ai_panel.probing)
    );
    let mut h = harness(e.state);
    ctrl_k(&mut h);
    type_text(&mut h, "ai arr");
    let hits = palette::results(&h.state().state);
    let first = match hits.actions.first() {
        Some(Hit::Action(entry)) => entry.clone(),
        other => panic!("expected AI arrange first, got {other:?}"),
    };
    assert_eq!(first.id, CommandId::AiArrange);
    assert!(
        first
            .disabled
            .as_deref()
            .is_some_and(|r| r.starts_with("No supported AI CLI was found"))
    );
    h.get_by_label_contains("No supported AI CLI was found");
    let before = h.state().state.action_log().len();
    h.key_press(Key::Enter);
    h.run_steps(2);
    let s = &h.state().state;
    assert_eq!(s.action_log().len(), before, "{:?}", s.action_log());
    assert!(s.palette.open);
    assert!(s.ai_panel.consent().is_none());
}

#[test]
fn palette_and_toolbar_agree_on_ai_arrange() {
    let mut e = env(true);
    e.state.dispatch(UiAction::ProbeAi);
    assert!(
        e.state
            .run_until(WAIT, |s| s.ai_providers.is_some() && !s.ai_panel.probing)
    );
    let reason = command_registry::command(CommandId::AiArrange).disabled_reason(&e.state);
    let menu = schemahouse::app::ai_panel::menu_state(&e.state).unwrap();
    assert_eq!(reason.is_none(), menu.enabled);
    assert_eq!(reason, menu.explanation);
}

#[test]
fn ctrl_k_while_export_dialog_is_open_does_nothing() {
    let mut e = env(true);
    e.state.dispatch(UiAction::OpenExport);
    let mut h = harness(e.state);
    ctrl_k(&mut h);
    assert!(!h.state().state.palette.open);
}

#[test]
fn enter_on_an_enabled_action_closes_and_dispatches_it() {
    let e = env(true);
    let mut h = harness(e.state);
    ctrl_k(&mut h);
    type_text(&mut h, "settings");
    h.key_press(Key::Enter);
    h.run_steps(2);
    let s = &h.state().state;
    assert!(!s.palette.open);
    assert!(s.action_log().contains(&UiAction::OpenSettings));
    assert!(s.settings_open);
}

#[test]
fn arrange_schema_entries_come_from_the_schemas() {
    let e = env(true);
    let entries = command_registry::entries(&e.state);
    let titles: Vec<&str> = entries.iter().map(|x| x.title.as_str()).collect();
    assert!(titles.contains(&"Arrange schema sales"), "{titles:?}");
    assert!(titles.contains(&"Arrange schema public"), "{titles:?}");
    let sales = entries
        .iter()
        .find(|x| x.title == "Arrange schema sales")
        .unwrap();
    assert_eq!(
        sales.action,
        UiAction::Arrange(sh_layout::LayoutScope::Schema("sales".into()))
    );
    assert!(sales.disabled.is_none());
}

// ------------------------------------------------- inline AI consent card

/// A fake AI service with one usable (opted-in experimental) provider that
/// counts every request that would have been sent.
struct CountingAi {
    sent: AtomicUsize,
}

impl AiProbe for CountingAi {
    fn providers(&self) -> Vec<ProviderStatus> {
        vec![ProviderStatus {
            provider: ProviderId::Claude,
            binary: Some(PathBuf::from("C:/fake/bin/claude.exe")),
            probe: None,
            availability: Availability::Experimental {
                reason: "not verified".into(),
            },
        }]
    }

    fn arrange(&self, _: &AiJob<'_>, _: &ArrangementPayload) -> Result<Arrangement, AiError> {
        self.sent.fetch_add(1, Ordering::SeqCst);
        Err(AiError::Cancelled)
    }

    fn export_ddl(&self, _: &AiJob<'_>, _: &DdlExportPayload) -> Result<DdlExportResult, AiError> {
        self.sent.fetch_add(1, Ordering::SeqCst);
        Err(AiError::Cancelled)
    }
}

/// Picks the first palette action with `id` (after typing `query`) with
/// Enter.
fn run_palette_action(h: &mut Harness<'_, SchemaHouseApp>, query: &str, id: CommandId) {
    ctrl_k(h);
    assert!(h.state().state.palette.open, "Ctrl K opens the palette");
    type_text(h, query);
    let hits = palette::results(&h.state().state);
    let first = match hits.actions.first() {
        Some(Hit::Action(entry)) => entry.clone(),
        other => panic!("expected an action, got {other:?}"),
    };
    assert_eq!(first.id, id);
    assert_eq!(first.disabled, None, "the action is offered");
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert!(!h.state().state.palette.open);
}

/// The inline consent card is not modal (`AppState::modal_open`): Ctrl K
/// opens the palette over it, and its AI actions only ever emit
/// `UiAction`s, so they neither grant consent nor send anything.
#[test]
fn ctrl_k_opens_over_a_pending_ai_consent_and_ai_actions_send_nothing() {
    let mut e = env(true);
    let ai = Arc::new(CountingAi {
        sent: AtomicUsize::new(0),
    });
    e.state.services.ai = ai.clone();
    e.state.prefs.ai.experimental_opt_in = vec![ProviderId::Claude];
    e.state.dispatch(UiAction::AiArrange);
    assert!(e.state.run_until(WAIT, |s| s.ai_panel.consent().is_some()));
    assert!(!e.state.modal_open(), "the consent card is inline");
    let mut h = harness(e.state);
    assert_eq!(h.state().state.right_panel, RightPanel::Ai);

    run_palette_action(&mut h, "ai arr", CommandId::AiArrange);
    run_palette_action(&mut h, "convert ddl", CommandId::AiConvert);
    h.run_steps(2);
    std::thread::sleep(std::time::Duration::from_millis(200));
    h.state_mut().state.pump_events();

    let s = &h.state().state;
    assert!(s.action_log().contains(&UiAction::AiArrange));
    let consent = s.ai_panel.consent().expect("the consent is still pending");
    assert_eq!(consent.task, AiTask::Arrange);
    assert!(s.prefs.ai.consents.is_empty(), "no consent was granted");
    assert!(!s.ai_panel.is_running(), "no AI run started");
    assert_eq!(ai.sent.load(Ordering::SeqCst), 0, "nothing was sent");
    // The card still answers for itself.
    h.state_mut()
        .state
        .dispatch(UiAction::AiPanel(Intent::Deny));
    assert!(h.state().state.ai_panel.consent().is_none());
    assert_eq!(ai.sent.load(Ordering::SeqCst), 0);
}

/// Focus-views U7 (R1): "Focus on selected table" says why without a
/// selection, and "Focus on table…" picks from every table, hidden ones
/// included, then opens the focus.
#[test]
fn focus_commands_say_why_and_the_focus_picker_lists_hidden_tables() {
    use schemahouse::app::focus;

    let mut e = env(true);
    let reason = |s: &AppState, id| {
        command_registry::entries(s)
            .into_iter()
            .find(|x| x.id == id)
            .expect("listed")
            .disabled
    };
    assert_eq!(
        reason(&e.state, CommandId::FocusSelected).as_deref(),
        Some(focus::SELECT_A_TABLE)
    );
    assert_eq!(reason(&e.state, CommandId::FocusOnTable), None);
    e.state
        .dispatch(UiAction::SelectTable(qn("sales", "orders")));
    assert_eq!(reason(&e.state, CommandId::FocusSelected), None);

    let mut h = harness(e.state);
    ctrl_k(&mut h);
    type_text(&mut h, "focus on table");
    assert!(matches!(
        palette::results(&h.state().state).actions.first(),
        Some(Hit::Action(a)) if a.id == CommandId::FocusOnTable
    ));
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert_eq!(
        h.state().state.palette.pick,
        Some(palette::Pick::FocusOn),
        "the picker opens"
    );
    type_text(&mut h, "old");
    let hits = palette::results(&h.state().state);
    assert!(matches!(
        hits.tables.first(),
        Some(Hit::Table { name, .. }) if *name == qn("archive", "old_orders")
    ));
    assert!(hits.actions.is_empty(), "tables only");
    h.key_press(Key::Enter);
    h.run_steps(2);
    let deadline = std::time::Instant::now() + WAIT;
    while h.state().state.focus_pending() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
        h.run_steps(1);
    }
    let s = &h.state().state;
    assert!(!s.palette.open);
    assert_eq!(
        s.canvas_members(),
        Some([qn("archive", "old_orders")].into())
    );
}

#[test]
fn the_palette_lists_one_open_viewpoint_entry_per_viewpoint() {
    use schemahouse::app::canvas_surface::Surface;
    use sh_model::{Viewpoint, ViewpointTable};

    let mut e = env(true);
    let doc = e.state.workspace.as_mut().unwrap().doc.as_mut().unwrap();
    for (id, name) in [("billing-0001", "Billing"), ("auth-0002", "Auth")] {
        doc.viewpoints.insert(
            id.into(),
            Viewpoint {
                name: name.into(),
                tables: [(qn("public", "users"), ViewpointTable::at(0, 0))].into(),
            },
        );
    }
    let titles: Vec<String> = command_registry::entries(&e.state)
        .into_iter()
        .filter(|x| x.id == CommandId::OpenViewpoint)
        .map(|x| x.title)
        .collect();
    assert_eq!(titles, ["Open viewpoint Auth", "Open viewpoint Billing"]);

    let mut h = harness(e.state);
    ctrl_k(&mut h);
    type_text(&mut h, "open viewpoint bill");
    assert!(matches!(
        palette::results(&h.state().state).actions.first(),
        Some(Hit::Action(a)) if a.id == CommandId::OpenViewpoint
            && a.title == "Open viewpoint Billing"
    ));
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert_eq!(
        h.state().state.workspace.as_ref().unwrap().surface,
        Surface::Viewpoint("billing-0001".into())
    );
}
