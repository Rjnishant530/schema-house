//! Replay tests for parse-only DDL import (U6), including golden models for
//! each mapped dialect.

use std::path::PathBuf;

use sh_ddl::{
    Dialect, MAX_DDL_BYTES, MAX_NESTING_DEPTH, ParseResult, QualifiedName, SchemaModel, parse_ddl,
};
use sh_model::{FkAction, Identity, Provenance, Snapshot, SourceKind, TableKind};

fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

fn pg(sql: &str) -> ParseResult {
    parse_ddl(sql, Dialect::PostgreSql)
}

fn assert_no_warnings(r: &ParseResult) {
    assert!(
        r.warnings.is_empty(),
        "unexpected warnings: {:#?}",
        r.warnings
    );
}

// ----- plan scenarios -----------------------------------------------------

#[test]
fn postgres_create_table_foreign_key_and_index() {
    let r = pg("
        CREATE TABLE users (id bigint PRIMARY KEY, email text NOT NULL);
        CREATE TABLE posts (
            id serial PRIMARY KEY,
            user_id bigint NOT NULL REFERENCES users (id) ON DELETE CASCADE,
            title text
        );
        CREATE INDEX posts_user_id_idx ON posts (user_id);
    ");
    assert_no_warnings(&r);
    let users = r.schema.table(&qn("public", "users")).expect("users");
    assert_eq!(users.primary_key.as_ref().unwrap().columns, vec!["id"]);
    assert!(!users.column("id").unwrap().nullable);
    assert!(!users.column("email").unwrap().nullable);

    let posts = r.schema.table(&qn("public", "posts")).expect("posts");
    let names: Vec<&str> = posts.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["id", "user_id", "title"]);
    assert_eq!(posts.foreign_keys.len(), 1);
    let fk = &posts.foreign_keys[0];
    assert_eq!(fk.columns, vec!["user_id"]);
    assert_eq!(fk.referenced_table, qn("public", "users"));
    assert_eq!(fk.referenced_columns, vec!["id"]);
    assert_eq!(fk.on_delete, FkAction::Cascade);
    assert_eq!(fk.on_update, FkAction::NoAction);
    assert_eq!(posts.indexes.len(), 1);
    assert_eq!(posts.indexes[0].name, "posts_user_id_idx");
    assert_eq!(posts.indexes[0].columns, vec!["user_id"]);
    assert!(!posts.indexes[0].unique);
    assert_eq!(r.schema.schemas.iter().collect::<Vec<_>>(), vec!["public"]);
}

#[test]
fn alter_add_column_then_drop_table() {
    let r = pg("
        CREATE TABLE a (id int);
        ALTER TABLE a ADD COLUMN name text NOT NULL DEFAULT 'x';
        CREATE TABLE b (id int);
        DROP TABLE b;
    ");
    assert_no_warnings(&r);
    let a = r.schema.table(&qn("public", "a")).unwrap();
    let name = a.column("name").expect("added column");
    assert!(!name.nullable);
    assert_eq!(name.default.as_deref(), Some("'x'"));
    assert_eq!(a.columns.len(), 2);
    assert!(r.schema.table(&qn("public", "b")).is_none());
    assert_eq!(r.schema.tables.len(), 1);
}

#[test]
fn unquoted_identifiers_fold_and_quoted_ones_stay_exact() {
    let r = pg(r#"
        CREATE TABLE Users (ID int, "MixedCase" int);
        CREATE TABLE "Users" (id int);
        CREATE TABLE App.Things (id int REFERENCES USERS (Id));
    "#);
    assert_no_warnings(&r);
    let lower = r.schema.table(&qn("public", "users")).expect("folded");
    assert!(lower.column("id").is_some());
    assert!(lower.column("MixedCase").is_some());
    assert!(
        r.schema.table(&qn("public", "Users")).is_some(),
        "quoted kept"
    );
    let things = r.schema.table(&qn("app", "things")).unwrap();
    assert_eq!(
        things.foreign_keys[0].referenced_table,
        qn("public", "users")
    );
    assert_eq!(things.foreign_keys[0].referenced_columns, vec!["id"]);
}

#[test]
fn unparsable_procedure_warns_with_its_line_and_the_rest_imports() {
    let sql = "CREATE TABLE before_proc (id int);\n\
               \n\
               DELIMITER //\n\
               CREATE PROCEDURE p()\n\
               BEGIN\n\
                 DECLARE x INT DEFAULT 0;\n\
                 IF x > 1 THEN SIGNAL SQLSTATE '45000'; END IF;\n\
               END //\n\
               DELIMITER ;\n\
               CREATE TABLE after_proc (id int);\n";
    let r = parse_ddl(sql, Dialect::MySql);
    assert!(r.schema.table(&qn("", "before_proc")).is_some());
    assert!(r.schema.table(&qn("", "after_proc")).is_some());
    assert_eq!(r.warnings.len(), 1, "{:#?}", r.warnings);
    let w = &r.warnings[0];
    assert_eq!(w.line, 4);
    assert_eq!(w.statement_index, 1);
    assert!(w.message.contains("CREATE PROCEDURE p()"), "{}", w.message);
}

#[test]
fn mysql_backticks_and_auto_increment() {
    let r = parse_ddl(
        "CREATE TABLE `Order Items` (
            `id` int NOT NULL AUTO_INCREMENT,
            `Qty` int DEFAULT 1,
            PRIMARY KEY (`id`)
        ) ENGINE=InnoDB;",
        Dialect::MySql,
    );
    assert_no_warnings(&r);
    let t = r.schema.table(&qn("", "Order Items")).expect("exact name");
    let id = t.column("id").unwrap();
    assert_eq!(id.identity, Some(Identity::AutoIncrement));
    assert!(!id.nullable);
    assert!(t.column("Qty").is_some(), "case preserved");
    assert_eq!(r.schema.schemas.iter().collect::<Vec<_>>(), vec![""]);
}

/// Runs `f` on a thread with a 1 MiB stack (the Windows main-thread size),
/// so a recursion bug shows up as a crash rather than passing on a big stack.
const STACK: usize = 1024 * 1024;

fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(f)
        .expect("spawn")
        .join()
        .expect("no stack overflow or panic")
}

#[test]
fn deep_parentheses_warn_instead_of_overflowing() {
    let r = on_small_stack(|| {
        let depth = 100_000;
        let sql = format!(
            "CREATE TABLE deep (a int CHECK ({}1{}));\nCREATE TABLE ok (id int);",
            "(".repeat(depth),
            ")".repeat(depth)
        );
        pg(&sql)
    });
    assert!(r.schema.table(&qn("public", "ok")).is_some());
    assert!(r.schema.table(&qn("public", "deep")).is_none());
    assert_eq!(r.warnings.len(), 1);
    assert_eq!(r.warnings[0].line, 1);
    assert!(r.warnings[0].message.contains("nests parentheses"));
}

#[test]
fn deep_unparenthesized_nesting_hits_the_recursion_limit() {
    for (dialect, prefix) in [
        (Dialect::PostgreSql, "NOT "),
        (Dialect::PostgreSql, "- "),
        (Dialect::MySql, "NOT "),
        (Dialect::Sqlite, "- "),
    ] {
        let r = on_small_stack(move || {
            let sql = format!(
                "CREATE TABLE deep (a int DEFAULT {}1);\nCREATE TABLE ok (id int);",
                prefix.repeat(50_000)
            );
            parse_ddl(&sql, dialect)
        });
        assert_eq!(r.schema.tables.len(), 1, "{dialect}: only `ok` imports");
        assert_eq!(r.warnings.len(), 1, "{dialect}");
        assert_eq!(r.warnings[0].line, 1, "{dialect}");
    }
}

#[test]
fn nesting_just_under_the_limits_still_parses() {
    let depth = MAX_NESTING_DEPTH - 2;
    let sql = format!(
        "CREATE TABLE t (a int CHECK ({}a > 0{}));",
        "(".repeat(depth),
        ")".repeat(depth)
    );
    let r = on_small_stack(move || pg(&sql));
    assert_no_warnings(&r);
    assert_eq!(r.schema.tables.len(), 1);
}

#[test]
fn empty_input_yields_an_empty_model() {
    for d in Dialect::ALL {
        for sql in ["", "   \n\t", "-- just a comment\n/* and another */ ;;"] {
            let r = parse_ddl(sql, d);
            assert_eq!(r.schema, SchemaModel::new(), "{d}");
            assert!(r.warnings.is_empty(), "{d}");
        }
    }
}

// ----- input limits ------------------------------------------------------

#[test]
fn oversized_input_is_refused_with_a_warning() {
    let sql = format!("CREATE TABLE t (id int);{}", " ".repeat(MAX_DDL_BYTES));
    let r = pg(&sql);
    assert!(r.schema.tables.is_empty());
    assert_eq!(r.warnings.len(), 1);
    assert_eq!(r.warnings[0].line, 0);
    assert!(r.warnings[0].message.contains("limit"));
}

#[test]
fn warnings_never_echo_long_input() {
    let long = "x".repeat(10_000);
    let r = pg(&format!(
        "CREATE TABLE ({long});\nCREATE TABLE t (c text DEFAULT '{long}' garbage);"
    ));
    assert_eq!(r.warnings.len(), 2);
    for w in &r.warnings {
        assert!(
            w.message.chars().count() <= sh_ddl::MAX_WARNING_CHARS + 3,
            "{}",
            w.message
        );
    }
}

#[test]
fn bom_and_crlf_are_handled() {
    let r = pg("\u{feff}CREATE TABLE a (id int);\r\n\r\nCREATE TABLE (oops);\r\n");
    assert!(r.schema.table(&qn("public", "a")).is_some());
    assert_eq!(r.warnings.len(), 1);
    assert_eq!(r.warnings[0].line, 3);
    assert_eq!(r.warnings[0].statement_index, 1);
    assert!(
        r.warnings[0].message.contains("Line: 3"),
        "{}",
        r.warnings[0].message
    );
}

// ----- statement coverage --------------------------------------------------

#[test]
fn constraints_types_comments_and_alter_add_constraint() {
    let r = pg("
        CREATE TYPE mood AS ENUM ('happy', 'sad');
        ALTER TYPE mood ADD VALUE 'meh' BEFORE 'sad';
        CREATE TYPE pair AS (a int, b text);
        CREATE TABLE p (id int, CONSTRAINT p_pk PRIMARY KEY (id));
        CREATE TABLE c (
            id int GENERATED BY DEFAULT AS IDENTITY,
            p_id int,
            m mood,
            total numeric(10,2) GENERATED ALWAYS AS (id * 2) STORED,
            CONSTRAINT c_uq UNIQUE (p_id, m),
            CHECK (id > 0)
        );
        ALTER TABLE c ADD CONSTRAINT c_p_fk FOREIGN KEY (p_id) REFERENCES p (id) ON UPDATE SET NULL;
        COMMENT ON TABLE c IS 'child';
        COMMENT ON COLUMN c.p_id IS 'parent';
    ");
    assert_no_warnings(&r);
    let mood = &r.schema.enums[&qn("public", "mood")];
    assert_eq!(mood.values, vec!["happy", "meh", "sad"]);
    let pair = &r.schema.composites[&qn("public", "pair")];
    assert_eq!(pair.fields.len(), 2);
    let p = r.schema.table(&qn("public", "p")).unwrap();
    assert_eq!(
        p.primary_key.as_ref().unwrap().name.as_deref(),
        Some("p_pk")
    );
    let c = r.schema.table(&qn("public", "c")).unwrap();
    assert_eq!(c.column("id").unwrap().identity, Some(Identity::ByDefault));
    assert!(c.column("total").unwrap().generated.is_some());
    assert_eq!(c.unique_constraints[0].columns, vec!["p_id", "m"]);
    assert_eq!(c.check_constraints.len(), 1);
    assert_eq!(c.foreign_keys[0].name.as_deref(), Some("c_p_fk"));
    assert_eq!(c.foreign_keys[0].on_update, FkAction::SetNull);
    assert_eq!(c.comment.as_deref(), Some("child"));
    assert_eq!(c.column("p_id").unwrap().comment.as_deref(), Some("parent"));
}

#[test]
fn rename_column_and_table_update_references() {
    let r = pg("
        CREATE TABLE p (id int PRIMARY KEY);
        CREATE TABLE c (id int, p_id int REFERENCES p (id));
        CREATE INDEX c_p_idx ON c (p_id DESC);
        ALTER TABLE p RENAME COLUMN id TO pid;
        ALTER TABLE c RENAME COLUMN p_id TO parent_id;
        ALTER TABLE p RENAME TO parents;
    ");
    assert_no_warnings(&r);
    let c = r.schema.table(&qn("public", "c")).unwrap();
    let fk = &c.foreign_keys[0];
    assert_eq!(fk.columns, vec!["parent_id"]);
    assert_eq!(fk.referenced_table, qn("public", "parents"));
    assert_eq!(fk.referenced_columns, vec!["pid"]);
    assert_eq!(c.indexes[0].columns, vec!["parent_id DESC"]);
    assert!(r.schema.table(&qn("public", "p")).is_none());
}

#[test]
fn drop_column_index_and_constraint() {
    let r = pg("
        CREATE TABLE t (id int PRIMARY KEY, a int UNIQUE, b int);
        CREATE INDEX t_b_idx ON t (b);
        CREATE INDEX t_ab_idx ON t (a, b);
        ALTER TABLE t DROP COLUMN b;
        ALTER TABLE t DROP CONSTRAINT t_a_key;
        ALTER TABLE t DROP CONSTRAINT t_pkey;
        CREATE INDEX t_a_idx ON t (a);
        DROP INDEX t_a_idx;
        DROP INDEX IF EXISTS nope;
    ");
    assert_no_warnings(&r);
    let t = r.schema.table(&qn("public", "t")).unwrap();
    assert!(t.column("b").is_none());
    assert!(t.indexes.is_empty());
    assert!(t.unique_constraints.is_empty());
    assert!(t.primary_key.is_none());
}

#[test]
fn views_get_columns_from_their_source_tables() {
    let r = pg("
        CREATE TABLE users (id bigint PRIMARY KEY, email text NOT NULL);
        CREATE TABLE orders (id int, user_id bigint, total numeric);
        CREATE VIEW v AS SELECT u.id, u.email AS login, o.total::text AS t, count(*) FROM users u JOIN orders o ON o.user_id = u.id GROUP BY 1, 2, 3;
        CREATE MATERIALIZED VIEW mv AS SELECT * FROM users;
        CREATE VIEW named (a, b) AS SELECT id, email FROM users;
    ");
    assert_no_warnings(&r);
    let v = r.schema.table(&qn("public", "v")).unwrap();
    assert_eq!(v.kind, TableKind::View);
    let cols: Vec<(&str, &str)> = v
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c.data_type.as_str()))
        .collect();
    assert_eq!(cols[0], ("id", "BIGINT"));
    assert_eq!(cols[1], ("login", "TEXT"));
    assert_eq!(cols[2], ("t", "TEXT"));
    assert_eq!(cols.len(), 4);
    assert!(v.view_definition.as_deref().unwrap().starts_with("SELECT"));
    let mv = r.schema.table(&qn("public", "mv")).unwrap();
    assert_eq!(mv.kind, TableKind::MaterializedView);
    assert_eq!(mv.columns.len(), 2);
    let named = r.schema.table(&qn("public", "named")).unwrap();
    assert_eq!(named.columns[1].name, "b");
    assert_eq!(named.columns[1].data_type, "TEXT");
}

#[test]
fn schema_objects_the_diagram_cannot_draw_are_unrepresented() {
    let r = pg("
        CREATE TABLE t (id int);
        CREATE FUNCTION f(a int) RETURNS int LANGUAGE sql AS $$ SELECT a; $$;
        CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f();
        CREATE SEQUENCE s;
        CREATE SEQUENCE gone;
        DROP SEQUENCE gone;
        CREATE EXTENSION IF NOT EXISTS pgcrypto;
    ");
    assert_no_warnings(&r);
    let kinds: Vec<(&str, &str)> = r
        .schema
        .unrepresented
        .iter()
        .map(|o| (o.kind.as_str(), o.name.as_str()))
        .collect();
    assert!(kinds.contains(&("function", "f")));
    assert!(kinds.contains(&("trigger", "trg")));
    assert!(kinds.contains(&("sequence", "s")));
    assert!(kinds.contains(&("extension", "pgcrypto")));
    assert!(!kinds.contains(&("sequence", "gone")));
    let trg = r
        .schema
        .unrepresented
        .iter()
        .find(|o| o.kind == "trigger")
        .unwrap();
    assert_eq!(trg.table, Some(qn("public", "t")));
}

#[test]
fn data_and_session_statements_are_ignored_silently() {
    let r = pg("
        BEGIN;
        SET client_encoding = 'UTF8';
        SELECT pg_catalog.set_config('search_path', '', false);
        CREATE TABLE t (id int);
        INSERT INTO t VALUES (1);
        UPDATE t SET id = 2;
        DELETE FROM t;
        GRANT SELECT ON t TO PUBLIC;
        COMMIT;
    ");
    assert_no_warnings(&r);
    assert_eq!(r.schema.tables.len(), 1);
}

#[test]
fn tolerant_replay_warns_on_impossible_statements() {
    let r = pg("
        CREATE TABLE t (id int);
        CREATE TABLE t (id int, x int);
        CREATE TABLE IF NOT EXISTS t (other int);
        ALTER TABLE missing ADD COLUMN x int;
        ALTER TABLE IF EXISTS missing ADD COLUMN x int;
        DROP TABLE missing;
        DROP TABLE IF EXISTS missing;
        CREATE INDEX i ON missing (x);
    ");
    let lines: Vec<usize> = r.warnings.iter().map(|w| w.statement_index).collect();
    assert_eq!(lines, vec![1, 3, 5, 7], "{:#?}", r.warnings);
    let t = r.schema.table(&qn("public", "t")).unwrap();
    assert_eq!(t.columns.len(), 2, "replaced by the second definition");
}

#[test]
fn search_path_changes_the_default_schema() {
    let r = pg("
        CREATE SCHEMA app;
        SET search_path TO app, public;
        CREATE TABLE a (id int);
        SET search_path = DEFAULT;
        CREATE TABLE b (id int);
    ");
    assert_no_warnings(&r);
    assert!(r.schema.table(&qn("app", "a")).is_some());
    assert!(r.schema.table(&qn("public", "b")).is_some());
}

#[test]
fn temporary_tables_are_not_modelled() {
    let r = pg("
        CREATE TEMP TABLE scratch (id int);
        ALTER TABLE scratch ADD COLUMN x int;
        DROP TABLE scratch;
    ");
    assert_no_warnings(&r);
    assert!(r.schema.tables.is_empty());
}

#[test]
fn sqlite_rebuild_pattern_keeps_foreign_keys() {
    let r = parse_ddl(
        "CREATE TABLE a (id INTEGER PRIMARY KEY);
         CREATE TABLE b (a_id INTEGER REFERENCES a (id));
         CREATE TABLE new_a (id INTEGER PRIMARY KEY, name TEXT);
         DROP TABLE a;
         ALTER TABLE new_a RENAME TO a;",
        Dialect::Sqlite,
    );
    assert_no_warnings(&r);
    let b = r.schema.table(&qn("", "b")).unwrap();
    assert_eq!(b.foreign_keys[0].referenced_table, qn("", "a"));
    assert!(
        r.schema
            .table(&qn("", "a"))
            .unwrap()
            .column("name")
            .is_some()
    );
}

#[test]
fn pg_dump_plain_output_imports_without_warnings() {
    let sql = "--\n-- PostgreSQL database dump\n--\n\\restrict abc123\n\
        SET statement_timeout = 0;\n\
        SET client_encoding = 'UTF8';\n\
        SELECT pg_catalog.set_config('search_path', '', false);\n\
        SET default_table_access_method = heap;\n\
        CREATE TABLE public.t (\n    id integer NOT NULL,\n    name character varying(20)\n);\n\
        ALTER TABLE public.t OWNER TO postgres;\n\
        CREATE SEQUENCE public.t_id_seq AS integer START WITH 1 INCREMENT BY 1 NO MINVALUE NO MAXVALUE CACHE 1;\n\
        ALTER SEQUENCE public.t_id_seq OWNED BY public.t.id;\n\
        ALTER TABLE ONLY public.t ALTER COLUMN id SET DEFAULT nextval('public.t_id_seq'::regclass);\n\
        COPY public.t (id, name) FROM stdin;\n1\ta;b\n2\t'\n\\.\n\
        SELECT pg_catalog.setval('public.t_id_seq', 2, true);\n\
        ALTER TABLE ONLY public.t\n    ADD CONSTRAINT t_pkey PRIMARY KEY (id);\n\
        CREATE INDEX t_name_idx ON public.t USING btree (name);\n\
        \\unrestrict abc123\n";
    let r = pg(sql);
    assert_no_warnings(&r);
    let t = r.schema.table(&qn("public", "t")).unwrap();
    assert_eq!(
        t.primary_key.as_ref().unwrap().name.as_deref(),
        Some("t_pkey")
    );
    assert!(
        t.column("id")
            .unwrap()
            .default
            .as_deref()
            .unwrap()
            .starts_with("nextval(")
    );
    assert_eq!(t.indexes[0].method.as_deref(), Some("btree"));
    assert!(r.schema.unrepresented.iter().any(|o| o.kind == "sequence"));
}

#[test]
fn mysqldump_output_imports_without_warnings() {
    let sql = "-- MySQL dump 10.13\n\
        /*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;\n\
        /*!50503 SET NAMES utf8mb4 */;\n\
        DROP TABLE IF EXISTS `t`;\n\
        /*!40101 SET @saved_cs_client     = @@character_set_client */;\n\
        CREATE TABLE `t` (\n  `id` int NOT NULL AUTO_INCREMENT,\n  \
        `created` timestamp NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,\n  \
        PRIMARY KEY (`id`)\n) ENGINE=InnoDB AUTO_INCREMENT=5 DEFAULT CHARSET=utf8mb4;\n\
        LOCK TABLES `t` WRITE;\n\
        /*!40000 ALTER TABLE `t` DISABLE KEYS */;\n\
        INSERT INTO `t` VALUES (1,'2020-01-01 00:00:00;');\n\
        /*!40000 ALTER TABLE `t` ENABLE KEYS */;\n\
        UNLOCK TABLES;\n\
        /*!50001 DROP VIEW IF EXISTS `v`*/;\n\
        /*!50001 CREATE ALGORITHM=UNDEFINED */\n\
        /*!50013 DEFINER=`root`@`localhost` SQL SECURITY DEFINER */\n\
        /*!50001 VIEW `v` AS select `t`.`id` AS `id` from `t` */;\n";
    let r = parse_ddl(sql, Dialect::MySql);
    assert_no_warnings(&r);
    assert!(r.schema.table(&qn("", "t")).is_some());
    let v = r.schema.table(&qn("", "v")).expect("view");
    assert_eq!(v.columns[0].name, "id");
    assert_eq!(v.columns[0].data_type, "INT");
}

#[test]
fn oracle_folds_unquoted_names_to_upper_case() {
    let r = parse_ddl(
        r#"CREATE TABLE emp (id NUMBER PRIMARY KEY, "lower" NUMBER);"#,
        Dialect::Oracle,
    );
    assert_no_warnings(&r);
    let t = r.schema.table(&qn("", "EMP")).expect("upper-cased");
    assert!(t.column("ID").is_some());
    assert!(t.column("lower").is_some());
}

#[test]
fn mysql_inline_index_and_column_positions() {
    let r = parse_ddl(
        "CREATE TABLE t (a int, b int, KEY (b), UNIQUE KEY uq_a (a));
         ALTER TABLE t ADD COLUMN z int FIRST;
         ALTER TABLE t ADD COLUMN m int AFTER a;
         ALTER TABLE t DROP INDEX uq_a;",
        Dialect::MySql,
    );
    assert_no_warnings(&r);
    let t = r.schema.table(&qn("", "t")).unwrap();
    let names: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["z", "a", "m", "b"]);
    assert_eq!(t.indexes[0].name, "b");
    assert!(t.unique_constraints.is_empty());
}

// ----- golden models ---------------------------------------------------

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
}

fn snapshot_json(schema: SchemaModel, dialect: Dialect) -> String {
    Snapshot {
        provenance: Provenance {
            executed: false,
            source: SourceKind::PastedDdl,
            dialect,
            image_digest: None,
            introspector_version: "sh-ddl golden".to_owned(),
            context_fingerprint: None,
        },
        built_from: Vec::new(),
        schema,
    }
    .to_json_string()
}

/// Replays `golden/<file>.sql` as `dialect` and compares the model with
/// `golden/<file>.json`. Set `UPDATE_GOLDEN=1` to rewrite the JSON.
fn check_golden(file: &str, dialect: Dialect) -> ParseResult {
    let dir = golden_dir();
    let sql = std::fs::read_to_string(dir.join(format!("{file}.sql"))).expect("fixture");
    let r = parse_ddl(&sql, dialect);
    let actual = snapshot_json(r.schema.clone(), dialect);
    let path = dir.join(format!("{file}.json"));
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &actual).expect("write golden");
    }
    let expected = std::fs::read_to_string(&path)
        .expect("golden file (run with UPDATE_GOLDEN=1 to create)")
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "golden mismatch for {file}");
    r
}

#[test]
fn golden_postgresql() {
    let r = check_golden("postgresql", Dialect::PostgreSql);
    assert_no_warnings(&r);
}

#[test]
fn golden_mysql() {
    let r = check_golden("mysql", Dialect::MySql);
    assert_no_warnings(&r);
}

#[test]
fn golden_sqlite() {
    let r = check_golden("sqlite", Dialect::Sqlite);
    assert_no_warnings(&r);
}

#[test]
fn golden_clickhouse() {
    let r = check_golden("clickhouse", Dialect::ClickHouse);
    assert_no_warnings(&r);
}

#[test]
fn golden_sqlserver() {
    let r = check_golden("sqlserver", Dialect::SqlServer);
    assert_no_warnings(&r);
}

#[test]
fn golden_oracle() {
    let r = check_golden("oracle", Dialect::Oracle);
    // sqlparser 0.64 can't parse Oracle procedures; the `/` terminator keeps
    // the failure to that one statement.
    assert_eq!(r.warnings.len(), 1, "{:#?}", r.warnings);
    assert_eq!(r.warnings[0].line, 4);
    assert!(r.warnings[0].message.contains("PROCEDURE"));
}

#[test]
fn mariadb_maps_through_mysql() {
    let sql = std::fs::read_to_string(golden_dir().join("mysql.sql")).unwrap();
    let mysql = parse_ddl(&sql, Dialect::MySql);
    let mariadb = parse_ddl(&sql, Dialect::MariaDb);
    assert_no_warnings(&mariadb);
    assert_eq!(mariadb.schema, mysql.schema);
}

#[test]
fn cockroachdb_maps_through_postgresql() {
    let sql = std::fs::read_to_string(golden_dir().join("postgresql.sql")).unwrap();
    let postgres = parse_ddl(&sql, Dialect::PostgreSql);
    let cockroach = parse_ddl(&sql, Dialect::CockroachDb);
    assert_no_warnings(&cockroach);
    assert_eq!(cockroach.schema, postgres.schema);
}

#[test]
fn replay_is_deterministic() {
    let sql = std::fs::read_to_string(golden_dir().join("postgresql.sql")).unwrap();
    assert_eq!(pg(&sql), pg(&sql));
}

// ----- pg_dump shapes sqlparser can't parse on its own ---------------------

#[test]
fn materialized_view_with_no_data_is_a_materialized_view_with_its_index() {
    let r = pg("
        CREATE TABLE public.orders (placed_at timestamptz, total numeric(12,2));
        CREATE MATERIALIZED VIEW public.daily AS
         SELECT date_trunc('day'::text, placed_at) AS day,
            sum(total) AS revenue,
            total
           FROM public.orders
          WITH NO DATA;
        CREATE MATERIALIZED VIEW public.filled AS SELECT total FROM public.orders WITH DATA;
        CREATE UNIQUE INDEX daily_day_idx ON public.daily USING btree (day);
    ");
    assert_no_warnings(&r);
    let mv = r
        .schema
        .table(&qn("public", "daily"))
        .expect("materialized view");
    assert_eq!(mv.kind, TableKind::MaterializedView);
    let cols: Vec<(&str, &str)> = mv
        .columns
        .iter()
        .map(|c| (c.name.as_str(), c.data_type.as_str()))
        .collect();
    assert_eq!(
        cols,
        vec![("day", ""), ("revenue", ""), ("total", "NUMERIC(12,2)")]
    );
    let def = mv.view_definition.as_deref().unwrap();
    assert!(def.starts_with("SELECT"), "{def}");
    assert!(!def.to_uppercase().contains("NO DATA"), "{def}");
    assert_eq!(mv.indexes.len(), 1);
    assert_eq!(mv.indexes[0].name, "daily_day_idx");
    assert!(mv.indexes[0].unique);
    let filled = r.schema.table(&qn("public", "filled")).expect("WITH DATA");
    assert_eq!(filled.kind, TableKind::MaterializedView);
    assert_eq!(filled.columns.len(), 1);
}

#[test]
fn alter_column_add_generated_identity_with_sequence_options() {
    let r = pg("
        CREATE TABLE public.users (id bigint NOT NULL, name text);
        CREATE TABLE public.orders (id bigint, note text);
        ALTER TABLE public.users ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY (
            SEQUENCE NAME public.users_id_seq
            START WITH 1
            INCREMENT BY 1
            NO MINVALUE
            NO MAXVALUE
            CACHE 1
        );
        ALTER TABLE ONLY public.orders ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY (
            SEQUENCE NAME public.orders_id_seq START WITH 10 INCREMENT BY 2 MINVALUE 1 MAXVALUE 1000 CYCLE CACHE 5
        );
        ALTER TABLE public.users ALTER COLUMN id SET NOT NULL;
    ");
    assert_no_warnings(&r);
    let users = r.schema.table(&qn("public", "users")).unwrap();
    let id = users.column("id").unwrap();
    assert_eq!(id.identity, Some(Identity::Always));
    assert!(!id.nullable);
    assert_eq!(users.column("name").unwrap().identity, None);
    let orders = r.schema.table(&qn("public", "orders")).unwrap();
    let id = orders.column("id").unwrap();
    assert_eq!(id.identity, Some(Identity::ByDefault));
    assert!(!id.nullable, "identity columns are implicitly NOT NULL");
}

#[test]
fn alter_column_add_identity_on_a_missing_column_warns() {
    let r = pg("
        CREATE TABLE t (id bigint);
        ALTER TABLE t ALTER COLUMN nope ADD GENERATED ALWAYS AS IDENTITY;
        ALTER TABLE missing ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY (START WITH 1);
        ALTER TABLE IF EXISTS missing ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY;
    ");
    let idx: Vec<usize> = r.warnings.iter().map(|w| w.statement_index).collect();
    assert_eq!(idx, vec![1, 2], "{:#?}", r.warnings);
}

fn fixture_dump() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/dbmate-postgres/db/schema.sql");
    std::fs::read_to_string(path).expect("fixtures/dbmate-postgres/db/schema.sql")
}

#[test]
fn real_pg_dump_fixture_imports_without_warnings() {
    let r = pg(&fixture_dump());
    assert_no_warnings(&r);

    let mv = r
        .schema
        .table(&qn("sales", "daily_revenue"))
        .expect("materialized view");
    assert_eq!(mv.kind, TableKind::MaterializedView);
    let names: Vec<&str> = mv.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["day", "revenue"]);
    assert_eq!(mv.indexes.len(), 1);
    assert_eq!(mv.indexes[0].name, "daily_revenue_day_idx");
    assert!(mv.indexes[0].unique);
    assert_eq!(mv.indexes[0].columns, vec!["day"]);

    let users = r.schema.table(&qn("public", "users")).unwrap();
    let id = users.column("id").unwrap();
    assert_eq!(id.identity, Some(Identity::Always));
    assert!(!id.nullable);
    let orders = r.schema.table(&qn("sales", "orders")).unwrap();
    assert_eq!(
        orders.column("id").unwrap().identity,
        Some(Identity::ByDefault)
    );
    // Untouched by the fix, but part of the same dump.
    assert_eq!(
        r.schema.table(&qn("sales", "order_totals")).unwrap().kind,
        TableKind::View
    );
    assert_eq!(
        r.schema
            .table(&qn("public", "AuditLog"))
            .unwrap()
            .foreign_keys
            .len(),
        1
    );
}

#[test]
fn inline_identity_with_sequence_name_parses() {
    let r = pg(
        "CREATE TABLE t (id int GENERATED BY DEFAULT AS IDENTITY (SEQUENCE NAME t_seq START WITH 5), x text);",
    );
    assert_no_warnings(&r);
    let t = r.schema.table(&qn("public", "t")).unwrap();
    assert_eq!(t.column("id").unwrap().identity, Some(Identity::ByDefault));
    assert_eq!(t.columns.len(), 2);
}
