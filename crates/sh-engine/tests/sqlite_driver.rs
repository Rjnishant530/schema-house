//! U8 SQLite driver tests (no Docker): in-process apply + introspection and
//! the KTD5 hardening.

mod common;

use std::time::Duration;

use sh_engine::drivers::{DialectDriver, DriverError, Session, SessionOptions, SqliteDriver};
use sh_model::{ApplyScript, Dialect, FkAction, Identity, QualifiedName, TableKind};

fn qn(name: &str) -> QualifiedName {
    QualifiedName::unqualified(name)
}

async fn start() -> SqliteDriver {
    SqliteDriver::start(&SessionOptions::default())
        .await
        .expect("start sqlite")
}

async fn start_with(opts: SessionOptions) -> SqliteDriver {
    SqliteDriver::start(&opts).await.expect("start sqlite")
}

fn unit(id: &str, sql: &str) -> ApplyScript {
    ApplyScript::new(id, sql, true)
}

#[tokio::test]
async fn three_related_migrations_introspect_with_fks_and_indexes() {
    let mut db = start().await;
    db.apply(&unit(
        "1",
        "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL);",
    ))
    .await
    .unwrap();
    db.apply(&unit(
        "2",
        "CREATE TABLE books (id INTEGER PRIMARY KEY, author_id INTEGER NOT NULL \
         REFERENCES authors(id) ON DELETE CASCADE, title TEXT NOT NULL UNIQUE);\n\
         CREATE INDEX books_author_idx ON books (author_id);",
    ))
    .await
    .unwrap();
    db.apply(&unit(
        "3",
        "CREATE TABLE reviews (book_id INTEGER NOT NULL REFERENCES books, stars INTEGER \
         CHECK (stars BETWEEN 1 AND 5), PRIMARY KEY (book_id, stars));\n\
         CREATE UNIQUE INDEX reviews_lower_idx ON reviews (book_id, abs(stars)) WHERE stars > 3;",
    ))
    .await
    .unwrap();
    let m = db.introspect().await.unwrap();
    db.finish().await.unwrap();

    assert_eq!(m.tables.len(), 3);
    let books = m.table(&qn("books")).unwrap();
    assert_eq!(books.primary_key.as_ref().unwrap().columns, vec!["id"]);
    assert!(
        !books.columns[0].nullable,
        "INTEGER PRIMARY KEY is the rowid"
    );
    let fk = &books.foreign_keys[0];
    assert_eq!(fk.columns, vec!["author_id"]);
    assert_eq!(fk.referenced_table, qn("authors"));
    assert_eq!(fk.referenced_columns, vec!["id"]);
    assert_eq!(fk.on_delete, FkAction::Cascade);
    assert_eq!(books.unique_constraints[0].columns, vec!["title"]);
    assert_eq!(books.indexes.len(), 1);
    assert_eq!(books.indexes[0].name, "books_author_idx");
    assert_eq!(books.indexes[0].columns, vec!["author_id"]);

    let reviews = m.table(&qn("reviews")).unwrap();
    assert_eq!(
        reviews.primary_key.as_ref().unwrap().columns,
        vec!["book_id", "stars"]
    );
    // `REFERENCES books` without columns resolves to books' primary key.
    assert_eq!(reviews.foreign_keys[0].referenced_columns, vec!["id"]);
    assert_eq!(
        reviews.check_constraints[0].expression,
        "stars BETWEEN 1 AND 5"
    );
    let idx = &reviews.indexes[0];
    assert!(idx.unique);
    assert_eq!(idx.columns, vec!["book_id", "abs(stars)"]);
    assert_eq!(idx.predicate.as_deref(), Some("stars > 3"));
}

#[tokio::test]
async fn dbmate_sqlite_fixture_matches_golden() {
    let mut db = start().await;
    let units = common::dbmate_units("dbmate-sqlite");
    assert!(units.len() >= 5);
    db.prepare(&units).await.unwrap();
    for u in &units {
        db.apply(u)
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", u.id));
    }
    let m = db.introspect().await.unwrap();
    db.finish().await.unwrap();

    let authors = m.table(&qn("authors")).unwrap();
    assert_eq!(authors.columns[0].identity, Some(Identity::AutoIncrement));
    let books = m.table(&qn("books")).unwrap();
    let dollars = books.column("price_dollars").unwrap();
    assert_eq!(dollars.generated.as_deref(), Some("price_cents / 100.0"));
    assert_eq!(
        books.unique_constraints[0].name.as_deref(),
        Some("books_isbn_unique")
    );
    let loans = m.table(&qn("loans")).unwrap();
    assert_eq!(loans.foreign_keys[0].columns, vec!["book_id", "edition_no"]);
    assert_eq!(loans.foreign_keys[0].on_delete, FkAction::Restrict);
    assert_eq!(m.table(&qn("open_loans")).unwrap().kind, TableKind::View);
    assert!(
        m.unrepresented
            .iter()
            .any(|u| u.kind == "trigger" && u.name == "books_no_negative_price")
    );
    common::assert_golden("sqlite_dbmate", &m);
}

#[tokio::test]
async fn session_maps_sqlite_dialect_without_docker() {
    let mut s = Session::start(Dialect::Sqlite, None, &SessionOptions::default())
        .await
        .unwrap();
    assert_eq!(s.dialect(), Dialect::Sqlite);
    assert!(s.image().is_none());
    assert!(s.container_id().is_none());
    s.apply(&unit("a", "CREATE TABLE t (x)")).await.unwrap();
    let m = s.introspect().await.unwrap();
    assert!(m.table(&qn("t")).is_some());
    s.finish().await.unwrap();
}

#[tokio::test]
async fn failing_second_unit_reports_that_unit_with_the_db_message() {
    let mut db = start().await;
    db.apply(&unit("0001_ok", "CREATE TABLE a (id INTEGER PRIMARY KEY);"))
        .await
        .unwrap();
    let err = db
        .apply(&unit("0002_broken", "CREATE TABLE b (id INTEGER;"))
        .await
        .unwrap_err();
    match &err {
        DriverError::UnitFailed {
            unit_id,
            db_message,
        } => {
            assert_eq!(unit_id, "0002_broken");
            assert!(db_message.contains("syntax error"), "{db_message}");
        }
        other => panic!("expected UnitFailed, got {other:?}"),
    }
    // A failed transactional unit leaves nothing behind.
    let err = db
        .apply(&unit(
            "0003",
            "CREATE TABLE c (x); INSERT INTO nope VALUES (1);",
        ))
        .await
        .unwrap_err();
    assert_eq!(err.unit_id(), Some("0003"));
    let m = db.introspect().await.unwrap();
    assert!(m.table(&qn("c")).is_none());
    db.finish().await.unwrap();
}

#[tokio::test]
async fn attach_and_vacuum_into_are_refused_and_create_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let attach_target = dir.path().join("attached.db");
    let vacuum_target = dir.path().join("copy.db");
    let mut db = start().await;
    db.apply(&unit("1", "CREATE TABLE t (x);")).await.unwrap();

    let sql = format!(
        "ATTACH DATABASE '{}' AS other;",
        attach_target.display().to_string().replace('\'', "''")
    );
    let err = db.apply(&unit("2", &sql)).await.unwrap_err();
    eprintln!("{err}");
    assert!(
        matches!(&err, DriverError::UnitFailed { unit_id, .. } if unit_id == "2"),
        "{err:?}"
    );

    let sql = format!(
        "VACUUM INTO '{}';",
        vacuum_target.display().to_string().replace('\'', "''")
    );
    let err = db
        .apply(&ApplyScript::new("3", sql, false))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, DriverError::UnitFailed { unit_id, .. } if unit_id == "3"),
        "{err:?}"
    );
    let err = db
        .apply(&ApplyScript::new("4", "VACUUM;", false))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), "unit_failed");

    assert!(!attach_target.exists(), "ATTACH created a file");
    assert!(!vacuum_target.exists(), "VACUUM INTO created a file");
    db.finish().await.unwrap();
}

#[tokio::test]
async fn never_ending_recursive_cte_hits_the_progress_timeout() {
    let opts = SessionOptions {
        unit_timeout: Duration::from_millis(500),
        ..SessionOptions::default()
    };
    let mut db = start_with(opts).await;
    let started = std::time::Instant::now();
    let err = db
        .apply(&unit(
            "loop",
            "WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r) \
             SELECT count(*) FROM r;",
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, DriverError::Timeout { unit_id: Some(u), .. } if u == "loop"),
        "{err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    // The connection is still usable after the interrupt.
    db.apply(&unit("after", "CREATE TABLE ok (x);"))
        .await
        .unwrap();
    db.finish().await.unwrap();
}

#[tokio::test]
async fn memory_and_disk_filling_migrations_fail_under_the_caps() {
    let opts = SessionOptions {
        sqlite: sh_engine::SqliteLimits {
            max_page_count: 2_048, // 8 MiB
            ..sh_engine::SqliteLimits::default()
        },
        ..SessionOptions::default()
    };
    let mut db = start_with(opts).await;
    // One value beyond SQLITE_LIMIT_LENGTH.
    let err = db
        .apply(&unit("blob", "SELECT randomblob(200000000);"))
        .await
        .unwrap_err();
    eprintln!("{err}");
    assert!(matches!(err, DriverError::UnitFailed { .. }), "{err:?}");
    // Accumulating blobs in one string hits the same limit.
    let err = db
        .apply(&unit(
            "concat",
            "WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r WHERE i < 200) \
             SELECT length(group_concat(randomblob(1000000))) FROM r;",
        ))
        .await
        .unwrap_err();
    eprintln!("{err}");
    assert!(matches!(err, DriverError::UnitFailed { .. }), "{err:?}");
    // Filling the database file stops at max_page_count.
    let err = db
        .apply(&unit(
            "fill",
            "CREATE TABLE big (b BLOB);\n\
             WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r WHERE i < 100) \
             INSERT INTO big SELECT randomblob(1000000) FROM r;",
        ))
        .await
        .unwrap_err();
    match &err {
        DriverError::UnitFailed { db_message, .. } => {
            assert!(db_message.contains("full"), "{db_message}")
        }
        other => panic!("{other:?}"),
    }
    db.finish().await.unwrap();
}

#[tokio::test]
async fn hardening_pragmas_are_denied_but_migration_pragmas_work() {
    let mut db = start().await;
    for (id, sql) in [
        ("mpc", "PRAGMA max_page_count = 1000000000;"),
        ("mpc-read", "PRAGMA max_page_count;"),
        (
            "mpc-tvf",
            "SELECT * FROM pragma_max_page_count(1000000000);",
        ),
        ("trusted", "PRAGMA trusted_schema = ON;"),
        ("tsd", "PRAGMA temp_store_directory = '/tmp';"),
        ("mmap", "PRAGMA mmap_size = 268435456;"),
        ("ws", "PRAGMA writable_schema = ON;"),
        ("ext", "SELECT load_extension('evil');"),
    ] {
        let err = db
            .apply(&ApplyScript::new(id, sql, false))
            .await
            .unwrap_err();
        eprintln!("{id}: {err}");
        assert!(
            matches!(&err, DriverError::UnitFailed { unit_id, .. } if unit_id == id),
            "{id}: {err:?}"
        );
    }
    db.apply(&ApplyScript::new(
        "fk",
        "PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA user_version = 3;",
        false,
    ))
    .await
    .unwrap();
    db.finish().await.unwrap();
}

#[tokio::test]
async fn finish_and_drop_remove_the_temp_database() {
    let db = start().await;
    let path = db.path().to_path_buf();
    assert!(path.exists());
    db.finish().await.unwrap();
    assert!(!path.exists());

    let mut db = start().await;
    db.apply(&ApplyScript::new(
        "wal",
        "PRAGMA journal_mode = WAL; CREATE TABLE t (x);",
        false,
    ))
    .await
    .unwrap();
    let path = db.path().to_path_buf();
    drop(db);
    assert!(!path.exists());
}

#[tokio::test]
async fn bom_and_crlf_scripts_apply() {
    let mut db = start().await;
    db.apply(&unit(
        "bom",
        "\u{feff}CREATE TABLE t (\r\n  x INTEGER\r\n);\r\n",
    ))
    .await
    .unwrap();
    let m = db.introspect().await.unwrap();
    assert_eq!(m.table(&qn("t")).unwrap().columns[0].data_type, "INTEGER");
    db.finish().await.unwrap();
}
