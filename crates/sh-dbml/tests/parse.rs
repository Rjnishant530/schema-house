//! DBML parsing (U1): column settings, keys, refs, checks, schemas, hints,
//! strings, skipped blocks and hostile input.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use sh_dbml::{
    DbmlImport, MAX_NESTING_DEPTH, MAX_WARNING_CHARS, Warning, dialect_from_database_type, parse,
};
use sh_model::{
    CheckConstraint, Column, Dialect, FkAction, ForeignKey, Identity, Index, PrimaryKey,
    QualifiedName, Table, UniqueConstraint,
};

fn fixture(path: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/dbml")
        .join(path);
    std::fs::read_to_string(&p)
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
        .replace("\r\n", "\n")
}

/// 1-based line of the first line containing `needle`.
fn line_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("`{needle}` not in input"))
        + 1
}

fn q(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

fn table<'a>(r: &'a DbmlImport, schema: &str, name: &str) -> &'a Table {
    r.schema.tables.get(&q(schema, name)).unwrap_or_else(|| {
        panic!(
            "table {schema}.{name} missing: {:#?}\n{:#?}",
            r.schema.tables.keys(),
            r.warnings
        )
    })
}

fn col<'a>(t: &'a Table, name: &str) -> &'a Column {
    t.column(name)
        .unwrap_or_else(|| panic!("column {name} missing in {}", t.name))
}

fn has_warning(warnings: &[Warning], line: usize, needle: &str) -> bool {
    warnings
        .iter()
        .any(|w| w.line == line && w.message.contains(needle))
}

fn assert_warning(r: &DbmlImport, line: usize, needle: &str) {
    assert!(
        has_warning(&r.warnings, line, needle),
        "no warning containing `{needle}` on line {line}: {:#?}",
        r.warnings
    );
}

fn basic() -> DbmlImport {
    parse(&fixture("basic.dbml"), Dialect::PostgreSql)
}

#[test]
fn basic_fixture_parses_without_warnings() {
    let r = basic();
    assert!(r.warnings.is_empty(), "{:#?}", r.warnings);
    assert_eq!(r.project.name.as_deref(), Some("shop"));
    assert_eq!(r.project.database_type.as_deref(), Some("PostgreSQL"));
    let names: Vec<String> = r.schema.tables.keys().map(|k| k.to_string()).collect();
    assert_eq!(
        names,
        [
            "billing.invoice_lines",
            "billing.invoices",
            "public.orders",
            "public.shipments",
            "public.users"
        ]
    );
    assert!(r.schema.schemas.contains("public") && r.schema.schemas.contains("billing"));
}

#[test]
fn every_column_setting_maps_to_column_fields() {
    let r = basic();
    let users = table(&r, "public", "users");
    assert_eq!(users.comment.as_deref(), Some("People who buy things"));

    let id = col(users, "id");
    assert_eq!(id.data_type, "bigint");
    assert_eq!(id.identity, Some(Identity::ByDefault));
    assert!(!id.nullable, "pk columns are not null");
    assert_eq!(
        users.primary_key,
        Some(PrimaryKey {
            name: None,
            columns: vec!["id".into()]
        })
    );

    let email = col(users, "email");
    assert_eq!(email.data_type, "varchar(255)");
    assert!(!email.nullable);
    assert_eq!(email.comment.as_deref(), Some("Login name"));
    assert!(users.unique_constraints.contains(&UniqueConstraint {
        name: None,
        columns: vec!["email".into()]
    }));

    let display = col(users, "display name");
    assert_eq!(display.data_type, "character varying");
    assert!(display.nullable);

    assert_eq!(col(users, "age").default.as_deref(), Some("18"));
    assert!(users.check_constraints.contains(&CheckConstraint {
        name: None,
        expression: "age >= 0".into()
    }));
    assert_eq!(col(users, "ratio").data_type, "double precision");
    assert_eq!(col(users, "ratio").default.as_deref(), Some("0.5"));
    assert_eq!(col(users, "country").default.as_deref(), Some("'NL'"));
    assert_eq!(col(users, "active").default.as_deref(), Some("true"));
    assert_eq!(col(users, "deleted_at").default.as_deref(), Some("null"));
    assert_eq!(col(users, "created_at").default.as_deref(), Some("now()"));
    assert_eq!(col(users, "tags").data_type, "text[]");
    assert!(col(users, "tags").nullable);
    assert_eq!(col(users, "tags").identity, None);
}

#[test]
fn increment_maps_to_the_dialects_natural_identity() {
    let text = "Table t {\n  id int [pk, increment]\n}\n";
    for (dialect, expected) in [
        (Dialect::PostgreSql, Identity::ByDefault),
        (Dialect::SqlServer, Identity::ByDefault),
        (Dialect::MySql, Identity::AutoIncrement),
        (Dialect::MariaDb, Identity::AutoIncrement),
        (Dialect::Sqlite, Identity::AutoIncrement),
    ] {
        let r = parse(text, dialect);
        let t = r.schema.tables.values().next().expect("table");
        assert_eq!(col(t, "id").identity, Some(expected), "{dialect}");
    }
}

#[test]
fn composite_pk_and_expression_and_desc_index_columns() {
    let r = basic();
    let invoices = table(&r, "billing", "invoices");
    assert_eq!(
        invoices.primary_key,
        Some(PrimaryKey {
            name: Some("invoices_pkey".into()),
            columns: vec!["order_id".into(), "line_no".into()]
        })
    );
    assert!(!col(invoices, "order_id").nullable);
    assert!(invoices.indexes.is_empty());

    let orders = table(&r, "public", "orders");
    let idx = |name: &str| -> &Index {
        orders
            .indexes
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("index {name}: {:#?}", orders.indexes))
    };
    assert_eq!(idx("orders_user_idx").columns, ["user_id"]);
    let placed = idx("orders_user_placed_idx");
    assert_eq!(placed.columns, ["user_id", "placed_at DESC"]);
    assert_eq!(placed.method.as_deref(), Some("btree"));
    let expr = idx("orders_status_expr_idx");
    assert_eq!(expr.columns, ["lower(status::text)"]);
    assert_eq!(expr.method.as_deref(), Some("hash"));
    let uniq = idx("orders_status_total_key");
    assert!(uniq.unique);
    assert_eq!(uniq.columns, ["status", "total * 2"]);
    // An unnamed index gets a generated name.
    assert_eq!(idx("orders_placed_at_idx").columns, ["placed_at"]);
    assert_eq!(orders.indexes.len(), 5);
}

#[test]
fn refs_of_every_form_map_to_the_right_direction_and_actions() {
    let r = basic();
    let orders = table(&r, "public", "orders");
    // Inline `ref: > U.id` through the table alias, plus the `-` ref below.
    let inline = ForeignKey {
        name: None,
        columns: vec!["user_id".into()],
        referenced_table: q("public", "users"),
        referenced_columns: vec!["id".into()],
        on_delete: FkAction::NoAction,
        on_update: FkAction::NoAction,
    };
    assert!(
        orders.foreign_keys.contains(&inline),
        "{:#?}",
        orders.foreign_keys
    );

    // `-`: the second endpoint (orders.id) holds the FK.
    let shipments = table(&r, "public", "shipments");
    assert!(shipments.foreign_keys.is_empty());
    let one_to_one = orders
        .foreign_keys
        .iter()
        .find(|f| f.name.as_deref() == Some("order_fk"))
        .expect("order_fk");
    assert_eq!(one_to_one.columns, ["id"]);
    assert_eq!(one_to_one.referenced_table, q("public", "shipments"));
    assert_eq!(one_to_one.referenced_columns, ["order_id"]);
    assert_eq!(one_to_one.on_delete, FkAction::Cascade);
    assert_eq!(one_to_one.on_update, FkAction::NoAction);
    assert_eq!(orders.foreign_keys.len(), 2);

    // Short form `>`: the left side holds the FK.
    let invoices = table(&r, "billing", "invoices");
    assert_eq!(
        invoices.foreign_keys,
        [ForeignKey {
            name: None,
            columns: vec!["order_id".into()],
            referenced_table: q("public", "orders"),
            referenced_columns: vec!["id".into()],
            on_delete: FkAction::Restrict,
            on_update: FkAction::NoAction,
        }]
    );

    // Long composite form, and `<` (the right side holds the FK).
    let lines = table(&r, "billing", "invoice_lines");
    let mut fks = lines.foreign_keys.clone();
    fks.sort();
    assert_eq!(
        fks,
        [
            ForeignKey {
                name: None,
                columns: vec!["order_id".into()],
                referenced_table: q("public", "orders"),
                referenced_columns: vec!["id".into()],
                on_delete: FkAction::NoAction,
                on_update: FkAction::SetDefault,
            },
            ForeignKey {
                name: Some("invoice_lines_fk".into()),
                columns: vec!["order_id".into(), "line_no".into()],
                referenced_table: q("billing", "invoices"),
                referenced_columns: vec!["order_id".into(), "line_no".into()],
                on_delete: FkAction::SetNull,
                on_update: FkAction::Cascade,
            },
        ]
    );
}

#[test]
fn optional_markers_on_relationship_operators_are_accepted() {
    let text = "Table a {\n  id int [pk]\n  b int\n}\nRef: a.b ?> a.id\nRef: a.b >? a.id [delete: cascade]\n";
    let r = parse(text, Dialect::PostgreSql);
    assert!(r.warnings.is_empty(), "{:#?}", r.warnings);
    assert_eq!(table(&r, "public", "a").foreign_keys.len(), 2);
}

#[test]
fn checks_and_v4_constraints_blocks_both_produce_check_constraints() {
    let r = basic();
    let orders = table(&r, "public", "orders");
    assert_eq!(
        orders.check_constraints,
        [
            CheckConstraint {
                name: None,
                expression: "placed_at is not null".into()
            },
            CheckConstraint {
                name: Some("orders_total_positive".into()),
                expression: "total >= 0".into()
            },
        ]
    );
    let invoices = table(&r, "billing", "invoices");
    assert_eq!(
        invoices.check_constraints,
        [CheckConstraint {
            name: Some("invoices_amount_positive".into()),
            expression: "amount > 0".into()
        }]
    );
}

#[test]
fn schema_qualified_tables_and_enums_and_default_schema() {
    let r = basic();
    let enums: Vec<String> = r.schema.enums.keys().map(|k| k.to_string()).collect();
    assert_eq!(enums, ["billing.currency", "public.order_status"]);
    assert_eq!(
        r.schema.enums[&q("public", "order_status")].values,
        ["created", "shipped", "on hold"]
    );
    assert_eq!(
        col(table(&r, "public", "orders"), "currency").data_type,
        "billing.currency"
    );

    let text = "Table t {\n  id int\n}\nTable s.u {\n  id int\n}\n";
    let ss = parse(text, Dialect::SqlServer);
    assert!(ss.schema.tables.contains_key(&q("dbo", "t")));
    assert!(ss.schema.tables.contains_key(&q("s", "u")));
    let my = parse(text, Dialect::MySql);
    assert!(my.schema.tables.contains_key(&q("", "t")));
    assert!(
        my.schema.tables.contains_key(&q("", "u")),
        "schemaless dialects drop the schema"
    );
    let ora = parse(text, Dialect::Oracle);
    assert!(ora.schema.tables.contains_key(&q("", "t")));
    assert!(ora.schema.tables.contains_key(&q("s", "u")));
}

#[test]
fn table_alias_resolves_in_refs_and_groups() {
    let text = "Table very_long_name as V {\n  id int [pk]\n  parent int\n}\nRef: V.parent > V.id\nTableGroup g {\n  V\n}\n";
    let r = parse(text, Dialect::PostgreSql);
    assert!(r.warnings.is_empty(), "{:#?}", r.warnings);
    let t = table(&r, "public", "very_long_name");
    assert_eq!(
        t.foreign_keys[0].referenced_table,
        q("public", "very_long_name")
    );
    assert_eq!(r.hints.groups[0].tables, [q("public", "very_long_name")]);
}

#[test]
fn groups_and_header_colors_are_hints_not_schema() {
    let text = fixture("groups.dbml");
    let r = parse(&text, Dialect::MySql);
    assert!(r.warnings.is_empty(), "{:#?}", r.warnings);
    assert_eq!(r.project.database_type.as_deref(), Some("mysql"));
    assert_eq!(r.hints.table_colors.len(), 2);
    assert_eq!(r.hints.table_colors[&q("", "accounts")], "#abc");
    assert_eq!(r.hints.table_colors[&q("", "contacts")], "#00ff00");
    assert_eq!(r.hints.groups.len(), 2);
    let sales = &r.hints.groups[0];
    assert_eq!(sales.name, "sales");
    assert_eq!(sales.color.as_deref(), Some("#ff0000"));
    assert_eq!(sales.note.as_deref(), Some("Sales team"));
    assert_eq!(sales.tables, [q("", "accounts"), q("", "deals")]);
    let support = &r.hints.groups[1];
    assert_eq!(support.name, "Support Desk");
    assert_eq!(support.color, None);
    assert_eq!(support.note.as_deref(), Some("Support tables"));
    assert_eq!(support.tables, [q("", "contacts"), q("", "notes_log")]);
    // Hints never touch the schema.
    assert!(r.schema.tables.values().all(|t| t.comment.is_none()));
    assert_eq!(r.schema.tables.len(), 4);
}

#[test]
fn invalid_colors_and_unknown_group_members_warn() {
    let text = "Table a [headercolor: red] {\n  id int\n}\nTableGroup g [color: #12345] {\n  a\n  ghost\n}\n";
    let r = parse(text, Dialect::PostgreSql);
    assert!(r.hints.table_colors.is_empty());
    assert_eq!(r.hints.groups[0].color, None);
    assert_eq!(r.hints.groups[0].tables, [q("public", "a")]);
    assert_warning(&r, 1, "headercolor");
    assert_warning(&r, 4, "color");
    assert_warning(&r, 6, "ghost");
}

#[test]
fn multi_line_strings_strip_indentation_and_unescape() {
    let r = basic();
    let orders = table(&r, "public", "orders");
    assert_eq!(
        orders.comment.as_deref(),
        Some("Orders placed by users.\n  Indented line.\nIt's escaped: \\ done.")
    );
    let text = "Table t [note: 'it\\'s \\\\ fine'] {\n  id int [note: '''one \\\n  two''']\n}\n";
    let r = parse(text, Dialect::PostgreSql);
    let t = table(&r, "public", "t");
    assert_eq!(t.comment.as_deref(), Some("it's \\ fine"));
    assert_eq!(col(t, "id").comment.as_deref(), Some("one   two"));
}

#[test]
fn unsupported_blocks_are_skipped_with_one_warning_each() {
    let text = fixture("unsupported_blocks.dbml");
    let r = parse(&text, Dialect::PostgreSql);
    assert_warning(&r, 1, "front matter");
    assert_warning(&r, line_of(&text, "use {"), "use");
    assert_warning(&r, line_of(&text, "TablePartial"), "TablePartial");
    assert_warning(&r, line_of(&text, "~base_template"), "partial");
    assert_warning(&r, line_of(&text, "Records"), "Records");
    assert_warning(&r, line_of(&text, "Note welcome"), "note");
    assert_warning(&r, line_of(&text, "DiagramView"), "DiagramView");
    assert_eq!(r.warnings.len(), 7, "{:#?}", r.warnings);
    let names: Vec<String> = r.schema.tables.keys().map(|k| k.to_string()).collect();
    assert_eq!(names, ["public.categories", "public.products"]);
    let products = table(&r, "public", "products");
    assert_eq!(products.columns.len(), 1);
    assert!(!col(products, "name").nullable);
}

#[test]
fn unknown_settings_warn_and_are_ignored() {
    let text = "Table t [frobnicate: 1] {\n  id int [pk, sparkle]\n  p int\n}\nRef: t.p > t.id [shiny: yes]\n";
    let r = parse(text, Dialect::PostgreSql);
    assert_warning(&r, 1, "frobnicate");
    assert_warning(&r, 2, "sparkle");
    assert_warning(&r, 5, "shiny");
    assert!(table(&r, "public", "t").primary_key.is_some());
    assert_eq!(table(&r, "public", "t").foreign_keys.len(), 1);
}

#[test]
fn unterminated_string_warns_and_keeps_the_rest() {
    let text = fixture("hostile/unterminated_string.dbml");
    let r = parse(&text, Dialect::PostgreSql);
    assert_warning(&r, 2, "unterminated");
    assert!(table(&r, "public", "a").column("name").is_some());
    assert!(table(&r, "public", "b").column("id").is_some());
}

#[test]
fn unbalanced_braces_warn_and_give_a_partial_schema() {
    let text = fixture("hostile/unbalanced_braces.dbml");
    let r = parse(&text, Dialect::PostgreSql);
    assert_warning(&r, line_of(&text, "Table b"), "missing `}`");
    assert!(table(&r, "public", "a").column("id").is_some());
    assert!(table(&r, "public", "b").column("id").is_some());
    assert!(table(&r, "public", "c").column("id").is_some());
    assert_warning(&r, line_of(&text, "Table c"), "not closed");
}

#[test]
fn refs_to_missing_tables_or_columns_and_many_to_many_warn() {
    let text = fixture("hostile/missing_ref.dbml");
    let r = parse(&text, Dialect::PostgreSql);
    assert!(table(&r, "public", "a").foreign_keys.is_empty());
    assert_warning(&r, 3, "ghosts");
    assert_warning(&r, 6, "missing_column");
    assert_warning(&r, 7, "many-to-many");
    assert_eq!(r.warnings.len(), 3, "{:#?}", r.warnings);
}

#[test]
fn deep_nesting_finishes_quickly_with_a_warning() {
    let depth = MAX_NESTING_DEPTH * 3;
    let text = format!(
        "Table a {{\n  id int\n}}\nMetadata {}{}\nTable b {{\n  id int\n}}\n",
        "{".repeat(depth),
        "}".repeat(depth)
    );
    let r = parse(&text, Dialect::PostgreSql);
    assert_warning(&r, 4, "nest");
    assert!(table(&r, "public", "a").column("id").is_some());
    assert!(table(&r, "public", "b").column("id").is_some());

    let brackets = format!("Table c [{}] {{\n  id int\n}}\n", "[".repeat(depth));
    let r = parse(&brackets, Dialect::PostgreSql);
    assert!(!r.warnings.is_empty());
}

#[test]
fn hostile_inputs_finish_quickly_with_bounded_warnings() {
    let big = "{".repeat(sh_dbml::MAX_DBML_BYTES);
    let garbage = "@ ) ] : > ,\n".repeat(200_000);
    let parens = format!("Table t {{\n  id varchar{}\n}}\n", "(".repeat(100_000));
    let mut many_tables = String::new();
    for i in 0..20_000 {
        many_tables.push_str(&format!("Table t{i} {{\n  id int [pk]\n}}\n"));
    }
    let too_big = "/".repeat(sh_dbml::MAX_DBML_BYTES + 1);
    for (label, input) in [
        ("braces", big.as_str()),
        ("garbage", garbage.as_str()),
        ("parens", parens.as_str()),
        ("many", many_tables.as_str()),
        ("too big", too_big.as_str()),
        ("empty", ""),
        ("quote", "'"),
        ("triple", "Table t [note: '''"),
        ("block comment", "/* never closed"),
        ("backtick", "Table t {\n  id int [default: `x"),
        ("dangling", "Table"),
        ("ref dangling", "Ref: a."),
        ("bom", "\u{feff}Table t {\n  id int\n}\n"),
    ] {
        let start = Instant::now();
        let r = parse(input, Dialect::PostgreSql);
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{label} took {:?}",
            start.elapsed()
        );
        assert!(r.warnings.len() <= sh_dbml::MAX_WARNINGS + 1, "{label}");
        for w in &r.warnings {
            assert!(w.message.chars().count() <= MAX_WARNING_CHARS, "{label}");
        }
        match label {
            "bom" => assert!(r.warnings.is_empty(), "{:#?}", r.warnings),
            "too big" => {
                assert!(r.schema.tables.is_empty());
                assert_eq!(r.warnings.len(), 1);
            }
            "many" => assert_eq!(r.schema.tables.len(), 20_000),
            "empty" => assert!(r.warnings.is_empty()),
            _ => {}
        }
        if !matches!(label, "bom" | "many" | "empty") {
            assert!(!r.warnings.is_empty(), "{label} should warn");
        }
    }
}

#[test]
fn long_identifiers_are_not_echoed_at_length() {
    let name = "x".repeat(10_000);
    let text = format!("Table a {{\n  id int [ref: > {name}.id]\n}}\n");
    let r = parse(&text, Dialect::PostgreSql);
    assert_eq!(r.warnings.len(), 1, "{:#?}", r.warnings);
    assert!(r.warnings[0].message.chars().count() < 200);
}

#[test]
fn keywords_are_case_insensitive_and_identifiers_case_preserved() {
    let text = "TABLE Users {\n  Id INT [PK, NOT NULL]\n  Name text [Note: 'n']\n  Parent INT\n  INDEXES {\n    Name [UNIQUE]\n  }\n}\nREF: Users.Id < Users.Parent\n";
    let r = parse(text, Dialect::PostgreSql);
    assert!(r.warnings.is_empty(), "{:#?}", r.warnings);
    let t = table(&r, "public", "Users");
    assert_eq!(col(t, "Id").data_type, "INT");
    assert!(t.primary_key.is_some());
    assert_eq!(col(t, "Name").comment.as_deref(), Some("n"));
    assert!(t.indexes[0].unique);
    assert_eq!(t.foreign_keys.len(), 1);
    let r = parse(
        "Table users {\n id int\n}\nRef: USERS.id > users.id\n",
        Dialect::PostgreSql,
    );
    assert!(r.warnings.iter().any(|w| w.message.contains("USERS")));
}

#[test]
fn columns_named_like_keywords_still_parse() {
    let text =
        "Table t {\n  note text\n  indexes int\n  \"Note\" varchar\n  Note: 'table note'\n}\n";
    let r = parse(text, Dialect::PostgreSql);
    assert!(r.warnings.is_empty(), "{:#?}", r.warnings);
    let t = table(&r, "public", "t");
    let names: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["note", "indexes", "Note"]);
    assert_eq!(t.comment.as_deref(), Some("table note"));
}

#[test]
fn an_index_on_an_empty_named_column_is_a_column_not_an_expression() {
    let text = "Table t {\n  \"\" int\n  indexes {\n    \"\"\n  }\n}\n";
    let r = parse(text, Dialect::PostgreSql);
    assert!(r.warnings.is_empty(), "{:#?}", r.warnings);
    let t = table(&r, "public", "t");
    assert_eq!(t.columns.len(), 1);
    assert_eq!(t.columns[0].name, "");
    assert_eq!(t.indexes.len(), 1, "{:#?}", t.indexes);
    assert_eq!(t.indexes[0].name, "t__idx");
    assert_eq!(t.indexes[0].columns, [""]);
}

#[test]
fn duplicate_tables_and_columns_warn() {
    let text = "Table t {\n  id int\n  id text\n}\nTable t {\n  x int\n}\n";
    let r = parse(text, Dialect::PostgreSql);
    assert_warning(&r, 3, "duplicate column");
    assert_warning(&r, 5, "duplicate table");
    assert_eq!(table(&r, "public", "t").columns.len(), 1);
}

#[test]
fn project_database_type_is_reported_and_mapped() {
    let r = parse(
        "Project p {\n  database_type: 'MySQL'\n}\n",
        Dialect::PostgreSql,
    );
    assert_eq!(r.project.database_type.as_deref(), Some("MySQL"));
    assert!(r.warnings.is_empty());
    let none = parse(&fixture("no_database_type.dbml"), Dialect::Sqlite);
    assert_eq!(none.project.database_type, None);
    assert!(none.warnings.is_empty());
    assert!(none.schema.tables.contains_key(&q("", "items")));

    for (text, expected) in [
        ("PostgreSQL", Some(Dialect::PostgreSql)),
        ("postgres", Some(Dialect::PostgreSql)),
        ("MYSQL", Some(Dialect::MySql)),
        ("MariaDB", Some(Dialect::MariaDb)),
        ("sqlite", Some(Dialect::Sqlite)),
        ("CockroachDB", Some(Dialect::CockroachDb)),
        ("ClickHouse", Some(Dialect::ClickHouse)),
        ("SQL Server", Some(Dialect::SqlServer)),
        ("mssql", Some(Dialect::SqlServer)),
        (" Oracle ", Some(Dialect::Oracle)),
        ("Snowflake", None),
        ("", None),
    ] {
        assert_eq!(dialect_from_database_type(text), expected, "{text}");
    }
    for d in Dialect::ALL {
        assert_eq!(
            dialect_from_database_type(sh_dbml::database_type_for(d)),
            Some(d)
        );
    }
}
