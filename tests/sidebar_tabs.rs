//! U7 (R12-R14, R18): the icon rail, the sidebar's Tables, Relationships,
//! Migrations and Checks tabs, and the inspector headed by the migration that created
//! the table. Migration provenance (U8 step 4) is computed off the UI
//! thread from the project's files; `fixtures/dbmate-postgres` opens from
//! its saved snapshot without Docker.

mod support;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use eframe::egui::accesskit::Toggled;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use schemahouse::app::actions::UiAction;
use schemahouse::app::flow::ProvenanceScope;
use schemahouse::app::inspector::{
    CLOSE_LABEL, FAILED_FILES, NO_MIGRATION_SOURCE, Origin, SOURCE_PENDING, SOURCE_UNKNOWN,
    defined_in,
};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{RecordingBuildRunner, Services};
use schemahouse::app::sidebar::{
    COPY_REPORT, MIGRATIONS_LOADING, NO_MIGRATIONS_PASTED, PARSE_FAILED, checks_rail_label,
    migration_hover, pending_label,
};
use schemahouse::app::state::{
    AppState, NOT_RUN_YET, ProvenanceData, ProvenanceStatus, SidebarTab, Source, Workspace,
};
use schemahouse::app::{AppEvent, RightPanel, SchemaHouseApp};
use sh_model::{
    Column, DiagramDoc, Dialect, ForeignKey, QualifiedName, SchemaModel, Table, TableLayout,
};
use sh_project::ScratchSession;

const WAIT: Duration = Duration::from_secs(60);

fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

fn services(rt: &tokio::runtime::Runtime, home: &Path) -> Services {
    support::fake_services(rt, home, Arc::new(RecordingBuildRunner::default()))
}

fn harness(app: SchemaHouseApp) -> Harness<'static, SchemaHouseApp> {
    support::app_harness(app, egui::vec2(1280.0, 800.0))
}

struct Opened {
    _rt: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
    h: Harness<'static, SchemaHouseApp>,
    /// The provenance state right after the open, before any frame.
    loading_at_open: bool,
}

/// Opens a copy of `fixtures/dbmate-postgres` from its saved snapshot (no
/// Docker; the first parse-only build saved it) and returns as soon as the
/// project is open: the provenance job was started but its result is not
/// handled yet.
fn open_postgres() -> Opened {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (tmp, root) = support::fixture("dbmate-postgres");
    support::first_build_parse_only(&rt, tmp.path(), &root);
    let mut state = AppState::new(services(&rt, tmp.path()), Prefs::default());
    state.dispatch(UiAction::OpenPath(root.join("db/migrations")));
    assert!(state.run_until(WAIT, |s| {
        s.busy.is_none() && s.workspace.as_ref().is_some_and(|w| w.schema.is_some())
    }));
    // Whatever gate the open raised (trust, new migrations) is not under
    // test here.
    state.dialog = None;
    let loading_at_open = state
        .workspace
        .as_ref()
        .is_some_and(|w| matches!(w.provenance, ProvenanceStatus::Loading));
    let h = harness(SchemaHouseApp::with_state(state));
    Opened {
        _rt: rt,
        _tmp: tmp,
        h,
        loading_at_open,
    }
}

fn ws<'a>(h: &'a Harness<'_, SchemaHouseApp>) -> &'a Workspace {
    h.state().state.workspace.as_ref().unwrap()
}

/// Waits for the provenance job and draws a frame.
fn wait_provenance(h: &mut Harness<'static, SchemaHouseApp>) -> Arc<ProvenanceData> {
    assert!(h.state_mut().state.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .is_some_and(|w| !matches!(w.provenance, ProvenanceStatus::Loading))
    }));
    h.run();
    match &ws(h).provenance {
        ProvenanceStatus::Ready(d) => d.clone(),
        other => panic!("provenance: {other:?}"),
    }
}

fn selection(h: &Harness<'_, SchemaHouseApp>) -> BTreeSet<QualifiedName> {
    h.state().canvas.selection().clone()
}

#[test]
fn provenance_is_loading_until_its_job_answers_then_lists_every_file() {
    let mut o = open_postgres();
    assert!(o.loading_at_open, "the job runs off the UI thread");
    let data = wait_provenance(&mut o.h);
    // Per-file provenance even though the build uses db/schema.sql (KTD10).
    assert_eq!(data.files.len(), 7);
    let users = data.created_in(&qn("public", "users")).unwrap().1;
    assert_eq!(users.file_name, "20240105090100_create_users.sql");
    assert_eq!(users.name, "create_users");
    assert_eq!(users.timestamp.as_deref(), Some("5 Jan 2024, 09:01"));
    assert_eq!(
        data.files[3].summary,
        "Creates sales.order_items, sales.orders"
    );
}

#[test]
fn migrations_tab_shows_a_loading_state_not_an_empty_list() {
    let mut o = open_postgres();
    wait_provenance(&mut o.h);
    // A job that has not answered yet (no job runs with this id).
    {
        let w = o.h.state_mut().state.workspace.as_mut().unwrap();
        w.provenance = ProvenanceStatus::Loading;
        w.provenance_job = u64::MAX;
    }
    o.h.get_by_label("Migrations").click();
    // The spinner keeps repainting: step instead of waiting to settle.
    o.h.run_steps(3);
    assert_eq!(o.h.state().state.sidebar.tab, SidebarTab::Migrations);
    o.h.get_by_label(MIGRATIONS_LOADING);
    assert!(o.h.query_by_label("create_users").is_none());
    o.h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(qn("public", "users")));
    o.h.run_steps(3);
    o.h.get_by_label(SOURCE_PENDING);
}

#[test]
fn rail_buttons_switch_tabs_show_pressed_state_and_hide_the_sidebar() {
    let mut o = open_postgres();
    o.h.run();
    assert!(o.h.get_by_label("Tables").accesskit_node().toggled() == Some(Toggled::True));
    o.h.get_by_label("Relationships").click();
    o.h.run();
    assert_eq!(o.h.state().state.sidebar.tab, SidebarTab::Relationships);
    assert!(o.h.get_by_label("Relationships").accesskit_node().toggled() == Some(Toggled::True));
    assert!(o.h.get_by_label("Tables").accesskit_node().toggled() != Some(Toggled::True));
    // Clicking the shown tab hides the sidebar; another tab shows it again.
    o.h.get_by_label("Relationships").click();
    o.h.run();
    assert!(!o.h.state().state.prefs.sidebar_open);
    o.h.get_by_label("Migrations").click();
    o.h.run();
    assert!(o.h.state().state.prefs.sidebar_open);
    assert_eq!(o.h.state().state.sidebar.tab, SidebarTab::Migrations);
    // The Viewpoints tab lists the committed viewpoints (focus-views R13).
    o.h.get_by_label("Viewpoints").click();
    o.h.run();
    assert_eq!(o.h.state().state.sidebar.tab, SidebarTab::Viewpoints);
    o.h.get_by_label(schemahouse::app::viewpoints::NO_VIEWPOINTS);
    // The last tab lists the schema checks; its label carries the open
    // count once the background check has answered.
    assert_eq!(SidebarTab::ALL.len(), 5);
    assert!(o.h.state_mut().state.run_until(WAIT, |s| {
        s.workspace.as_ref().is_some_and(|w| w.findings().is_some())
    }));
    o.h.run();
    let open = ws(&o.h).findings().unwrap().open.len();
    o.h.get_by_label(&checks_rail_label(Some(open))).click();
    o.h.run();
    assert_eq!(o.h.state().state.sidebar.tab, SidebarTab::Checks);
    o.h.get_by_label(COPY_REPORT);
    // Settings sits at the bottom of the rail.
    o.h.get_by_label("Settings").click();
    o.h.run();
    assert!(o.h.state().state.settings_open);
}

#[test]
fn clicking_a_relationship_selects_both_tables() {
    let mut o = open_postgres();
    o.h.get_by_label("Relationships").click();
    o.h.run();
    o.h.get_by_label("users → sales.orders").click();
    o.h.run();
    assert_eq!(
        selection(&o.h),
        BTreeSet::from([qn("public", "users"), qn("sales", "orders")])
    );
    // Two tables: the inspector has no single table to show.
    assert_eq!(o.h.state().state.sidebar.selected, None);
    assert!(o.h.query_by_label(CLOSE_LABEL).is_none());
    // A composite key lists every column.
    o.h.get_by_label("sales.order_items → sales.shipments");
}

#[test]
fn a_relationship_selects_only_the_visible_table_of_the_pair() {
    let mut o = open_postgres();
    o.h.state_mut().state.dispatch(UiAction::Doc(
        schemahouse::canvas::DocCommand::SetSchemaHidden {
            schema: "public".into(),
            hidden: true,
        },
    ));
    o.h.get_by_label("Relationships").click();
    o.h.run();
    o.h.get_by_label("users → sales.orders").click();
    o.h.run();
    assert_eq!(selection(&o.h), BTreeSet::from([qn("sales", "orders")]));
    // One table: the inspector opens on it.
    assert_eq!(
        o.h.state().state.sidebar.selected,
        Some(qn("sales", "orders"))
    );
}

#[test]
fn clicking_a_migration_selects_the_tables_it_touched() {
    let mut o = open_postgres();
    wait_provenance(&mut o.h);
    o.h.get_by_label("Migrations").click();
    o.h.run();
    o.h.get_by_label("create_sales_orders").click();
    o.h.run();
    assert_eq!(
        selection(&o.h),
        BTreeSet::from([qn("sales", "orders"), qn("sales", "order_items")])
    );
    assert_eq!(o.h.state().state.sidebar.migration, Some(3));
    // One table: the inspector opens on it.
    o.h.get_by_label("create_users").click();
    o.h.run();
    assert_eq!(selection(&o.h), BTreeSet::from([qn("public", "users")]));
    assert_eq!(
        o.h.state().state.sidebar.selected,
        Some(qn("public", "users"))
    );
}

#[test]
fn selecting_users_shows_the_file_that_created_it() {
    let mut o = open_postgres();
    wait_provenance(&mut o.h);
    o.h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(qn("public", "users")));
    o.h.run();
    o.h.get_by_label("Table public.users");
    let link = defined_in("20240105090100_create_users.sql");
    assert_eq!(link, "Defined in 20240105090100_create_users.sql");
    o.h.get_by_label(&link).click();
    o.h.run();
    // The link shows the file in the Migrations tab.
    let s = &o.h.state().state;
    assert_eq!(s.sidebar.tab, SidebarTab::Migrations);
    assert!(s.prefs.sidebar_open);
    o.h.get_by_label("create_users");
    // The sidebar row and the inspector heading never share a label.
    assert_eq!(o.h.query_all_by_label("users").count(), 0);
}

#[test]
fn an_unattributed_table_says_the_source_is_unknown_and_names_failed_files() {
    let mut o = open_postgres();
    let data = wait_provenance(&mut o.h);
    let mut data = (*data).clone();
    data.provenance.tables.remove(&qn("public", "users"));
    data.provenance.units[2].parse_failed = true;
    o.h.state_mut().state.workspace.as_mut().unwrap().provenance =
        ProvenanceStatus::Ready(Arc::new(data));
    o.h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(qn("public", "users")));
    o.h.run();
    o.h.get_by_label(SOURCE_UNKNOWN);
    o.h.get_by_label(FAILED_FILES);
    o.h.get_by_label("20240105090200_create_audit_log.sql");
    assert!(o.h.query_by_label_contains("Defined in").is_none());
}

#[test]
fn stale_provenance_results_are_dropped() {
    let mut o = open_postgres();
    let data = wait_provenance(&mut o.h);
    let (workspace, job) = {
        let w = ws(&o.h);
        (w.id, w.provenance_job)
    };
    let s = &mut o.h.state_mut().state;
    // An older job of this workspace.
    s.handle_event(AppEvent::Provenance {
        workspace,
        job: job - 1,
        result: Ok(None),
    });
    // The current job id, but another workspace.
    s.handle_event(AppEvent::Provenance {
        workspace: workspace + 1000,
        job,
        result: Err("late".into()),
    });
    match &s.workspace.as_ref().unwrap().provenance {
        ProvenanceStatus::Ready(d) => assert!(Arc::ptr_eq(d, &data)),
        other => panic!("a stale result was applied: {other:?}"),
    }
    // A new request supersedes the one that runs: only its result counts.
    s.refresh_provenance();
    let first = s.workspace.as_ref().unwrap().provenance_job;
    s.refresh_provenance();
    let second = s.workspace.as_ref().unwrap().provenance_job;
    assert!(second > first);
    s.handle_event(AppEvent::Provenance {
        workspace,
        job: first,
        result: Ok(None),
    });
    assert!(matches!(
        s.workspace.as_ref().unwrap().provenance,
        ProvenanceStatus::Loading
    ));
    // Closing the project forgets it all.
    s.close_workspace();
    assert!(s.workspace.is_none());
}

// ------------------------------------------------------- new files not run yet

/// The origin the inspector would show for `table` now.
fn origin_of(h: &Harness<'_, SchemaHouseApp>, table: &QualifiedName) -> Origin {
    schemahouse::app::inspector::origin(ws(h), table)
}

#[test]
fn a_new_migration_not_run_yet_attributes_nothing_and_is_listed_as_not_run() {
    let mut o = open_postgres();
    let before = wait_provenance(&mut o.h);
    let users = qn("public", "users");
    let origin_before = origin_of(&o.h, &users);
    assert!(
        matches!(&origin_before, Origin::DefinedIn { file, .. } if file == "20240105090100_create_users.sql"),
        "{origin_before:?}"
    );
    // Trusted, so the new file is offered in the message bar (R9) rather
    // than behind the trust gate.
    let folder = {
        let s = &mut o.h.state_mut().state;
        let key = s
            .workspace
            .as_ref()
            .unwrap()
            .project()
            .unwrap()
            .project
            .key()
            .clone();
        s.prefs.trust.trust_folder(&key);
        s.workspace
            .as_ref()
            .unwrap()
            .project()
            .unwrap()
            .project
            .folder()
            .dir()
            .to_path_buf()
    };
    // A new file that alters users and creates a table, on disk but not run.
    let new_file = "20240105090700_alter_users.sql";
    std::fs::write(
        folder.join(new_file),
        "-- migrate:up\nALTER TABLE users ADD COLUMN nickname text;\n\
         CREATE TABLE extra (id bigint);\n\n-- migrate:down\nDROP TABLE extra;\n",
    )
    .unwrap();
    let job_before = ws(&o.h).provenance_job;
    o.h.state_mut().state.inspect(false);
    assert!(o.h.state_mut().state.run_until(WAIT, |s| {
        s.workspace.as_ref().is_some_and(|w| {
            w.pending_new.is_some()
                && w.provenance_job != job_before
                && matches!(w.provenance, ProvenanceStatus::Ready(_))
        })
    }));
    o.h.state_mut().state.dialog = None;
    let data = wait_provenance(&mut o.h);
    // The replay is the one the shown snapshot was built from.
    assert_eq!(data.provenance, before.provenance);
    assert_eq!(data.files, before.files);
    assert!(!data.provenance.tables.contains_key(&qn("public", "extra")));
    let pending: Vec<&str> = data.pending.iter().map(|f| f.file_name.as_str()).collect();
    assert_eq!(pending, [new_file]);
    assert_eq!(data.pending[0].summary, NOT_RUN_YET);
    assert_eq!(origin_of(&o.h, &users), origin_before);

    // The inspector still names only the file that created users.
    o.h.state_mut().state.dispatch(UiAction::SelectTable(users));
    o.h.run();
    o.h.get_by_label(&defined_in("20240105090100_create_users.sql"));
    assert!(o.h.query_by_label_contains(new_file).is_none());

    // The Migrations tab lists the new file, marked as not run yet.
    o.h.get_by_label("Migrations").click();
    o.h.run();
    o.h.get_by_label("create_users");
    o.h.get_by_label(&pending_label("alter_users"));
    assert_eq!(data.file_count(), 8);
    // Picking it selects nothing.
    o.h.get_by_label(&pending_label("alter_users")).click();
    o.h.run();
    assert_eq!(o.h.state().state.sidebar.migration, None);
}

#[test]
fn the_defined_in_link_keeps_the_migration_highlighted() {
    let mut o = open_postgres();
    wait_provenance(&mut o.h);
    o.h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(qn("public", "users")));
    o.h.run();
    o.h.get_by_label(&defined_in("20240105090100_create_users.sql"))
        .click();
    o.h.run();
    o.h.run_steps(5);
    let s = &o.h.state().state;
    assert_eq!(s.sidebar.tab, SidebarTab::Migrations);
    assert_eq!(s.sidebar.migration, Some(1), "highlighted like a click");
    assert_eq!(s.sidebar.reveal_migration, None, "the scroll was consumed");
    let row = o.h.get_by_label("create_users");
    assert_eq!(row.accesskit_node().toggled(), Some(Toggled::True));
    let other = o.h.get_by_label("create_audit_log");
    assert_ne!(other.accesskit_node().toggled(), Some(Toggled::True));
}

#[test]
fn a_reveal_while_provenance_loads_lands_once_it_is_ready() {
    let mut o = open_postgres();
    wait_provenance(&mut o.h);
    // Forty files: the last ones start out of view.
    let sql: Vec<(String, String)> = (0..40)
        .map(|i| {
            (
                format!("2024010509{i:04}_step_{i:02}.sql"),
                format!("CREATE TABLE step_table_{i} (id int);"),
            )
        })
        .collect();
    let many = Arc::new(ProvenanceData::compute(
        sql.iter().map(|(n, s)| (n.as_str(), s.as_str())),
        Dialect::PostgreSql,
    ));
    let workspace = {
        let w = o.h.state_mut().state.workspace.as_mut().unwrap();
        w.provenance = ProvenanceStatus::Loading;
        w.provenance_job = u64::MAX;
        w.id
    };
    o.h.state_mut()
        .state
        .dispatch(UiAction::RevealMigration(35));
    // The spinner keeps repainting: step instead of waiting to settle.
    o.h.run_steps(3);
    assert_eq!(o.h.state().state.sidebar.reveal_migration, Some(35));
    o.h.get_by_label(MIGRATIONS_LOADING);

    o.h.state_mut().state.handle_event(AppEvent::Provenance {
        workspace,
        job: u64::MAX,
        result: Ok(Some(many)),
    });
    o.h.run();
    let s = &o.h.state().state;
    assert_eq!(s.sidebar.reveal_migration, None);
    assert_eq!(s.sidebar.migration, Some(35));
    let row = o.h.get_by_label("step_35");
    assert_eq!(row.accesskit_node().toggled(), Some(Toggled::True));
    assert!(
        o.h.query_by_label("step_00").is_none(),
        "the list scrolled to the revealed row"
    );
}

fn snapshot(dialect: Dialect, executed: bool, built_from: &[&str]) -> sh_model::Snapshot {
    sh_model::Snapshot {
        provenance: sh_model::Provenance {
            executed,
            source: if executed {
                sh_model::SourceKind::Database
            } else {
                sh_model::SourceKind::MigrationReplay
            },
            dialect,
            image_digest: None,
            introspector_version: "test".into(),
            context_fingerprint: None,
        },
        built_from: built_from
            .iter()
            .map(|id| sh_model::BuiltFrom {
                unit_id: (*id).to_string(),
                fingerprint: "f".into(),
            })
            .collect(),
        schema: SchemaModel::new(),
    }
}

#[test]
fn an_executed_oracle_snapshot_replays_in_the_migration_user_schema() {
    let mut w = Workspace::new(Source::Scratch(Box::new(ScratchSession {
        path: "x.schemahouse.toml".into(),
        doc: pasted_doc(),
    })));
    w.snapshot = Some(snapshot(Dialect::Oracle, true, &["V1__customers.sql"]));
    let scope = ProvenanceScope::of(&w);
    assert_eq!(scope.default_schema.as_deref(), Some("SCHEMAHOUSE"));
    assert_eq!(
        scope.built_from,
        Some(BTreeSet::from(["V1__customers.sql".to_string()]))
    );
    // The names the introspected Oracle tables carry.
    let data = ProvenanceData::compute_in(
        [
            ("V1__customers.sql", "CREATE TABLE customers (id NUMBER);"),
            (
                "V2__orders.sql",
                "ALTER TABLE customers ADD note VARCHAR2(10);",
            ),
        ],
        Dialect::Oracle,
        scope.default_schema.as_deref(),
    );
    let (unit, file) = data
        .created_in(&qn("SCHEMAHOUSE", "CUSTOMERS"))
        .expect("attributed");
    assert_eq!((unit, file.file_name.as_str()), (0, "V1__customers.sql"));
    assert_eq!(
        data.provenance.tables[&qn("SCHEMAHOUSE", "CUSTOMERS")].altered_in,
        [1]
    );

    // A parse-only Oracle snapshot keeps unqualified names; other dialects
    // keep their own default.
    w.snapshot = Some(snapshot(Dialect::Oracle, false, &[]));
    let scope = ProvenanceScope::of(&w);
    assert_eq!(scope.default_schema, None);
    assert_eq!(scope.built_from, None);
    w.snapshot = Some(snapshot(Dialect::PostgreSql, true, &[]));
    assert_eq!(ProvenanceScope::of(&w).default_schema, None);
}

#[test]
fn the_hover_names_the_parse_error_not_an_earlier_warning() {
    let data = ProvenanceData::compute(
        [(
            "1_mixed.sql",
            "ALTER TABLE missing ADD COLUMN x int;\nCREATE TABLEE oops (;",
        )],
        Dialect::PostgreSql,
    );
    let unit = &data.provenance.units[0];
    assert_eq!(unit.warnings.len(), 2);
    let hover = migration_hover(&data.files[0], unit);
    assert!(hover.starts_with("1_mixed.sql\n"), "{hover}");
    assert!(hover.contains(PARSE_FAILED), "{hover}");
    assert!(hover.contains("could not parse"), "{hover}");
    assert!(!hover.contains("missing"), "{hover}");
    // A unit with only a semantic warning has no parse error to show.
    let data = ProvenanceData::compute(
        [("2_warn.sql", "ALTER TABLE missing ADD COLUMN x int;")],
        Dialect::PostgreSql,
    );
    assert_eq!(
        migration_hover(&data.files[0], &data.provenance.units[0]),
        "2_warn.sql"
    );
}

// ----------------------------------------------------------------- pasted SQL

fn table(schema: &str, name: &str, cols: &[&str]) -> Table {
    let mut t = Table::new(qn(schema, name));
    for c in cols {
        t.columns.push(Column::new(*c, "bigint"));
    }
    t
}

fn pasted_schema(with_orders: bool) -> SchemaModel {
    let mut s = SchemaModel::new();
    s.insert_table(table("public", "users", &["id", "email"]));
    if with_orders {
        let mut orders = table("public", "orders", &["id", "user_id"]);
        orders.foreign_keys.push(ForeignKey {
            name: None,
            columns: vec!["user_id".into()],
            referenced_table: qn("public", "users"),
            referenced_columns: vec!["id".into()],
            on_delete: Default::default(),
            on_update: Default::default(),
        });
        s.insert_table(orders);
    }
    s
}

fn pasted_doc() -> DiagramDoc {
    let mut d = DiagramDoc::new("pasted-sql", Some(Dialect::PostgreSql));
    d.tables
        .insert(qn("public", "users"), TableLayout::at(0, 0));
    d.tables
        .insert(qn("public", "orders"), TableLayout::at(300, 0));
    d
}

struct Pasted {
    _rt: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
    h: Harness<'static, SchemaHouseApp>,
}

fn pasted() -> Pasted {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut state = AppState::new(services(&rt, tmp.path()), Prefs::default());
    let path = tmp.path().join("shop.schemahouse.toml");
    let mut w = Workspace::new(Source::Scratch(Box::new(ScratchSession {
        path,
        doc: pasted_doc(),
    })));
    w.schema = Some(pasted_schema(true));
    w.doc = Some(pasted_doc());
    state.workspace = Some(w);
    let mut h = harness(SchemaHouseApp::with_state(state));
    h.run();
    Pasted {
        _rt: rt,
        _tmp: tmp,
        h,
    }
}

#[test]
fn pasted_sql_has_no_migration_source() {
    let mut p = pasted();
    assert!(matches!(
        ws(&p.h).provenance,
        ProvenanceStatus::NotApplicable
    ));
    p.h.get_by_label("users").click();
    p.h.run();
    p.h.get_by_label(NO_MIGRATION_SOURCE);
    p.h.get_by_label("Table public.users");
    p.h.get_by_label("Migrations").click();
    p.h.run();
    p.h.get_by_label(NO_MIGRATIONS_PASTED);
}

#[test]
fn a_rebuild_that_drops_the_selected_table_closes_the_inspector() {
    let mut p = pasted();
    p.h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(qn("public", "orders")));
    p.h.run();
    p.h.get_by_label(CLOSE_LABEL);
    let workspace = ws(&p.h).id;
    p.h.state_mut().state.handle_event(AppEvent::ScratchBuilt {
        workspace,
        id: 0,
        result: Ok((pasted_schema(false), pasted_doc(), false)),
    });
    assert_eq!(p.h.state().state.sidebar.selected, None);
    p.h.run();
    assert!(p.h.query_by_label(CLOSE_LABEL).is_none());
    assert!(p.h.query_by_label("Table public.orders").is_none());
}

#[test]
fn selecting_while_ask_ai_is_open_keeps_the_ai_panel() {
    let mut p = pasted();
    p.h.state_mut().state.dispatch(UiAction::ToggleAiPanel);
    p.h.run();
    p.h.get_by_label("users").click();
    p.h.run();
    let s = &p.h.state().state;
    assert_eq!(s.right_panel, RightPanel::Ai);
    assert_eq!(s.sidebar.selected, Some(qn("public", "users")));
    p.h.get_by_label("Close Ask AI");
    assert!(p.h.query_by_label(CLOSE_LABEL).is_none());
    // Closing Ask AI shows the inspector for the current selection.
    p.h.get_by_label("Close Ask AI").click();
    p.h.run();
    p.h.get_by_label("Table public.users");
}

#[test]
fn tables_tab_search_still_filters_rows() {
    let mut p = pasted();
    p.h.get_by_label("orders");
    p.h.state_mut().state.sidebar.search = "email".into();
    p.h.run();
    p.h.get_by_label("users");
    assert!(p.h.query_by_label("orders").is_none());
}

/// The inspector's outer left edge: its title starts after the colour
/// swatch (11 px and 8 px spacing) inside the panel's 16 px margin.
fn inspector_left(h: &Harness<'_, SchemaHouseApp>, title: &str) -> f32 {
    h.get_by_label(title).rect().left() - 35.0
}

/// A width the developer drags the inspector to sticks after the drag and
/// in later frames, instead of growing back to the content's width.
#[test]
fn a_dragged_inspector_width_sticks() {
    let mut o = open_postgres();
    wait_provenance(&mut o.h);
    o.h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(qn("public", "users")));
    o.h.run();
    let title = "Table public.users";
    // It opens at its default width; its right edge stays put.
    let right = inspector_left(&o.h, title) + schemahouse::app::inspector::WIDTH;
    assert!(
        (1240.0..=1280.0).contains(&right),
        "opens at its default width against the window's right edge, got {right}"
    );

    // Drag the panel's left edge outward, back inward, then past its
    // minimum width (where it stops).
    let min = schemahouse::app::inspector::MIN_WIDTH;
    for (to, expected) in [
        (right - 520.0, right - 520.0),
        (right - 250.0, right - 250.0),
        (right - 100.0, right - min),
    ] {
        let edge = egui::pos2(inspector_left(&o.h, title), 400.0);
        o.h.hover_at(edge);
        o.h.run_steps(2);
        o.h.drag_at(edge);
        o.h.run_steps(2);
        let to = egui::pos2(to, 400.0);
        o.h.hover_at(to);
        o.h.run_steps(2);
        o.h.drop_at(to);
        o.h.run_steps(4);
        let left = inspector_left(&o.h, title);
        assert!(
            (left - expected).abs() < 4.0,
            "the inspector keeps the dragged edge at {expected}, got {left}"
        );
    }
}

/// A schema header's table count is painted clear of its name: the
/// checkbox (box and label) ends before the count starts.
#[test]
fn schema_header_count_does_not_overlap_the_name() {
    let mut o = open_postgres();
    o.h.run();
    let shapes = o.h.output().shapes.clone();
    let mut texts = Vec::new();
    for c in &shapes {
        collect_texts(&c.shape, &mut texts);
    }
    for schema in ["public", "sales"] {
        let header = o.h.get_by_label(schema).rect();
        let count = ws(&o.h)
            .schema
            .as_ref()
            .unwrap()
            .tables
            .keys()
            .filter(|q| q.schema == schema)
            .count()
            .to_string();
        let painted: Vec<egui::Rect> = texts
            .iter()
            .filter(|(s, r)| *s == count && header.y_range().contains(r.center().y))
            .map(|(_, r)| *r)
            .collect();
        assert_eq!(painted.len(), 1, "one count on the {schema} header");
        assert!(
            !painted[0].intersects(header),
            "the {schema} count {:?} overlaps its name {header:?}",
            painted[0]
        );
    }
}

fn collect_texts(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
    match shape {
        egui::Shape::Vec(v) => v.iter().for_each(|s| collect_texts(s, out)),
        egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
        _ => {}
    }
}
