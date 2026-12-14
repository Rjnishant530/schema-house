//! Schema-lint U7: finding markers on the canvas, the "Show only tables
//! with findings" filter and the inspector's Findings section (R9, R10,
//! R11, R13; KTD13; F1). The project is a PostgreSQL migration built
//! parse-only, so no Docker is needed.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use schemahouse::app::SchemaHouseApp;
use schemahouse::app::actions::UiAction;
use schemahouse::app::command_registry::{self, CommandId};
use schemahouse::app::inspector::{FINDINGS, row_mark_label};
use schemahouse::app::palette::{self, Hit};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::RecordingBuildRunner;
use schemahouse::app::sidebar::{REASON_HINT, finding_label, suppress_label};
use schemahouse::app::state::{AppState, SidebarTab, Workspace};
use schemahouse::canvas::{DocCommand, marker_label};
use sh_lint::{Finding, Rule, Severity};
use sh_model::QualifiedName;

const WAIT: Duration = Duration::from_secs(60);

/// customers ← orders (unindexed FK, duplicate index: a warning and an
/// info), and `audit` with no primary key and no relationship (two
/// findings). `customers` has none.
const PG_MIGRATION: &str = "-- migrate:up
CREATE TABLE customers (id serial PRIMARY KEY, name text NOT NULL);
CREATE TABLE orders (
    id serial PRIMARY KEY,
    customer_id integer NOT NULL REFERENCES customers (id),
    placed_at timestamptz
);
CREATE INDEX orders_placed_idx ON orders (placed_at);
CREATE INDEX orders_placed_again ON orders (placed_at);
CREATE TABLE audit (payload text);
-- migrate:down
DROP TABLE audit;
DROP TABLE orders;
DROP TABLE customers;
";

struct Env {
    _rt: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
    root: PathBuf,
    h: Harness<'static, SchemaHouseApp>,
}

impl Env {
    fn ws(&self) -> &Workspace {
        self.h.state().state.workspace.as_ref().unwrap()
    }

    fn state(&mut self) -> &mut AppState {
        &mut self.h.state_mut().state
    }

    fn open(&self) -> Vec<Finding> {
        self.ws().findings().unwrap().open.clone()
    }

    fn findings_on(&self, table: &str) -> Vec<Finding> {
        self.open()
            .into_iter()
            .filter(|f| f.table.name == table)
            .collect()
    }

    fn label(&self, f: &Finding) -> String {
        finding_label(f, self.ws().dialect(), false)
    }

    /// Selects `table` (inspector) and shows the Tables tab, so the
    /// inspector is the only place listing findings.
    fn inspect(&mut self, table: &str) {
        self.state().dispatch(UiAction::SelectTable(q(table)));
        self.state()
            .dispatch(UiAction::SetSidebarTab(SidebarTab::Tables));
        self.h.run();
    }

    fn highlight(&self) -> Option<BTreeSet<QualifiedName>> {
        self.h
            .state()
            .state
            .canvas_highlight()
            .map(|h| (*h).clone())
    }
}

fn env() -> Env {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    let migrations = root.join("db/migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(migrations.join("20240101000000_init.sql"), PG_MIGRATION).unwrap();
    support::first_build_parse_only(&rt, tmp.path(), &root);
    let services =
        support::fake_services(&rt, tmp.path(), Arc::new(RecordingBuildRunner::default()));
    let mut state = AppState::new(services, Prefs::default());
    state.dispatch(UiAction::OpenPath(migrations));
    assert!(
        state.run_until(WAIT, |s| s.busy.is_none()
            && s.workspace.as_ref().is_some_and(|w| w.findings().is_some())),
        "findings computed"
    );
    state.dialog = None;
    let mut h = support::app_harness(SchemaHouseApp::with_state(state), egui::vec2(1280.0, 800.0));
    h.run();
    Env {
        _rt: rt,
        _tmp: tmp,
        root,
        h,
    }
}

fn q(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn set(names: &[&str]) -> BTreeSet<QualifiedName> {
    names.iter().map(|n| q(n)).collect()
}

/// Every file of the project and its bytes.
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.insert(p.clone(), std::fs::read(&p).unwrap());
            }
        }
    }
    out
}

fn toolbar_label(id: CommandId) -> &'static str {
    command_registry::command(id).label
}

#[test]
fn tables_with_open_findings_carry_a_marker_and_the_others_none() {
    let e = env();
    let marks = e.ws().finding_markers().expect("findings computed");
    let orders = &marks[&q("orders")];
    assert_eq!(orders.marker.count, 2);
    assert_eq!(orders.marker.severity, Severity::Warning);
    assert_eq!(marks[&q("audit")].marker.count, 2);
    assert!(!marks.contains_key(&q("customers")));

    e.h.get_by_label(&marker_label(&q("orders"), 2));
    e.h.get_by_label(&marker_label(&q("audit"), 2));
    for n in 1..=3 {
        assert!(
            e.h.query_by_label(&marker_label(&q("customers"), n))
                .is_none()
        );
    }
}

#[test]
fn the_marker_preference_hides_every_marker_and_changes_no_project_file() {
    let mut e = env();
    let before = files(&e.root);
    let toggle = toolbar_label(CommandId::ToggleFindingMarkers);
    e.h.get_by_label(toggle).click();
    e.h.run();
    assert!(!e.h.state().state.prefs.finding_markers);
    assert!(e.h.state().state.prefs_dirty, "a per-user preference");
    assert!(e.h.query_by_label(&marker_label(&q("orders"), 2)).is_none());
    assert!(e.h.query_by_label(&marker_label(&q("audit"), 2)).is_none());
    e.state().flush_blocking().unwrap();
    assert_eq!(files(&e.root), before, "schemahouse.toml is unchanged");

    e.h.get_by_label(toggle).click();
    e.h.run();
    assert!(e.h.state().state.prefs.finding_markers);
    e.h.get_by_label(&marker_label(&q("orders"), 2));
}

#[test]
fn the_filter_dims_tables_without_findings_and_combines_with_search() {
    let mut e = env();
    assert_eq!(e.highlight(), None);
    e.h.get_by_label(toolbar_label(CommandId::ToggleFindingsFilter))
        .click();
    e.h.run();
    assert!(e.h.state().state.findings_filter);
    assert_eq!(e.highlight(), Some(set(&["orders", "audit"])));

    // "customer" matches customers (name) and orders (customer_id): only
    // orders matches both.
    e.state().sidebar.search = "customer".into();
    e.h.run();
    assert_eq!(e.highlight(), Some(set(&["orders"])));

    e.h.get_by_label(toolbar_label(CommandId::ToggleFindingsFilter))
        .click();
    e.h.run();
    assert!(!e.h.state().state.findings_filter);
    assert_eq!(e.highlight(), Some(set(&["customers", "orders"])));
    e.state().sidebar.search.clear();
    e.h.run();
    assert_eq!(e.highlight(), None);
}

#[test]
fn a_suppressed_finding_leaves_the_marker_and_the_filter() {
    let mut e = env();
    e.state().findings_filter = true;
    for f in e.findings_on("audit") {
        e.state()
            .dispatch(UiAction::Doc(DocCommand::SetSuppression {
                table: f.table.clone(),
                key: f.key(),
                value: Some(sh_model::Suppression::default()),
            }));
    }
    e.h.run();
    assert!(!e.ws().finding_markers().unwrap().contains_key(&q("audit")));
    assert_eq!(e.highlight(), Some(set(&["orders"])));
    assert!(e.h.query_by_label(&marker_label(&q("audit"), 2)).is_none());
}

#[test]
fn the_inspector_lists_a_tables_findings_and_marks_the_named_fk_and_index() {
    let mut e = env();
    e.inspect("orders");
    e.h.get_by_label("Table public.orders");
    e.h.get_by_label(FINDINGS);
    let findings = e.findings_on("orders");
    assert_eq!(findings.len(), 2, "{findings:?}");
    for f in &findings {
        e.h.get_by_label(&f.message);
        e.h.get_by_label(&suppress_label(&e.label(f)));
    }
    let fk = findings
        .iter()
        .find(|f| f.rule == Rule::FkWithoutIndex)
        .unwrap();
    let index = findings
        .iter()
        .find(|f| f.rule == Rule::RedundantIndex)
        .unwrap();
    e.h.get_by_label(&row_mark_label(&fk.message));
    e.h.get_by_label(&row_mark_label(&index.message));

    e.inspect("customers");
    e.h.get_by_label("Table public.customers");
    assert!(e.h.query_by_label(FINDINGS).is_none());
}

/// The SetSuppression commands `e` applied.
fn suppressions(e: &Env) -> Vec<DocCommand> {
    e.h.state()
        .state
        .action_log()
        .iter()
        .filter_map(|a| match a {
            UiAction::Doc(c @ DocCommand::SetSuppression { .. }) => Some(c.clone()),
            _ => None,
        })
        .collect()
}

fn type_reason_and_enter(e: &mut Env, reason: &str) {
    let field = e.h.get_by_label(REASON_HINT);
    field.focus();
    field.type_text(reason);
    e.h.run();
    e.h.key_press(egui::Key::Enter);
    e.h.run();
}

#[test]
fn suppress_in_the_inspector_makes_the_same_change_as_the_checks_tab() {
    // Checks tab.
    let mut tab = env();
    tab.state()
        .dispatch(UiAction::SetSidebarTab(SidebarTab::Checks));
    tab.h.run();
    let f = tab
        .findings_on("audit")
        .into_iter()
        .find(|f| f.rule == Rule::NoPrimaryKey)
        .unwrap();
    tab.h.get_by_label(&suppress_label(&tab.label(&f))).click();
    tab.h.run();
    type_reason_and_enter(&mut tab, "log table");

    // Inspector.
    let mut ins = env();
    ins.inspect("audit");
    ins.h.get_by_label(&suppress_label(&ins.label(&f))).click();
    ins.h.run();
    type_reason_and_enter(&mut ins, "log table");

    let expected = vec![DocCommand::SetSuppression {
        table: q("audit"),
        key: f.key(),
        value: Some(sh_model::Suppression {
            reason: "log table".into(),
        }),
    }];
    assert_eq!(suppressions(&tab), expected);
    assert_eq!(suppressions(&ins), expected);
    let doc = |e: &Env| e.ws().doc.as_ref().unwrap().tables[&q("audit")].clone();
    assert_eq!(doc(&ins), doc(&tab));
    assert!(ins.h.query_by_label(&f.message).is_none());
    assert!(ins.h.query_by_label(REASON_HINT).is_none());
}

#[test]
fn inspector_suppress_is_disabled_while_read_only() {
    let mut e = env();
    e.inspect("audit");
    let f = e.findings_on("audit").remove(0);
    let label = suppress_label(&e.label(&f));
    assert!(!e.h.get_by_label(&label).accesskit_node().is_disabled());
    e.state().workspace.as_mut().unwrap().applying = true;
    e.h.run();
    assert!(e.h.get_by_label(&label).accesskit_node().is_disabled());
}

/// Opens the palette, searches `query` and runs the first action, which
/// must be `id` and enabled.
fn run_palette_action(e: &mut Env, query: &str, id: CommandId) {
    e.h.key_press_modifiers(
        egui::Modifiers::CTRL.plus(egui::Modifiers::COMMAND),
        egui::Key::K,
    );
    e.h.run_steps(2);
    assert!(e.h.state().state.palette.open);
    e.h.event(egui::Event::Text(query.into()));
    e.h.run_steps(2);
    match palette::results(&e.h.state().state).actions.first() {
        Some(Hit::Action(entry)) => {
            assert_eq!(entry.id, id);
            assert_eq!(entry.disabled, None);
        }
        other => panic!("expected an action, got {other:?}"),
    }
    e.h.key_press(egui::Key::Enter);
    e.h.run_steps(2);
    assert!(!e.h.state().state.palette.open);
}

#[test]
fn both_toggles_are_in_the_toolbar_and_the_palette_without_the_checks_tab() {
    let mut e = env();
    assert_eq!(e.h.state().state.sidebar.tab, SidebarTab::Tables);
    let filter =
        e.h.get_by_label(toolbar_label(CommandId::ToggleFindingsFilter))
            .rect();
    let markers =
        e.h.get_by_label(toolbar_label(CommandId::ToggleFindingMarkers))
            .rect();
    assert!(
        (filter.center().y - markers.center().y).abs() < 1.0,
        "side by side"
    );

    run_palette_action(
        &mut e,
        "show only tables with findings",
        CommandId::ToggleFindingsFilter,
    );
    assert!(e.h.state().state.findings_filter);
    run_palette_action(
        &mut e,
        "show finding markers",
        CommandId::ToggleFindingMarkers,
    );
    assert!(!e.h.state().state.prefs.finding_markers);
    assert_eq!(e.h.state().state.sidebar.tab, SidebarTab::Tables);
}
