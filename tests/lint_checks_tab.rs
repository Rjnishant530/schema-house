//! Schema-lint U6: the Checks sidebar tab. Findings grouped by rule with
//! the open count on the rail, navigation, suppress and unsuppress with a
//! reason, rule switches, Copy SQL and Copy report (R7, R8, R13, R17, R19,
//! R20; F1, F2, F4; AE8, AE9). The project is a PostgreSQL migration built
//! parse-only, so no Docker is needed.

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use schemahouse::app::actions::UiAction;
use schemahouse::app::command_registry::{self, CommandId};
use schemahouse::app::inspector::HIDDEN_TABLE;
use schemahouse::app::palette::{self, Hit};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::RecordingBuildRunner;
use schemahouse::app::sidebar::{
    COPY_REPORT, DISABLED_RULES, NO_FINDINGS, PARSE_ONLY_NOTE, REASON_HINT, SHOW_SUPPRESSED,
    checks_rail_label, copy_sql_label, finding_label, rule_off_label, rule_on_label,
    suppress_label, unsuppress_label,
};
use schemahouse::app::state::{AppState, SidebarTab, Workspace};
use schemahouse::app::{CanvasRequest, SchemaHouseApp};
use schemahouse::canvas::DocCommand;
use sh_lint::{Finding, Rule};
use sh_model::{QualifiedName, Snapshot};

const WAIT: Duration = Duration::from_secs(60);

/// customers ← orders (unindexed FK, duplicate index), and `audit` with no
/// primary key and no relationship: one finding of each of four rules.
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

/// A schema with nothing to report.
const CLEAN_MIGRATION: &str = "-- migrate:up
CREATE TABLE customers (id serial PRIMARY KEY);
CREATE TABLE orders (id serial PRIMARY KEY, customer_id integer REFERENCES customers (id));
CREATE INDEX orders_customer_idx ON orders (customer_id);
-- migrate:down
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
    fn migrations(&self) -> PathBuf {
        self.root.join("db/migrations")
    }

    fn ws(&self) -> &Workspace {
        self.h.state().state.workspace.as_ref().unwrap()
    }

    fn state(&mut self) -> &mut AppState {
        &mut self.h.state_mut().state
    }

    fn open(&self) -> Vec<Finding> {
        self.ws().findings().unwrap().open.clone()
    }

    /// The open finding of `rule` on `table`.
    fn finding(&self, rule: Rule, table: &str) -> Finding {
        self.open()
            .into_iter()
            .find(|f| f.rule == rule && f.table.name == table)
            .unwrap_or_else(|| panic!("no {rule} on {table}: {:?}", self.open()))
    }

    fn label(&self, f: &Finding) -> String {
        let ws = self.ws();
        let hidden = ws.doc.as_ref().unwrap().is_hidden(&f.table);
        finding_label(f, ws.dialect(), hidden)
    }

    fn show_checks(&mut self) {
        self.state()
            .dispatch(UiAction::SetSidebarTab(SidebarTab::Checks));
        self.h.run();
    }
}

/// A PostgreSQL project with `sql` as its only migration, built
/// parse-only, opened with its findings computed and the Checks tab shown.
fn env_with(sql: &str, executed: bool) -> Env {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    let migrations = root.join("db/migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(migrations.join("20240101000000_init.sql"), sql).unwrap();
    support::first_build_parse_only(&rt, tmp.path(), &root);
    if executed {
        let path = migrations.join("schemahouse.snapshot.json");
        let mut snap = Snapshot::from_json_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        snap.provenance.executed = true;
        snap.provenance.source = sh_model::SourceKind::Database;
        std::fs::write(&path, snap.to_json_string()).unwrap();
    }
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
    let h = support::app_harness(SchemaHouseApp::with_state(state), egui::vec2(1280.0, 800.0));
    let mut e = Env {
        _rt: rt,
        _tmp: tmp,
        root,
        h,
    };
    e.show_checks();
    e
}

fn env() -> Env {
    env_with(PG_MIGRATION, false)
}

fn q(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

/// The text the last frame put on the clipboard.
fn copied(h: &Harness<'_, SchemaHouseApp>) -> Option<String> {
    h.output()
        .platform_output
        .commands
        .iter()
        .find_map(|c| match c {
            egui::OutputCommand::CopyText(t) => Some(t.clone()),
            _ => None,
        })
}

/// Clicks `label` and returns what that click put on the clipboard.
fn click_and_copy(e: &mut Env, label: &str) -> Option<String> {
    e.h.get_by_label(label).click();
    // One frame per queued event: the last one is the click's.
    e.h.step();
    let text = copied(&e.h);
    e.h.run();
    text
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

#[test]
fn the_rail_names_the_open_count_and_the_tab_lists_findings_grouped_by_rule() {
    let e = env();
    let open = e.open();
    assert_eq!(open.len(), 4, "{open:?}");
    let label = checks_rail_label(Some(4));
    assert!(label.contains('4'), "{label}");
    e.h.get_by_label(&label);
    for rule in [
        Rule::NoPrimaryKey,
        Rule::FkWithoutIndex,
        Rule::RedundantIndex,
        Rule::IsolatedTable,
    ] {
        e.h.get_by_label(&rule_off_label(rule));
    }
    assert!(
        e.h.query_by_label(&rule_off_label(Rule::FkTypeMismatch))
            .is_none()
    );
    for f in &open {
        e.h.get_by_label(&e.label(f));
    }
    // No suppressions and no switched-off rules yet.
    assert!(e.h.query_by_label(DISABLED_RULES).is_none());
}

#[test]
fn clicking_a_finding_selects_its_table_and_centres_it() {
    let mut e = env();
    let f = e.finding(Rule::NoPrimaryKey, "audit");
    e.h.get_by_label(&e.label(&f)).click();
    e.h.run();
    let s = &e.h.state().state;
    assert_eq!(s.sidebar.selected, Some(q("audit")));
    assert!(
        s.action_log()
            .contains(&UiAction::SelectFinding(q("audit")))
    );
    assert_eq!(e.h.state().canvas.selection().len(), 1);
    e.h.get_by_label("Table public.audit");

    e.state().dispatch(UiAction::SelectFinding(q("orders")));
    assert!(
        e.state()
            .canvas_requests
            .contains(&CanvasRequest::Center(q("orders")))
    );
}

#[test]
fn a_finding_on_a_hidden_table_opens_the_inspector_without_centring() {
    let mut e = env();
    e.state()
        .dispatch(UiAction::Doc(DocCommand::SetTableHidden {
            tables: vec![q("audit")],
            hidden: true,
        }));
    e.h.run();
    let f = e.finding(Rule::NoPrimaryKey, "audit");
    let label = e.label(&f);
    assert!(label.contains("hidden"), "{label}");
    e.h.get_by_label(&label).click();
    e.h.run();
    assert_eq!(e.h.state().state.sidebar.selected, Some(q("audit")));
    e.h.get_by_label("Table public.audit");
    e.h.get_by_label(HIDDEN_TABLE);

    e.state().dispatch(UiAction::SelectFinding(q("audit")));
    assert!(
        !e.state()
            .canvas_requests
            .iter()
            .any(|r| matches!(r, CanvasRequest::Center(_))),
        "{:?}",
        e.state().canvas_requests
    );
}

#[test]
fn suppress_with_a_reason_then_show_suppressed_and_unsuppress() {
    let mut e = env();
    let f = e.finding(Rule::NoPrimaryKey, "audit");
    let row = e.label(&f);
    e.h.get_by_label(&suppress_label(&row)).click();
    e.h.run();
    let field = e.h.get_by_label(REASON_HINT);
    field.focus();
    field.type_text("log table");
    e.h.run();
    e.h.key_press(egui::Key::Enter);
    e.h.run();

    assert!(e.h.query_by_label(&row).is_none(), "the row left the list");
    assert_eq!(e.open().len(), 3);
    e.h.get_by_label(&checks_rail_label(Some(3)));
    let suppressed = &e.ws().findings().unwrap().suppressed;
    assert_eq!(suppressed.len(), 1);
    assert_eq!(suppressed[0].reason, "log table");

    e.h.get_by_label(SHOW_SUPPRESSED).click();
    e.h.run();
    e.h.get_by_label(&row);
    e.h.get_by_label_contains("log table");
    e.h.get_by_label(&unsuppress_label(&row)).click();
    e.h.run();
    assert_eq!(e.open().len(), 4);
    assert!(e.ws().findings().unwrap().suppressed.is_empty());
    e.h.get_by_label(&checks_rail_label(Some(4)));
}

#[test]
fn escape_cancels_a_suppression() {
    let mut e = env();
    let f = e.finding(Rule::IsolatedTable, "audit");
    let row = e.label(&f);
    e.h.get_by_label(&suppress_label(&row)).click();
    e.h.run();
    e.h.get_by_label(REASON_HINT).focus();
    e.h.run();
    e.h.key_press(egui::Key::Escape);
    e.h.run();
    assert!(e.h.query_by_label(REASON_HINT).is_none());
    assert_eq!(e.open().len(), 4);
    e.h.get_by_label(&row);
}

#[test]
fn a_parse_only_diagram_says_findings_may_differ_and_an_executed_one_does_not() {
    let e = env();
    assert!(e.ws().not_executed);
    e.h.get_by_label(PARSE_ONLY_NOTE);

    let e = env_with(PG_MIGRATION, true);
    assert!(!e.ws().not_executed);
    assert!(e.h.query_by_label(PARSE_ONLY_NOTE).is_none());
    assert_eq!(e.open().len(), 4, "the same findings");
}

#[test]
fn copy_sql_on_a_redundant_index_copies_drop_index_and_changes_no_file() {
    let mut e = env();
    let before = files(&e.root);
    let f = e.finding(Rule::RedundantIndex, "orders");
    let label = copy_sql_label(&e.label(&f));
    let text = click_and_copy(&mut e, &label).expect("copied");
    assert!(text.starts_with("DROP INDEX"), "{text}");
    assert_eq!(
        text,
        sh_export::drop_index_sql(
            sh_model::Dialect::PostgreSql,
            &q("orders"),
            "orders_placed_idx"
        )
    );
    assert_eq!(files(&e.root), before, "nothing was written");
    assert!(
        e.h.state()
            .state
            .toasts
            .iter()
            .any(|t| t.text.contains("Copied")),
        "a Copied toast"
    );

    // fk-without-index copies a CREATE INDEX.
    let f = e.finding(Rule::FkWithoutIndex, "orders");
    let label = copy_sql_label(&e.label(&f));
    let text = click_and_copy(&mut e, &label).expect("copied");
    assert!(text.starts_with("CREATE INDEX"), "{text}");
    assert!(text.contains("customer_id"), "{text}");
}

#[test]
fn copy_sql_is_offered_only_for_index_findings() {
    let e = env();
    for (rule, table) in [
        (Rule::NoPrimaryKey, "audit"),
        (Rule::IsolatedTable, "audit"),
    ] {
        let label = copy_sql_label(&e.label(&e.finding(rule, table)));
        assert!(e.h.query_by_label(&label).is_none(), "{label}");
    }
    for (rule, table) in [
        (Rule::RedundantIndex, "orders"),
        (Rule::FkWithoutIndex, "orders"),
    ] {
        e.h.get_by_label(&copy_sql_label(&e.label(&e.finding(rule, table))));
    }
}

#[test]
fn turning_a_rule_off_and_on_is_undoable_and_saved() {
    let mut e = env();
    let isolated = e.finding(Rule::IsolatedTable, "audit");
    let row = e.label(&isolated);
    e.h.get_by_label(&rule_off_label(Rule::IsolatedTable))
        .click();
    e.h.run();
    assert!(e.h.query_by_label(&row).is_none(), "the group is gone");
    e.h.get_by_label(&checks_rail_label(Some(3)));
    e.h.get_by_label(DISABLED_RULES);
    e.h.get_by_label(&rule_on_label(Rule::IsolatedTable));

    e.state().dispatch(UiAction::SaveNow);
    assert!(
        e.state()
            .run_until(WAIT, |s| !s.workspace.as_ref().unwrap().autosave.is_dirty())
    );
    let text = std::fs::read_to_string(e.migrations().join("schemahouse.toml")).unwrap();
    assert!(
        text.contains("[lint.rules.\"isolated-table\"]\nenabled = false\n"),
        "{text}"
    );

    e.h.get_by_label(&rule_on_label(Rule::IsolatedTable))
        .click();
    e.h.run();
    e.h.get_by_label(&row);
    assert!(e.h.query_by_label(DISABLED_RULES).is_none());

    // Undo reverses each step: off again, then on.
    e.state().dispatch(UiAction::Undo);
    e.h.run();
    assert!(e.h.query_by_label(&row).is_none());
    e.state().dispatch(UiAction::Undo);
    e.h.run();
    e.h.get_by_label(&row);
    e.h.get_by_label(&checks_rail_label(Some(4)));
}

#[test]
fn rule_switches_and_suppress_are_disabled_while_read_only() {
    let mut e = env();
    e.state().workspace.as_mut().unwrap().applying = true;
    e.h.run();
    let f = e.finding(Rule::NoPrimaryKey, "audit");
    e.h.get_by_label(&rule_off_label(Rule::NoPrimaryKey))
        .click();
    e.h.get_by_label(&suppress_label(&e.label(&f))).click();
    e.h.run();
    assert_eq!(e.open().len(), 4);
    assert!(e.h.query_by_label(REASON_HINT).is_none());
}

#[test]
fn copy_report_copies_the_markdown_report_of_the_open_findings() {
    let mut e = env();
    let expected = sh_lint::report_markdown(&e.open(), sh_model::Dialect::PostgreSql);
    assert_eq!(
        click_and_copy(&mut e, COPY_REPORT).as_deref(),
        Some(expected.as_str())
    );

    // The palette command copies the same text.
    e.state().dispatch(UiAction::CopyChecksReport);
    e.h.step();
    assert_eq!(copied(&e.h), Some(expected));
}

#[test]
fn a_schema_without_findings_shows_an_empty_state() {
    let e = env_with(CLEAN_MIGRATION, false);
    assert!(e.open().is_empty(), "{:?}", e.open());
    e.h.get_by_label(NO_FINDINGS);
    e.h.get_by_label(&checks_rail_label(Some(0)));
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
fn the_palette_shows_the_checks_tab_and_copies_the_report() {
    let mut e = env();
    e.state()
        .dispatch(UiAction::SetSidebarTab(SidebarTab::Tables));
    run_palette_action(&mut e, "show checks", CommandId::ShowChecks);
    assert_eq!(e.h.state().state.sidebar.tab, SidebarTab::Checks);
    run_palette_action(&mut e, "copy checks report", CommandId::CopyChecksReport);
    assert!(
        e.h.state()
            .state
            .action_log()
            .contains(&UiAction::CopyChecksReport)
    );

    // Not offered while the schema is being checked.
    e.state().workspace.as_mut().unwrap().schema_revision += 1;
    let reason =
        command_registry::command(CommandId::CopyChecksReport).disabled_reason(&e.h.state().state);
    assert_eq!(reason.as_deref(), Some(command_registry::CHECKS_PENDING));
}
