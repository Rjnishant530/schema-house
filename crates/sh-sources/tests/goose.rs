//! The goose adapter (U5; R1, R4, R7, R8, R10, R13, R14, AE1, AE6): only
//! the `-- +goose Up` section of each `.sql` migration is applied, in
//! numeric version order, with `NO TRANSACTION` honored and `ENVSUB`
//! regions rendered by the substitution step; a Go migration refuses the
//! folder by name. The shared `fixtures/goose-postgres` project renders to a
//! golden (rewrite with `SH_UPDATE_GOLDEN=1`).

mod common;

use std::path::{Path, PathBuf};

use common::*;
use sh_model::Dialect;
use sh_sources::goose::{GOOSE_ID, GooseAdapter};
use sh_sources::{
    AdapterError, Confidence, Detection, HintOrigin, MigrationAdapter, MigrationUnit,
    SidecarLocation, Substitution, default_registry, required_values,
};

/// A temp repo (with `.git`) whose `db/migrations` holds `files`.
/// Returns `(tempdir, repo, migrations folder)`.
fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "ref: refs/heads/main\n");
    let dir = repo.join("db").join("migrations");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files {
        write(&dir, name, text);
    }
    (tmp, repo, dir)
}

fn units_in(dir: &Path, home: &Path) -> Result<Vec<MigrationUnit>, AdapterError> {
    GooseAdapter.units(&open(dir, home))
}

/// The error for a folder holding `files`.
fn error_for(files: &[(&str, &str)]) -> AdapterError {
    let (tmp, _, dir) = project(files);
    units_in(&dir, tmp.path()).unwrap_err()
}

const USERS: &str =
    "-- +goose Up\nCREATE TABLE users (id INT);\n\n-- +goose Down\nDROP TABLE users;\n";

// ------------------------------------------------------------------ AE1, AE6

#[test]
fn ae1_only_the_up_section_is_applied_and_the_tool_is_named_goose() {
    let (tmp, _, dir) = project(&[("00001_users.sql", USERS)]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(ids(&units), ["1"]);
    assert_eq!(
        units[0].up_sql,
        "-- +goose Up\nCREATE TABLE users (id INT);\n\n"
    );
    assert!(!units[0].up_sql.contains("DROP"));
    assert!(units[0].transactional && !units[0].repeatable);
    assert_eq!(units[0].substitution, None);

    let folder = open(&dir, tmp.path());
    assert_eq!(GooseAdapter.detect(&folder), Confidence::High);
    let d = default_registry().detect_folder(&folder);
    assert!(
        matches!(&d, Detection::Detected { adapter_id, confidence: Confidence::High, .. }
            if *adapter_id == GOOSE_ID),
        "{d:?}"
    );
    let registry = default_registry();
    assert_eq!(registry.get(GOOSE_ID).unwrap().display_name(), "goose");
}

#[test]
fn ae6_a_go_migration_refuses_the_folder_naming_it() {
    let mut files: Vec<(String, String)> = (1..=11)
        .filter(|n| *n != 7)
        .map(|n| {
            (
                format!("{n:05}_t{n}.sql"),
                format!("-- +goose Up\nCREATE TABLE t{n} (id INT);\n"),
            )
        })
        .collect();
    files.push(("00007_backfill.go".into(), "package migrations\n".into()));
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .collect();
    let err = error_for(&files);
    assert_eq!(error_tag(&err), "Unsupported(00007_backfill.go)");
    assert!(err.to_string().contains("00007_backfill.go"), "{err}");
}

#[test]
fn the_first_go_migration_in_version_order_is_named() {
    // By name `10_a.go` sorts first; by version `9_b.go` does.
    let err = error_for(&[
        ("1_a.sql", USERS),
        ("10_a.go", "package m\n"),
        ("9_b.go", "package m\n"),
    ]);
    assert_eq!(error_tag(&err), "Unsupported(9_b.go)");
}

#[test]
fn go_files_without_a_version_and_go_tests_are_ignored() {
    let (tmp, _, dir) = project(&[
        ("1_users.sql", USERS),
        ("helpers.go", "package m\n"),
        ("1_users_test.go", "package m\n"),
    ]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(ids(&units), ["1"]);
}

// ------------------------------------------------------------------ order

#[test]
fn versions_sort_numerically_and_a_timestamp_comes_last() {
    let up = |t: &str| format!("-- +goose Up\nCREATE TABLE {t} (id INT);\n");
    let (a, b, c, d) = (up("a"), up("b"), up("c"), up("d"));
    let (tmp, _, dir) = project(&[
        ("20240101120000_c.sql", &c),
        ("2_b.sql", &b),
        ("10_d.sql", &d),
        ("1_a.sql", &a),
    ]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(ids(&units), ["1", "2", "10", "20240101120000"]);
    let keys: Vec<&str> = units.iter().map(|u| u.order_key.as_str()).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "order_key is byte-sortable in apply order");
    assert_eq!(units[2].order_key, "00000000000000000010");
    assert_eq!(file_name(&units[3].source_path), "20240101120000_c.sql");
}

#[test]
fn leading_zeros_and_a_plus_sign_name_the_same_version() {
    for other in ["1_b.sql", "+1_b.sql"] {
        let err = error_for(&[("001_a.sql", USERS), (other, USERS)]);
        assert!(matches!(err, AdapterError::Malformed { .. }), "{err:?}");
        let text = err.to_string();
        assert!(text.contains("001_a.sql") && text.contains(other), "{text}");
    }
}

#[test]
fn sql_names_goose_cannot_version_are_malformed() {
    for name in [
        "seed.sql",
        "abc_x.sql",
        "0_x.sql",
        "-1_x.sql",
        "99999999999999999999_x.sql",
    ] {
        let err = error_for(&[("1_users.sql", USERS), (name, USERS)]);
        assert_eq!(error_tag(&err), format!("Malformed({name})"));
    }
}

#[test]
fn other_files_and_folders_are_ignored() {
    let (tmp, _, dir) = project(&[
        ("1_users.sql", USERS),
        ("schemahouse.toml", "adapter = \"goose\"\n"),
        ("schemahouse.snapshot.json", "{}\n"),
        ("schemahouse.dbml", "Table t {}\n"),
        ("README.md", "# migrations\n"),
        // goose globs `*.sql` case-sensitively.
        ("3_c.SQL", "not read\n"),
        ("nested/2_b.sql", "-- +goose Up\nSELECT 1;\n"),
    ]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(ids(&units), ["1"]);
    assert_eq!(
        GooseAdapter.sidecar_location(&open(&dir, tmp.path())),
        SidecarLocation::Folder
    );
}

#[test]
fn nothing_to_apply_is_no_migrations() {
    let err = error_for(&[("README.md", "x\n")]);
    assert_eq!(error_tag(&err), "NoMigrations");
}

// ------------------------------------------------------------- annotations

#[test]
fn no_transaction_in_any_case_anywhere_makes_the_unit_non_transactional() {
    let (tmp, _, dir) = project(&[
        (
            "1_a.sql",
            "-- +goose no transaction\n-- +goose Up\nCREATE INDEX CONCURRENTLY i ON t (a);\n",
        ),
        (
            "2_b.sql",
            "-- +goose Up\nSELECT 1;\n-- +goose Down\n-- +goose NO TRANSACTION\nSELECT 2;\n",
        ),
        ("3_c.sql", "-- +goose Up\nSELECT 3;\n"),
    ]);
    let units = units_in(&dir, tmp.path()).unwrap();
    let tx: Vec<bool> = units.iter().map(|u| u.transactional).collect();
    assert_eq!(tx, [false, false, true]);
}

#[test]
fn an_indented_annotation_is_malformed() {
    let err = error_for(&[("1_a.sql", "  -- +goose Up\nCREATE TABLE a (id INT);\n")]);
    assert_eq!(error_tag(&err), "Malformed(1_a.sql)");
    assert!(err.to_string().contains("whitespace"), "{err}");
}

#[test]
fn a_statement_block_with_a_plpgsql_function_stays_intact() {
    let sql = "-- +goose Up\n-- +goose StatementBegin\nCREATE FUNCTION f() RETURNS int AS $$\n\
               BEGIN\n  RETURN 1;\nEND;\n$$ LANGUAGE plpgsql;\n-- +goose StatementEnd\n\n\
               -- +goose Down\nDROP FUNCTION f();\n";
    let (tmp, _, dir) = project(&[("1_f.sql", sql)]);
    let units = units_in(&dir, tmp.path()).unwrap();
    let down = sql.find("-- +goose Down").unwrap();
    assert_eq!(units[0].up_sql, sql[..down]);
}

#[test]
fn a_missing_up_annotation_fails_naming_the_file() {
    for text in [
        "CREATE TABLE a (id INT);\n",
        "-- just a comment\n",
        "",
        "-- +goose Down\nDROP TABLE a;\n",
    ] {
        let err = error_for(&[("1_a.sql", USERS), ("2_b.sql", text)]);
        assert_eq!(error_tag(&err), "Malformed(2_b.sql)", "{text:?}");
    }
}

#[test]
fn annotations_out_of_place_are_malformed_like_goose() {
    for text in [
        // Statements before the Up annotation.
        "CREATE TABLE x (id INT);\n-- +goose Up\nSELECT 1;\n",
        // Two Up annotations.
        "-- +goose Up\nSELECT 1;\n-- +goose Up\nSELECT 2;\n",
        // Two Down annotations.
        "-- +goose Up\nSELECT 1;\n-- +goose Down\n-- +goose Down\n",
        // Down inside an unfinished statement block.
        "-- +goose Up\n-- +goose StatementBegin\nSELECT 1;\n-- +goose Down\n",
        // A block that never ends.
        "-- +goose Up\n-- +goose StatementBegin\nSELECT 1;\n",
        // An end without a beginning.
        "-- +goose Up\nSELECT 1;\n-- +goose StatementEnd\n",
        // A block before Up.
        "-- +goose StatementBegin\n-- +goose Up\nSELECT 1;\n",
        // Not an annotation goose knows.
        "-- +goose Up\n-- +goose Sideways\nSELECT 1;\n",
        // An empty annotation.
        "-- +goose\n-- +goose Up\nSELECT 1;\n",
        // A comment mentioning +goose twice.
        "-- +goose Up -- +goose Down\nSELECT 1;\n",
    ] {
        let err = error_for(&[("1_a.sql", text)]);
        assert_eq!(error_tag(&err), "Malformed(1_a.sql)", "{text:?}");
    }
}

#[test]
fn annotations_are_matched_case_insensitively() {
    let (tmp, _, dir) = project(&[(
        "1_a.sql",
        "-- +goose up\n-- +goose statementbegin\nSELECT 1;\n-- +goose STATEMENTEND\n\
         -- +goose DOWN\nSELECT 2;\n",
    )]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert!(units[0].up_sql.contains("SELECT 1;"));
    assert!(!units[0].up_sql.contains("SELECT 2;"));
}

#[test]
fn crlf_and_a_bom_are_read_like_lf() {
    let (tmp, _, dir) = project(&[(
        "1_a.sql",
        "\u{feff}-- +goose Up\r\nCREATE TABLE a (id INT);\r\n-- +goose Down\r\nDROP TABLE a;\r\n",
    )]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(
        units[0].up_sql,
        "-- +goose Up\r\nCREATE TABLE a (id INT);\r\n"
    );
}

#[test]
fn editing_the_down_section_changes_no_fingerprint() {
    let (tmp, _, dir) = project(&[("1_users.sql", USERS)]);
    let before = units_in(&dir, tmp.path()).unwrap();
    write(
        &dir,
        "1_users.sql",
        USERS.replace("DROP TABLE users;", "DROP TABLE users CASCADE;"),
    );
    let after = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(before, after);
}

// ------------------------------------------------------------------ ENVSUB

#[test]
fn envsub_regions_in_the_up_section_attach_a_goose_substitution() {
    let (tmp, _, dir) = project(&[
        (
            "1_a.sql",
            "-- +goose Up\n-- +goose ENVSUB ON\nCREATE TABLE ${TABLE} (id INT DEFAULT ${N:-1});\n\
             -- +goose ENVSUB OFF\n-- +goose Down\nDROP TABLE ${TABLE};\n",
        ),
        // Regions only in the Down section are never asked for.
        (
            "2_b.sql",
            "-- +goose Up\nSELECT '${LITERAL}';\n-- +goose Down\n-- +goose ENVSUB ON\n\
             DROP TABLE ${DOWN_ONLY};\n",
        ),
        // A region switched on before the Up annotation covers the section.
        (
            "3_c.sql",
            "-- +goose envsub on\n-- +goose Up\nCREATE TABLE ${EARLY} (id INT);\n",
        ),
    ]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(units[0].substitution, Some(Substitution::goose()));
    assert_eq!(units[1].substitution, None);
    assert_eq!(units[2].substitution, Some(Substitution::goose()));
    assert!(units[2].up_sql.starts_with("-- +goose envsub on\n"));
    assert_eq!(required_values(&units).unwrap(), ["EARLY", "TABLE"]);
}

// ------------------------------------------------------------ dialect hints

fn hints_for(env: &str) -> sh_sources::DialectHints {
    let (tmp, repo, dir) = project(&[("1_users.sql", USERS)]);
    write(&repo, ".env", env);
    let hints = GooseAdapter.dialect_hints(&open(&dir, tmp.path()));
    let text = format!(
        "{hints:?} {}",
        hints
            .problems
            .iter()
            .map(|p| p.to_string())
            .collect::<String>()
    );
    assert!(!text.contains("secret"), "a credential leaked: {text}");
    drop(tmp);
    hints
}

#[test]
fn goose_driver_is_a_definitive_hint() {
    let hints = hints_for("GOOSE_DRIVER=sqlite3\n");
    assert_eq!(hints.hints.len(), 1, "{:?}", hints.hints);
    assert_eq!(hints.hints[0].dialect, Dialect::Sqlite);
    assert_eq!(hints.hints[0].weight, 100);
    assert!(matches!(
        hints.hints[0].origin,
        HintOrigin::DriverSetting { .. }
    ));
    assert!(hints.problems.is_empty(), "{:?}", hints.problems);
}

#[test]
fn an_unsupported_goose_driver_is_reported_by_name() {
    let hints = hints_for("GOOSE_DRIVER=vertica\n");
    assert!(hints.hints.is_empty(), "{:?}", hints.hints);
    assert!(
        matches!(
            hints.problems.as_slice(),
            [AdapterError::UnsupportedDialect {
                database: "Vertica",
                ..
            }]
        ),
        "{:?}",
        hints.problems
    );
}

#[test]
fn only_the_scheme_of_a_url_dbstring_is_read() {
    let hints = hints_for("GOOSE_DBSTRING=postgres://u:secret@h/db\n");
    assert_eq!(hints.hints.len(), 1, "{:?}", hints.hints);
    assert_eq!(hints.hints[0].dialect, Dialect::PostgreSql);
    assert!(matches!(
        hints.hints[0].origin,
        HintOrigin::UrlScheme { .. }
    ));
    // A key-value DSN gives nothing and is no problem.
    let hints = hints_for("GOOSE_DBSTRING=\"user=u password=secret dbname=x\"\n");
    assert!(hints.hints.is_empty(), "{:?}", hints.hints);
    assert!(hints.problems.is_empty(), "{:?}", hints.problems);
}

#[test]
fn database_url_and_compose_images_support_the_goose_settings() {
    let hints = hints_for("DATABASE_URL=mysql://u:secret@h/db\n");
    assert_eq!(hints.hints.len(), 1, "{:?}", hints.hints);
    assert_eq!(hints.hints[0].dialect, Dialect::MySql);
    assert!(hints.hints[0].weight < 100, "{:?}", hints.hints);

    let (tmp, repo, dir) = project(&[("1_users.sql", USERS)]);
    write(
        &repo,
        "docker-compose.yml",
        "services:\n  db:\n    image: postgres:16\n    environment:\n      \
         - GOOSE_DRIVER=postgres\n",
    );
    let hints = GooseAdapter.dialect_hints(&open(&dir, tmp.path()));
    let tags: Vec<(Dialect, u32, String)> = hints
        .hints
        .iter()
        .map(|h| (h.dialect, h.weight, origin_tag(&h.origin)))
        .collect();
    assert_eq!(
        tags,
        [
            (
                Dialect::PostgreSql,
                100,
                "driver-setting(docker-compose.yml)".to_string()
            ),
            (
                Dialect::PostgreSql,
                30,
                "compose-image(docker-compose.yml)".to_string()
            ),
        ]
    );
}

// ------------------------------------------------------------------ watch

#[test]
fn watched_files_are_sql_and_go_files() {
    let a = GooseAdapter;
    for name in ["1_a.sql", "seed.sql", "00007_backfill.go", "helpers.go"] {
        assert!(a.is_migration_file(Path::new(name)), "{name}");
    }
    for name in [
        "1_a_test.go",
        "schemahouse.toml",
        "schemahouse.snapshot.json",
        "README.md",
    ] {
        assert!(!a.is_migration_file(Path::new(name)), "{name}");
    }
}

// ---------------------------------------------------------------- fixture

#[test]
fn golden_goose_postgres_fixture() {
    let rel = "goose-postgres/db/migrations";
    let mut out = render_fixture(rel);
    let registry = default_registry();
    let Detection::Detected { folder, .. } = registry.detect(&fixture(rel)).unwrap() else {
        unreachable!("render_fixture checked the detection")
    };
    let units = GooseAdapter.units(&folder).unwrap();
    out.push_str("envsub:\n");
    for u in units.iter().filter(|u| u.substitution.is_some()) {
        out.push_str(&format!("  {}\n", u.id));
    }
    out.push_str(&format!(
        "needs values: {:?}\n",
        required_values(&units).unwrap()
    ));
    let hints = GooseAdapter.dialect_hints(&folder);
    out.push_str("hints:\n");
    for h in &hints.hints {
        out.push_str(&format!(
            "  {} {} {}\n",
            h.dialect,
            h.weight,
            origin_tag(&h.origin)
        ));
    }
    out.push_str("problems:\n");
    for e in &hints.problems {
        out.push_str(&format!("  {}\n", error_tag(e)));
    }
    assert!(!out.contains("secret"), "a credential leaked:\n{out}");
    assert!(
        out.starts_with("fixture: goose-postgres/db/migrations\nadapter: goose (High)\n"),
        "{out}"
    );
    assert!(out.contains("dialect: postgresql"), "{out}");
    assert!(units.iter().all(|u| !u.up_sql.contains("DROP")));
    assert_golden("goose/postgres.txt", &out);
}
