//! Read-only project status (KTD3): what `check`, `build` and `export` see,
//! classified without writing anything, and the committed view with tables
//! the layout lacks placed in memory (R5, R6, R16, AE3).

mod common;

use common::*;
use sh_model::QualifiedName;
use sh_pipeline::{CommittedStatus, ReadStatus, StatusClass, read_status, render_doc};
use sh_sources::default_registry;

fn status_of(p: &TempProject) -> CommittedStatus {
    match read_status(&p.migrations(), &default_registry(), &p.options()).unwrap() {
        ReadStatus::Opened(s) => *s,
        other => panic!("expected an opened project, got {other:?}"),
    }
}

/// Reads the status and proves nothing in the folder changed.
fn read_only_status(p: &TempProject) -> CommittedStatus {
    let before = p.files();
    let s = status_of(p);
    assert_eq!(p.files(), before, "reading the status wrote a file");
    s
}

fn built(fixture: &str) -> TempProject {
    let p = TempProject::fixture(fixture);
    p.first_build();
    p
}

#[test]
fn an_in_sync_project_reports_in_sync_and_its_last_unit() {
    let p = built("dbmate-sqlite");
    let s = read_only_status(&p);
    assert_eq!(s.class, StatusClass::InSync);
    assert!(!s.class.is_stale());
    assert_eq!(s.last_included(), Some("20240301080400"));
}

#[test]
fn ae3_one_extra_migration_reports_new_migrations_by_name() {
    let p = built("dbmate-sqlite");
    p.add_migration(
        "20240301080500_create_audit_log.sql",
        "CREATE TABLE audit_log (id INTEGER PRIMARY KEY);",
    );
    let s = read_only_status(&p);
    let StatusClass::NewMigrations(n) = &s.class else {
        panic!("{:?}", s.class)
    };
    let names: Vec<_> = n.added.iter().map(|u| u.file_name()).collect();
    assert_eq!(names, ["20240301080500_create_audit_log.sql"]);
    assert!(s.class.is_stale());
    assert_eq!(s.last_included(), Some("20240301080400"));
}

#[test]
fn a_rewritten_migration_reports_history_rewritten() {
    let p = built("dbmate-sqlite");
    let first = p.migrations().join("20240301080000_create_authors.sql");
    let text = std::fs::read_to_string(&first).unwrap();
    std::fs::write(
        &first,
        text.replace("-- migrate:up\n", "-- migrate:up\nSELECT 1;\n"),
    )
    .unwrap();
    let s = read_only_status(&p);
    let StatusClass::HistoryRewritten(h) = &s.class else {
        panic!("{:?}", s.class)
    };
    assert_eq!(h.edited.len(), 1);
    assert!(s.class.is_stale());
}

#[test]
fn a_conflicted_toml_reports_conflicted_and_writes_no_backup() {
    let p = built("dbmate-sqlite");
    let toml = std::fs::read_to_string(p.diagram_path()).unwrap();
    std::fs::write(
        p.diagram_path(),
        format!("<<<<<<< HEAD\n{toml}=======\n{toml}>>>>>>> other\n"),
    )
    .unwrap();
    let s = read_only_status(&p);
    let StatusClass::Conflicted { files } = &s.class else {
        panic!("{:?}", s.class)
    };
    assert_eq!(files.len(), 1);
    assert!(files[0].ends_with("schemahouse.toml"), "{files:?}");
    assert!(!p.migrations().join("schemahouse.toml.conflict-1").exists());
}

#[test]
fn an_invalid_toml_or_snapshot_reports_unreadable_with_the_file_name() {
    let p = built("dbmate-sqlite");
    let toml = std::fs::read(p.diagram_path()).unwrap();
    std::fs::write(p.diagram_path(), "this is [not toml").unwrap();
    let s = read_only_status(&p);
    let StatusClass::Unreadable { files } = &s.class else {
        panic!("{:?}", s.class)
    };
    assert!(files[0].path.ends_with("schemahouse.toml"), "{files:?}");

    std::fs::write(p.diagram_path(), toml).unwrap();
    std::fs::write(p.snapshot_path(), "{ not json").unwrap();
    let s = read_only_status(&p);
    let StatusClass::Unreadable { files } = &s.class else {
        panic!("{:?}", s.class)
    };
    assert!(
        files[0].path.ends_with("schemahouse.snapshot.json"),
        "{files:?}"
    );
}

#[test]
fn a_folder_without_a_toml_reports_no_diagram() {
    let p = TempProject::fixture("dbmate-sqlite");
    let s = read_only_status(&p);
    assert_eq!(s.class, StatusClass::NoDiagram);

    // Also when only the toml is gone.
    let p = built("dbmate-sqlite");
    std::fs::remove_file(p.diagram_path()).unwrap();
    assert_eq!(read_only_status(&p).class, StatusClass::NoDiagram);
}

#[test]
fn a_toml_without_a_snapshot_needs_a_first_build() {
    let p = built("dbmate-sqlite");
    std::fs::remove_file(p.snapshot_path()).unwrap();
    let s = read_only_status(&p);
    assert_eq!(s.class, StatusClass::NoSnapshot);
    assert!(s.class.is_stale());
    assert_eq!(s.last_included(), None);
}

#[test]
fn a_path_that_is_not_one_project_is_not_opened() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("proj/.git")).unwrap();
    let options = sh_project::OpenOptions {
        home: Some(tmp.path().to_path_buf()),
    };
    let r = read_status(&tmp.path().join("proj"), &default_registry(), &options).unwrap();
    assert!(matches!(r, ReadStatus::NotOpened { .. }), "{r:?}");
}

#[test]
fn r16_a_table_missing_from_the_layout_is_placed_in_memory_only() {
    let p = built("dbmate-sqlite");
    let authors = QualifiedName::new("", "authors");
    let mut doc = p.diagram();
    assert!(doc.tables.remove(&authors).is_some(), "{:?}", doc.tables);
    p.write_diagram(&doc);

    let s = read_only_status(&p);
    let rendered = s.render().expect("a snapshot renders");
    assert!(rendered.tables.contains_key(&authors));
    let snapshot = s.status.snapshot.as_ref().unwrap();
    let expected =
        sh_project::layout_missing(&doc, &snapshot.schema, &sh_pipeline::canonical_placer());
    assert_eq!(rendered, expected);
    assert_eq!(render_doc(&s.project, &s.status), Some(expected));
    // The committed toml still lacks the table.
    assert_eq!(p.diagram(), doc);
}
