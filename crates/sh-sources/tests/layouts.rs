//! The layout table (U1, KTD1 to KTD3): every known tool's layout is
//! refused by name, opened directly and found by a repo-root scan, and
//! nothing recognized is ever read as plain SQL (R1 to R6, AE5, AE6).

mod common;

use std::path::{Path, PathBuf};

use common::*;
use sh_sources::{
    AdapterError, Confidence, Detection, MigrationAdapter, PlainSqlAdapter, SourceFolder, Tool,
    default_registry,
};

/// Rows whose adapter has shipped: `(fixture under fixtures/layouts,
/// migrations folder inside it, adapter id)`.
const SUPPORTED: &[(&str, &str, &str)] = &[
    ("golang-migrate", "", "golang-migrate"),
    ("goose", "", "goose"),
    ("prisma", "prisma/migrations", "prisma"),
    // Read as Prisma; the MongoDB provider refuses it when read (AE4).
    ("prisma-mongodb", "prisma/migrations", "prisma"),
    ("drizzle-journal", "", "drizzle"),
    ("drizzle-folders", "", "drizzle"),
    ("flyway", "", "flyway"),
    ("flyway-config", "db/sql", "flyway"),
    ("spring-boot", "src/main/resources/db/migration", "flyway"),
    ("atlas", "", "atlas"),
    ("diesel", "migrations", "diesel"),
];

/// Refused rows: `(fixture under fixtures/layouts, migrations folder inside
/// it, tool)`.
const ROWS: &[(&str, &str, Tool)] = &[
    ("sqitch", "", Tool::Sqitch),
    ("liquibase-changelog", "", Tool::Liquibase),
    ("liquibase-sql", "", Tool::Liquibase),
    ("prisma8", "", Tool::Prisma8),
    ("refinery", "migrations", Tool::Refinery),
    ("goose-go", "", Tool::Goose),
    ("sqldelight", "", Tool::SqlDelight),
    ("rails", "db/migrate", Tool::Rails),
    ("django", "", Tool::Django),
    ("alembic", "", Tool::Alembic),
    ("laravel", "", Tool::Laravel),
    ("efcore", "", Tool::EfCore),
    ("ecto", "", Tool::Ecto),
    ("javascript", "", Tool::JavaScript),
];

fn layout(rel: &str) -> PathBuf {
    fixture("layouts").join(rel)
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// A temp repo (with `.git`) holding a copy of `fixtures/layouts/<name>`
/// at `<repo>/app`. Returns `(tempdir, repo)`.
fn repo_with(name: &str) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "ref: refs/heads/main\n");
    copy_dir(&layout(name), &repo.join("app"));
    (tmp, repo)
}

fn detect(path: &Path, home: &Path) -> Detection {
    default_registry().detect_folder(&open(path, home))
}

fn unsupported_tool(d: &Detection) -> Option<Tool> {
    match d {
        Detection::Unsupported { tool, .. } => Some(*tool),
        _ => None,
    }
}

fn join(base: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .filter(|p| !p.is_empty())
        .fold(base.to_path_buf(), |p, part| p.join(part))
}

#[test]
fn every_row_is_refused_by_name_when_opened() {
    for &(name, rel, tool) in ROWS {
        let (tmp, repo) = repo_with(name);
        let d = detect(&join(&repo.join("app"), rel), tmp.path());
        assert_eq!(unsupported_tool(&d), Some(tool), "{name}: {d:?}");
        let Detection::Unsupported { reason, .. } = d else {
            unreachable!()
        };
        assert!(reason.contains(tool.display_name()), "{name}: {reason}");
    }
}

#[test]
fn every_row_is_listed_as_refused_by_a_repo_root_scan() {
    for &(name, rel, tool) in ROWS {
        let (tmp, repo) = repo_with(name);
        let d = detect(&repo, tmp.path());
        let Detection::NotFound {
            candidate_folders,
            refused,
        } = &d
        else {
            panic!("{name}: {d:?}");
        };
        let expected = join(Path::new("app"), rel);
        assert!(
            refused
                .iter()
                .any(|r| r.tool == tool && r.relative == expected),
            "{name}: {refused:?}"
        );
        assert!(
            candidate_folders.is_empty(),
            "{name}: nothing offered as plain SQL: {candidate_folders:?}"
        );
    }
}

#[test]
fn the_committed_fixtures_open_the_same_way() {
    for &(name, rel, tool) in ROWS {
        let d = default_registry()
            .detect(&join(&layout(name), rel))
            .unwrap();
        assert_eq!(unsupported_tool(&d), Some(tool), "{name}: {d:?}");
    }
}

#[test]
fn every_supported_row_opens_with_its_adapter_directly_and_from_a_repo_root() {
    for &(name, rel, adapter) in SUPPORTED {
        let (tmp, repo) = repo_with(name);
        let d = detect(&join(&repo.join("app"), rel), tmp.path());
        assert!(
            matches!(&d, Detection::Detected { adapter_id, confidence: Confidence::High, .. }
                if *adapter_id == adapter),
            "{name}: {d:?}"
        );
        let d = default_registry()
            .detect(&join(&layout(name), rel))
            .unwrap();
        assert!(
            matches!(&d, Detection::Detected { adapter_id, .. } if *adapter_id == adapter),
            "{name} (committed): {d:?}"
        );
        let d = detect(&repo, tmp.path());
        let expected = join(Path::new("app"), rel);
        let found = match &d {
            Detection::Detected {
                folder, adapter_id, ..
            } => *adapter_id == adapter && folder.dir().ends_with(&expected),
            Detection::NotFound {
                candidate_folders, ..
            } => candidate_folders
                .iter()
                .any(|c| c.relative == expected && c.best().adapter_id == adapter),
            _ => false,
        };
        assert!(found, "{name} (scan): {d:?}");
    }
}

// ------------------------------------------------------------ AE5, AE6

#[test]
fn ae5_sqitch_project_and_its_deploy_folder_are_refused() {
    let (tmp, repo) = repo_with("sqitch");
    let app = repo.join("app");
    for folder in [app.clone(), app.join("deploy"), app.join("revert")] {
        let d = detect(&folder, tmp.path());
        assert_eq!(unsupported_tool(&d), Some(Tool::Sqitch), "{d:?}");
    }
    // A `deploy` folder without a plan beside it is just a folder.
    std::fs::remove_file(app.join("sqitch.plan")).unwrap();
    let d = detect(&app.join("deploy"), tmp.path());
    assert_eq!(unsupported_tool(&d), None, "{d:?}");
}

#[test]
fn ae6_goose_folder_with_a_go_migration_names_it_and_offers_nothing() {
    let (tmp, repo) = repo_with("goose-go");
    let d = detect(&repo.join("app"), tmp.path());
    let Detection::Unsupported { tool, reason, .. } = &d else {
        panic!("{d:?}");
    };
    assert_eq!(*tool, Tool::Goose);
    assert!(reason.contains("00007_backfill.go"), "{reason}");
    let err = PlainSqlAdapter
        .units(&open(&repo.join("app"), tmp.path()))
        .unwrap_err();
    assert!(err.to_string().contains("00007_backfill.go"), "{err}");
}

#[test]
fn goose_folder_was_plain_sql_and_is_now_read_as_goose() {
    let (tmp, repo) = repo_with("goose");
    let folder = open(&repo.join("app"), tmp.path());
    // Plain SQL alone would still claim it: the layout table must decide first.
    assert_eq!(PlainSqlAdapter.detect(&folder), Confidence::Medium);
    let d = default_registry().detect_folder(&folder);
    assert!(
        matches!(
            &d,
            Detection::Detected {
                adapter_id: "goose",
                ..
            }
        ),
        "{d:?}"
    );
}

// ------------------------------------------------------------ member folders

#[test]
fn per_folder_migrations_point_at_their_project() {
    for (name, project, sub, tool) in [
        (
            "prisma",
            "prisma/migrations",
            "20240102000000_orders",
            Tool::Prisma,
        ),
        (
            "diesel",
            "migrations",
            "2024-01-01-000000_create_users",
            Tool::Diesel,
        ),
        (
            "diesel",
            "migrations",
            "00000000000000_diesel_initial_setup",
            Tool::Diesel,
        ),
        ("drizzle-folders", "", "20250101120000_init", Tool::Drizzle),
        ("prisma8", "", "20250101120000_init", Tool::Prisma8),
    ] {
        let (tmp, repo) = repo_with(name);
        let project_dir = join(&repo.join("app"), project);
        let d = detect(&project_dir.join(sub), tmp.path());
        let Detection::MemberOfProject {
            project: p,
            tool: t,
        } = &d
        else {
            panic!("{name}/{sub}: {d:?}");
        };
        assert_eq!(*t, tool, "{name}");
        assert_eq!(p.dir(), std::fs::canonicalize(&project_dir).unwrap());
    }
}

#[test]
fn prisma_parent_folder_lists_only_the_migrations_folder() {
    let (tmp, repo) = repo_with("prisma");
    for opened in [repo.join("app"), repo.join("app").join("prisma")] {
        let d = detect(&opened, tmp.path());
        let Detection::NotFound {
            candidate_folders,
            refused,
        } = &d
        else {
            panic!("{d:?}");
        };
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(
            candidate_folders.len(),
            1,
            "no subfolder listed: {candidate_folders:?}"
        );
        assert_eq!(candidate_folders[0].best().adapter_id, "prisma");
        assert!(candidate_folders[0].relative.ends_with("migrations"));
    }
}

#[test]
fn drizzle_subfolders_are_not_prisma() {
    let d = default_registry()
        .detect(&layout("drizzle-folders"))
        .unwrap();
    assert!(
        matches!(
            &d,
            Detection::Detected {
                adapter_id: "drizzle",
                ..
            }
        ),
        "{d:?}"
    );
}

// ------------------------------------------------------------ Flyway

#[test]
fn flyway_config_redirects_to_its_location_and_hides_siblings() {
    let (tmp, repo) = repo_with("flyway-config");
    let app = repo.join("app");
    let d = detect(&app, tmp.path());
    let Detection::MemberOfProject { project, tool } = &d else {
        panic!("{d:?}");
    };
    assert_eq!(*tool, Tool::Flyway);
    assert_eq!(
        project.dir(),
        std::fs::canonicalize(app.join("db").join("sql")).unwrap()
    );

    // Scanning from above: only the location, never the sibling folder.
    let d = detect(&repo, tmp.path());
    let found: Vec<PathBuf> = match &d {
        Detection::Detected { folder, .. } => vec![folder.dir().to_path_buf()],
        Detection::NotFound {
            candidate_folders,
            refused,
        } => {
            assert!(refused.is_empty(), "{refused:?}");
            candidate_folders
                .iter()
                .map(|c| c.folder.dir().to_path_buf())
                .collect()
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(
        found,
        [std::fs::canonicalize(app.join("db").join("sql")).unwrap()]
    );

    // The sibling, opened directly, is not Flyway through the config.
    let d = detect(&app.join("other"), tmp.path());
    assert!(
        !matches!(
            &d,
            Detection::Detected {
                adapter_id: "flyway",
                ..
            }
        ) && unsupported_tool(&d).is_none(),
        "{d:?}"
    );
}

#[test]
fn flyway_config_with_several_locations_is_refused_naming_the_key() {
    let (tmp, repo) = repo_with("flyway-config");
    let app = repo.join("app");
    write(
        &app,
        "flyway.toml",
        "[flyway]\nlocations = [\"filesystem:db/sql\", \"filesystem:other\"]\n",
    );
    for folder in [app.clone(), app.join("db").join("sql")] {
        let d = detect(&folder, tmp.path());
        let Detection::Unsupported { tool, reason, .. } = &d else {
            panic!("{d:?}");
        };
        assert_eq!(*tool, Tool::Flyway);
        assert!(reason.contains("`locations`"), "{reason}");
        assert!(reason.contains("flyway.toml"), "{reason}");
        assert!(!reason.contains("db/sql"), "no values: {reason}");
    }
}

#[test]
fn flyway_conf_and_default_locations() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "x");
    // No `locations` key: Flyway's default `sql` folder beside the config.
    write(&repo, "flyway.toml", "[flyway]\n");
    write(&repo, "sql/V1__init.sql", "CREATE TABLE a (id INT);\n");
    let d = detect(&repo, tmp.path());
    let Detection::MemberOfProject { project, .. } = &d else {
        panic!("{d:?}");
    };
    assert!(project.dir().ends_with("sql"));

    // flyway.conf with a comma-separated list.
    std::fs::remove_file(repo.join("flyway.toml")).unwrap();
    write(
        &repo,
        "flyway.conf",
        "# comment\nflyway.url=jdbc:postgresql://u:secret@localhost/db\nflyway.locations=filesystem:sql,filesystem:more\n",
    );
    write(&repo, "more/V2__x.sql", "CREATE TABLE b (id INT);\n");
    let d = detect(&repo, tmp.path());
    let Detection::Unsupported { reason, .. } = &d else {
        panic!("{d:?}");
    };
    assert!(reason.contains("flyway.conf"), "{reason}");
    assert!(
        !reason.contains("secret") && !reason.contains("jdbc"),
        "{reason}"
    );
}

#[test]
fn spring_boot_default_location_is_found_but_not_the_gradle_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "x");
    let sql = "CREATE TABLE a (id INT);\n";
    write(&repo, "src/main/resources/db/migration/V1__init.sql", sql);
    write(&repo, "build/resources/main/db/migration/V1__init.sql", sql);
    write(
        &repo,
        "service/src/main/resources/db/migration/V1__init.sql",
        sql,
    );
    let Detection::NotFound {
        candidate_folders,
        refused,
    } = detect(&repo, tmp.path())
    else {
        panic!()
    };
    assert!(refused.is_empty(), "{refused:?}");
    let rel: Vec<PathBuf> = candidate_folders
        .iter()
        .map(|c| c.relative.clone())
        .collect();
    let migration = join(Path::new(""), "src/main/resources/db/migration");
    assert_eq!(rel, [Path::new("service").join(&migration), migration]);
    assert!(
        candidate_folders
            .iter()
            .all(|c| c.best().adapter_id == "flyway")
    );
}

#[test]
fn refinery_needs_positive_evidence() {
    let (tmp, repo) = repo_with("refinery");
    let migrations = repo.join("app").join("migrations");
    let d = detect(&migrations, tmp.path());
    assert_eq!(unsupported_tool(&d), Some(Tool::Refinery), "{d:?}");

    // Without the dependency it is Flyway (KTD3).
    write(
        &repo.join("app"),
        "Cargo.toml",
        "[package]\nname = \"app\"\n\n[dependencies]\nserde = \"1\"\n",
    );
    let d = detect(&migrations, tmp.path());
    assert!(
        matches!(
            &d,
            Detection::Detected {
                adapter_id: "flyway",
                ..
            }
        ),
        "{d:?}"
    );

    // refinery.toml is evidence on its own.
    write(&repo, "refinery.toml", "[main]\ndb_type = \"Postgres\"\n");
    let d = detect(&migrations, tmp.path());
    assert_eq!(unsupported_tool(&d), Some(Tool::Refinery), "{d:?}");
}

// ------------------------------------------------------------ markers

#[test]
fn liquibase_marker_counts_only_on_the_first_line() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(
        &dir,
        "001_users.sql",
        "-- users\n\n--liquibase formatted sql\nCREATE TABLE users (id INT);\n",
    );
    let d = detect(&dir, tmp.path());
    assert!(
        matches!(
            d,
            Detection::Detected {
                adapter_id: "plain-sql",
                ..
            }
        ),
        "{d:?}"
    );
    // A BOM before the marker still counts.
    write(
        &dir,
        "001_users.sql",
        "\u{feff}-- Liquibase formatted SQL\nCREATE TABLE users (id INT);\n",
    );
    assert_eq!(
        unsupported_tool(&detect(&dir, tmp.path())),
        Some(Tool::Liquibase)
    );
}

#[test]
fn unknown_code_migration_keeps_the_generic_message() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "001_x.go", "package m\n");
    let folder = open(&dir, tmp.path());
    let d = default_registry().detect_folder(&folder);
    assert!(
        matches!(
            d,
            Detection::Detected {
                adapter_id: "plain-sql",
                ..
            }
        ),
        "{d:?}"
    );
    let err = PlainSqlAdapter.units(&folder).unwrap_err();
    assert!(err.to_string().contains("code-based"), "{err}");
}

// ------------------------------------------------------------ R5 and the scan

#[test]
fn r5_unmarked_numbered_sql_and_dbmate_keep_todays_behavior() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "001_init.sql", "CREATE TABLE a (id INT);\n");
    write(&dir, "002_users.sql", "CREATE TABLE users (id INT);\n");
    let folder = open(&dir, tmp.path());
    let d = default_registry().detect_folder(&folder);
    assert!(
        matches!(
            d,
            Detection::Detected {
                adapter_id: "plain-sql",
                confidence: Confidence::Medium,
                ..
            }
        ),
        "{d:?}"
    );
    let units = PlainSqlAdapter.units(&folder).unwrap();
    assert_eq!(ids(&units), ["001_init.sql", "002_users.sql"]);

    for dbmate in [
        "dbmate-postgres/db/migrations",
        "dbmate-sqlite/db/migrations",
    ] {
        let d = default_registry().detect(&fixture(dbmate)).unwrap();
        assert!(
            matches!(
                d,
                Detection::Detected {
                    adapter_id: "dbmate",
                    ..
                }
            ),
            "{dbmate}: {d:?}"
        );
    }
    for plain in [
        "plain-sql/postgres",
        "plain-sql-mssql",
        "plain-sql-oracle",
        "plain-sql-clickhouse",
        "plain-sql-cockroach",
    ] {
        let d = default_registry().detect(&fixture(plain)).unwrap();
        assert!(
            matches!(
                d,
                Detection::Detected {
                    adapter_id: "plain-sql",
                    ..
                }
            ),
            "{plain}: {d:?}"
        );
    }
}

#[test]
fn scan_never_descends_into_a_recognized_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "x");
    write(
        &repo,
        "goose/00001_a.sql",
        "-- +goose Up\nCREATE TABLE a (id INT);\n",
    );
    write(
        &repo,
        "goose/nested/001_b.sql",
        "CREATE TABLE b (id INT);\n",
    );
    write(
        &repo,
        "db/migrations/001_c.sql",
        "CREATE TABLE c (id INT);\n",
    );
    write(&repo, "sqldelight/1.sqm", "CREATE TABLE d (id INT);\n");
    write(
        &repo,
        "sqldelight/nested/001_e.sql",
        "CREATE TABLE e (id INT);\n",
    );
    let Detection::NotFound {
        candidate_folders,
        refused,
    } = detect(&repo, tmp.path())
    else {
        panic!()
    };
    let rel: Vec<&Path> = candidate_folders
        .iter()
        .map(|c| c.relative.as_path())
        .collect();
    assert_eq!(
        rel,
        [Path::new("db").join("migrations"), PathBuf::from("goose")]
    );
    assert_eq!(candidate_folders[1].best().adapter_id, "goose");
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].relative, Path::new("sqldelight"));
}

#[test]
fn weak_root_with_a_refused_subfolder_is_not_opened_silently() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "x");
    write(&repo, "init.sql", "CREATE TABLE t (id INT);\n");
    write(&repo, "sqldelight/1.sqm", "CREATE TABLE a (id INT);\n");
    let d = detect(&repo, tmp.path());
    let Detection::NotFound {
        candidate_folders,
        refused,
    } = &d
    else {
        panic!("{d:?}");
    };
    assert_eq!(candidate_folders.len(), 1);
    assert_eq!(candidate_folders[0].relative, PathBuf::new());
    assert_eq!(refused[0].tool, Tool::SqlDelight);
}

#[test]
fn plain_sql_refuses_a_recognized_folder_even_when_asked_directly() {
    let (tmp, repo) = repo_with("goose");
    let err = PlainSqlAdapter
        .units(&open(&repo.join("app"), tmp.path()))
        .unwrap_err();
    match &err {
        AdapterError::Unsupported { reason, .. } => assert!(reason.contains("goose"), "{reason}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn unreadable_or_oversized_files_are_no_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "x");
    let dir = repo.join("m");
    // Not UTF-8, and a goose marker only after the 64 KiB prefix.
    write(&dir, "001_bin.sql", [0xffu8, 0xfe, 0x00, 0x80]);
    let mut late = "-- filler\n".repeat(7000);
    late.push_str("-- +goose Up\nCREATE TABLE a (id INT);\n");
    write(&dir, "002_late.sql", late);
    // An oversized Cargo.toml naming refinery is not read.
    let mut cargo = String::from("[dependencies]\nrefinery = \"0.8\"\n");
    cargo.push_str(&"# pad\n".repeat(200_000));
    write(&repo, "Cargo.toml", cargo);
    write(&repo, "v/V1__init.sql", "CREATE TABLE a (id INT);\n");
    // An invalid flyway.toml is ignored.
    write(&repo, "f/flyway.toml", "[flyway\nlocations = \n");
    write(&repo, "f/001_a.sql", "CREATE TABLE a (id INT);\n");
    let outside = tmp.path().join("outside");
    write(&outside, "001_x.sql", "-- +goose Up\n");
    let _ = try_dir_link(&outside, &dir.join("003_link"));

    let d = detect(&dir, tmp.path());
    assert!(
        matches!(
            d,
            Detection::Detected {
                adapter_id: "plain-sql",
                ..
            }
        ),
        "{d:?}"
    );
    let d = detect(&repo.join("v"), tmp.path());
    assert!(
        matches!(
            &d,
            Detection::Detected {
                adapter_id: "flyway",
                ..
            }
        ),
        "{d:?}"
    );
    let d = detect(&repo.join("f"), tmp.path());
    assert!(
        matches!(
            d,
            Detection::Detected {
                adapter_id: "plain-sql",
                ..
            }
        ),
        "{d:?}"
    );
}

#[test]
fn recognition_reads_only_inside_the_bound() {
    // A sqitch.plan above the opened folder, with no repo: the bound is the
    // opened folder, so its parent is never consulted.
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "proj/sqitch.plan", "%project=x\n");
    write(
        tmp.path(),
        "proj/deploy/users.sql",
        "CREATE TABLE u (id INT);\n",
    );
    let folder =
        SourceFolder::open_with_home(&tmp.path().join("proj/deploy"), Some(tmp.path())).unwrap();
    let d = default_registry().detect_folder(&folder);
    assert_eq!(unsupported_tool(&d), None, "{d:?}");
}
