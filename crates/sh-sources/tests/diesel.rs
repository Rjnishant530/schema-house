//! The Diesel adapter (U10; R1, R7, R8, R12, R13, R14): a Diesel migrations
//! folder opens as one project whose units are the `<version>_<name>/up.sql`
//! subfolders in Diesel's version order, `metadata.toml` decides the
//! transaction, and `diesel.toml` and every `metadata.toml` are context
//! files. A `diesel.toml` whose `dir` leaves the repository refuses the
//! folder, naming the key. The `fixtures/diesel-postgres` project (generated
//! with `diesel setup` and `diesel migration generate` on diesel_cli 2.4.1)
//! renders to a golden (rewrite with `SH_UPDATE_GOLDEN=1`).

mod common;

use std::path::{Path, PathBuf};

use common::*;
use sh_model::Dialect;
use sh_sources::dialect::{DialectOutcome, infer_from_units};
use sh_sources::diesel::{DIESEL_ID, DieselAdapter};
use sh_sources::{
    AdapterError, Confidence, Detection, HintOrigin, MigrationAdapter, MigrationUnit,
    SidecarLocation, Tool, WatchMode, default_registry,
};

const SETUP: &str = "00000000000000_diesel_initial_setup";
const SETUP_SQL: &str = "CREATE OR REPLACE FUNCTION diesel_manage_updated_at(_tbl regclass) \
                         RETURNS VOID AS $$\nBEGIN\nEND;\n$$ LANGUAGE plpgsql;\n";

/// A temp repo (with `.git` and a default `diesel.toml`) whose `migrations`
/// folder holds `files` (paths relative to it). Returns `(tempdir, repo,
/// migrations folder)`.
fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "ref: refs/heads/main\n");
    write(
        &repo,
        "diesel.toml",
        "[print_schema]\nfile = \"src/schema.rs\"\n\n[migrations_directory]\ndir = \"migrations\"\n",
    );
    let dir = repo.join("migrations");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files {
        write(&dir, name, text);
    }
    (tmp, repo, dir)
}

/// The three migrations of the plan's first scenario.
fn three() -> Vec<(&'static str, &'static str)> {
    vec![
        ("00000000000000_diesel_initial_setup/up.sql", SETUP_SQL),
        (
            "00000000000000_diesel_initial_setup/down.sql",
            "DROP FUNCTION IF EXISTS diesel_manage_updated_at(_tbl regclass);\n",
        ),
        (
            "2024-01-01-000000_create_users/up.sql",
            "CREATE TABLE users (id SERIAL PRIMARY KEY);\n",
        ),
        (
            "2024-01-01-000000_create_users/down.sql",
            "DROP TABLE users;\n",
        ),
        (
            "2024-02-01-000000_create_posts/up.sql",
            "CREATE TABLE posts (id SERIAL PRIMARY KEY, user_id INTEGER REFERENCES users);\n",
        ),
        (
            "2024-02-01-000000_create_posts/down.sql",
            "DROP TABLE posts;\n",
        ),
    ]
}

fn units_in(dir: &Path, home: &Path) -> Result<Vec<MigrationUnit>, AdapterError> {
    DieselAdapter.units(&open(dir, home))
}

fn error_for(files: &[(&str, &str)]) -> AdapterError {
    let (tmp, _, dir) = project(files);
    units_in(&dir, tmp.path()).unwrap_err()
}

fn refusal(d: &Detection) -> Option<(Tool, &str)> {
    match d {
        Detection::Unsupported { tool, reason, .. } => Some((*tool, reason.as_str())),
        _ => None,
    }
}

// ------------------------------------------------------------------ units

#[test]
fn three_migrations_open_as_one_project_in_version_order() {
    let (tmp, repo, dir) = project(&three());
    let folder = open(&dir, tmp.path());

    let registry = default_registry();
    let d = registry.detect_folder(&folder);
    assert!(
        matches!(&d, Detection::Detected { adapter_id, confidence: Confidence::High, .. }
            if *adapter_id == DIESEL_ID),
        "{d:?}"
    );
    assert_eq!(registry.get(DIESEL_ID).unwrap().display_name(), "Diesel");
    assert_eq!(DieselAdapter.detect(&folder), Confidence::High);

    let units = DieselAdapter.units(&folder).unwrap();
    assert_eq!(
        ids(&units),
        [
            SETUP,
            "2024-01-01-000000_create_users",
            "2024-02-01-000000_create_posts"
        ]
    );
    let keys: Vec<&str> = units.iter().map(|u| u.order_key.as_str()).collect();
    assert_eq!(keys, ["00000000000000", "20240101000000", "20240201000000"]);
    for u in &units {
        assert_eq!(u.source_path, folder.dir().join(&u.id).join("up.sql"));
        assert!(u.transactional && !u.repeatable, "{}", u.id);
        assert_eq!(u.substitution, None);
        assert!(!u.up_sql.contains("DROP"), "down.sql is never read");
    }
    // The setup migration creates Diesel's helper function.
    assert!(units[0].up_sql.contains("diesel_manage_updated_at"));

    // Scanned from the repo root, only the project is a candidate.
    let Detection::NotFound {
        candidate_folders,
        refused,
    } = registry.detect_folder(&open(&repo, tmp.path()))
    else {
        panic!("a repo root is scanned");
    };
    assert!(refused.is_empty(), "{refused:?}");
    let rel: Vec<&Path> = candidate_folders
        .iter()
        .map(|c| c.relative.as_path())
        .collect();
    assert_eq!(rel, [Path::new("migrations")]);
    assert_eq!(candidate_folders[0].best().adapter_id, DIESEL_ID);
}

#[test]
fn versions_drop_dashes_and_compare_as_strings_not_names() {
    let (tmp, _, dir) = project(&[
        // Name order puts `2024-01-02` (`-` is 0x2D) before `20240101`;
        // Diesel orders by version, `20240101000000` first.
        (
            "2024-01-02-000000_b/up.sql",
            "CREATE TABLE b (id INT PRIMARY KEY);\n",
        ),
        (
            "20240101000000_a/up.sql",
            "CREATE TABLE a (id INT PRIMARY KEY);\n",
        ),
        // Versions compare as text: `06` sorts before `1`, as in Diesel.
        ("06_y/up.sql", "CREATE TABLE y (id INT PRIMARY KEY);\n"),
        ("1_x/up.sql", "CREATE TABLE x (id INT PRIMARY KEY);\n"),
    ]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(
        ids(&units),
        ["06_y", "1_x", "20240101000000_a", "2024-01-02-000000_b"]
    );
    assert!(units.windows(2).all(|w| w[0].order_key < w[1].order_key));
}

#[test]
fn a_subfolder_with_only_down_sql_fails_naming_it_and_an_empty_one_is_ignored() {
    let mut files = three();
    files.push((
        "2024-03-01-000000_drop_posts/down.sql",
        "DROP TABLE posts;\n",
    ));
    let err = error_for(&files);
    assert_eq!(error_tag(&err), "Malformed(2024-03-01-000000_drop_posts)");
    assert!(
        err.to_string().contains("2024-03-01-000000_drop_posts"),
        "{err}"
    );

    // A folder holding only a hidden file is not empty for Diesel either.
    let mut files = three();
    files.push(("2024-03-01-000000_later/.keep", ""));
    let err = error_for(&files);
    assert_eq!(error_tag(&err), "Malformed(2024-03-01-000000_later)");

    let (tmp, _, dir) = project(&three());
    std::fs::create_dir_all(dir.join("2024-03-01-000000_empty")).unwrap();
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(units.len(), 3);
}

#[test]
fn root_files_and_hidden_folders_are_not_migrations() {
    let mut files = three();
    files.extend([
        (".keep", ""),
        ("README.md", "notes\n"),
        ("up.sql", "DROP TABLE everything;\n"),
        (".cache/up.sql", "DROP TABLE hidden;\n"),
    ]);
    let (tmp, _, dir) = project(&files);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(units.len(), 3);
    assert!(units.iter().all(|u| !u.up_sql.contains("DROP")));
}

#[test]
fn duplicate_versions_fail_naming_both_folders() {
    let err = error_for(&[
        (
            "2024-01-01-000000_a/up.sql",
            "CREATE TABLE a (id INT PRIMARY KEY);\n",
        ),
        (
            "20240101000000_b/up.sql",
            "CREATE TABLE b (id INT PRIMARY KEY);\n",
        ),
    ]);
    assert!(matches!(err, AdapterError::Malformed { .. }), "{err:?}");
    let shown = err.to_string();
    assert!(
        shown.contains("2024-01-01-000000_a") && shown.contains("20240101000000_b"),
        "{shown}"
    );
}

#[test]
fn an_empty_up_sql_is_malformed_as_diesel_refuses_to_run_it() {
    let mut files = three();
    files.push(("2024-03-01-000000_nothing/up.sql", ""));
    let err = error_for(&files);
    assert_eq!(error_tag(&err), "Malformed(up.sql)");
    assert!(
        err.to_string().contains("2024-03-01-000000_nothing"),
        "{err}"
    );
}

#[test]
fn no_migration_folders_is_nothing_to_apply() {
    let (tmp, _, dir) = project(&[(".keep", "")]);
    let err = units_in(&dir, tmp.path()).unwrap_err();
    assert_eq!(error_tag(&err), "NoMigrations");
}

#[test]
fn sql_is_kept_exactly_as_on_disk() {
    let sql = "\u{feff}-- Your SQL goes here\r\nCREATE TABLE a (id INT PRIMARY KEY);\r\n";
    let (tmp, _, dir) = project(&[("2024-01-01-000000_a/up.sql", sql)]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(units[0].up_sql, sql);
    assert_eq!(units[0].fingerprint, sh_sources::unit_fingerprint(sql));
}

#[test]
fn a_linked_migration_folder_is_skipped_and_a_link_out_of_the_folder_refused() {
    let (tmp, repo, dir) = project(&three());
    let outside = repo.join("elsewhere");
    write(&outside, "up.sql", "CREATE TABLE evil (id INT);\n");
    if try_dir_link(&outside, &dir.join("2024-05-01-000000_linked")).is_some() {
        assert_eq!(units_in(&dir, tmp.path()).unwrap().len(), 3);
    }
    let sub = dir.join("2024-06-01-000000_c");
    std::fs::create_dir_all(&sub).unwrap();
    if try_symlink_file(&outside.join("up.sql"), &sub.join("up.sql")).is_some() {
        let err = units_in(&dir, tmp.path()).unwrap_err();
        assert_eq!(error_tag(&err), "OutsideFolder(up.sql)");
    }
}

// ------------------------------------------------------------------ metadata.toml

#[test]
fn metadata_toml_decides_the_transaction_as_diesel_reads_it() {
    for (metadata, transactional) in [
        ("run_in_transaction = false\n", false),
        ("run_in_transaction = true\n", true),
        // The field defaults to `false` when the file exists without it
        // (serde's field default; checked against diesel_cli 2.4.1).
        ("# nothing here\n", false),
        ("", false),
        ("other = 1\n", false),
        // A file Diesel cannot parse falls back to the default: a transaction.
        ("run_in_transaction = \"no\"\n", true),
        ("this is not toml", true),
    ] {
        let (tmp, _, dir) = project(&[
            (
                "2024-01-01-000000_a/up.sql",
                "CREATE TABLE a (id INT PRIMARY KEY);\n",
            ),
            (
                "2024-01-02-000000_b/up.sql",
                "CREATE INDEX CONCURRENTLY a_idx ON a (id);\n",
            ),
            ("2024-01-02-000000_b/metadata.toml", metadata),
        ]);
        let units = units_in(&dir, tmp.path()).unwrap();
        assert!(units[0].transactional, "{metadata:?}");
        assert_eq!(units[1].transactional, transactional, "{metadata:?}");
    }
}

#[test]
fn diesel_toml_and_every_metadata_toml_are_context_files() {
    let mut files = three();
    files.push((
        "2024-02-01-000000_create_posts/metadata.toml",
        "run_in_transaction = false\n",
    ));
    let (tmp, repo, dir) = project(&files);
    let folder = open(&dir, tmp.path());
    let ctx = DieselAdapter.context_files(&folder).unwrap();
    let real = |p: &Path| std::fs::canonicalize(p).unwrap();
    let got: Vec<PathBuf> = ctx.iter().map(|p| real(p)).collect();
    assert_eq!(
        got,
        [
            real(&repo.join("diesel.toml")),
            real(&dir.join("2024-02-01-000000_create_posts/metadata.toml")),
        ]
    );
    let before = sh_sources::context_fingerprint(&folder, &ctx)
        .unwrap()
        .unwrap();

    // Flipping run_in_transaction changes the context fingerprint (KTD14),
    // while the unit fingerprints follow the SQL only.
    let units = DieselAdapter.units(&folder).unwrap();
    write(
        &dir,
        "2024-02-01-000000_create_posts/metadata.toml",
        "run_in_transaction = true\n",
    );
    let after = sh_sources::context_fingerprint(&folder, &ctx)
        .unwrap()
        .unwrap();
    assert_ne!(before, after);
    let again = DieselAdapter.units(&folder).unwrap();
    assert_eq!(
        units.iter().map(|u| &u.fingerprint).collect::<Vec<_>>(),
        again.iter().map(|u| &u.fingerprint).collect::<Vec<_>>()
    );
    assert!(!units[2].transactional && again[2].transactional);

    // Without diesel.toml or metadata files there is nothing to fingerprint.
    std::fs::remove_file(repo.join("diesel.toml")).unwrap();
    std::fs::remove_file(dir.join("2024-02-01-000000_create_posts/metadata.toml")).unwrap();
    assert!(DieselAdapter.context_files(&folder).unwrap().is_empty());
}

// ------------------------------------------------------------------ diesel.toml

#[test]
fn diesel_toml_pointing_at_db_migrations_makes_that_folder_the_project() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "ref: refs/heads/main\n");
    write(
        &repo,
        "diesel.toml",
        "[migrations_directory]\ndir = \"db/migrations\"\n",
    );
    let dir = repo.join("db").join("migrations");
    // Only `diesel.toml` marks it: the subfolder holds no up.sql yet.
    write(&dir, "2024-01-01-000000_a/down.sql", "DROP TABLE a;\n");
    let registry = default_registry();
    let d = registry.detect_folder(&open(&dir, tmp.path()));
    assert!(
        matches!(&d, Detection::Detected { adapter_id, .. } if *adapter_id == DIESEL_ID),
        "{d:?}"
    );
    write(
        &dir,
        "2024-01-01-000000_a/up.sql",
        "CREATE TABLE a (id INT);\n",
    );

    // From the repo root the scan finds it.
    let Detection::NotFound {
        candidate_folders, ..
    } = registry.detect_folder(&open(&repo, tmp.path()))
    else {
        panic!("a repo root is scanned");
    };
    assert!(
        candidate_folders
            .iter()
            .any(|c| c.relative == Path::new("db").join("migrations")
                && c.best().adapter_id == DIESEL_ID),
        "{candidate_folders:?}"
    );

    // Opening one migration offers the project.
    let d = registry.detect_folder(&open(&dir.join("2024-01-01-000000_a"), tmp.path()));
    let Detection::MemberOfProject { project, tool } = &d else {
        panic!("{d:?}");
    };
    assert_eq!(*tool, Tool::Diesel);
    assert_eq!(project.dir(), std::fs::canonicalize(&dir).unwrap());

    // The same subfolders without diesel.toml naming the folder are not
    // Diesel's.
    std::fs::remove_file(dir.join("2024-01-01-000000_a/up.sql")).unwrap();
    write(
        &repo,
        "diesel.toml",
        "[migrations_directory]\ndir = \"migrations\"\n",
    );
    let d = registry.detect_folder(&open(&dir, tmp.path()));
    assert!(
        !matches!(&d, Detection::Detected { adapter_id, .. } if *adapter_id == DIESEL_ID),
        "{d:?}"
    );
}

#[test]
fn a_dir_outside_the_repository_refuses_the_folder_naming_the_key() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("elsewhere").join("migrations");
    write(
        &outside,
        "2024-01-01-000000_a/up.sql",
        "CREATE TABLE a (id INT);\n",
    );
    let absolute = outside.to_string_lossy().replace('\\', "/");
    for dir_value in ["../elsewhere/migrations", absolute.as_str()] {
        let repo = tmp.path().join("repo");
        let _ = std::fs::remove_dir_all(&repo);
        write(&repo, ".git/HEAD", "ref: refs/heads/main\n");
        write(
            &repo,
            "diesel.toml",
            format!("[migrations_directory]\ndir = \"{dir_value}\"\n"),
        );
        let local = repo.join("migrations");
        write(
            &local,
            "2024-01-01-000000_a/up.sql",
            "CREATE TABLE a (id INT);\n",
        );

        let registry = default_registry();
        for (what, opened) in [("config folder", &repo), ("migrations folder", &local)] {
            let d = registry.detect_folder(&open(opened, tmp.path()));
            let Some((tool, reason)) = refusal(&d) else {
                panic!("{dir_value} {what}: {d:?}");
            };
            assert_eq!(tool, Tool::Diesel);
            assert!(
                reason.contains("[migrations_directory] dir"),
                "{dir_value} {what}: {reason}"
            );
            assert!(!reason.contains("elsewhere"), "value not shown: {reason}");
        }
        // The adapter refuses too when called directly.
        let err = DieselAdapter.units(&open(&local, tmp.path())).unwrap_err();
        assert_eq!(error_tag(&err), "Unsupported(diesel.toml)");
        assert!(!err.to_string().contains("elsewhere"), "{err}");
    }

    // Missing and inside the repository: no refusal, the folder is Diesel.
    let repo = tmp.path().join("repo");
    write(
        &repo,
        "diesel.toml",
        "[migrations_directory]\ndir = \"not/there\"\n",
    );
    let d = default_registry().detect_folder(&open(&repo.join("migrations"), tmp.path()));
    assert!(
        matches!(&d, Detection::Detected { adapter_id, .. } if *adapter_id == DIESEL_ID),
        "{d:?}"
    );
}

// ------------------------------------------------------------------ dialect hints

#[test]
fn database_url_in_dotenv_is_read_as_diesel_reads_it() {
    for (value, expected) in [
        ("postgres://u:pw@h/db", Some(Dialect::PostgreSql)),
        ("postgresql://u:pw@h/db", Some(Dialect::PostgreSql)),
        ("mysql://u:pw@h/db", Some(Dialect::MySql)),
        ("mariadb://u:pw@h/db", Some(Dialect::MariaDb)),
        // Anything that is not a server URL is a SQLite file to Diesel.
        ("db/app.sqlite3", Some(Dialect::Sqlite)),
        ("file:test.db", Some(Dialect::Sqlite)),
        ("sqlite://app.db", Some(Dialect::Sqlite)),
        ("${DB:-postgres://h/db}", Some(Dialect::PostgreSql)),
        ("${DB}", None),
    ] {
        let (tmp, repo, dir) = project(&three());
        write(&repo, ".env", format!("DATABASE_URL={value}\n"));
        let hints = DieselAdapter.dialect_hints(&open(&dir, tmp.path()));
        assert!(hints.problems.is_empty(), "{value}: {:?}", hints.problems);
        let got: Vec<Dialect> = hints.hints.iter().map(|h| h.dialect).collect();
        assert_eq!(got, expected.into_iter().collect::<Vec<_>>(), "{value}");
        for h in &hints.hints {
            assert_eq!(h.weight, 100, "{value}");
            assert_eq!(
                h.origin,
                HintOrigin::UrlScheme {
                    file: std::fs::canonicalize(&repo).unwrap().join(".env")
                },
                "{value}"
            );
        }
    }
}

#[test]
fn an_unknown_server_scheme_is_a_problem_without_its_value() {
    let (tmp, repo, dir) = project(&three());
    write(&repo, ".env", "DATABASE_URL=supersecretdb://u:pw@h/db\n");
    let hints = DieselAdapter.dialect_hints(&open(&dir, tmp.path()));
    assert!(hints.hints.is_empty());
    assert_eq!(hints.problems.len(), 1);
    let shown = format!("{} {:?}", hints.problems[0], hints.problems[0]);
    assert!(
        !shown.contains("supersecretdb") && !shown.contains("pw"),
        "{shown}"
    );
    assert_eq!(error_tag(&hints.problems[0]), "Malformed(.env)");
}

#[test]
fn compose_database_url_and_image_are_hints() {
    let (tmp, repo, dir) = project(&three());
    write(
        &repo,
        "docker-compose.yml",
        "services:\n  app:\n    environment:\n      DATABASE_URL: mysql://u:pw@db/app\n  db:\n    image: mysql:8\n",
    );
    let hints = DieselAdapter.dialect_hints(&open(&dir, tmp.path()));
    assert!(hints.problems.is_empty(), "{:?}", hints.problems);
    let got: Vec<(Dialect, u32)> = hints.hints.iter().map(|h| (h.dialect, h.weight)).collect();
    assert_eq!(got, [(Dialect::MySql, 100), (Dialect::MySql, 30)]);
}

// ------------------------------------------------------------------ sidecar, watching

#[test]
fn schemahouse_files_at_the_root_leave_the_migration_list_unchanged() {
    let (tmp, _, dir) = project(&three());
    let folder = open(&dir, tmp.path());
    assert_eq!(
        DieselAdapter.sidecar_location(&folder),
        SidecarLocation::Folder
    );
    let before = DieselAdapter.units(&folder).unwrap();
    let sidecar = folder.sidecar_dir(SidecarLocation::Folder).unwrap();
    for name in [
        "schemahouse.toml",
        "schemahouse.snapshot.json",
        "schemahouse.dbml",
    ] {
        write(&sidecar, name, "x\n");
    }
    assert_eq!(DieselAdapter.units(&folder).unwrap(), before);
    let d = default_registry().detect_folder(&folder);
    assert!(
        matches!(&d, Detection::Detected { adapter_id, .. } if *adapter_id == DIESEL_ID),
        "{d:?}"
    );
}

#[test]
fn watching_is_recursive_and_looks_at_up_sql_and_metadata() {
    let a = DieselAdapter;
    assert_eq!(a.watch_mode(), WatchMode::Recursive);
    for p in [
        "2024-01-01-000000_a/up.sql",
        "2024-01-01-000000_a/metadata.toml",
    ] {
        assert!(a.is_migration_file(Path::new(p)), "{p}");
    }
    for p in [
        "schemahouse.toml",
        "schemahouse.snapshot.json",
        "schemahouse.dbml",
        "2024-01-01-000000_a/down.sql",
        ".keep",
    ] {
        assert!(!a.is_migration_file(Path::new(p)), "{p}");
    }
    let (tmp, _, dir) = project(&three());
    assert!(a.schema_dump(&open(&dir, tmp.path())).unwrap().is_none());
}

// ---------------------------------------------------------------- fixture

#[test]
fn golden_diesel_postgres_fixture() {
    let rel = "diesel-postgres/migrations";
    let mut out = render_fixture(rel);
    let registry = default_registry();
    let Detection::Detected { folder, .. } = registry.detect(&fixture(rel)).unwrap() else {
        unreachable!("render_fixture checked the detection")
    };
    let units = DieselAdapter.units(&folder).unwrap();
    out.push_str("context files:\n");
    for path in DieselAdapter.context_files(&folder).unwrap() {
        let rel = path
            .strip_prefix(folder.bound())
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        out.push_str(&format!("  {rel}\n"));
    }
    assert!(
        out.starts_with("fixture: diesel-postgres/migrations\nadapter: diesel (High)\n"),
        "{out}"
    );
    assert_eq!(units.len(), 4);
    assert_eq!(units[0].id, SETUP);
    assert!(units[0].up_sql.contains("diesel_manage_updated_at"));
    assert!(units[3].id.ends_with("_posts_title_index") && !units[3].transactional);
    assert!(units[..3].iter().all(|u| u.transactional));
    assert!(units.windows(2).all(|w| w[0].order_key < w[1].order_key));
    let inference = infer_from_units(&DieselAdapter.dialect_hints(&folder).hints, &units);
    assert!(
        matches!(
            inference.outcome,
            DialectOutcome::Decided {
                dialect: Dialect::PostgreSql,
                ..
            }
        ),
        "{:?}",
        inference.outcome
    );
    assert_golden("diesel/postgres.txt", &out);
}
