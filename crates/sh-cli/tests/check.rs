//! `schemahouse-cli check` end to end (R3, R4, R5, AE3, F2): the status
//! line, the exit codes of KTD12, and nothing written.

mod common;

use common::*;
use sh_model::DiagramDoc;

fn check(p: &TempProject) -> Run {
    p.cli(&["check", path_str(&p.migrations())])
}

#[test]
fn ae3_an_unrecorded_migration_is_stale_names_the_file_and_writes_nothing() {
    let p = TempProject::built("dbmate-sqlite");
    p.add_migration(
        "20240301080500_create_audit_log.sql",
        "CREATE TABLE audit_log (id INTEGER PRIMARY KEY);",
    );
    let before = p.files();
    let r = check(&p);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.stdout.starts_with("stale:"), "{r:?}");
    assert!(
        r.stdout.contains("20240301080500_create_audit_log.sql"),
        "{r:?}"
    );
    assert_eq!(p.files(), before);
}

#[test]
fn an_in_sync_diagram_exits_0() {
    let p = TempProject::built("dbmate-sqlite");
    let before = p.files();
    let r = check(&p);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.stdout.starts_with("in sync:"), "{r:?}");
    assert!(r.stdout.contains("20240301080400"), "{r:?}");
    assert_eq!(p.files(), before);
}

#[test]
fn the_project_root_is_accepted_as_the_folder() {
    let p = TempProject::built("dbmate-sqlite");
    let r = p.cli(&["check", path_str(&p.root())]);
    assert_eq!(r.code, 0, "{r:?}");
}

#[test]
fn a_rewritten_migration_is_stale_with_history_rewritten() {
    let p = TempProject::built("dbmate-sqlite");
    let first = p.migrations().join("20240301080000_create_authors.sql");
    let text = std::fs::read_to_string(&first).unwrap();
    std::fs::write(
        &first,
        text.replace("-- migrate:up\n", "-- migrate:up\nSELECT 1;\n"),
    )
    .unwrap();
    let r = check(&p);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.stdout.contains("history rewritten"), "{r:?}");
    assert!(
        r.stdout.contains("20240301080000_create_authors.sql"),
        "{r:?}"
    );
}

#[test]
fn a_missing_snapshot_is_stale() {
    let p = TempProject::created("dbmate-sqlite", None);
    let r = check(&p);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.stdout.contains("snapshot"), "{r:?}");
}

#[test]
fn a_conflicted_toml_is_an_input_error_naming_the_file_without_backups() {
    let p = TempProject::built("dbmate-sqlite");
    let toml = std::fs::read_to_string(p.diagram_path()).unwrap();
    std::fs::write(
        p.diagram_path(),
        format!("<<<<<<< HEAD\n{toml}=======\n{toml}>>>>>>> other\n"),
    )
    .unwrap();
    let before = p.files();
    let r = check(&p);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains("conflict"), "{r:?}");
    assert!(r.stderr.contains("schemahouse.toml"), "{r:?}");
    assert_eq!(p.files(), before, "no .conflict-<n> backup");
}

#[test]
fn a_folder_without_a_toml_says_to_create_the_diagram_in_the_app() {
    let p = TempProject::fixture("dbmate-sqlite");
    let r = check(&p);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(
        r.stderr
            .contains("create the diagram in the SchemaHouse app first"),
        "{r:?}"
    );
    assert!(!p.diagram_path().exists());
}

#[test]
fn a_toml_from_a_newer_schemahouse_is_refused_with_the_loaders_message() {
    let p = TempProject::built("dbmate-sqlite");
    let text = std::fs::read_to_string(p.diagram_path()).unwrap().replacen(
        "format_version = 1",
        "format_version = 2",
        1,
    );
    std::fs::write(p.diagram_path(), text).unwrap();
    let before = p.files();
    let r = check(&p);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains("newer SchemaHouse"), "{r:?}");
    assert_eq!(p.files(), before);
}

#[test]
fn a_dbml_document_is_refused_as_a_folder_and_as_a_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("docs");
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::copy(
        repo_root().join("fixtures/dbml/basic.dbml"),
        dir.join("basic.dbml"),
    )
    .unwrap();
    let mut doc = DiagramDoc::new(sh_project::DBML_ADAPTER_ID, None);
    doc.source.dbml = Some("basic.dbml".into());
    std::fs::write(dir.join("basic.schemahouse.toml"), doc.to_toml_string()).unwrap();

    for target in [dir.clone(), dir.join("basic.schemahouse.toml")] {
        let r = cli_in(tmp.path(), &["check", path_str(&target)], &[]);
        assert_eq!(r.code, 2, "{r:?}");
        assert!(r.stderr.contains("migrations projects"), "{r:?}");
    }
}

#[test]
fn an_unsupported_migrations_layout_is_an_input_error_with_the_adapters_message() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("mig");
    copy_dir(&repo_root().join("fixtures/hostile/unsupported-go"), &dir);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(
        dir.join("schemahouse.toml"),
        DiagramDoc::new("plain-sql", None).to_toml_string(),
    )
    .unwrap();
    let r = cli_in(tmp.path(), &["check", path_str(&dir)], &[]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains(".go"), "{r:?}");
}

#[test]
fn a_missing_folder_is_an_input_error() {
    let tmp = tempfile::tempdir().unwrap();
    let r = cli_in(tmp.path(), &["check", "no-such-folder"], &[]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stdout.is_empty(), "errors go to stderr: {r:?}");
}

#[test]
fn r4_no_output_prints_a_secret() {
    // A dbmate project whose `.env` holds a connection string.
    let p = TempProject::created("dbmate-postgres", None);
    assert!(
        std::fs::read_to_string(p.root().join(".env"))
            .unwrap()
            .contains("secret")
    );
    let r = check(&p);
    assert!(!r.all().contains("secret"), "{r:?}");

    // An error path that echoes the argument.
    let r = p.cli(&["check", "postgres://u:secret@h/db"]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(!r.all().contains("secret"), "{r:?}");
    let r = p.cli(&["check", "--bogus=postgres://u:secret@h/db"]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(!r.all().contains("secret"), "{r:?}");
}

#[test]
fn a_bad_flag_exits_2_with_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let r = cli_in(tmp.path(), &["check", "--no-such-flag", "."], &[]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains("Usage"), "{r:?}");

    let r = cli_in(tmp.path(), &["frobnicate"], &[]);
    assert_eq!(r.code, 2, "{r:?}");
}

#[test]
fn help_names_the_documented_workflow_and_version_is_the_package_version() {
    let tmp = tempfile::tempdir().unwrap();
    let r = cli_in(tmp.path(), &["--help"], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.stdout.contains("docs/cli.md"), "{r:?}");
    assert!(r.stdout.contains("GitHub Actions"), "{r:?}");
    for cmd in ["check", "build", "export"] {
        assert!(r.stdout.contains(cmd), "{cmd}: {r:?}");
    }
    let r = cli_in(tmp.path(), &["--version"], &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.stdout.contains(env!("CARGO_PKG_VERSION")), "{r:?}");
}
