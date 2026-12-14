//! Map the output of `clickhouse.sql` onto a [`SchemaModel`].
//!
//! ClickHouse has no schema level inside the fixed throwaway database, so
//! every name uses an empty schema component (KTD8). It has no foreign keys
//! and no unique constraints. Mapping choices:
//!
//! - `Nullable(T)` (also inside `LowCardinality(...)`) makes a column
//!   nullable; every other column is NOT NULL.
//! - `DEFAULT` expressions are defaults; `MATERIALIZED` and `ALIAS`
//!   expressions are generated columns (`EPHEMERAL` keeps its default).
//! - The primary key is the table's `primary_key` expression list (unnamed);
//!   entries may be expressions such as `toDate(ts)`.
//! - Data-skipping indexes map to non-unique indexes whose single "column" is
//!   the index expression and whose method is the full index type.
//! - `CHECK` constraints and projections come from `create_table_query`.
//! - The table engine (except for views) is an unrepresented `engine` object
//!   named after the engine, with `engine_full` as detail; projections and
//!   SQL user-defined functions are unrepresented too.

use std::collections::BTreeMap;

use serde::Deserialize;
use sh_model::{
    CheckConstraint, Column, Index, PrimaryKey, QualifiedName, SchemaModel, Table, TableKind,
    UnrepresentedObject,
};

use super::{CatalogError, non_empty, parse_json};

#[derive(Debug, Deserialize)]
struct Doc {
    data: Vec<Row>,
}

#[derive(Debug, Deserialize)]
struct Row {
    kind: String,
    table: String,
    name: String,
    #[serde(rename = "type", default)]
    data_type: String,
    #[serde(default)]
    default_kind: String,
    #[serde(default)]
    expression: String,
    #[serde(default)]
    comment: String,
    #[serde(default)]
    engine: String,
    #[serde(default)]
    engine_full: String,
    #[serde(default)]
    primary_key: String,
    #[serde(default)]
    create_query: String,
}

/// Whether a ClickHouse type admits NULL.
pub fn is_nullable_type(t: &str) -> bool {
    let t = t.trim();
    let inner = t
        .strip_prefix("LowCardinality(")
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or(t);
    inner.starts_with("Nullable(")
}

/// Split a comma-separated expression list at top level (outside brackets
/// and quotes), trimming each entry. Empty input gives no entries.
pub fn split_top_level(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut cur = String::new();
    let mut chars = list.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                cur.push(c);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() || !out.is_empty() {
        out.push(cur.trim().to_string());
    }
    out.retain(|s| !s.is_empty());
    out
}

/// The elements of the column list of a `CREATE TABLE` statement as
/// ClickHouse prints it in `create_table_query`.
pub fn table_elements(create_query: &str) -> Vec<String> {
    let mut quote: Option<char> = None;
    let mut depth = 0i32;
    let mut start = None;
    let mut chars = create_query.char_indices();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' {
                chars.next();
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '(' => {
                if depth == 0 && start.is_none() {
                    start = Some(i + 1);
                }
                depth += 1;
            }
            ')' => {
                depth -= 1;
                if depth == 0
                    && let Some(s) = start
                {
                    return split_top_level(&create_query[s..i]);
                }
            }
            _ => {}
        }
    }
    Vec::new()
}

/// Strip ClickHouse identifier quoting (`` `a``b` `` or `"a"`).
fn unquote_ident(s: &str) -> String {
    let s = s.trim();
    for q in ['`', '"'] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            let inner = &s[1..s.len() - 1];
            return inner
                .replace(&format!("\\{q}"), &q.to_string())
                .replace(&format!("{q}{q}"), &q.to_string());
        }
    }
    s.to_string()
}

/// Split `<ident> <rest>` where the identifier may be quoted.
fn take_ident(s: &str) -> (String, &str) {
    let s = s.trim_start();
    if let Some(q) = s.chars().next().filter(|c| *c == '`' || *c == '"') {
        let mut escaped = false;
        for (i, c) in s.char_indices().skip(1) {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                return (unquote_ident(&s[..=i]), &s[i + 1..]);
            }
        }
        return (unquote_ident(s), "");
    }
    let end = s.find(char::is_whitespace).unwrap_or(s.len());
    (s[..end].to_string(), &s[end..])
}

fn strip_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let s = s.trim_start();
    let head = s.get(..kw.len())?;
    let rest = &s[kw.len()..];
    (head.eq_ignore_ascii_case(kw) && (rest.is_empty() || rest.starts_with(char::is_whitespace)))
        .then_some(rest)
}

/// `CONSTRAINT name CHECK expr` elements: `(name, expr)`.
pub fn check_constraints(create_query: &str) -> Vec<(String, String)> {
    table_elements(create_query)
        .iter()
        .filter_map(|el| {
            let rest = strip_keyword(el, "CONSTRAINT")?;
            let (name, rest) = take_ident(rest);
            let expr = strip_keyword(rest, "CHECK")?;
            Some((name, expr.trim().to_string()))
        })
        .collect()
}

/// `PROJECTION name (...)` elements: `(name, definition)`.
pub fn projections(create_query: &str) -> Vec<(String, String)> {
    table_elements(create_query)
        .iter()
        .filter_map(|el| {
            let rest = strip_keyword(el, "PROJECTION")?;
            let (name, rest) = take_ident(rest);
            Some((name, rest.trim().to_string()))
        })
        .collect()
}

/// Parse the catalog document into a (not yet normalized) model.
pub fn parse(json: &str) -> Result<SchemaModel, CatalogError> {
    let doc: Doc = parse_json(json)?;
    let mut model = SchemaModel::new();
    model.schemas.insert(String::new());
    let mut tables: BTreeMap<String, Table> = BTreeMap::new();
    let mut rows_by_kind: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
    for r in &doc.data {
        rows_by_kind.entry(r.kind.as_str()).or_default().push(r);
    }

    for t in rows_by_kind.get("table").into_iter().flatten() {
        let mut table = Table::new(QualifiedName::unqualified(&t.name));
        table.kind = match t.engine.as_str() {
            "View" | "LiveView" | "WindowView" => TableKind::View,
            "MaterializedView" => TableKind::MaterializedView,
            _ => TableKind::Table,
        };
        table.comment = non_empty(Some(t.comment.clone()));
        if table.kind != TableKind::Table {
            table.view_definition = non_empty(Some(t.expression.trim().to_string()));
        } else {
            model.unrepresented.push(UnrepresentedObject {
                kind: "engine".into(),
                schema: String::new(),
                name: t.engine.clone(),
                table: Some(QualifiedName::unqualified(&t.name)),
                detail: non_empty(Some(t.engine_full.clone())),
            });
        }
        let pk = split_top_level(&t.primary_key);
        if !pk.is_empty() {
            table.primary_key = Some(PrimaryKey {
                name: None,
                columns: pk,
            });
        }
        for (name, expression) in check_constraints(&t.create_query) {
            table.check_constraints.push(CheckConstraint {
                name: Some(name),
                expression,
            });
        }
        for (name, detail) in projections(&t.create_query) {
            model.unrepresented.push(UnrepresentedObject {
                kind: "projection".into(),
                schema: String::new(),
                name,
                table: Some(QualifiedName::unqualified(&t.name)),
                detail: non_empty(Some(detail)),
            });
        }
        tables.insert(t.name.clone(), table);
    }

    for c in rows_by_kind.get("column").into_iter().flatten() {
        let Some(table) = tables.get_mut(&c.table) else {
            continue;
        };
        let expr = non_empty(Some(c.expression.clone()));
        let (default, generated) = match c.default_kind.as_str() {
            "MATERIALIZED" | "ALIAS" => (None, expr),
            _ => (expr, None),
        };
        table.columns.push(Column {
            name: c.name.clone(),
            data_type: c.data_type.clone(),
            nullable: is_nullable_type(&c.data_type),
            default,
            identity: None,
            generated,
            comment: non_empty(Some(c.comment.clone())),
        });
    }

    for i in rows_by_kind.get("index").into_iter().flatten() {
        let Some(table) = tables.get_mut(&i.table) else {
            continue;
        };
        table.indexes.push(Index {
            name: i.name.clone(),
            columns: vec![i.expression.clone()],
            unique: false,
            method: non_empty(Some(i.data_type.clone())),
            predicate: None,
        });
    }

    for f in rows_by_kind.get("function").into_iter().flatten() {
        model.unrepresented.push(UnrepresentedObject {
            kind: "function".into(),
            schema: String::new(),
            name: f.name.clone(),
            table: None,
            detail: non_empty(Some(f.create_query.clone())),
        });
    }

    for (_, t) in tables {
        model.insert_table(t);
    }
    Ok(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "meta": [{"name": "kind", "type": "String"}],
      "data": [
        {"kind": "column", "table": "events", "name": "id", "position": 1, "type": "UInt64",
         "default_kind": "", "expression": "", "comment": "row id", "engine": "", "engine_full": "",
         "primary_key": "", "sorting_key": "", "create_query": ""},
        {"kind": "column", "table": "events", "name": "ts", "position": 2,
         "type": "LowCardinality(Nullable(String))", "default_kind": "DEFAULT",
         "expression": "'x'", "comment": "", "engine": "", "engine_full": "", "primary_key": "",
         "sorting_key": "", "create_query": ""},
        {"kind": "column", "table": "events", "name": "day", "position": 3, "type": "Date",
         "default_kind": "MATERIALIZED", "expression": "toDate(now())", "comment": "",
         "engine": "", "engine_full": "", "primary_key": "", "sorting_key": "", "create_query": ""},
        {"kind": "function", "table": "", "name": "plus_one", "position": 0, "type": "",
         "default_kind": "", "expression": "", "comment": "", "engine": "", "engine_full": "",
         "primary_key": "", "sorting_key": "", "create_query": "CREATE FUNCTION plus_one AS x -> (x + 1)"},
        {"kind": "index", "table": "events", "name": "ts_idx", "position": 0,
         "type": "bloom_filter(0.01)", "default_kind": "", "expression": "ts", "comment": "",
         "engine": "", "engine_full": "", "primary_key": "", "sorting_key": "", "create_query": "4"},
        {"kind": "table", "table": "events", "name": "events", "position": 0, "type": "",
         "default_kind": "", "expression": "", "comment": "All events", "engine": "MergeTree",
         "engine_full": "MergeTree ORDER BY (id, toDate(ts)) SETTINGS index_granularity = 8192",
         "primary_key": "id, toDate(ts)", "sorting_key": "id, toDate(ts)",
         "create_query": "CREATE TABLE schemahouse.events (`id` UInt64 COMMENT 'row id', `ts` String, INDEX ts_idx ts TYPE bloom_filter(0.01) GRANULARITY 4, CONSTRAINT `id, positive` CHECK id > 0, CONSTRAINT a ASSUME id < 10, PROJECTION p (SELECT id ORDER BY ts)) ENGINE = MergeTree ORDER BY (id, toDate(ts))"},
        {"kind": "table", "table": "v", "name": "v", "position": 0, "type": "", "default_kind": "",
         "expression": "SELECT id FROM schemahouse.events", "comment": "", "engine": "View",
         "engine_full": "", "primary_key": "", "sorting_key": "", "create_query": "CREATE VIEW schemahouse.v (`id` UInt64) AS SELECT id FROM schemahouse.events"}
      ],
      "rows": 7
    }"#;

    #[test]
    fn maps_tables_columns_indexes_and_engines() {
        let m = parse(SAMPLE).unwrap();
        assert_eq!(m.schemas.iter().collect::<Vec<_>>(), vec![""]);
        let t = m.table(&QualifiedName::unqualified("events")).unwrap();
        assert_eq!(t.comment.as_deref(), Some("All events"));
        assert_eq!(t.columns.len(), 3);
        assert!(!t.columns[0].nullable);
        assert_eq!(t.columns[0].comment.as_deref(), Some("row id"));
        assert!(t.columns[1].nullable);
        assert_eq!(t.columns[1].default.as_deref(), Some("'x'"));
        assert_eq!(t.columns[2].generated.as_deref(), Some("toDate(now())"));
        assert_eq!(t.columns[2].default, None);
        let pk = t.primary_key.as_ref().unwrap();
        assert_eq!(pk.name, None);
        assert_eq!(pk.columns, vec!["id", "toDate(ts)"]);
        assert_eq!(t.indexes[0].columns, vec!["ts"]);
        assert_eq!(t.indexes[0].method.as_deref(), Some("bloom_filter(0.01)"));
        assert_eq!(t.check_constraints.len(), 1);
        assert_eq!(t.check_constraints[0].name.as_deref(), Some("id, positive"));
        assert_eq!(t.check_constraints[0].expression, "id > 0");
        assert!(t.foreign_keys.is_empty());

        let events = QualifiedName::unqualified("events");
        let engines: Vec<_> = m.unrepresented_for(&events).collect();
        assert!(engines.iter().any(|u| {
            u.kind == "engine"
                && u.name == "MergeTree"
                && u.detail
                    .as_deref()
                    .unwrap()
                    .starts_with("MergeTree ORDER BY")
        }));
        assert!(
            engines
                .iter()
                .any(|u| u.kind == "projection" && u.name == "p")
        );
        assert!(
            m.unrepresented
                .iter()
                .any(|u| u.kind == "function" && u.name == "plus_one")
        );

        let v = m.table(&QualifiedName::unqualified("v")).unwrap();
        assert_eq!(v.kind, TableKind::View);
        assert_eq!(
            v.view_definition.as_deref(),
            Some("SELECT id FROM schemahouse.events")
        );
        assert_eq!(
            m.unrepresented_for(&QualifiedName::unqualified("v"))
                .count(),
            0
        );
    }

    #[test]
    fn top_level_split_respects_brackets_and_quotes() {
        assert_eq!(
            split_top_level("a, f(b, c), 'x,y', `q,r`, [1, 2]"),
            vec!["a", "f(b, c)", "'x,y'", "`q,r`", "[1, 2]"]
        );
        assert!(split_top_level("").is_empty());
        assert!(split_top_level("  ").is_empty());
        assert_eq!(
            table_elements("CREATE TABLE db.`t(` (`a` String DEFAULT ')', `b` UInt8) ENGINE = Log"),
            vec!["`a` String DEFAULT ')'", "`b` UInt8"]
        );
    }

    #[test]
    fn nullable_detection() {
        assert!(is_nullable_type("Nullable(Int32)"));
        assert!(is_nullable_type("LowCardinality(Nullable(String))"));
        assert!(!is_nullable_type("Array(Nullable(Int32))"));
        assert!(!is_nullable_type("String"));
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse("").is_err());
        assert!(parse("{\"meta\": []}").is_err());
    }
}
