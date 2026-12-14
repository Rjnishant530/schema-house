//! Focus-views U9: the viewpoints UI. Saving a focus or a path as a
//! viewpoint, creating one from the canvas selection, the name prompt's
//! checks (KTD5), rename, delete with Undo, the Viewpoints tab, the
//! palette entries, and the 150-table check when following relations
//! (R4's assumption) (R13, R14, R17, R19; AE3, AE5).

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use schemahouse::app::SchemaHouseApp;
use schemahouse::app::actions::UiAction;
use schemahouse::app::canvas_surface::Surface;
use schemahouse::app::command_registry::{self, CommandId};
use schemahouse::app::dialogs::{Dialog, NamePurpose};
use schemahouse::app::focus::FOCUS_LIMIT;
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{RecordingBuildRunner, Services};
use schemahouse::app::state::{AppState, EDITS_PAUSED, SaveError, SidebarTab, Source, Workspace};
use schemahouse::app::viewpoints;
use sh_engine::EngineStatus;
use sh_model::viewpoint::{MAX_NAME_CHARS, NameProblem};
use sh_model::{
    Column, DiagramDoc, Dialect, ForeignKey, QualifiedName, SchemaModel, Table, TableLayout,
    Viewpoint, ViewpointTable,
};
use sh_project::{ProjectState, ScratchSession};

const BILLING: &str = "billing-0001";

fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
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

/// invoices → orders → customers, invoices → accounts → customers, users.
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
    ] {
        s.insert_table(t);
    }
    s
}

fn doc(schema: &SchemaModel) -> DiagramDoc {
    let mut d = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    for (i, q) in schema.tables.keys().enumerate() {
        d.tables
            .insert(q.clone(), TableLayout::at(i as i32 * 400, i as i32 * 30));
    }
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
    state: AppState,
}

impl Env {
    fn new() -> Env {
        Env::with(schema())
    }

    fn with(schema: SchemaModel) -> Env {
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
            path,
            doc: doc(&schema),
        };
        session.save().unwrap();
        let mut ws = Workspace::new(Source::Scratch(Box::new(session)));
        ws.set_schema(schema.clone());
        ws.doc = Some(doc(&schema));
        ws.base = Some(doc(&schema));
        state.workspace = Some(ws);
        Env {
            _rt: rt,
            _tmp: tmp,
            state,
        }
    }

    fn ws(&self) -> &Workspace {
        self.state.workspace.as_ref().unwrap()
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

    fn focus(&mut self, name: &str) {
        self.state.dispatch(UiAction::FocusOn(qn(name)));
        while self.state.focus_pending() {
            assert!(self.state.wait_for_event(Duration::from_secs(30)));
        }
    }

    /// The id of the only viewpoint named `name`.
    fn id_of(&self, name: &str) -> String {
        let ids: Vec<&String> = self
            .whole()
            .viewpoints
            .iter()
            .filter(|(_, v)| v.name == name)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids.len(), 1, "one viewpoint named {name}");
        ids[0].clone()
    }

    /// The prefilled name and the error of the open name prompt.
    fn prompt(&self) -> (&str, Option<&str>, &NamePurpose) {
        match self.state.dialog.as_ref() {
            Some(Dialog::ViewpointName(p)) => (&p.name, p.error.as_deref(), &p.purpose),
            other => panic!("no name prompt: {:?}", other.map(Dialog::kind)),
        }
    }
}

fn names(list: &[&str]) -> BTreeSet<QualifiedName> {
    list.iter().map(|n| qn(n)).collect()
}

#[test]
fn ae3_a_rearranged_focus_saved_as_billing_keeps_its_arrangement() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::DeleteViewpoint(BILLING.into()));
    let tables_before = e.whole().tables.clone();
    e.focus("orders");
    e.state.dispatch(UiAction::CanvasDoc(
        schemahouse::canvas::DocCommand::MoveTables {
            moves: vec![(qn("orders"), 4000, 4000)],
        },
    ));
    let arranged = e.positions();
    let len = e.ws().history.undo_len();

    e.state.dispatch(UiAction::SaveSessionAsViewpoint);
    assert_eq!(e.prompt().0, "Focus: orders", "prefilled from the focus");
    e.state
        .dispatch(UiAction::SubmitViewpointName("Billing".into()));
    assert!(e.state.dialog.is_none());
    let id = e.id_of("Billing");
    assert!(id.starts_with("billing-"), "{id}");
    assert_eq!(e.surface(), &Surface::Viewpoint(id.clone()));
    assert_eq!(e.positions(), arranged, "the focus arrangement is kept");
    assert_eq!(e.ws().history.undo_len(), len + 1, "one undoable step");
    assert_eq!(e.whole().tables, tables_before, "whole diagram unchanged");
    let listed: Vec<String> = viewpoints::list(e.whole())
        .into_iter()
        .map(|(_, v)| v.name.clone())
        .collect();
    assert_eq!(listed, ["Billing"]);
}

#[test]
fn a_path_is_saved_with_its_chain_under_a_prefilled_unique_name() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::FindPath {
        from: qn("invoices"),
        to: qn("customers"),
    });
    let chain = e.positions();
    e.state.dispatch(UiAction::SaveSessionAsViewpoint);
    assert_eq!(e.prompt().0, "Path: invoices → customers");
    e.state.dispatch(UiAction::SubmitViewpointName(
        "Path: invoices → customers".into(),
    ));
    let id = e.id_of("Path: invoices → customers");
    assert_eq!(e.surface(), &Surface::Viewpoint(id));
    assert_eq!(e.positions(), chain);

    // The same path again: the prompt suggests "… 2" (KTD5).
    e.state.dispatch(UiAction::FindPath {
        from: qn("invoices"),
        to: qn("customers"),
    });
    e.state.dispatch(UiAction::SaveSessionAsViewpoint);
    assert_eq!(e.prompt().0, "Path: invoices → customers 2");
}

#[test]
fn a_viewpoint_from_a_whole_diagram_selection_keeps_relative_positions() {
    let mut e = Env::new();
    let picked = names(&["orders", "customers", "invoices"]);
    let whole: BTreeMap<QualifiedName, (i32, i32)> = picked
        .iter()
        .map(|q| {
            let l = &e.whole().tables[q];
            (q.clone(), (l.x, l.y))
        })
        .collect();
    e.state.canvas_selection = picked.clone();
    assert_eq!(
        command_registry::command(CommandId::NewViewpointFromSelection).disabled_reason(&e.state),
        None
    );
    e.state.dispatch(UiAction::NewViewpointFromSelection(
        picked.iter().cloned().collect(),
    ));
    assert!(matches!(e.prompt().2, NamePurpose::Create { .. }));
    e.state
        .dispatch(UiAction::SubmitViewpointName("Sales".into()));
    let id = e.id_of("Sales");
    assert_eq!(e.surface(), &Surface::Viewpoint(id));
    assert_eq!(e.members(), picked);
    let shown = e.positions();
    let (ox, oy) = (whole[&qn("orders")].0, whole[&qn("orders")].1);
    let (sx, sy) = (shown[&qn("orders")].0, shown[&qn("orders")].1);
    for q in &picked {
        assert_eq!(
            (shown[q].0 - sx, shown[q].1 - sy),
            (whole[q].0 - ox, whole[q].1 - oy),
            "{q} keeps its place relative to orders"
        );
    }
}

#[test]
fn new_from_selection_needs_a_selection() {
    let mut e = Env::new();
    assert_eq!(
        command_registry::command(CommandId::NewViewpointFromSelection)
            .disabled_reason(&e.state)
            .as_deref(),
        Some(viewpoints::SELECT_TABLES)
    );
    e.state
        .dispatch(UiAction::NewViewpointFromSelection(Vec::new()));
    assert!(e.state.dialog.is_none());
}

#[test]
fn empty_blank_duplicate_and_long_names_are_refused_with_the_reason() {
    let mut e = Env::new();
    e.state.canvas_selection = names(&["users"]);
    e.state
        .dispatch(UiAction::NewViewpointFromSelection(vec![qn("users")]));
    let count = e.whole().viewpoints.len();
    let too_long = "a".repeat(MAX_NAME_CHARS + 1);
    for (name, problem) in [
        ("", NameProblem::Empty),
        ("   ", NameProblem::Empty),
        ("billing", NameProblem::Taken),
        (" BILLING ", NameProblem::Taken),
        (too_long.as_str(), NameProblem::TooLong),
    ] {
        e.state.dispatch(UiAction::SubmitViewpointName(name.into()));
        let problem = problem.to_string();
        assert_eq!(e.prompt().1, Some(problem.as_str()), "{name:?}");
        assert_eq!(e.whole().viewpoints.len(), count, "{name:?} not created");
    }
    let longest = "a".repeat(MAX_NAME_CHARS);
    e.state
        .dispatch(UiAction::SubmitViewpointName(longest.clone()));
    assert!(e.state.dialog.is_none());
    e.id_of(&longest);
}

#[test]
fn rename_changes_only_the_name() {
    let mut e = Env::new();
    let before = e.whole().viewpoints[BILLING].clone();
    e.state.dispatch(UiAction::RenameViewpoint(BILLING.into()));
    assert_eq!(e.prompt().0, "Billing");
    assert!(matches!(e.prompt().2, NamePurpose::Rename { id } if id == BILLING));
    e.state
        .dispatch(UiAction::SubmitViewpointName("Invoicing".into()));
    assert!(e.state.dialog.is_none());
    let after = &e.whole().viewpoints[BILLING];
    assert_eq!(after.name, "Invoicing");
    assert_eq!(after.tables, before.tables);
    assert_eq!(e.whole().viewpoints.len(), 1, "the id stays");
    // A viewpoint may keep its own name in another case.
    e.state.dispatch(UiAction::RenameViewpoint(BILLING.into()));
    e.state
        .dispatch(UiAction::SubmitViewpointName("INVOICING".into()));
    assert_eq!(e.whole().viewpoints[BILLING].name, "INVOICING");
}

#[test]
fn delete_removes_it_and_the_toast_offers_undo() {
    let mut e = Env::new();
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    let before = e.whole().viewpoints[BILLING].clone();
    e.state.toasts.clear();
    e.state.dispatch(UiAction::DeleteViewpoint(BILLING.into()));
    assert!(!e.whole().viewpoints.contains_key(BILLING));
    assert_eq!(e.surface(), &Surface::Whole);
    assert_eq!(e.state.toasts.len(), 1, "one toast: {:?}", e.state.toasts);
    let toast = e.state.toasts[0].clone();
    assert_eq!(toast.text, viewpoints::deleted("Billing"));
    let (label, action) = toast.action.expect("the toast offers Undo");
    assert_eq!(label, viewpoints::UNDO);
    e.state.dispatch(action);
    assert_eq!(e.whole().viewpoints.get(BILLING), Some(&before));
}

/// The toast's Undo delete, taken right after deleting Billing.
fn undo_delete_action(e: &mut Env) -> UiAction {
    e.state.toasts.clear();
    e.state.dispatch(UiAction::DeleteViewpoint(BILLING.into()));
    let toast = e.state.toasts.pop().expect("a toast");
    toast.action.expect("the toast offers Undo").1
}

#[test]
fn undo_delete_never_reverts_a_later_edit() {
    let mut e = Env::new();
    let action = undo_delete_action(&mut e);
    e.state
        .dispatch(UiAction::Doc(schemahouse::canvas::DocCommand::MoveTables {
            moves: vec![(qn("users"), 4000, 4000)],
        }));
    let after_move = e.whole().clone();
    e.state.dispatch(action);
    assert_eq!(e.whole(), &after_move, "the move stays, nothing is undone");
    assert!(!e.whole().viewpoints.contains_key(BILLING));
    assert!(
        e.state
            .toasts
            .iter()
            .any(|t| t.text == viewpoints::CANT_UNDO_DELETE),
        "{:?}",
        e.state.toasts
    );
}

#[test]
fn undo_delete_after_the_delete_was_already_undone_changes_nothing() {
    let mut e = Env::new();
    let action = undo_delete_action(&mut e);
    e.state.dispatch(UiAction::Undo);
    let restored = e.whole().clone();
    assert!(restored.viewpoints.contains_key(BILLING));
    let undo_len = e.ws().history.undo_len();
    e.state.dispatch(action);
    assert_eq!(e.whole(), &restored);
    assert_eq!(e.ws().history.undo_len(), undo_len);
}

#[test]
fn closing_the_project_drops_the_undo_delete_toast() {
    let mut e = Env::new();
    undo_delete_action(&mut e);
    e.state
        .toast_with("again", viewpoints::UNDO, UiAction::Undo);
    e.state.toast("a plain notice");
    e.state.close_workspace();
    assert!(
        e.state.toasts.iter().all(|t| t.action.is_none()),
        "{:?}",
        e.state.toasts
    );
    assert!(e.state.toasts.iter().any(|t| t.text == "a plain notice"));
}

#[test]
fn the_palette_commands_follow_the_shown_canvas() {
    let mut e = Env::new();
    let reason = |s: &AppState, id| command_registry::command(id).disabled_reason(s);
    assert_eq!(
        reason(&e.state, CommandId::ShowWholeDiagram).as_deref(),
        Some(viewpoints::ALREADY_WHOLE)
    );
    assert_eq!(
        reason(&e.state, CommandId::SaveAsViewpoint).as_deref(),
        Some(viewpoints::SESSION_FIRST)
    );
    assert_eq!(
        reason(&e.state, CommandId::RenameViewpoint).as_deref(),
        Some(viewpoints::VIEWPOINT_FIRST)
    );
    assert_eq!(
        reason(&e.state, CommandId::DeleteViewpoint).as_deref(),
        Some(viewpoints::VIEWPOINT_FIRST)
    );
    let opens: Vec<(String, UiAction)> = command_registry::entries(&e.state)
        .into_iter()
        .filter(|x| x.id == CommandId::OpenViewpoint)
        .map(|x| (x.title, x.action))
        .collect();
    assert_eq!(
        opens,
        [(
            "Open viewpoint Billing".to_string(),
            UiAction::OpenViewpoint(BILLING.into())
        )]
    );

    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    for id in [
        CommandId::ShowWholeDiagram,
        CommandId::RenameViewpoint,
        CommandId::DeleteViewpoint,
    ] {
        assert_eq!(reason(&e.state, id), None, "{id:?}");
    }
    let run = |s: &mut AppState, id| {
        let a = command_registry::command(id).action(s).unwrap();
        s.dispatch(a);
    };
    run(&mut e.state, CommandId::RenameViewpoint);
    assert!(matches!(e.prompt().2, NamePurpose::Rename { id } if id == BILLING));
    e.state.dispatch(UiAction::CloseDialog);
    run(&mut e.state, CommandId::DeleteViewpoint);
    assert!(e.whole().viewpoints.is_empty());

    e.focus("orders");
    assert_eq!(reason(&e.state, CommandId::SaveAsViewpoint), None);
    run(&mut e.state, CommandId::SaveAsViewpoint);
    assert_eq!(e.prompt().0, "Focus: orders");
    e.state.dispatch(UiAction::CloseDialog);
    run(&mut e.state, CommandId::ShowWholeDiagram);
    assert_eq!(e.surface(), &Surface::Whole);
}

#[test]
fn with_saving_blocked_viewpoint_edits_are_refused() {
    let mut e = Env::new();
    e.state.canvas_selection = names(&["users"]);
    e.focus("orders");
    e.state.workspace.as_mut().unwrap().save_error = Some(SaveError {
        message: "Not saving layout changes: conflict markers".into(),
        blocked: true,
    });
    let before = e.whole().clone();
    for id in [
        CommandId::SaveAsViewpoint,
        CommandId::NewViewpointFromSelection,
    ] {
        assert_eq!(
            command_registry::command(id)
                .disabled_reason(&e.state)
                .as_deref(),
            Some(command_registry::NOT_EDITABLE),
            "{id:?}"
        );
    }
    // Even when asked directly, nothing is created, renamed or deleted.
    e.state.dispatch(UiAction::SaveSessionAsViewpoint);
    assert!(e.state.dialog.is_none());
    assert!(
        matches!(e.surface(), Surface::Session(_)),
        "the focus stays"
    );
    e.state.dispatch(UiAction::RenameViewpoint(BILLING.into()));
    assert!(e.state.dialog.is_none());
    e.state.dispatch(UiAction::DeleteViewpoint(BILLING.into()));
    assert_eq!(e.whole(), &before);
    assert!(e.state.toasts.iter().any(|t| t.text == EDITS_PAUSED));
}

/// `users` is referenced by `n` tables.
fn hub_schema(n: usize) -> SchemaModel {
    let mut s = schema();
    for i in 0..n {
        s.insert_table(table(&format!("t{i:03}"), &[("user_id", "users")]));
    }
    s
}

#[test]
fn following_relations_past_the_limit_asks_first() {
    let mut e = Env::with(hub_schema(FOCUS_LIMIT + 10));
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    e.state.dispatch(UiAction::AddToCanvas(vec![qn("users")]));
    assert_eq!(e.members(), names(&["invoices", "orders", "users"]));
    let len = e.ws().history.undo_len();

    e.state.dispatch(UiAction::FollowRelations(qn("users")));
    let count = 3 + FOCUS_LIMIT + 10;
    match e.state.dialog.as_ref() {
        Some(Dialog::CanvasLimit(p)) => {
            assert_eq!(p.count, count);
            assert_eq!(p.tables.len(), FOCUS_LIMIT + 10);
        }
        other => panic!("no prompt: {:?}", other.map(Dialog::kind)),
    }
    assert_eq!(e.members().len(), 3, "nothing added before the answer");
    e.state.dispatch(UiAction::CloseDialog);
    assert_eq!(e.members().len(), 3, "Cancel adds nothing");

    e.state.dispatch(UiAction::FollowRelations(qn("users")));
    let Some(Dialog::CanvasLimit(p)) = e.state.dialog.as_ref() else {
        panic!("asked again");
    };
    let tables = p.tables.clone();
    e.state.dispatch(UiAction::ConfirmAddToCanvas(tables));
    assert!(e.state.dialog.is_none());
    assert_eq!(e.members().len(), count);
    assert_eq!(e.ws().history.undo_len(), len + 1, "one undoable step");
}

#[test]
fn following_relations_within_the_limit_adds_at_once() {
    let mut e = Env::with(hub_schema(FOCUS_LIMIT - 3));
    e.state.dispatch(UiAction::OpenViewpoint(BILLING.into()));
    e.state.dispatch(UiAction::AddToCanvas(vec![qn("users")]));
    e.state.dispatch(UiAction::FollowRelations(qn("users")));
    assert!(e.state.dialog.is_none());
    assert_eq!(e.members().len(), FOCUS_LIMIT);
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

fn surface(h: &Harness<'_, SchemaHouseApp>) -> Surface {
    h.state().state.workspace.as_ref().unwrap().surface.clone()
}

#[test]
fn the_viewpoints_tab_lists_opens_renames_and_deletes() {
    let e = Env::new();
    let mut h = harness(e.state);
    h.get_by_label(SidebarTab::Viewpoints.label()).click();
    h.run_steps(2);
    assert_eq!(h.state().state.sidebar.tab, SidebarTab::Viewpoints);
    let new = h.get_by_label(viewpoints::NEW_FROM_SELECTION);
    assert!(new.accesskit_node().is_disabled(), "no selection yet");
    h.get_by_label("Billing").click();
    h.run_steps(2);
    assert_eq!(surface(&h), Surface::Viewpoint(BILLING.into()));

    h.get_by_label(&viewpoints::menu_label("Billing")).click();
    h.run_steps(2);
    h.get_by_label(viewpoints::RENAME).click();
    // The prompt's first frame only measures it.
    h.run_steps(4);
    assert!(matches!(
        h.state().state.dialog,
        Some(Dialog::ViewpointName(_))
    ));
    h.get_by_label(viewpoints::NAME_LABEL);
    h.get_by_label(viewpoints::CANCEL).click();
    h.run_steps(2);
    assert!(h.state().state.dialog.is_none());

    h.get_by_label(&viewpoints::menu_label("Billing")).click();
    h.run_steps(2);
    h.get_by_label(viewpoints::DELETE).click();
    // The toast's first frame only measures it.
    h.run_steps(4);
    assert_eq!(surface(&h), Surface::Whole);
    h.get_by_label(viewpoints::NO_VIEWPOINTS);
    h.get_by_label(viewpoints::UNDO).click();
    h.run_steps(2);
    h.get_by_label("Billing");
}

#[test]
fn save_as_viewpoint_is_offered_by_the_focus_bar_and_the_paths_panel() {
    let e = Env::new();
    let mut h = harness(e.state);
    dispatch(&mut h, UiAction::FocusOn(qn("orders")));
    let deadline = Instant::now() + Duration::from_secs(30);
    while h.state().state.focus_pending() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
        h.run_steps(1);
    }
    h.get_by_label(viewpoints::SAVE_AS_VIEWPOINT).click();
    h.run_steps(4);
    h.get_by_label(viewpoints::SAVE).click();
    h.run_steps(2);
    let ws = h.state().state.workspace.as_ref().unwrap();
    let saved: Vec<&String> = ws
        .doc
        .as_ref()
        .unwrap()
        .viewpoints
        .iter()
        .filter(|(_, v)| v.name == "Focus: orders")
        .map(|(id, _)| id)
        .collect();
    assert_eq!(saved.len(), 1);
    assert_eq!(ws.surface, Surface::Viewpoint(saved[0].clone()));

    dispatch(
        &mut h,
        UiAction::FindPath {
            from: qn("invoices"),
            to: qn("customers"),
        },
    );
    h.get_by_label(viewpoints::SAVE_AS_VIEWPOINT).click();
    h.run_steps(2);
    assert!(matches!(
        h.state().state.dialog,
        Some(Dialog::ViewpointName(_))
    ));
}

#[test]
fn the_new_viewpoint_button_uses_the_canvas_selection() {
    let e = Env::new();
    let mut h = harness(e.state);
    dispatch(&mut h, UiAction::SetSidebarTab(SidebarTab::Viewpoints));
    dispatch(
        &mut h,
        UiAction::SelectTables(vec![qn("orders"), qn("customers")]),
    );
    assert_eq!(
        h.state().state.canvas_selection,
        names(&["orders", "customers"])
    );
    let new = h.get_by_label(viewpoints::NEW_FROM_SELECTION);
    assert!(!new.accesskit_node().is_disabled());
    new.click();
    h.run_steps(4);
    h.get_by_label(viewpoints::SAVE).click();
    h.run_steps(2);
    let s = &h.state().state;
    assert_eq!(s.canvas_members(), Some(names(&["orders", "customers"])));
}

// ------------------------------------------------------------- AE5 (app)

const WAIT: Duration = Duration::from_secs(60);

fn migrations(root: &Path) -> std::path::PathBuf {
    root.join("db/migrations")
}

fn settled(s: &AppState) -> bool {
    matches!(support::project_state(s), Some(ProjectState::InSync))
        && s.dialog.is_none()
        && s.workspace
            .as_ref()
            .is_some_and(|w| w.snapshot.is_some() && !w.build.is_busy() && !w.applying)
}

const AE5_INIT: &str = "-- migrate:up
CREATE TABLE users (id serial PRIMARY KEY, email text);
CREATE TABLE orders (id serial PRIMARY KEY, user_id int REFERENCES users (id));
CREATE TABLE legacy_sessions (token text, expires timestamp);
-- migrate:down
DROP TABLE legacy_sessions;
DROP TABLE orders;
DROP TABLE users;
";

const AE5_CHANGE: &str = "-- migrate:up
ALTER TABLE users RENAME TO accounts;
DROP TABLE legacy_sessions;
CREATE TABLE audit_log (id serial PRIMARY KEY, account_id int REFERENCES accounts (id));
-- migrate:down
DROP TABLE audit_log;
ALTER TABLE accounts RENAME TO users;
";

#[test]
fn ae5_a_renamed_table_keeps_its_place_and_its_outside_count_rises() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(migrations(&root)).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(migrations(&root).join("20240101000000_init.sql"), AE5_INIT).unwrap();
    support::first_build_parse_only(&rt, tmp.path(), &root);
    let services = support::fake_services(
        &rt,
        tmp.path(),
        Arc::new(support::NoDockerBuildRunner::default()),
    );
    let mut s = AppState::new(services, Prefs::default());
    s.dispatch(UiAction::OpenPath(migrations(&root)));
    assert!(s.run_until(WAIT, settled), "opened");

    let users = qn("users");
    let legacy = qn("legacy_sessions");
    s.canvas_selection = [users.clone(), legacy.clone()].into();
    s.dispatch(UiAction::NewViewpointFromSelection(vec![
        users.clone(),
        legacy.clone(),
    ]));
    s.dispatch(UiAction::SubmitViewpointName("Billing".into()));
    let ws = s.workspace.as_ref().unwrap();
    let id = ws
        .surface
        .viewpoint()
        .expect("Billing is shown")
        .to_string();
    let place = ws.doc.as_ref().unwrap().viewpoints[&id].tables[&users];
    let outside = |s: &AppState, q: &QualifiedName| {
        s.workspace
            .as_ref()
            .unwrap()
            .surface_view()
            .unwrap()
            .outside[q]
    };
    let before = outside(&s, &users);

    std::fs::write(
        migrations(&root).join("20240201000000_change.sql"),
        AE5_CHANGE,
    )
    .unwrap();
    s.inspect(false);
    loop {
        assert!(s.run_until(WAIT, |s| {
            s.dialog.is_some()
                || s.workspace
                    .as_ref()
                    .is_some_and(|w| w.new_migrations_bar().is_some() && !w.build.is_busy())
        }));
        match s.dialog.as_ref().map(Dialog::kind) {
            Some("diff_preview") => break,
            Some("trust") => s.dispatch(UiAction::TrustFolder),
            Some("build_error") | None => s.dispatch(UiAction::BuildParseOnly),
            other => panic!("unexpected dialog {other:?}"),
        }
    }
    let Some(Dialog::DiffPreview(d)) = s.dialog.as_ref() else {
        unreachable!()
    };
    let accounts = qn("accounts");
    assert!(d.accepted.is_rename_accepted(&users, &accounts));
    let accepted = d.accepted.clone();
    s.dispatch(UiAction::ApplyUpdate(accepted));
    assert!(s.run_until(WAIT, settled), "applied");

    let ws = s.workspace.as_ref().unwrap();
    assert_eq!(ws.surface, Surface::Viewpoint(id.clone()), "Billing stays");
    let billing = &ws.doc.as_ref().unwrap().viewpoints[&id];
    assert_eq!(
        billing.tables.keys().cloned().collect::<BTreeSet<_>>(),
        [accounts.clone()].into(),
        "accounts where users was, legacy_sessions gone, audit_log not added"
    );
    assert_eq!(billing.tables[&accounts], place);
    assert_eq!(outside(&s, &accounts), before + 1);
}
