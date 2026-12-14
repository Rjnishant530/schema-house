//! Explicit rename extraction (U6 / KTD8).

use sh_ddl::{Dialect, QualifiedName, explicit_renames, parse_ddl};

fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

#[test]
fn alter_table_rename_to_is_returned() {
    let renames = explicit_renames("ALTER TABLE users RENAME TO accounts;", Dialect::PostgreSql);
    assert_eq!(
        renames,
        vec![(qn("public", "users"), qn("public", "accounts"))]
    );
}

#[test]
fn renames_are_found_without_the_table_being_created() {
    // A newly added migration only renames; the table came from older ones.
    let renames = explicit_renames(
        "-- migrate:up\nALTER TABLE app.Users RENAME TO \"Accounts\";\n",
        Dialect::PostgreSql,
    );
    assert_eq!(renames, vec![(qn("app", "users"), qn("app", "Accounts"))]);
}

#[test]
fn mysql_rename_table_with_several_pairs() {
    let renames = explicit_renames(
        "RENAME TABLE `Old` TO `New`, a TO b; ALTER TABLE c RENAME TO d;",
        Dialect::MySql,
    );
    assert_eq!(
        renames,
        vec![
            (qn("", "Old"), qn("", "New")),
            (qn("", "a"), qn("", "b")),
            (qn("", "c"), qn("", "d")),
        ]
    );
}

#[test]
fn mariadb_and_sqlite_renames() {
    assert_eq!(
        explicit_renames("ALTER TABLE t1 RENAME TO t2;", Dialect::MariaDb),
        vec![(qn("", "t1"), qn("", "t2"))]
    );
    assert_eq!(
        explicit_renames("ALTER TABLE \"T1\" RENAME TO t2;", Dialect::Sqlite),
        vec![(qn("", "T1"), qn("", "t2"))]
    );
}

#[test]
fn chains_are_returned_in_order() {
    let renames = explicit_renames(
        "ALTER TABLE a RENAME TO b; ALTER TABLE b RENAME TO c;",
        Dialect::PostgreSql,
    );
    assert_eq!(
        renames,
        vec![
            (qn("public", "a"), qn("public", "b")),
            (qn("public", "b"), qn("public", "c")),
        ]
    );
}

#[test]
fn view_renames_and_schema_moves() {
    let renames = explicit_renames(
        "ALTER VIEW v RENAME TO w; ALTER VIEW s1.x SET SCHEMA s2;",
        Dialect::PostgreSql,
    );
    assert_eq!(
        renames,
        vec![
            (qn("public", "v"), qn("public", "w")),
            (qn("s1", "x"), qn("s2", "x")),
        ]
    );
}

#[test]
fn sql_server_sp_rename() {
    let renames = explicit_renames(
        "EXEC sp_rename N'[dbo].[Old Name]', N'NewName';\n\
         EXEC sp_rename 'dbo.T.Col', 'Col2', 'COLUMN';\n\
         EXEC sp_rename 'Plain', 'Other', 'OBJECT';",
        Dialect::SqlServer,
    );
    assert_eq!(
        renames,
        vec![
            (qn("dbo", "Old Name"), qn("dbo", "NewName")),
            (qn("dbo", "Plain"), qn("dbo", "Other")),
        ]
    );
}

#[test]
fn search_path_applies_to_rename_resolution() {
    let renames = explicit_renames(
        "SET search_path TO app; ALTER TABLE a RENAME TO b;",
        Dialect::PostgreSql,
    );
    assert_eq!(renames, vec![(qn("app", "a"), qn("app", "b"))]);
}

#[test]
fn scripts_without_renames_and_bad_statements_yield_nothing() {
    assert!(explicit_renames("", Dialect::PostgreSql).is_empty());
    assert!(
        explicit_renames(
            "CREATE TABLE t (id int); ALTER TABLE t ADD COLUMN x int; ALTER TABLE ((( RENAME;",
            Dialect::PostgreSql
        )
        .is_empty()
    );
}

#[test]
fn replay_applies_renames_and_retargets_foreign_keys() {
    let r = parse_ddl(
        "CREATE TABLE users (id int PRIMARY KEY);
         CREATE TABLE posts (user_id int REFERENCES users (id));
         CREATE TRIGGER t BEFORE INSERT ON users FOR EACH ROW EXECUTE FUNCTION f();
         ALTER TABLE users RENAME TO accounts;",
        Dialect::PostgreSql,
    );
    assert!(r.warnings.is_empty(), "{:#?}", r.warnings);
    assert!(r.schema.table(&qn("public", "users")).is_none());
    assert!(r.schema.table(&qn("public", "accounts")).is_some());
    let posts = r.schema.table(&qn("public", "posts")).unwrap();
    assert_eq!(
        posts.foreign_keys[0].referenced_table,
        qn("public", "accounts")
    );
    let trigger = &r.schema.unrepresented[0];
    assert_eq!(trigger.table, Some(qn("public", "accounts")));
}

#[test]
fn renaming_a_missing_table_warns_in_replay_but_is_still_reported() {
    let sql = "ALTER TABLE ghost RENAME TO spirit;";
    let r = parse_ddl(sql, Dialect::PostgreSql);
    assert_eq!(r.warnings.len(), 1);
    assert_eq!(explicit_renames(sql, Dialect::PostgreSql).len(), 1);
}
