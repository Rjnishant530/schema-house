//! dbmate adapter (U5): ordering, parsing, detection, dialect hints from
//! project files (without leaking credentials), and `db/schema.sql`.
//!
//! Every project is built in a temp dir (with a `.git` folder so the repo
//! root bounds the upward `.env`/compose search); goldens pin the rendered
//! results. The shared `fixtures/dbmate-*` folders are covered by
//! `dbmate_fixtures.rs`.

mod common;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::*;
use sh_model::{DiagramDoc, Dialect};
use sh_sources::dbmate::{DBMATE_ID, DumpFreshness, is_dbmate_migration_name};
use sh_sources::{
    AdapterError, Confidence, DbmateAdapter, Detection, DialectHints, HintOrigin, MigrationAdapter,
    MigrationUnit, SidecarLocation, SourceFolder, default_registry, infer_from_units,
    unit_fingerprint,
};

const SECRET: &str = "secret";

/// A temp project: `<tmp>/proj` with `.git`, and the migrations folder at
/// `proj/db/migrations`.
struct Project {
    tmp: tempfile::TempDir,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let p = Project { tmp };
        std::fs::create_dir_all(p.root().join(".git")).unwrap();
        std::fs::create_dir_all(p.migrations()).unwrap();
        for (name, contents) in files {
            write(&p.root(), name, contents);
        }
        p
    }
    fn root(&self) -> PathBuf {
        self.tmp.path().join("proj")
    }
    fn migrations(&self) -> PathBuf {
        self.root().join("db").join("migrations")
    }
    fn folder(&self) -> SourceFolder {
        open(&self.migrations(), self.tmp.path())
    }
    fn units(&self) -> Result<Vec<MigrationUnit>, AdapterError> {
        DbmateAdapter.units(&self.folder())
    }
    fn hints(&self) -> DialectHints {
        DbmateAdapter.dialect_hints(&self.folder())
    }
    fn dialect(&self) -> Option<Dialect> {
        let units = self.units().unwrap_or_default();
        infer_from_units(&self.hints().hints, &units).dialect()
    }
}

fn mig(up: &str) -> String {
    format!("-- migrate:up\n{up}\n-- migrate:down\nSELECT 1;\n")
}

/// Stable text for a project: detection, units, hints, problems, dialect,
/// schema dump and its freshness.
fn render(p: &Project) -> String {
    let mut out = String::new();
    let folder = p.folder();
    let detection = default_registry().detect_folder(&folder);
    match &detection {
        Detection::Detected {
            adapter_id,
            confidence,
            ..
        } => writeln!(out, "adapter: {adapter_id} ({confidence:?})").unwrap(),
        other => writeln!(out, "detection: {other:?}").unwrap(),
    }
    let units = match DbmateAdapter.units(&folder) {
        Ok(units) => {
            writeln!(out, "units:").unwrap();
            for u in &units {
                let tx = if u.transactional { "tx" } else { "no-tx" };
                writeln!(
                    out,
                    "  {} {} {tx} {}",
                    u.id,
                    file_name(&u.source_path),
                    u.fingerprint
                )
                .unwrap();
            }
            units
        }
        Err(e) => {
            writeln!(out, "error: {}", error_tag(&e)).unwrap();
            Vec::new()
        }
    };
    let hints = DbmateAdapter.dialect_hints(&folder);
    writeln!(out, "hints:").unwrap();
    for h in &hints.hints {
        writeln!(
            out,
            "  {} {} {}",
            h.dialect,
            h.weight,
            origin_tag(&h.origin)
        )
        .unwrap();
    }
    writeln!(out, "problems:").unwrap();
    for e in &hints.problems {
        writeln!(out, "  {}", error_tag(e)).unwrap();
    }
    let inference = infer_from_units(&hints.hints, &units);
    let ranked: Vec<String> = inference
        .ranked
        .iter()
        .map(|s| format!("{}={}", s.dialect, s.score))
        .collect();
    writeln!(
        out,
        "dialect: {} [{}]",
        inference
            .dialect()
            .map_or("ambiguous".to_string(), |d| d.to_string()),
        ranked.join(", ")
    )
    .unwrap();
    match DbmateAdapter.schema_dump(&folder) {
        Ok(None) => writeln!(out, "schema dump: none").unwrap(),
        Ok(Some(dump)) => {
            writeln!(
                out,
                "schema dump: {} versions [{}]",
                file_name(&dump.path),
                dump.recorded_versions.join(", ")
            )
            .unwrap();
            writeln!(out, "freshness: {:?}", dump.freshness(&units)).unwrap();
        }
        Err(e) => writeln!(out, "schema dump error: {}", error_tag(&e)).unwrap(),
    }
    assert!(!out.contains(SECRET), "secret leaked into render:\n{out}");
    out
}

// ---------------------------------------------------------------- goldens

const PG_DUMP: &str = "\
--
-- PostgreSQL database dump
--

SET statement_timeout = 0;

CREATE TABLE public.schema_migrations (
    version character varying(128) NOT NULL
);

CREATE TABLE public.users (
    id bigint NOT NULL
);

--
-- Dbmate schema migrations
--

INSERT INTO public.schema_migrations (version) VALUES
    ('20240105090000'),
    ('20240105090100');
";

fn postgres_project() -> Project {
    Project::new(&[
        (
            ".env",
            "# local dev\nDATABASE_URL=postgres://u:secret@h/db?sslmode=disable\n",
        ),
        ("db/schema.sql", PG_DUMP),
        (
            "db/migrations/20240105090000_create_users.sql",
            "-- migrate:up\nCREATE TABLE users (id bigserial PRIMARY KEY, email text NOT NULL);\n\n\
             -- migrate:down\nDROP TABLE users;\n",
        ),
        (
            "db/migrations/20240105090100_create_orders.sql",
            "-- migrate:up\nCREATE TABLE orders (id bigserial PRIMARY KEY, \
             user_id bigint REFERENCES users (id), meta jsonb);\n\n-- migrate:down\nDROP TABLE orders;\n",
        ),
        (
            "db/migrations/20240105090200_index_concurrently.sql",
            "-- migrate:up transaction:false\nCREATE INDEX CONCURRENTLY orders_user_idx ON orders (user_id);\n\n\
             -- migrate:down transaction:false\nDROP INDEX CONCURRENTLY orders_user_idx;\n",
        ),
        ("db/migrations/README.md", "not a migration\n"),
    ])
}

#[test]
fn golden_postgres_project() {
    assert_golden("dbmate/postgres.txt", &render(&postgres_project()));
}

#[test]
fn golden_mariadb_project() {
    let p = Project::new(&[
        (".env", "DATABASE_URL=\"mysql://u:secret@db:3306/shop\"\n"),
        (
            "docker-compose.yml",
            "services:\n  db:\n    image: mariadb:11\n    environment:\n      \
             MARIADB_ROOT_PASSWORD: secret\n",
        ),
        (
            "db/migrations/20240210120000_create_users.sql",
            "-- migrate:up\nCREATE TABLE `users` (id INT AUTO_INCREMENT PRIMARY KEY) ENGINE=InnoDB;\n\
             -- migrate:down\nDROP TABLE `users`;\n",
        ),
    ]);
    assert_golden("dbmate/mariadb.txt", &render(&p));
}

#[test]
fn golden_sqlite_dump_only() {
    let p = Project::new(&[
        (
            "db/schema.sql",
            "CREATE TABLE IF NOT EXISTS \"schema_migrations\" (version varchar(128) primary key);\n\
             CREATE TABLE authors (id integer primary key, name text);\n\
             -- Dbmate schema migrations\nINSERT INTO \"schema_migrations\" (version) VALUES\n  \
             ('1'),\n  ('2');\n",
        ),
        (
            "db/migrations/1_authors.sql",
            &mig("CREATE TABLE authors (id integer primary key, name text);"),
        ),
        (
            "db/migrations/2_books.sql",
            &mig("CREATE TABLE books (id integer primary key, author_id integer);"),
        ),
        (
            "db/migrations/3_tags.sql",
            &mig("CREATE TABLE tags (id integer primary key);"),
        ),
    ]);
    assert_golden("dbmate/sqlite-dump-only.txt", &render(&p));
}

#[test]
fn golden_edge_project() {
    let p = Project::new(&[
        (
            "db/migrations/9_b.sql",
            "\u{feff}-- migrate:up\r\nCREATE TABLE b (id int);\r\n-- migrate:down\r\nDROP TABLE b;\r\n",
        ),
        (
            "db/migrations/20240101_a.sql",
            "-- leading comment\n\n-- migrate:up\nCREATE TABLE a (id int);\n-- migrate:down\nDROP TABLE a;\n\
             -- migrate:up transaction:false\nCREATE TABLE a2 (id int);\n-- migrate:down\nDROP TABLE a2;\n",
        ),
        ("db/migrations/100.sql", &mig("CREATE TABLE c (id int);")),
        ("db/migrations/init.sql", "CREATE TABLE ignored (id int);\n"),
        (
            "db/migrations/4_upper.SQL",
            "CREATE TABLE ignored (id int);\n",
        ),
        ("db/migrations/5_dir.sql/keep", ""),
    ]);
    assert_golden("dbmate/edge.txt", &render(&p));
}

// --------------------------------------------------------------- ordering

#[test]
fn files_are_ordered_by_plain_file_name_comparison() {
    let p = Project::new(&[
        ("db/migrations/9_b.sql", &mig("CREATE TABLE b (id int);")),
        (
            "db/migrations/20240101_a.sql",
            &mig("CREATE TABLE a (id int);"),
        ),
        ("db/migrations/10_c.sql", &mig("CREATE TABLE c (id int);")),
    ]);
    let units = p.units().unwrap();
    assert_eq!(ids(&units), ["10", "20240101", "9"]);
    let names: Vec<String> = units.iter().map(|u| file_name(&u.source_path)).collect();
    assert_eq!(names, ["10_c.sql", "20240101_a.sql", "9_b.sql"]);
    let keys: Vec<&str> = units.iter().map(|u| u.order_key.as_str()).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "order_key is byte-sortable in apply order");
}

#[test]
fn only_dbmate_file_names_are_migrations() {
    for name in [
        "1.sql",
        "20240101_a.sql",
        "001_init.down.sql",
        "1-x.sql",
        "123abc.sql",
    ] {
        assert!(is_dbmate_migration_name(name), "{name}");
        assert!(DbmateAdapter.is_migration_file(&Path::new("db/migrations").join(name)));
    }
    for name in [
        "init.sql",
        "a1.sql",
        "1_a.SQL",
        "1_a.sql.bak",
        "1_a.txt",
        "schemahouse.toml",
        "schemahouse.snapshot.json",
        "\u{0661}_arabic_digit.sql",
        ".sql",
    ] {
        assert!(!is_dbmate_migration_name(name), "{name}");
        assert!(!DbmateAdapter.is_migration_file(Path::new(name)));
    }
}

// ---------------------------------------------------------------- parsing

#[test]
fn multiple_up_sections_form_one_unit_in_order_without_down_sections() {
    let text = "-- migrate:up\nCREATE TABLE a (id int);\n-- migrate:down\nDROP TABLE a;\n\
                -- migrate:up\nCREATE TABLE b (id int);\n-- migrate:down\nDROP TABLE b;\n";
    let p = Project::new(&[("db/migrations/1_two.sql", text)]);
    let units = p.units().unwrap();
    assert_eq!(units.len(), 1);
    let up = &units[0].up_sql;
    assert_eq!(
        up,
        "-- migrate:up\nCREATE TABLE a (id int);\n-- migrate:up\nCREATE TABLE b (id int);\n"
    );
    assert!(!up.contains("DROP"));
    assert!(units[0].transactional);
    assert_eq!(units[0].id, "1");
    assert_eq!(units[0].fingerprint, unit_fingerprint(up));
}

#[test]
fn transaction_false_makes_the_unit_non_transactional() {
    let p = Project::new(&[
        (
            "db/migrations/1_a.sql",
            "-- migrate:up transaction:false\nCREATE INDEX CONCURRENTLY i ON t (c);\n\
             -- migrate:down\nDROP INDEX i;\n",
        ),
        (
            "db/migrations/2_b.sql",
            "-- migrate:up\nSELECT 1;\n-- migrate:down transaction:false\nSELECT 2;\n",
        ),
        (
            "db/migrations/3_c.sql",
            "-- migrate:up transaction:true\nSELECT 1;\n-- migrate:down\nSELECT 2;\n\
             -- migrate:up transaction:false\nSELECT 3;\n-- migrate:down\nSELECT 4;\n",
        ),
    ]);
    let tx: Vec<bool> = p.units().unwrap().iter().map(|u| u.transactional).collect();
    assert_eq!(tx, [false, true, false]);
}

#[test]
fn missing_up_is_an_error_naming_the_file() {
    let p = Project::new(&[
        ("db/migrations/1_ok.sql", &mig("SELECT 1;")),
        ("db/migrations/2_bad.sql", "CREATE TABLE t (id int);\n"),
    ]);
    let err = p.units().unwrap_err();
    assert_eq!(error_tag(&err), "Malformed(2_bad.sql)");
    let msg = err.to_string();
    assert!(
        msg.contains("2_bad.sql") && msg.contains("-- migrate:up"),
        "{msg}"
    );
}

#[test]
fn dbmate_parse_rules_are_enforced() {
    // dbmate (pkg/dbmate/migration.go) rejects these files, so SchemaHouse
    // must not build a schema dbmate would never produce.
    for (body, needle) in [
        ("-- migrate:up\nSELECT 1;\n", "-- migrate:down"),
        (
            "SELECT 0;\n-- migrate:up\nSELECT 1;\n-- migrate:down\n",
            "preceding",
        ),
        (
            "-- migrate:up\nSELECT 1;\n-- migrate:down\nSELECT 2;\n-- migrate:down\nSELECT 3;\n",
            "preceded by",
        ),
        (
            "-- migrate:upx\nSELECT 1;\n-- migrate:down\n",
            "-- migrate:up",
        ),
    ] {
        let p = Project::new(&[("db/migrations/1_x.sql", body)]);
        let err = p.units().unwrap_err();
        assert_eq!(error_tag(&err), "Malformed(1_x.sql)", "{body}");
        assert!(err.to_string().contains(needle), "{err} / {needle}");
    }
}

#[test]
fn marker_variants_dbmate_accepts() {
    let p = Project::new(&[
        (
            "db/migrations/1_a.sql",
            "--migrate:up\nSELECT 1;\n--\tmigrate:down\nSELECT 2;\n",
        ),
        (
            "db/migrations/2_b.sql",
            "-- comment first\n   -- indented comment\n\n-- migrate:up   \nSELECT 1;\n-- migrate:down\n",
        ),
    ]);
    let units = p.units().unwrap();
    assert_eq!(units[0].up_sql, "--migrate:up\nSELECT 1;\n");
    assert_eq!(units[1].up_sql, "-- migrate:up   \nSELECT 1;\n");
}

#[test]
fn duplicate_versions_name_both_files() {
    let p = Project::new(&[
        ("db/migrations/001_a.sql", &mig("SELECT 1;")),
        ("db/migrations/001_b.sql", &mig("SELECT 2;")),
        ("db/migrations/1_c.sql", &mig("SELECT 3;")),
    ]);
    let err = p.units().unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("001_a.sql") && msg.contains("001_b.sql") && msg.contains("001"),
        "{msg}"
    );
}

#[test]
fn editing_only_the_down_section_keeps_the_fingerprint() {
    let before =
        "-- migrate:up\r\nCREATE TABLE t (id int);\r\n-- migrate:down\r\nDROP TABLE t;\r\n";
    let after = "-- migrate:up\r\nCREATE TABLE t (id int);\r\n-- migrate:down transaction:false\r\nDROP TABLE IF EXISTS t CASCADE;\r\n";
    let a = Project::new(&[("db/migrations/1_t.sql", before)]);
    let b = Project::new(&[("db/migrations/1_t.sql", after)]);
    let (ua, ub) = (a.units().unwrap(), b.units().unwrap());
    assert_eq!(ua[0].fingerprint, ub[0].fingerprint);
    assert_eq!(
        ua[0].up_sql,
        "-- migrate:up\r\nCREATE TABLE t (id int);\r\n"
    );
    // LF copy fingerprints the same (KTD6), while up_sql keeps CRLF.
    let lf = Project::new(&[("db/migrations/1_t.sql", &before.replace("\r\n", "\n"))]);
    assert_eq!(lf.units().unwrap()[0].fingerprint, ua[0].fingerprint);
    // Editing the up section does change it.
    let c = Project::new(&[(
        "db/migrations/1_t.sql",
        &before.replace("id int", "id bigint"),
    )]);
    assert_ne!(c.units().unwrap()[0].fingerprint, ua[0].fingerprint);
}

#[test]
fn empty_folder_has_no_migrations() {
    let p = Project::new(&[("db/migrations/README.md", "later\n")]);
    assert!(matches!(
        p.units().unwrap_err(),
        AdapterError::NoMigrations { .. }
    ));
}

#[test]
fn symlinked_migration_outside_the_folder_is_refused() {
    let p = Project::new(&[("db/migrations/1_a.sql", &mig("SELECT 1;"))]);
    let outside = p.tmp.path().join("elsewhere.sql");
    std::fs::write(&outside, mig("SELECT 2;")).unwrap();
    if try_symlink_file(&outside, &p.migrations().join("2_link.sql")).is_none() {
        return;
    }
    assert_eq!(
        error_tag(&p.units().unwrap_err()),
        "OutsideFolder(2_link.sql)"
    );
}

// -------------------------------------------------------------- detection

#[test]
fn detection_levels_and_registry_preference() {
    // Markers: High, and the registry picks dbmate over plain-sql's Medium.
    let p = postgres_project();
    assert_eq!(DbmateAdapter.detect(&p.folder()), Confidence::High);
    assert!(matches!(
        default_registry().detect_folder(&p.folder()),
        Detection::Detected {
            adapter_id: DBMATE_ID,
            confidence: Confidence::High,
            ..
        }
    ));
    // Opening the repo root finds db/migrations as the dbmate candidate.
    let Detection::NotFound {
        candidate_folders, ..
    } = default_registry().detect_folder(&open(&p.root(), p.tmp.path()))
    else {
        panic!("expected candidates");
    };
    assert_eq!(candidate_folders.len(), 1);
    assert_eq!(candidate_folders[0].best().adapter_id, DBMATE_ID);

    // Markers outside a db/migrations folder are enough.
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "sql/1_a.sql", mig("SELECT 1;"));
    let folder = open(&tmp.path().join("sql"), tmp.path());
    assert_eq!(DbmateAdapter.detect(&folder), Confidence::High);

    // An empty db/migrations folder: Medium (a new dbmate project).
    let empty = Project::new(&[]);
    assert_eq!(DbmateAdapter.detect(&empty.folder()), Confidence::Medium);

    // Numbered SQL without markers is plain SQL, even in db/migrations.
    let plain = Project::new(&[("db/migrations/001_a.sql", "CREATE TABLE a (id int);\n")]);
    assert_eq!(
        DbmateAdapter.detect(&plain.folder()),
        Confidence::NotDetected
    );
    assert!(matches!(
        default_registry().detect_folder(&plain.folder()),
        Detection::Detected {
            adapter_id: "plain-sql",
            ..
        }
    ));

    // Nothing dbmate-like at all.
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "x/notes.txt", "hi\n");
    assert_eq!(
        DbmateAdapter.detect(&open(&tmp.path().join("x"), tmp.path())),
        Confidence::NotDetected
    );
}

#[test]
fn sidecar_stays_in_the_migrations_folder() {
    let p = postgres_project();
    assert_eq!(
        DbmateAdapter.sidecar_location(&p.folder()),
        SidecarLocation::Folder
    );
}

// ---------------------------------------------------------- dialect hints

#[test]
fn env_database_url_yields_postgres_without_leaking_the_secret() {
    let p = Project::new(&[
        (".env", "DATABASE_URL=postgres://u:secret@h/db\n"),
        ("db/migrations/1_a.sql", &mig("CREATE TABLE a (id int);")),
    ]);
    let logs = capture_logs(|| {
        let hints = p.hints();
        assert_eq!(hints.problems.len(), 0, "{:?}", hints.problems);
        assert_eq!(hints.hints.len(), 1);
        assert_eq!(hints.hints[0].dialect, Dialect::PostgreSql);
        assert!(matches!(
            hints.hints[0].origin,
            HintOrigin::UrlScheme { .. }
        ));
        assert!(!format!("{hints:?}").contains(SECRET));
        assert_eq!(p.dialect(), Some(Dialect::PostgreSql));
        // The diagram file written from the result holds no credentials.
        let toml = DiagramDoc::new(DBMATE_ID, p.dialect()).to_toml_string();
        assert!(!toml.contains(SECRET), "{toml}");
        assert!(toml.contains("postgresql"), "{toml}");
    });
    assert!(
        logs.contains("dbmate dialect hints"),
        "capture works: {logs}"
    );
    assert!(!logs.contains(SECRET), "{logs}");
}

#[test]
fn driver_setting_comes_first_and_counts() {
    let p = Project::new(&[
        (
            ".env",
            "DBMATE_DRIVER=sqlite\nDATABASE_URL=sqlite:db/app.db\n",
        ),
        ("db/migrations/1_a.sql", &mig("CREATE TABLE a (id int);")),
    ]);
    let hints = p.hints();
    let tags: Vec<String> = hints.hints.iter().map(|h| origin_tag(&h.origin)).collect();
    assert_eq!(tags, ["driver-setting(.env)", "url-scheme(.env)"]);
    assert_eq!(p.dialect(), Some(Dialect::Sqlite));
}

#[test]
fn malformed_compose_with_a_secret_yields_a_redacted_error() {
    let p = Project::new(&[
        (
            "docker-compose.yml",
            "services:\n  app:\n    environment:\n      DATABASE_URL: \"postgres://u:secret@h/db\n\
             \t  PASSWORD: secret\n",
        ),
        ("db/migrations/1_a.sql", &mig("SELECT 1;")),
    ]);
    let logs = capture_logs(|| {
        let hints = p.hints();
        assert!(!hints.problems.is_empty());
        for e in &hints.problems {
            assert_eq!(error_tag(e), "Malformed(docker-compose.yml)");
            let shown = format!("{e} {e:?}");
            assert!(!shown.contains(SECRET), "{shown}");
            assert!(shown.contains("value not shown"), "{shown}");
        }
        assert!(!format!("{hints:?}").contains(SECRET));
    });
    assert!(!logs.contains(SECRET), "{logs}");
}

#[test]
fn unrecognized_scheme_is_reported_without_echoing_the_value() {
    let p = Project::new(&[
        (
            ".env",
            "DATABASE_URL=secretdb://u:x@h/db\nDBMATE_DRIVER=secret\n",
        ),
        ("db/migrations/1_a.sql", &mig("SELECT 1;")),
    ]);
    let hints = p.hints();
    assert!(hints.hints.is_empty());
    assert_eq!(hints.problems.len(), 2);
    let shown = format!("{:?} {}", hints.problems, hints.problems[0]);
    assert!(!shown.contains(SECRET), "{shown}");
}

#[test]
fn bigquery_scheme_is_an_unsupported_dialect() {
    let p = Project::new(&[
        (
            ".env",
            "DATABASE_URL=bigquery://projectid/location/dataset\n",
        ),
        ("db/migrations/1_a.sql", &mig("SELECT 1;")),
    ]);
    let hints = p.hints();
    assert!(hints.hints.is_empty());
    assert_eq!(hints.problems.len(), 1);
    let e = &hints.problems[0];
    assert_eq!(error_tag(e), "UnsupportedDialect(.env)");
    assert!(e.to_string().contains("BigQuery"), "{e}");
    let p = Project::new(&[
        (
            ".env.production",
            "DATABASE_URL=spanner-postgres://h/p/i/db\n",
        ),
        ("db/migrations/1_a.sql", &mig("SELECT 1;")),
    ]);
    assert_eq!(
        error_tag(&p.hints().problems[0]),
        "UnsupportedDialect(.env.production)"
    );
}

#[test]
fn mysql_url_plus_mariadb_compose_image_infers_mariadb() {
    let p = Project::new(&[
        (".env", "DATABASE_URL=mysql://u:secret@db/app\n"),
        (
            "compose.yaml",
            "services:\n  db:\n    image: mariadb:11\n  cache:\n    image: redis:7\n",
        ),
        ("db/migrations/1_a.sql", &mig("CREATE TABLE a (id int);")),
    ]);
    assert_eq!(p.dialect(), Some(Dialect::MariaDb));
    // Without the image, a mysql scheme means MySQL.
    let q = Project::new(&[
        (".env", "DATABASE_URL=mysql://u:secret@db/app\n"),
        ("db/migrations/1_a.sql", &mig("CREATE TABLE a (id int);")),
    ]);
    assert_eq!(q.dialect(), Some(Dialect::MySql));
}

#[test]
fn compose_database_url_is_read_too() {
    let p = Project::new(&[
        (
            "docker-compose.dev.yml",
            "services:\n  app:\n    environment:\n      - DATABASE_URL=postgres://u:secret@db/app\n",
        ),
        ("db/migrations/1_a.sql", &mig("SELECT 1;")),
    ]);
    let tags: Vec<String> = p
        .hints()
        .hints
        .iter()
        .map(|h| format!("{} {}", h.dialect, origin_tag(&h.origin)))
        .collect();
    assert_eq!(tags, ["postgresql url-scheme(docker-compose.dev.yml)"]);
}

#[test]
fn only_a_pg_dump_schema_file_infers_postgres() {
    let p = Project::new(&[
        ("db/schema.sql", PG_DUMP),
        ("db/migrations/1_a.sql", &mig("CREATE TABLE a (id int);")),
    ]);
    let hints = p.hints();
    assert_eq!(hints.hints.len(), 1);
    assert!(matches!(
        hints.hints[0].origin,
        HintOrigin::SchemaDump { .. }
    ));
    assert_eq!(p.dialect(), Some(Dialect::PostgreSql));
}

#[test]
fn schema_dump_signatures() {
    for (sql, dialect) in [
        (
            "-- MySQL dump 10.13\n/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;\n",
            Dialect::MySql,
        ),
        (
            "-- MariaDB dump 10.19\n/*!40101 SET NAMES utf8mb4 */;\n",
            Dialect::MariaDb,
        ),
        (
            "CREATE TABLE db.t (id UInt64) ENGINE = MergeTree ORDER BY id;\n",
            Dialect::ClickHouse,
        ),
        (
            "CREATE TABLE IF NOT EXISTS \"schema_migrations\" (version varchar(128) primary key);\n",
            Dialect::Sqlite,
        ),
    ] {
        let p = Project::new(&[
            ("db/schema.sql", sql),
            ("db/migrations/1_a.sql", &mig("SELECT 1;")),
        ]);
        let hints = p.hints();
        assert_eq!(hints.hints.len(), 1, "{sql}");
        assert_eq!(hints.hints[0].dialect, dialect, "{sql}");
    }
}

#[test]
fn env_files_outside_the_repo_are_not_read() {
    let p = Project::new(&[("db/migrations/1_a.sql", &mig("SELECT 1;"))]);
    // Above the .git root (but inside the home ceiling): ignored.
    write(p.tmp.path(), ".env", "DATABASE_URL=mysql://u:secret@h/db\n");
    assert!(p.hints().hints.is_empty());
}

#[test]
fn hints_in_order_driver_url_image_dump() {
    let p = Project::new(&[
        (".env", "DATABASE_URL=postgres://u:secret@h/db\n"),
        (".env.local", "DBMATE_DRIVER=postgres\n"),
        (
            "docker-compose.yml",
            "services:\n  db:\n    image: postgres:16\n",
        ),
        ("db/schema.sql", PG_DUMP),
        ("db/migrations/1_a.sql", &mig("SELECT 1;")),
    ]);
    let tags: Vec<String> = p
        .hints()
        .hints
        .iter()
        .map(|h| format!("{} {}", h.weight, origin_tag(&h.origin)))
        .collect();
    assert_eq!(
        tags,
        [
            "100 driver-setting(.env.local)",
            "100 url-scheme(.env)",
            "30 compose-image(docker-compose.yml)",
            "60 schema-dump(schema.sql)",
        ]
    );
}

// ------------------------------------------------------------ schema dump

#[test]
fn schema_dump_returns_recorded_versions_and_reports_staleness() {
    let p = postgres_project();
    let units = p.units().unwrap();
    let dump = DbmateAdapter.schema_dump(&p.folder()).unwrap().unwrap();
    assert_eq!(file_name(&dump.path), "schema.sql");
    assert_eq!(
        dump.path.parent().map(file_name).as_deref(),
        Some("db"),
        "{}",
        dump.path.display()
    );
    assert_eq!(dump.sql, PG_DUMP);
    assert_eq!(dump.recorded_versions, ["20240105090000", "20240105090100"]);
    assert!(!dump.is_current(&units));
    assert_eq!(
        dump.freshness(&units),
        DumpFreshness::Stale {
            missing_from_dump: vec!["20240105090200".into()],
            unknown_to_folder: vec![],
        }
    );
    assert_eq!(dump.freshness(&units[..2]), DumpFreshness::Current);
    assert!(dump.is_current(&units[..2]));
}

#[test]
fn no_schema_dump_is_none() {
    let p = Project::new(&[("db/migrations/1_a.sql", &mig("SELECT 1;"))]);
    assert_eq!(DbmateAdapter.schema_dump(&p.folder()).unwrap(), None);
}

#[test]
fn schema_dump_footer_forms() {
    for (footer, expected) in [
        // MySQL (dbmate mysql driver)
        (
            "\n--\n-- Dbmate schema migrations\n--\n\nLOCK TABLES `schema_migrations` WRITE;\n\
             INSERT INTO `schema_migrations` (version) VALUES\n  ('20240101'),\n  ('20240102');\nUNLOCK TABLES;\n",
            vec!["20240101", "20240102"],
        ),
        // SQLite
        (
            "-- Dbmate schema migrations\nINSERT INTO \"schema_migrations\" (version) VALUES\n  ('1'),\n  ('2');\n",
            vec!["1", "2"],
        ),
        // ClickHouse (backslash escapes, database-qualified table)
        (
            "\n--\n-- Dbmate schema migrations\n--\n\nINSERT INTO `db`.`schema_migrations` (version) VALUES\n    \
             ('7'),\n    ('8');\n",
            vec!["7", "8"],
        ),
        // PostgreSQL with no migrations applied
        ("\n--\n-- Dbmate schema migrations\n--\n\n", vec![]),
        // No footer at all
        ("CREATE TABLE t (id int);\n", vec![]),
    ] {
        let p = Project::new(&[
            ("db/schema.sql", footer),
            ("db/migrations/1_a.sql", &mig("SELECT 1;")),
        ]);
        let dump = DbmateAdapter.schema_dump(&p.folder()).unwrap().unwrap();
        assert_eq!(dump.recorded_versions, expected, "{footer}");
    }
}

#[test]
fn malformed_schema_dump_footer_is_an_error() {
    let p = Project::new(&[
        (
            "db/schema.sql",
            "-- Dbmate schema migrations\nINSERT INTO schema_migrations (version) VALUES\n  ('1'),\n  ('2\n",
        ),
        ("db/migrations/1_a.sql", &mig("SELECT 1;")),
    ]);
    let err = DbmateAdapter.schema_dump(&p.folder()).unwrap_err();
    assert_eq!(error_tag(&err), "Malformed(schema.sql)");
}

// ---------------------------------------------------------------- logging

/// Runs `f` with a subscriber that records every event and span field
/// (debug-formatted) at all levels, and returns the recorded text.
fn capture_logs(f: impl FnOnce()) -> String {
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    struct Recorder(Arc<Mutex<String>>);
    struct V<'a>(&'a mut String);
    impl Visit for V<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            let _ = write!(self.0, "{}={value:?} ", field.name());
        }
    }
    impl Subscriber for Recorder {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, span: &Attributes<'_>) -> Id {
            span.record(&mut V(&mut self.0.lock().unwrap()));
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, values: &Record<'_>) {
            values.record(&mut V(&mut self.0.lock().unwrap()));
        }
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut s = self.0.lock().unwrap();
            event.record(&mut V(&mut s));
            s.push('\n');
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    // tracing-core computes callsite interest and the global max level from
    // the *calling thread's* default while only one dispatcher was ever
    // registered, so a parallel test thread (no subscriber) could switch our
    // events off. A second, never-installed dispatcher kept alive for the
    // whole run makes it consult every live dispatcher instead.
    static KEEPALIVE: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
    KEEPALIVE.get_or_init(|| tracing::Dispatch::new(Recorder(Arc::default())));
    static SERIAL: Mutex<()> = Mutex::new(());
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let buf = Arc::new(Mutex::new(String::new()));
    tracing::subscriber::with_default(Recorder(buf.clone()), f);
    buf.lock().unwrap().clone()
}
