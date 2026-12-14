//! U11 pasted-DDL sessions: `<name>.schemahouse.toml` with the DDL embedded.

mod common;

use common::*;
use sh_model::{Dialect, GridPlacer};
use sh_project::{
    BuildMode, CancelToken, ProjectError, SCRATCH_ADAPTER_ID, ScratchSession, build,
    testing::FakeEngine,
};

const DDL: &str = "CREATE TABLE users (id int PRIMARY KEY);\nCREATE TABLE orders (id int PRIMARY KEY, user_id int REFERENCES users(id));\n";

#[test]
fn create_parse_layout_save_and_reload() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = ScratchSession::create(tmp.path(), "shop", DDL, Dialect::PostgreSql).unwrap();
    assert_eq!(s.path, tmp.path().join("shop.schemahouse.toml"));
    assert_eq!(s.doc.source.adapter, SCRATCH_ADAPTER_ID);
    assert_eq!(s.ddl(), DDL);

    let input = s.build_input().unwrap();
    let result = run(build(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &CancelToken::new(),
        |_| {},
    ))
    .unwrap();
    assert!(!result.executed());
    assert_eq!(result.schema.tables.len(), 2);
    s.apply_schema(&result.schema, &GridPlacer::default());
    assert_eq!(s.doc.tables.len(), 2);
    s.save().unwrap();

    let back = ScratchSession::load(&s.path).unwrap();
    assert_eq!(back, s);
    assert!(std::fs::read_to_string(&s.path).unwrap().contains("ddl = "));

    // Editing the DDL keeps existing positions and drops removed tables.
    let users_pos = s.doc.tables[&qn("public", "users")].clone();
    s.set_ddl("CREATE TABLE users (id int);\nCREATE TABLE items (id int);\n");
    let input = s.build_input().unwrap();
    let result = run(build(
        &input,
        BuildMode::ParseOnly,
        &FakeEngine::default(),
        &CancelToken::new(),
        |_| {},
    ))
    .unwrap();
    s.apply_schema(&result.schema, &GridPlacer::default());
    assert_eq!(s.doc.tables[&qn("public", "users")], users_pos);
    assert!(s.doc.tables.contains_key(&qn("public", "items")));
    assert!(!s.doc.tables.contains_key(&qn("public", "orders")));
}

#[test]
fn names_are_validated_and_existing_files_are_not_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    for bad in [
        "",
        "  ",
        "../up",
        "a/b",
        "a\\b",
        ".hidden",
        "con",
        "COM1",
        "x:y",
        "trailing.",
    ] {
        assert!(
            matches!(
                ScratchSession::create(tmp.path(), bad, DDL, Dialect::Sqlite),
                Err(ProjectError::InvalidName(_))
            ),
            "{bad:?} accepted"
        );
    }
    ScratchSession::create(tmp.path(), "one", DDL, Dialect::Sqlite).unwrap();
    assert!(ScratchSession::create(tmp.path(), "one", "x", Dialect::Sqlite).is_err());
    assert_eq!(
        ScratchSession::load(&tmp.path().join("one.schemahouse.toml"))
            .unwrap()
            .ddl(),
        DDL
    );
}

#[test]
fn loading_a_project_diagram_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("schemahouse.toml");
    sh_model::save_diagram(&path, &sh_model::DiagramDoc::new("dbmate", None)).unwrap();
    assert!(matches!(
        ScratchSession::load(&path),
        Err(ProjectError::NotScratch { .. })
    ));
}
