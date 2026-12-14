//! `schemahouse-cli build` end to end (R6-R12, AE1, AE2, AE4, AE5, F1).
//! SQLite builds run in process; the Docker-gated tests are `#[ignore]`d
//! and run on the Linux CI job (`cargo test -p sh-cli -- --ignored`).

mod common;

use common::*;
use sh_model::{DiagramDoc, Dialect, QualifiedName};
use sh_pipeline::MaintainOptions;

/// A Docker endpoint nothing listens on: any connection attempt fails, so
/// a refusal that still names its gate ran before any connection.
fn no_docker(tmp: &std::path::Path) -> Vec<(&'static str, String)> {
    let host = if cfg!(windows) {
        "npipe:////./pipe/schemahouse_cli_test_no_docker".to_string()
    } else {
        "unix:///nonexistent/schemahouse-cli-test/docker.sock".to_string()
    };
    vec![
        ("DOCKER_HOST", host),
        ("DOCKER_CONTEXT", String::new()),
        (
            "DOCKER_CONFIG",
            tmp.join("no-docker-config").display().to_string(),
        ),
    ]
}

fn build(p: &TempProject, extra: &[&str]) -> Run {
    build_env(p, extra, &[])
}

fn build_env(p: &TempProject, extra: &[&str], env: &[(&str, &str)]) -> Run {
    let folder = p.migrations();
    let mut args = vec!["build", path_str(&folder)];
    args.extend_from_slice(extra);
    let docker = no_docker(p.tmp.path());
    let mut all: Vec<(&str, &str)> = docker.iter().map(|(k, v)| (*k, v.as_str())).collect();
    all.extend_from_slice(env);
    cli_in(p.tmp.path(), &args, &all)
}

fn three(p: &TempProject) -> [Vec<u8>; 3] {
    [p.diagram_path(), p.snapshot_path(), p.mirror_path()].map(|f| std::fs::read(f).unwrap())
}

const AUDIT: &str = "DROP TABLE book_tags;\nCREATE TABLE audit_log (id INTEGER PRIMARY KEY, author_id INTEGER REFERENCES authors (id));";

#[test]
fn ae1_a_new_migration_changes_only_its_tables_and_matches_the_apps_bytes() {
    let cli = TempProject::built("dbmate-sqlite");
    let app = TempProject::built("dbmate-sqlite");
    assert_eq!(three(&cli), three(&app));
    let before = cli.diagram();
    for p in [&cli, &app] {
        p.add_migration("20240301090000_audit.sql", AUDIT);
    }
    let r = build(&cli, &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.stdout.starts_with("built:"), "{r:?}");
    for f in [
        "schemahouse.toml",
        "schemahouse.snapshot.json",
        "schemahouse.dbml",
    ] {
        assert!(r.stdout.contains(f), "{f}: {r:?}");
    }
    // The app's Run then Apply, called directly.
    app.pipeline_build(&MaintainOptions::default());
    assert_eq!(
        three(&cli),
        three(&app),
        "byte-identical to the app's files"
    );

    let after = cli.diagram();
    let book_tags = QualifiedName::unqualified("book_tags");
    assert!(!after.tables.contains_key(&book_tags));
    assert!(
        after
            .tables
            .contains_key(&QualifiedName::unqualified("audit_log"))
    );
    for (name, layout) in &before.tables {
        if *name != book_tags {
            assert_eq!(after.tables.get(name), Some(layout), "{name} moved");
        }
    }

    // No churn: a follow-up check is in sync and a second build writes nothing.
    let r = cli.cli(&["check", path_str(&cli.migrations())]);
    assert_eq!(r.code, 0, "{r:?}");
    let files = cli.files();
    let r = build(&cli, &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.stdout.starts_with("in sync:"), "{r:?}");
    assert_eq!(cli.files(), files);
}

#[test]
fn a_first_build_after_the_app_created_the_diagram_writes_the_three_files() {
    let p = TempProject::created("dbmate-sqlite", None);
    let r = build(&p, &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(p.snapshot_path().exists() && p.mirror_path().exists());
    assert_eq!(p.diagram().source.dialect, Some(Dialect::Sqlite));
    let app = TempProject::built("dbmate-sqlite");
    assert_eq!(three(&p), three(&app));
}

#[test]
fn ae2_a_failing_migration_exits_3_names_the_file_and_the_database_error_and_writes_nothing() {
    let p = TempProject::built("dbmate-sqlite");
    p.add_migration(
        "20240301090000_broken.sql",
        "CREATE TABLEE broken (id INTEGER);",
    );
    let before = p.files();
    let r = build(&p, &[]);
    assert_eq!(r.code, 3, "{r:?}");
    assert!(r.stderr.contains("20240301090000_broken.sql"), "{r:?}");
    assert!(r.stderr.contains("syntax error"), "{r:?}");
    assert_eq!(p.files(), before);
}

#[test]
fn r4_a_database_error_quoting_a_connection_string_prints_no_secret() {
    let p = TempProject::built("dbmate-sqlite");
    std::fs::write(
        p.root().join(".env"),
        "DATABASE_URL=postgres://u:secret@h/db\n",
    )
    .unwrap();
    p.add_migration(
        "20240301090000_leak.sql",
        "'postgres://u:secret@h/db' oops;",
    );
    let r = build(&p, &[]);
    assert_eq!(r.code, 3, "{r:?}");
    assert!(!r.all().contains("secret"), "{r:?}");
}

#[test]
fn ae4_no_toml_exits_2_with_the_app_message_and_writes_nothing() {
    let p = TempProject::fixture("dbmate-sqlite");
    let before = p.files();
    let r = build(&p, &[]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(
        r.stderr
            .contains("create the diagram in the SchemaHouse app first"),
        "{r:?}"
    );
    assert_eq!(p.files(), before);
}

#[test]
fn a_conflicted_snapshot_is_refused_and_left_alone() {
    let p = TempProject::built("dbmate-sqlite");
    let snap = std::fs::read_to_string(p.snapshot_path()).unwrap();
    std::fs::write(
        p.snapshot_path(),
        format!("<<<<<<< HEAD\n{snap}=======\n{snap}>>>>>>> other\n"),
    )
    .unwrap();
    p.add_migration("20240301090000_more.sql", "CREATE TABLE more (id INTEGER);");
    let before = p.files();
    let r = build(&p, &[]);
    assert_eq!(r.code, 2, "{r:?}");
    assert_eq!(p.files(), before);
}

/// `dbmate-postgres` with a toml overriding the image.
fn image_override() -> TempProject {
    let p = TempProject::fixture("dbmate-postgres");
    let mut doc = DiagramDoc::new("dbmate", None);
    doc.source.image = Some("someone/custom-postgres".into());
    p.write_diagram(&doc);
    p
}

#[test]
fn ae5_an_image_override_without_the_flag_is_refused_by_name_before_docker() {
    let p = image_override();
    let before = p.files();
    let r = build(&p, &[]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains("someone/custom-postgres"), "{r:?}");
    assert!(r.stderr.contains("--allow-image"), "{r:?}");
    assert!(
        !r.all().contains("Docker is not"),
        "no connection was tried: {r:?}"
    );
    assert_eq!(p.files(), before);
}

#[test]
fn an_allow_image_flag_naming_another_image_is_refused() {
    let p = image_override();
    let r = build(&p, &["--allow-image", "someone/other"]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains("someone/custom-postgres"), "{r:?}");
}

#[test]
fn the_matching_allow_image_flag_passes_the_gate_and_reaches_docker() {
    let p = image_override();
    let before = p.files();
    let r = build(&p, &["--allow-image", "someone/custom-postgres"]);
    assert_eq!(r.code, 3, "{r:?}");
    assert!(r.stderr.contains("Docker"), "{r:?}");
    assert_eq!(p.files(), before);
}

#[test]
fn sql_server_without_the_eula_flag_is_refused_naming_the_flag() {
    let p = TempProject::created("dbmate-postgres", Some(Dialect::SqlServer));
    let before = p.files();
    let r = build(&p, &[]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains("--accept-mssql-eula"), "{r:?}");
    assert_eq!(p.files(), before);
}

/// A dbmate project with no `.env`, no schema dump and one portable
/// migration: nothing hints at the dialect.
fn no_hints() -> TempProject {
    let p = TempProject::created("dbmate-postgres", None);
    std::fs::remove_file(p.root().join(".env")).unwrap();
    std::fs::remove_file(p.root().join("db/schema.sql")).unwrap();
    for e in std::fs::read_dir(p.migrations()).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_some_and(|x| x == "sql") {
            std::fs::remove_file(path).unwrap();
        }
    }
    p.add_migration(
        "20240101000000_users.sql",
        "CREATE TABLE users (id integer);",
    );
    p
}

#[test]
fn r11_an_ambiguous_dialect_lists_candidates_and_a_flag_records_it() {
    let p = no_hints();
    let before = p.files();
    let r = build(&p, &[]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains("postgresql"), "candidates: {r:?}");
    assert!(r.stderr.contains("--dialect"), "{r:?}");
    assert_eq!(p.files(), before);

    // SQLite runs in process, so the flag's choice is recorded for real.
    let r = build(&p, &["--dialect", "sqlite"]);
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(p.diagram().source.dialect, Some(Dialect::Sqlite));
}

#[test]
fn r11_a_dialect_flag_disagreeing_with_the_recorded_one_writes_nothing() {
    let p = TempProject::created("dbmate-sqlite", Some(Dialect::Sqlite));
    let before = p.files();
    let r = build(&p, &["--dialect", "postgresql"]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains("sqlite"), "{r:?}");
    assert_eq!(p.files(), before);
}

#[test]
fn an_unknown_dialect_is_a_usage_error() {
    let p = TempProject::created("dbmate-sqlite", None);
    let r = build(&p, &["--dialect", "postgres9"]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(!p.snapshot_path().exists());
}

#[test]
fn r12_parse_only_over_an_executed_snapshot_keeps_it_and_writes_nothing() {
    let p = TempProject::built("dbmate-sqlite");
    p.add_migration("20240301090000_more.sql", "CREATE TABLE more (id INTEGER);");
    let before = p.files();
    let r = build(&p, &["--parse-only"]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.stdout.contains("executed snapshot"), "{r:?}");
    assert_eq!(p.files(), before);
}

#[test]
fn an_in_sync_project_exits_0_and_writes_nothing() {
    let p = TempProject::built("dbmate-sqlite");
    let before = p.files();
    let r = build(&p, &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.stdout.starts_with("in sync:"), "{r:?}");
    assert_eq!(p.files(), before);
}

#[test]
fn docker_unavailable_for_a_postgresql_project_exits_3() {
    let p = TempProject::created("dbmate-postgres", None);
    let before = p.files();
    let r = build(&p, &[]);
    assert_eq!(r.code, 3, "{r:?}");
    assert!(r.stderr.contains("Docker"), "{r:?}");
    assert!(
        !r.all().contains("secret"),
        "the .env URL is never printed: {r:?}"
    );
    assert_eq!(p.files(), before);
}

#[test]
fn a_zero_timeout_is_a_usage_error() {
    let p = TempProject::created("dbmate-sqlite", None);
    let r = build(&p, &["--timeout", "0"]);
    assert_eq!(r.code, 2, "{r:?}");
}

#[test]
fn a_huge_timeout_is_a_usage_error_not_a_crash() {
    let p = TempProject::created("dbmate-sqlite", None);
    let before = p.files();
    for huge in ["18446744073709551615", "604801"] {
        let r = build(&p, &["--timeout", huge]);
        assert_eq!(r.code, 2, "{huge}: {r:?}");
        assert!(!r.all().contains("panicked"), "{huge}: {r:?}");
    }
    assert_eq!(p.files(), before);
}

#[test]
fn a_week_long_timeout_is_accepted() {
    let p = TempProject::created("dbmate-sqlite", None);
    let r = build(&p, &["--timeout", "604800"]);
    assert_ne!(r.code, 2, "{r:?}");
    assert_ne!(r.code, 4, "{r:?}");
}

/// A Flyway SQLite project whose migration needs the placeholder
/// `app_prefix`; returns the project and the folder to pass.
fn flyway_with_placeholder() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("sql")).unwrap();
    std::fs::write(
        root.join("flyway.toml"),
        "[environments.default]\nurl = \"jdbc:sqlite:app.db\"\n\n[flyway]\nlocations = [\"filesystem:sql\"]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("sql/V1__users.sql"),
        "CREATE TABLE ${app_prefix}users (id INTEGER PRIMARY KEY);\n",
    )
    .unwrap();
    let options = sh_project::OpenOptions {
        home: Some(tmp.path().to_path_buf()),
    };
    let c = match sh_pipeline::read_status(
        &root.join("sql"),
        &sh_sources::default_registry(),
        &options,
    )
    .unwrap()
    {
        sh_pipeline::ReadStatus::Opened(c) => c,
        other => panic!("{other:?}"),
    };
    let toml = c.project.files().diagram_path().to_path_buf();
    std::fs::write(
        &toml,
        DiagramDoc::new(c.project.adapter_id(), Some(Dialect::Sqlite)).to_toml_string(),
    )
    .unwrap();
    (tmp, toml.parent().unwrap().to_path_buf())
}

#[test]
fn placeholder_values_come_from_schemahouse_value_variables_and_are_never_printed() {
    let (tmp, folder) = flyway_with_placeholder();
    let r = cli_in(tmp.path(), &["build", path_str(&folder)], &[]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains("app_prefix"), "{r:?}");
    assert!(r.stderr.contains("SCHEMAHOUSE_VALUE_app_prefix"), "{r:?}");

    let r = cli_in(
        tmp.path(),
        &["build", path_str(&folder)],
        &[("SCHEMAHOUSE_VALUE_app_prefix", "zq_")],
    );
    assert_eq!(r.code, 0, "{r:?}");
    assert!(!r.all().contains("zq_"), "{r:?}");
    let snapshot = std::fs::read_to_string(folder.join("schemahouse.snapshot.json")).unwrap();
    assert!(snapshot.contains("zq_users"), "the value was rendered");
}

#[test]
#[ignore = "needs Docker (Linux CI job)"]
fn docker_a_postgresql_build_succeeds_and_leaves_no_container_behind() {
    let p = TempProject::created("dbmate-postgres", None);
    let r = cli_in(p.tmp.path(), &["build", path_str(&p.migrations())], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(p.snapshot_path().exists());
    let ps = std::process::Command::new("docker")
        .args(["ps", "-aq", "--filter", "label=schemahouse.owner=cli"])
        .output()
        .expect("docker ps");
    assert!(
        String::from_utf8_lossy(&ps.stdout).trim().is_empty(),
        "a CLI container is left: {ps:?}"
    );
    let r = p.cli(&["check", path_str(&p.migrations())]);
    assert_eq!(r.code, 0, "{r:?}");
}
