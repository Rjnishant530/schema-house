//! The golang-migrate / sqlx up/down adapter (U3; R1, R5, R7, R8, R13, R14):
//! only `.up.` files are applied, in numeric version order; folders whose
//! files the two tools would read differently are refused by name; the
//! shared `fixtures/golang-migrate-postgres` and `fixtures/sqlx-sqlite`
//! projects render to goldens (rewrite with `SH_UPDATE_GOLDEN=1`).

mod common;

use std::path::{Path, PathBuf};

use common::*;
use sh_model::Dialect;
use sh_sources::golang_migrate::{GOLANG_MIGRATE_ID, GolangMigrateAdapter};
use sh_sources::{
    AdapterError, Confidence, Detection, HintOrigin, MigrationAdapter, MigrationUnit,
    SidecarLocation, default_registry,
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
    GolangMigrateAdapter.units(&open(dir, home))
}

const PAIRS: &[(&str, &str)] = &[
    ("1_users.up.sql", "CREATE TABLE users (id INT);\n"),
    ("1_users.down.sql", "DROP TABLE users;\n"),
    ("2_orders.up.sql", "CREATE TABLE orders (id INT);\n"),
    ("10_audit.up.sql", "CREATE TABLE audit (id INT);\n"),
];

#[test]
fn up_files_apply_in_numeric_version_order_and_downs_never() {
    let (tmp, _, dir) = project(PAIRS);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(ids(&units), ["1", "2", "10"]);
    let names: Vec<String> = units.iter().map(|u| file_name(&u.source_path)).collect();
    assert_eq!(
        names,
        ["1_users.up.sql", "2_orders.up.sql", "10_audit.up.sql"]
    );
    assert!(units.iter().all(|u| !u.up_sql.contains("DROP")));
    assert!(units.iter().all(|u| u.transactional && !u.repeatable));
    let keys: Vec<&str> = units.iter().map(|u| u.order_key.as_str()).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "order_key is byte-sortable in apply order");
    assert_eq!(units[2].order_key, "00000000000000000010");
}

#[test]
fn editing_a_down_file_changes_no_fingerprint() {
    let (tmp, _, dir) = project(PAIRS);
    let before = units_in(&dir, tmp.path()).unwrap();
    write(&dir, "1_users.down.sql", "DROP TABLE users CASCADE;\n");
    let after = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(before, after);
}

#[test]
fn no_transaction_counts_only_at_the_very_start() {
    let (tmp, _, dir) = project(&[
        (
            "1_a.up.sql",
            "-- no-transaction\nCREATE INDEX CONCURRENTLY i ON t (a);\n",
        ),
        ("2_b.up.sql", "SELECT 1;\n-- no-transaction\n"),
        ("3_c.up.sql", "-- no-transactional, still a prefix match\n"),
    ]);
    let units = units_in(&dir, tmp.path()).unwrap();
    let tx: Vec<bool> = units.iter().map(|u| u.transactional).collect();
    assert_eq!(tx, [false, true, false]);
}

#[test]
fn duplicate_versions_fail_naming_both_files() {
    let (tmp, _, dir) = project(&[("3_a.up.sql", "SELECT 1;\n"), ("3_b.up.sql", "SELECT 2;\n")]);
    let err = units_in(&dir, tmp.path()).unwrap_err();
    assert!(matches!(err, AdapterError::Malformed { .. }), "{err:?}");
    let text = err.to_string();
    assert!(
        text.contains("3_a.up.sql") && text.contains("3_b.up.sql"),
        "{text}"
    );
}

#[test]
fn leading_zeros_name_the_same_version() {
    let (tmp, _, dir) = project(&[
        ("001_a.up.sql", "SELECT 1;\n"),
        ("1_b.up.sql", "SELECT 2;\n"),
    ]);
    let err = units_in(&dir, tmp.path()).unwrap_err();
    assert!(matches!(err, AdapterError::Malformed { .. }), "{err:?}");
    let (tmp, _, dir) = project(&[("000001_a.up.sql", "SELECT 1;\n")]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(ids(&units), ["1"]);
}

#[test]
fn a_version_too_large_for_the_tools_is_malformed() {
    let (tmp, _, dir) = project(&[("99999999999999999999999_a.up.sql", "SELECT 1;\n")]);
    let err = units_in(&dir, tmp.path()).unwrap_err();
    assert_eq!(
        error_tag(&err),
        "Malformed(99999999999999999999999_a.up.sql)"
    );
}

#[test]
fn a_non_sql_up_file_is_unsupported() {
    let (tmp, _, dir) = project(&[("1_init.up.sql", "SELECT 1;\n"), ("2_init.up.json", "[]\n")]);
    let err = units_in(&dir, tmp.path()).unwrap_err();
    assert_eq!(error_tag(&err), "Unsupported(2_init.up.json)");
    // A folder of only non-SQL up files is still golang-migrate, refused.
    let (tmp, _, dir) = project(&[("1_init.up.cql", "CREATE TABLE t (id int);\n")]);
    let err = units_in(&dir, tmp.path()).unwrap_err();
    assert_eq!(error_tag(&err), "Unsupported(1_init.up.cql)");
    let d = default_registry().detect_folder(&open(&dir, tmp.path()));
    assert!(
        matches!(&d, Detection::Detected { adapter_id, .. } if *adapter_id == GOLANG_MIGRATE_ID),
        "{d:?}"
    );
}

#[test]
fn files_the_two_tools_read_differently_are_malformed() {
    for (extra, text) in [
        // sqlx runs it, golang-migrate skips it.
        ("001_init.sql", "CREATE TABLE extra (id INT);\n"),
        // sqlx fails on it, golang-migrate skips it.
        ("seed_data.sql", "INSERT INTO users VALUES (1);\n"),
        // golang-migrate runs it, sqlx skips it.
        ("5_x.up.SQL", "SELECT 1;\n"),
    ] {
        let mut files = PAIRS.to_vec();
        files.push((extra, text));
        let (tmp, _, dir) = project(&files);
        let err = units_in(&dir, tmp.path()).unwrap_err();
        assert_eq!(error_tag(&err), format!("Malformed({extra})"));
    }
}

#[test]
fn other_files_and_folders_are_ignored() {
    let mut files = PAIRS.to_vec();
    files.extend([
        ("schemahouse.toml", "adapter = \"golang-migrate\"\n"),
        ("schemahouse.snapshot.json", "{}\n"),
        ("README.md", "# migrations\n"),
        ("seed.sql", "SELECT 1;\n"),
        ("notes/4_x.up.sql", "SELECT 1;\n"),
    ]);
    let (tmp, _, dir) = project(&files);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(ids(&units), ["1", "2", "10"]);
    assert_eq!(
        GolangMigrateAdapter.sidecar_location(&open(&dir, tmp.path())),
        SidecarLocation::Folder
    );
}

#[test]
fn only_down_files_or_nothing_is_no_migrations() {
    let (tmp, _, dir) = project(&[("README.md", "x\n")]);
    let err = units_in(&dir, tmp.path()).unwrap_err();
    assert_eq!(error_tag(&err), "NoMigrations");
}

#[test]
fn database_url_scheme_is_a_hint_and_its_credentials_go_nowhere() {
    let (tmp, repo, dir) = project(PAIRS);
    write(
        &repo,
        ".env",
        "DATABASE_URL=postgres://user:secret@host/db\n",
    );
    let folder = open(&dir, tmp.path());
    let hints = GolangMigrateAdapter.dialect_hints(&folder);
    assert_eq!(hints.hints.len(), 1, "{:?}", hints.hints);
    assert_eq!(hints.hints[0].dialect, Dialect::PostgreSql);
    assert!(matches!(
        hints.hints[0].origin,
        HintOrigin::UrlScheme { .. }
    ));
    assert!(hints.problems.is_empty(), "{:?}", hints.problems);
    let text = format!("{hints:?}");
    assert!(!text.contains("secret"), "{text}");
}

#[test]
fn golang_migrate_and_sqlx_url_schemes() {
    for (url, expected) in [
        ("pgx5://u:secret@h/db", Some(Dialect::PostgreSql)),
        ("cockroachdb://u:secret@h/db", Some(Dialect::CockroachDb)),
        ("mariadb://u:secret@h/db", Some(Dialect::MariaDb)),
        ("sqlite:data.db", Some(Dialect::Sqlite)),
        ("sqlserver://u:secret@h", Some(Dialect::SqlServer)),
        ("mongodb://u:secret@h/db", None),
    ] {
        let (tmp, repo, dir) = project(PAIRS);
        write(&repo, ".env", format!("DATABASE_URL={url}\n"));
        let hints = GolangMigrateAdapter.dialect_hints(&open(&dir, tmp.path()));
        let got = hints.hints.first().map(|h| h.dialect);
        assert_eq!(got, expected, "{url}");
        let text = format!(
            "{hints:?} {}",
            hints
                .problems
                .iter()
                .map(|p| p.to_string())
                .collect::<String>()
        );
        assert!(!text.contains("secret"), "{text}");
        if expected.is_none() {
            assert!(
                matches!(
                    hints.problems.as_slice(),
                    [AdapterError::UnsupportedDialect {
                        database: "MongoDB",
                        ..
                    }]
                ),
                "{:?}",
                hints.problems
            );
        }
    }
}

#[test]
fn the_sqlx_single_file_layout_stays_plain_sql() {
    let (tmp, _, dir) = project(&[("20240101_init.sql", "CREATE TABLE a (id INT);\n")]);
    let folder = open(&dir, tmp.path());
    assert_eq!(
        GolangMigrateAdapter.detect(&folder),
        Confidence::NotDetected
    );
    let d = default_registry().detect_folder(&folder);
    assert!(
        matches!(&d, Detection::Detected { adapter_id, .. } if *adapter_id == "plain-sql"),
        "{d:?}"
    );
}

#[test]
fn an_up_down_folder_is_detected_as_golang_migrate() {
    let (tmp, _, dir) = project(PAIRS);
    let folder = open(&dir, tmp.path());
    assert_eq!(GolangMigrateAdapter.detect(&folder), Confidence::High);
    let d = default_registry().detect_folder(&folder);
    assert!(
        matches!(&d, Detection::Detected { adapter_id, .. } if *adapter_id == GOLANG_MIGRATE_ID),
        "{d:?}"
    );
    let registry = default_registry();
    let adapter = registry.get(GOLANG_MIGRATE_ID).unwrap();
    assert_eq!(
        adapter.display_name(),
        "golang-migrate / sqlx (up/down files)"
    );
}

#[test]
fn watched_files_are_up_files_and_sql_files_that_could_refuse_the_folder() {
    let a = GolangMigrateAdapter;
    for name in ["1_a.up.sql", "1_a.up.json", "001_init.sql", "seed_x.sql"] {
        assert!(a.is_migration_file(Path::new(name)), "{name}");
    }
    for name in [
        "1_a.down.sql",
        "schemahouse.toml",
        "schemahouse.snapshot.json",
        "README.md",
        "seed.sql",
    ] {
        assert!(!a.is_migration_file(Path::new(name)), "{name}");
    }
}

// ---------------------------------------------------------------- fixtures

fn render(name: &str, rel: &str) -> String {
    let mut out = render_fixture(&format!("{name}/{rel}"));
    let path = fixture(name).join(rel);
    let registry = default_registry();
    let Detection::Detected { folder, .. } = registry.detect(&path).unwrap() else {
        unreachable!("render_fixture checked the detection")
    };
    let hints = GolangMigrateAdapter.dialect_hints(&folder);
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
    out
}

#[test]
fn golden_golang_migrate_postgres_fixture() {
    let out = render("golang-migrate-postgres", "db/migrations");
    assert!(out.starts_with(
        "fixture: golang-migrate-postgres/db/migrations\nadapter: golang-migrate (High)\n"
    ));
    assert!(out.contains("dialect: postgresql"), "{out}");
    assert_golden("golang_migrate/postgres.txt", &out);
}

#[test]
fn golden_sqlx_sqlite_fixture() {
    let out = render("sqlx-sqlite", "migrations");
    assert!(out.starts_with("fixture: sqlx-sqlite/migrations\nadapter: golang-migrate (High)\n"));
    assert!(out.contains("dialect: sqlite"), "{out}");
    assert_golden("golang_migrate/sqlite.txt", &out);
}
