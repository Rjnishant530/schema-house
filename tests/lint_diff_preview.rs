//! Schema-lint U8: the diff preview for new migrations lists the findings
//! the change adds and resolves, after suppressions, and the suppressions
//! Apply would remove (R18, R15, KTD12; F3, F4). Apply is never blocked.
//! The projects are PostgreSQL migrations built parse-only, so no Docker
//! is needed.

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use schemahouse::app::SchemaHouseApp;
use schemahouse::app::actions::UiAction;
use schemahouse::app::dialogs::{
    CHECKS_HEADING, Dialog, DiffPreviewState, added_finding_label, removed_suppression_label,
    resolved_finding_label,
};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::state::AppState;
use schemahouse::canvas::DocCommand;
use sh_lint::Rule;
use sh_model::{Dialect, QualifiedName, Suppression, SuppressionKey, load_diagram};
use sh_project::ProjectState;

const WAIT: Duration = Duration::from_secs(60);
const PG: Option<Dialect> = Some(Dialect::PostgreSql);

fn q(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn migrations(root: &Path) -> PathBuf {
    root.join("db/migrations")
}

fn settled(s: &AppState) -> bool {
    matches!(support::project_state(s), Some(ProjectState::InSync))
        && s.dialog.is_none()
        && s.workspace.as_ref().is_some_and(|w| {
            w.snapshot.is_some() && !w.build.is_busy() && !w.applying && w.findings().is_some()
        })
}

/// A PostgreSQL project with `init` as its only migration, built
/// parse-only and opened with its findings computed.
fn open_project(rt: &tokio::runtime::Runtime, tmp: &Path, init: &str) -> (PathBuf, AppState) {
    let root = tmp.join("proj");
    std::fs::create_dir_all(migrations(&root)).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(migrations(&root).join("20240101000000_init.sql"), init).unwrap();
    support::first_build_parse_only(rt, tmp, &root);
    let services =
        support::fake_services(rt, tmp, Arc::new(support::NoDockerBuildRunner::default()));
    let mut s = AppState::new(services, Prefs::default());
    s.dispatch(UiAction::OpenPath(migrations(&root)));
    assert!(
        s.run_until(WAIT, settled),
        "opened: {:?}",
        s.dialog.as_ref().map(|d| d.kind())
    );
    (root, s)
}

/// Adds `sql` as a new migration and builds it parse-only, up to the diff
/// preview: trusts the folder when asked, and without Docker takes the
/// parse-only build the message bar or the build error offers.
fn preview_migration(s: &mut AppState, root: &Path, sql: &str) {
    std::fs::write(migrations(root).join("20240201000000_change.sql"), sql).unwrap();
    s.inspect(false);
    let kind = |s: &AppState| s.dialog.as_ref().map(|d| d.kind());
    loop {
        assert!(
            s.run_until(WAIT, |s| s.dialog.is_some()
                || s.workspace
                    .as_ref()
                    .is_some_and(
                        |w| w.new_migrations_bar().is_some() && !w.build.is_busy()
                    )),
            "stuck: {:?}",
            kind(s)
        );
        match kind(s) {
            Some("diff_preview") => return,
            Some("trust") => s.dispatch(UiAction::TrustFolder),
            Some("build_error") | None => s.dispatch(UiAction::BuildParseOnly),
            other => panic!("unexpected dialog {other:?}"),
        }
    }
}

fn preview(s: &AppState) -> &DiffPreviewState {
    match s.dialog.as_ref() {
        Some(Dialog::DiffPreview(d)) => d,
        _ => panic!("no diff preview"),
    }
}

fn preview_mut(s: &mut AppState) -> &mut DiffPreviewState {
    match s.dialog.as_mut() {
        Some(Dialog::DiffPreview(d)) => d,
        _ => panic!("no diff preview"),
    }
}

/// `(rule, table)` of the added and the resolved findings.
type Delta = (Vec<(Rule, String)>, Vec<(Rule, String)>);

fn delta(s: &AppState) -> Delta {
    let c = preview(s).checks().expect("checks computed");
    let ids = |v: &[sh_lint::Finding]| {
        v.iter()
            .map(|f| (f.rule, f.table.name.clone()))
            .collect::<Vec<_>>()
    };
    (ids(&c.added), ids(&c.resolved))
}

/// Renders the app with its dialog for one settled frame.
fn harness(s: AppState) -> Harness<'static, SchemaHouseApp> {
    support::app_harness(SchemaHouseApp::with_state(s), egui::vec2(1280.0, 800.0))
}

fn apply(s: &mut AppState) {
    let accepted = preview(s).accepted.clone();
    s.dispatch(UiAction::ApplyUpdate(accepted));
    assert!(s.run_until(WAIT, settled), "applied");
}

fn suppress(s: &mut AppState, table: &str, key: SuppressionKey, reason: &str) {
    s.dispatch(UiAction::Doc(DocCommand::SetSuppression {
        table: q(table),
        key,
        value: Some(Suppression {
            reason: reason.into(),
        }),
    }));
    s.dispatch(UiAction::SaveNow);
    assert!(s.run_until(WAIT, |s| !s.workspace.as_ref().unwrap().autosave.is_dirty()));
}

#[test]
fn a_mistyped_unindexed_foreign_key_shows_two_added_findings_and_apply_stays_enabled() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (root, mut s) = open_project(
        &rt,
        tmp.path(),
        "-- migrate:up
CREATE TABLE customers (id bigserial PRIMARY KEY);
CREATE TABLE orders (id bigserial PRIMARY KEY);
-- migrate:down
DROP TABLE orders;
DROP TABLE customers;
",
    );
    preview_migration(
        &mut s,
        &root,
        "-- migrate:up
ALTER TABLE orders ADD COLUMN customer_id integer REFERENCES customers (id);
-- migrate:down
ALTER TABLE orders DROP COLUMN customer_id;
",
    );
    let (added, resolved) = delta(&s);
    assert_eq!(added.len(), 2, "{added:?}");
    assert!(added.contains(&(Rule::FkTypeMismatch, "orders".into())));
    assert!(added.contains(&(Rule::FkWithoutIndex, "orders".into())));
    assert!(resolved.is_empty(), "{resolved:?}");

    let labels: Vec<String> = preview(&s)
        .checks()
        .unwrap()
        .added
        .iter()
        .map(|f| added_finding_label(f, PG))
        .collect();
    let mut h = harness(s);
    h.run_steps(4);
    h.get_by_label(CHECKS_HEADING);
    for l in &labels {
        h.get_by_label(l);
    }
    // Findings never block Apply.
    h.get_by_label("Apply").click();
    h.run_steps(4);
    let s = &mut h.state_mut().state;
    assert!(s.run_until(WAIT, settled), "applied");
    let ws = s.workspace.as_ref().unwrap();
    assert!(
        ws.snapshot.as_ref().unwrap().schema.tables[&q("orders")]
            .columns
            .iter()
            .any(|c| c.name == "customer_id")
    );
}

#[test]
fn adding_the_missing_index_shows_one_resolved_finding() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (root, mut s) = open_project(
        &rt,
        tmp.path(),
        "-- migrate:up
CREATE TABLE customers (id bigserial PRIMARY KEY);
CREATE TABLE orders (id bigserial PRIMARY KEY, customer_id bigint REFERENCES customers (id));
-- migrate:down
DROP TABLE orders;
DROP TABLE customers;
",
    );
    preview_migration(
        &mut s,
        &root,
        "-- migrate:up
CREATE INDEX idx_orders_customer_id ON orders (customer_id);
-- migrate:down
DROP INDEX idx_orders_customer_id;
",
    );
    assert_eq!(
        delta(&s),
        (vec![], vec![(Rule::FkWithoutIndex, "orders".to_string())])
    );
    let label = resolved_finding_label(&preview(&s).checks().unwrap().resolved[0], PG);
    let mut h = harness(s);
    h.run_steps(4);
    h.get_by_label(CHECKS_HEADING);
    h.get_by_label(&label);
}

const AUDIT_INIT: &str = "-- migrate:up
CREATE TABLE customers (id serial PRIMARY KEY);
CREATE TABLE audit_events (payload text);
-- migrate:down
DROP TABLE audit_events;
DROP TABLE customers;
";

const AUDIT_RENAME: &str = "-- migrate:up
ALTER TABLE audit_events RENAME TO audit_log;
-- migrate:down
ALTER TABLE audit_log RENAME TO audit_events;
";

#[test]
fn an_accepted_rename_adds_and_resolves_nothing_and_unticking_it_does() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (root, mut s) = open_project(&rt, tmp.path(), AUDIT_INIT);
    preview_migration(&mut s, &root, AUDIT_RENAME);
    assert!(
        preview(&s)
            .accepted
            .is_rename_accepted(&q("audit_events"), &q("audit_log"))
    );
    assert!(preview(&s).checks().unwrap().is_empty());

    // Unticking the rename in the dialog recomputes the lists.
    let mut h = harness(s);
    h.run_steps(4);
    assert!(h.query_by_label(CHECKS_HEADING).is_none());
    h.get_by_label_contains("Rename public.audit_events")
        .click();
    h.run_steps(4);
    let s = &h.state().state;
    assert!(
        !preview(s)
            .accepted
            .is_rename_accepted(&q("audit_events"), &q("audit_log"))
    );
    assert_eq!(
        delta(s),
        (
            vec![(Rule::NoPrimaryKey, "audit_log".to_string())],
            vec![(Rule::NoPrimaryKey, "audit_events".to_string())],
        )
    );
    h.get_by_label(CHECKS_HEADING);
}

#[test]
fn a_suppression_carried_by_an_accepted_rename_hides_the_finding() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (root, mut s) = open_project(&rt, tmp.path(), AUDIT_INIT);
    let key = SuppressionKey::table(Rule::NoPrimaryKey.id());
    suppress(&mut s, "audit_events", key.clone(), "log table");
    preview_migration(&mut s, &root, AUDIT_RENAME);
    assert!(preview(&s).checks().unwrap().is_empty());

    // Without the rename, the table entry is dropped with its suppression:
    // the finding is new on `audit_log` and the suppression goes away.
    preview_mut(&mut s).set_rename(q("audit_events"), q("audit_log"), false);
    let c = preview(&s).checks().unwrap();
    assert_eq!(
        delta(&s),
        (vec![(Rule::NoPrimaryKey, "audit_log".to_string())], vec![])
    );
    assert_eq!(c.removed, vec![(q("audit_events"), key.clone())]);

    // Ticking it again restores the empty lists.
    preview_mut(&mut s).set_rename(q("audit_events"), q("audit_log"), true);
    assert!(preview(&s).checks().unwrap().is_empty());
}

#[test]
fn a_change_with_nothing_lint_relevant_shows_no_checks_block() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (root, mut s) = open_project(&rt, tmp.path(), AUDIT_INIT);
    preview_migration(
        &mut s,
        &root,
        "-- migrate:up
ALTER TABLE customers ADD COLUMN name text;
-- migrate:down
ALTER TABLE customers DROP COLUMN name;
",
    );
    assert!(preview(&s).checks().unwrap().is_empty());
    let lines = preview(&s).preview.summary(&preview(&s).accepted).lines;
    assert!(!lines.is_empty());
    let mut h = harness(s);
    h.run_steps(4);
    // The summary is shown as before, with no Checks block under it.
    for line in &lines {
        h.get_by_label(line);
    }
    assert!(h.query_by_label(CHECKS_HEADING).is_none());
}

#[test]
fn dropping_a_suppressed_index_lists_the_suppression_and_apply_removes_it() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (root, mut s) = open_project(
        &rt,
        tmp.path(),
        "-- migrate:up
CREATE TABLE customers (id serial PRIMARY KEY);
CREATE TABLE orders (id serial PRIMARY KEY, customer_id integer REFERENCES customers (id));
CREATE INDEX customer_idx ON orders (customer_id);
CREATE INDEX idx_orders_user ON orders (customer_id);
-- migrate:down
DROP TABLE orders;
DROP TABLE customers;
",
    );
    let key = SuppressionKey::index(Rule::RedundantIndex.id(), "idx_orders_user");
    let open = s.workspace.as_ref().unwrap().findings().unwrap();
    assert!(
        open.open
            .iter()
            .any(|f| f.table == q("orders") && f.key() == key),
        "{:?}",
        open.open
    );
    suppress(&mut s, "orders", key.clone(), "kept on purpose");
    preview_migration(
        &mut s,
        &root,
        "-- migrate:up
DROP INDEX idx_orders_user;
-- migrate:down
CREATE INDEX idx_orders_user ON orders (customer_id);
",
    );
    let c = preview(&s).checks().unwrap();
    assert!(c.added.is_empty() && c.resolved.is_empty(), "{c:?}");
    assert_eq!(c.removed, vec![(q("orders"), key.clone())]);
    let label = removed_suppression_label(&q("orders"), &key, PG);
    let mut h = harness(s);
    h.run_steps(4);
    h.get_by_label(CHECKS_HEADING);
    h.get_by_label(&label);

    let s = &mut h.state_mut().state;
    apply(s);
    let path = migrations(&root).join("schemahouse.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("idx_orders_user"), "{text}");
    let doc = load_diagram(&path).unwrap();
    assert!(doc.tables[&q("orders")].suppress.is_empty());
}
