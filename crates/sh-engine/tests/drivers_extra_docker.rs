//! U9 Docker integration tests (KTD16): `#[ignore]` by default and a no-op
//! unless `SCHEMAHOUSE_DOCKER_TESTS=1`.
//!
//! Run: `SCHEMAHOUSE_DOCKER_TESTS=1 cargo test -p sh-engine --test drivers_extra_docker -- --ignored --nocapture`
//! Rewrite goldens: add `SCHEMAHOUSE_UPDATE_GOLDEN=1`.
//!
//! Each fixture test prints a `TIMING` line (image pull, container start to
//! readiness, apply, introspect) used for `docs/releasing.md`.

mod common;

use common::{enabled, qn, runtime, session_containers};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use sh_engine::drivers::{DialectDriver, DriverError, Session, SessionOptions, server_dialect};
use sh_engine::{DockerRuntime, ImageRef, default_image};
use sh_model::{ApplyScript, Dialect, FkAction, Identity, SchemaModel, TableKind};
use tokio::sync::Mutex;

/// One database at a time keeps memory use predictable.
static DOCKER_LOCK: Mutex<()> = Mutex::const_new(());

/// KNOWN FAILING (U9): Oracle Database Free (pinned 23.26 image) refuses to
/// start without a network interface (`ORA-00600 [ksipc: no private ips avail
/// for use]`), and the sandbox runs with `NetworkMode: none` (KTD4). The tests
/// that need a running Oracle therefore only run when
/// `SCHEMAHOUSE_ORACLE_DOCKER_TESTS=1` is also set; they fail today with that
/// error. `oracle_plain_sql.json` was produced by the same catalog query and
/// mapper on the same image attached to an `--internal` network (manual run).
fn oracle_enabled() -> bool {
    enabled() && std::env::var("SCHEMAHOUSE_ORACLE_DOCKER_TESTS").as_deref() == Ok("1")
}

fn opts() -> SessionOptions {
    SessionOptions {
        accept_mssql_eula: true,
        ..SessionOptions::default()
    }
}

/// `fixtures/<fixture>/*.sql` in name order, one transactional unit per
/// file (the plain-SQL adapter's rules).
fn plain_sql_units(fixture: &str) -> Vec<ApplyScript> {
    let dir = common::repo_root().join("fixtures").join(fixture);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "sql"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| {
            let id = p.file_name().unwrap().to_string_lossy().into_owned();
            ApplyScript::new(id, std::fs::read_to_string(p).unwrap(), true)
        })
        .collect()
}

async fn start(rt: &DockerRuntime, dialect: Dialect, opts: &SessionOptions) -> Session {
    Session::start(dialect, Some(rt), opts)
        .await
        .unwrap_or_else(|e| panic!("start {dialect}: {e}"))
}

/// Pull (if needed), start, apply every unit, introspect, finish; check
/// that the container is gone and print the timings.
async fn build(rt: &DockerRuntime, dialect: Dialect, units: &[ApplyScript]) -> SchemaModel {
    let image = default_image(server_dialect(dialect).unwrap()).image_ref();
    let t = Instant::now();
    let pulled = rt.ensure_image(&image, |_| {}).await.expect("image");
    let pull = t.elapsed();
    let t = Instant::now();
    let mut s = start(rt, dialect, &opts()).await;
    let started = t.elapsed();
    let t = Instant::now();
    s.prepare(units).await.expect("prepare");
    for u in units {
        if let Err(e) = s.apply(u).await {
            s.finish().await.ok();
            panic!("{dialect} unit {} failed: {e}", u.id);
        }
    }
    let applied = t.elapsed();
    let t = Instant::now();
    let model = s.introspect().await;
    let introspected = t.elapsed();
    s.finish().await.expect("finish");
    assert!(
        session_containers(rt).await.is_empty(),
        "container left behind"
    );
    println!(
        "TIMING {dialect}: image {pulled:?} in {:.1}s, start to ready {:.1}s, apply {} units {:.1}s, introspect {:.1}s",
        pull.as_secs_f64(),
        started.as_secs_f64(),
        units.len(),
        applied.as_secs_f64(),
        introspected.as_secs_f64()
    );
    model.unwrap_or_else(|e| panic!("introspect {dialect}: {e}"))
}

#[test]
fn fixtures_are_plain_sql_folders() {
    for f in [
        "plain-sql-cockroach",
        "plain-sql-clickhouse",
        "plain-sql-mssql",
        "plain-sql-oracle",
    ] {
        let units = plain_sql_units(f);
        assert!(units.len() >= 2, "{f}");
        assert!(units.windows(2).all(|w| w[0].id < w[1].id));
    }
}

// ---------------------------------------------------------------- CockroachDB

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn cockroach_fixture_matches_golden() {
    if !enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let m = build(
        &rt,
        Dialect::CockroachDb,
        &plain_sql_units("plain-sql-cockroach"),
    )
    .await;

    let users = m.table(&qn("public", "users")).unwrap();
    assert_eq!(users.comment.as_deref(), Some("Registered accounts."));
    assert_eq!(users.unique_constraints.len(), 1);
    let orders = m.table(&qn("public", "orders")).unwrap();
    assert_eq!(orders.columns[0].identity, Some(Identity::ByDefault));
    let fk = &orders.foreign_keys[0];
    assert_eq!(fk.referenced_table, qn("public", "users"));
    assert_eq!(fk.on_delete, FkAction::Cascade);
    assert_eq!(orders.check_constraints.len(), 1);
    assert!(
        orders
            .indexes
            .iter()
            .any(|i| i.name == "orders_pending_idx" && i.predicate.is_some())
    );
    let events = m.table(&qn("public", "events")).unwrap();
    assert!(
        events.columns.iter().all(|c| c.name != "rowid"),
        "hidden rowid leaked"
    );
    assert_eq!(
        m.enums[&qn("public", "order_status")].values,
        vec!["pending", "paid", "shipped"]
    );
    assert_eq!(
        m.table(&qn("reporting", "order_totals")).unwrap().kind,
        TableKind::View
    );
    common::assert_golden("cockroach_plain_sql", &m);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn cockroach_stops_at_the_failing_statement() {
    if !enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let mut s = start(&rt, Dialect::CockroachDb, &opts()).await;
    let bad = ApplyScript::new(
        "002_bad.sql",
        "CREATE TABLE ok_before (id INT PRIMARY KEY);\nCREATE TABLE broken (id INT REFERENCES nope (id));\nCREATE TABLE never (id INT);\n",
        true,
    );
    let err = s.apply(&bad).await.unwrap_err();
    let model = s.introspect().await.unwrap();
    s.finish().await.unwrap();
    assert_eq!(err.kind(), "unit_failed", "{err}");
    assert_eq!(err.unit_id(), Some("002_bad.sql"));
    assert!(err.to_string().contains("nope"), "{err}");
    assert!(model.table(&qn("public", "ok_before")).is_some());
    assert!(model.table(&qn("public", "never")).is_none());
}

// ----------------------------------------------------------------- ClickHouse

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn clickhouse_fixture_matches_golden() {
    if !enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let m = build(
        &rt,
        Dialect::ClickHouse,
        &plain_sql_units("plain-sql-clickhouse"),
    )
    .await;

    let events = m.table(&qn("", "events")).unwrap();
    assert_eq!(events.comment.as_deref(), Some("Raw click stream"));
    assert_eq!(
        events.primary_key.as_ref().unwrap().columns,
        vec!["id", "ts"]
    );
    assert!(events.column("user_id").unwrap().nullable);
    assert!(!events.column("id").unwrap().nullable);
    assert_eq!(
        events.column("day").unwrap().generated.as_deref(),
        Some("toDate(ts)")
    );
    assert_eq!(
        events.check_constraints[0].name.as_deref(),
        Some("id_positive")
    );
    assert_eq!(events.indexes.len(), 2);
    assert!(events.foreign_keys.is_empty());
    // Scenario: a MergeTree table lists its engine under unrepresented objects.
    let events_qn = qn("", "events");
    let engine = m
        .unrepresented_for(&events_qn)
        .find(|u| u.kind == "engine")
        .expect("engine object");
    assert_eq!(engine.name, "MergeTree");
    assert!(engine.detail.as_deref().unwrap().contains("ORDER BY"));
    assert_eq!(
        m.table(&qn("", "daily_counts_mv")).unwrap().kind,
        TableKind::MaterializedView
    );
    assert_eq!(
        m.table(&qn("", "recent_events")).unwrap().kind,
        TableKind::View
    );
    common::assert_golden("clickhouse_plain_sql", &m);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn clickhouse_stops_at_the_failing_query() {
    if !enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let mut s = start(&rt, Dialect::ClickHouse, &opts()).await;
    let bad = ApplyScript::new(
        "001_bad.sql",
        "CREATE TABLE ok_before (id UInt8) ENGINE = Memory;\nCREATE TABLE broken (id Nope) ENGINE = Memory;\nCREATE TABLE never (id UInt8) ENGINE = Memory;\n",
        true,
    );
    let err = s.apply(&bad).await.unwrap_err();
    let model = s.introspect().await.unwrap();
    s.finish().await.unwrap();
    assert_eq!(err.kind(), "unit_failed", "{err}");
    assert!(err.to_string().contains("Nope"), "{err}");
    assert!(model.table(&qn("", "ok_before")).is_some());
    assert!(model.table(&qn("", "never")).is_none());
}

// ----------------------------------------------------------------- SQL Server

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn mssql_without_eula_fails_before_any_pull() {
    if !enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    // An image that does not exist anywhere: a pull attempt would fail
    // differently, so the EULA error proves nothing was pulled.
    let image = ImageRef::parse("schemahouse-test/never-pulled:0").unwrap();
    let options = SessionOptions {
        image: Some(image.clone()),
        accept_mssql_eula: false,
        ..SessionOptions::default()
    };
    let err = Session::start(Dialect::SqlServer, Some(&rt), &options)
        .await
        .unwrap_err();
    assert_eq!(err.kind(), "eula_not_accepted", "{err}");
    assert!(!rt.image_present(&image).await.unwrap());
    assert!(session_containers(&rt).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn mssql_fixture_matches_golden() {
    if !enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let m = build(&rt, Dialect::SqlServer, &plain_sql_units("plain-sql-mssql")).await;

    let users = m.table(&qn("dbo", "users")).unwrap();
    assert_eq!(users.comment.as_deref(), Some("Registered accounts."));
    assert_eq!(
        users.column("email").unwrap().comment.as_deref(),
        Some("Login address.")
    );
    assert_eq!(users.columns[0].identity, Some(Identity::Always));
    assert_eq!(
        users.primary_key.as_ref().unwrap().name.as_deref(),
        Some("PK_users")
    );
    let orders = m.table(&qn("sales", "orders")).unwrap();
    // System-named constraint names are random, so they are not reported.
    assert_eq!(orders.primary_key.as_ref().unwrap().name, None);
    assert_eq!(
        orders.column("line_total").unwrap().generated.as_deref(),
        Some("([quantity]*[unit_price])")
    );
    let fk = &orders.foreign_keys[0];
    assert_eq!(fk.referenced_table, qn("dbo", "users"));
    assert_eq!(fk.on_delete, FkAction::Cascade);
    let idx = orders
        .indexes
        .iter()
        .find(|i| i.name == "IX_orders_user_placed")
        .unwrap();
    assert_eq!(idx.columns, vec!["user_id", "placed_at DESC"]);
    assert!(
        orders
            .indexes
            .iter()
            .any(|i| i.name == "IX_orders_big" && i.predicate.is_some())
    );
    assert_eq!(
        m.table(&qn("sales", "order_totals")).unwrap().kind,
        TableKind::View
    );
    assert!(
        m.unrepresented
            .iter()
            .any(|u| u.kind == "procedure" && u.name == "touch_order")
    );
    common::assert_golden("mssql_plain_sql", &m);
}

/// Scenarios: a script with `GO` separators applies batch by batch, and an
/// error reports the failing batch; a schema whose `FOR JSON` output exceeds
/// 10 KB introspects intact.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn mssql_go_batches_and_large_for_json() {
    if !enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let mut s = start(&rt, Dialect::SqlServer, &opts()).await;

    // Batches: CREATE VIEW must start its batch, and a SET in batch 1 must
    // still hold in batch 3 (one session for the whole unit).
    let batches = ApplyScript::new(
        "001_batches.sql",
        "SET QUOTED_IDENTIFIER ON;\nCREATE TABLE \"t1\" (id INT NOT NULL PRIMARY KEY);\nGO\n\
         CREATE VIEW v1 AS SELECT id FROM t1;\nGO\n\
         CREATE TABLE t2 (id INT NOT NULL, CONSTRAINT FK_t2_t1 FOREIGN KEY (id) REFERENCES t1 (id));\nGO 1\n",
        true,
    );
    s.apply(&batches).await.expect("GO batches apply");

    let failing = ApplyScript::new(
        "002_failing.sql",
        "CREATE TABLE t3 (id INT);\nGO\nCREATE TABLE t4 (id INT);\nGO\n\
         -- batch 3 fails on its second line\nINSERT INTO nope VALUES (1);\nGO\nCREATE TABLE never (id INT);\nGO\n",
        true,
    );
    let err = s.apply(&failing).await.unwrap_err();
    let DriverError::UnitFailed {
        unit_id,
        db_message,
    } = &err
    else {
        panic!("expected UnitFailed, got {err:?}");
    };
    assert_eq!(unit_id, "002_failing.sql");
    assert!(
        db_message.starts_with("batch 3 of 4 (starting at line 5)"),
        "{db_message}"
    );
    assert!(db_message.contains("nope"), "{db_message}");

    // Big schema: 60 tables with long column comments.
    let mut big = String::new();
    for t in 0..60 {
        big.push_str(&format!(
            "CREATE TABLE dbo.wide_{t:02} (id INT NOT NULL PRIMARY KEY, a NVARCHAR(50), b DECIMAL(9,3), c DATETIME2);\nGO\n\
             EXEC sp_addextendedproperty N'MS_Description', N'{}', N'SCHEMA', N'dbo', N'TABLE', N'wide_{t:02}', N'COLUMN', N'a';\nGO\n",
            format!("comment {t} with spaces, quotes \"x\" and unicode é ✓ ").repeat(3)
        ));
    }
    s.apply(&ApplyScript::new("003_big.sql", big, true))
        .await
        .expect("big schema");
    let m = s.introspect().await.expect("introspect");
    s.finish().await.unwrap();

    assert!(m.table(&qn("dbo", "t3")).is_some());
    assert!(m.table(&qn("dbo", "t4")).is_some());
    assert!(m.table(&qn("dbo", "never")).is_none());
    assert_eq!(m.table(&qn("dbo", "v1")).unwrap().kind, TableKind::View);
    assert_eq!(m.table(&qn("dbo", "t2")).unwrap().foreign_keys.len(), 1);
    let json = serde_json::to_string(&m).unwrap();
    assert!(
        json.len() > 10 * 1024,
        "model JSON is only {} bytes",
        json.len()
    );
    for t in 0..60 {
        let table = m.table(&qn("dbo", &format!("wide_{t:02}"))).unwrap();
        assert_eq!(table.columns.len(), 4);
        assert_eq!(
            table.column("a").unwrap().comment.as_deref(),
            Some(
                format!("comment {t} with spaces, quotes \"x\" and unicode é ✓ ")
                    .repeat(3)
                    .as_str()
            )
        );
    }
}

// --------------------------------------------------------------------- Oracle

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn oracle_fixture_matches_golden() {
    if !oracle_enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let m = build(&rt, Dialect::Oracle, &plain_sql_units("plain-sql-oracle")).await;

    let customers = m.table(&qn("SCHEMAHOUSE", "CUSTOMERS")).unwrap();
    assert_eq!(customers.comment.as_deref(), Some("Registered accounts."));
    assert_eq!(
        customers.column("EMAIL").unwrap().comment.as_deref(),
        Some("Login address & contact.")
    );
    assert_eq!(customers.columns[0].identity, Some(Identity::Always));
    assert_eq!(
        customers.column("EMAIL").unwrap().data_type,
        "VARCHAR2(320 CHAR)"
    );
    let orders = m.table(&qn("SCHEMAHOUSE", "ORDERS")).unwrap();
    assert_eq!(orders.columns[0].identity, Some(Identity::ByDefault));
    assert!(orders.column("LINE_TOTAL").unwrap().generated.is_some());
    let fk = &orders.foreign_keys[0];
    assert_eq!(fk.name.as_deref(), Some("ORDERS_CUSTOMER_FK"));
    assert_eq!(fk.on_delete, FkAction::Cascade);
    // The unnamed primary key and check get SYS_C names: not reported.
    assert_eq!(orders.primary_key.as_ref().unwrap().name, None);
    assert_eq!(orders.check_constraints.len(), 1);
    let idx = orders
        .indexes
        .iter()
        .find(|i| i.name == "ORDERS_CUSTOMER_PLACED_IDX")
        .unwrap();
    assert_eq!(idx.columns, vec!["CUSTOMER_ID", "PLACED_AT DESC"]);
    assert_eq!(
        m.table(&qn("SCHEMAHOUSE", "ORDER_TOTALS")).unwrap().kind,
        TableKind::View
    );
    assert!(
        m.unrepresented
            .iter()
            .any(|u| u.kind == "procedure" && u.name == "TOUCH_ORDER")
    );
    common::assert_golden("oracle_plain_sql", &m);
}

/// Scenario: a view created with compilation errors is a unit failure.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn oracle_view_with_compilation_errors_fails_the_unit() {
    if !oracle_enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let mut s = start(&rt, Dialect::Oracle, &opts()).await;
    let ok = ApplyScript::new("001_ok.sql", "CREATE TABLE t (id NUMBER);\n", true);
    s.apply(&ok).await.expect("plain unit");
    let bad = ApplyScript::new(
        "002_force_view.sql",
        "CREATE OR REPLACE FORCE VIEW broken_v AS SELECT missing_col FROM missing_table;\n",
        true,
    );
    let err = s.apply(&bad).await.unwrap_err();
    let failing_sql = ApplyScript::new(
        "003_error.sql",
        "CREATE TABLE t (id NUMBER);\nCREATE TABLE never (id NUMBER);\n",
        true,
    );
    let err2 = s.apply(&failing_sql).await.unwrap_err();
    let m = s.introspect().await.expect("introspect");
    s.finish().await.unwrap();
    assert_eq!(err.kind(), "unit_failed", "{err}");
    assert_eq!(err.unit_id(), Some("002_force_view.sql"));
    assert!(err.to_string().contains("compilation errors"), "{err}");
    assert_eq!(err2.kind(), "unit_failed", "{err2}");
    assert!(err2.to_string().contains("ORA-00955"), "{err2}");
    assert!(m.table(&qn("SCHEMAHOUSE", "NEVER")).is_none());
}

/// Pins the known limitation: in the network-less sandbox Oracle exits
/// during start-up, and the error says why (not a unit failure).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn oracle_without_network_fails_at_start_with_an_explanation() {
    if !enabled() || oracle_enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let t = Instant::now();
    let err = Session::start(Dialect::Oracle, Some(&rt), &opts())
        .await
        .unwrap_err();
    println!(
        "TIMING oracle: start failed after {:.1}s: {err}",
        t.elapsed().as_secs_f64()
    );
    assert!(err.unit_id().is_none());
    assert!(!matches!(err, DriverError::UnitFailed { .. }));
    assert!(err.to_string().contains("network-less sandbox"), "{err}");
    assert!(
        session_containers(&rt).await.is_empty(),
        "container left behind"
    );
}

/// Scenario: a readiness-probe timeout classifies as a timeout, not as a
/// migration failure.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker; set SCHEMAHOUSE_DOCKER_TESTS=1"]
async fn oracle_readiness_timeout_is_a_timeout() {
    if !enabled() {
        return;
    }
    let _g = DOCKER_LOCK.lock().await;
    let rt = runtime().await;
    let options = SessionOptions {
        slow_ready_timeout: Duration::from_secs(3),
        ..opts()
    };
    let err = Session::start(Dialect::Oracle, Some(&rt), &options)
        .await
        .unwrap_err();
    assert_eq!(err.kind(), "timeout", "{err}");
    assert_eq!(err.unit_id(), None);
    assert!(!matches!(err, DriverError::UnitFailed { .. }));
    assert!(
        session_containers(&rt).await.is_empty(),
        "container left behind"
    );
}
