//! Map the output of `oracle.sql` onto a [`SchemaModel`].
//!
//! SQL*Plus prints the document as framed chunks (`|<chunk>|`, one per
//! line); [`unframe_chunks`] restores it. Mapping choices:
//!
//! - Keys are `(owner, name)` in exact (usually upper-case) spelling.
//! - Constraint names Oracle generated (`SYS_C...`) are `None`, so repeated
//!   builds produce the same model; `NOT NULL` check constraints are folded
//!   into `nullable`.
//! - `GENERATED ALWAYS|BY DEFAULT AS IDENTITY` maps to
//!   [`Identity::Always`] / [`Identity::ByDefault`] (the backing sequence's
//!   `NEXTVAL` default is not reported); virtual columns are `generated`.
//! - Oracle has no `ON UPDATE` action; `ON DELETE` comes from `DELETE_RULE`.
//! - Index columns are names or function-based expressions; a descending
//!   column is `NAME DESC`. The method is `INDEX_TYPE` (`NORMAL`, `BITMAP`,
//!   `FUNCTION-BASED NORMAL`, ...). Indexes backing PK/unique constraints are
//!   excluded.
//! - Procedures, functions, packages, types, synonyms, sequences (except
//!   identity sequences), triggers and partitions are unrepresented.

use serde::{Deserialize, Deserializer};
use sh_model::{
    CheckConstraint, Column, FkAction, ForeignKey, Identity, Index, PrimaryKey, QualifiedName,
    SchemaModel, Table, TableKind, UniqueConstraint, UnrepresentedObject,
};

use super::{CatalogError, parse_json};

/// `null` (what an empty `JSON_ARRAYAGG` returns) reads as an empty list.
fn null_as_empty<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
struct Doc {
    #[serde(default, deserialize_with = "null_as_empty")]
    schemas: Vec<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    tables: Vec<OraTable>,
    #[serde(default, deserialize_with = "null_as_empty")]
    unrepresented: Vec<OraUnrepresented>,
}

#[derive(Debug, Deserialize)]
struct OraTable {
    schema: String,
    name: String,
    kind: String,
    comment: Option<String>,
    view_definition: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    columns: Vec<OraColumn>,
    #[serde(default, deserialize_with = "null_as_empty")]
    constraints: Vec<OraConstraint>,
    #[serde(default, deserialize_with = "null_as_empty")]
    indexes: Vec<OraIndex>,
}

#[derive(Debug, Deserialize)]
struct OraColumn {
    name: String,
    data_type: String,
    nullable: bool,
    default: Option<String>,
    generated: Option<String>,
    identity: Option<String>,
    comment: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OraConstraint {
    name: Option<String>,
    #[serde(rename = "type")]
    contype: String,
    expression: Option<String>,
    on_delete: Option<String>,
    ref_schema: Option<String>,
    ref_table: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    columns: Vec<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    ref_columns: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct OraIndex {
    name: String,
    unique: bool,
    method: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    columns: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct OraUnrepresented {
    kind: String,
    schema: String,
    name: String,
    table_schema: Option<String>,
    table_name: Option<String>,
    detail: Option<String>,
}

/// Restore the document from SQL*Plus output: every line framed as
/// `|...|` is a chunk; anything else (blank lines, banners) is ignored.
pub fn unframe_chunks(stdout: &str) -> String {
    stdout
        .lines()
        .filter_map(|l| {
            let l = l.strip_suffix('\r').unwrap_or(l);
            l.strip_prefix('|')?.strip_suffix('|')
        })
        .collect()
}

fn fk_action(rule: Option<&str>) -> FkAction {
    match rule {
        Some("CASCADE") => FkAction::Cascade,
        Some("SET NULL") => FkAction::SetNull,
        Some("SET DEFAULT") => FkAction::SetDefault,
        _ => FkAction::NoAction,
    }
}

/// A function-based "expression" that is just a quoted column (how Oracle
/// stores descending index columns) reads as the column name.
fn index_column(expr: String) -> String {
    let (body, desc) = match expr.strip_suffix(" DESC") {
        Some(b) => (b, true),
        None => (expr.as_str(), false),
    };
    let unquoted = body
        .strip_prefix('"')
        .and_then(|b| b.strip_suffix('"'))
        .filter(|inner| !inner.contains('"'));
    match unquoted {
        Some(name) if desc => format!("{name} DESC"),
        Some(name) => name.to_string(),
        None => expr,
    }
}

/// Parse the catalog document (already unframed) into a (not yet
/// normalized) model.
pub fn parse(json: &str) -> Result<SchemaModel, CatalogError> {
    let doc: Doc = parse_json(json)?;
    let mut model = SchemaModel::new();
    model.schemas.extend(doc.schemas);

    for t in doc.tables {
        let mut table = Table::new(QualifiedName::new(t.schema, t.name));
        table.kind = match t.kind.as_str() {
            "view" => TableKind::View,
            "materialized_view" => TableKind::MaterializedView,
            _ => TableKind::Table,
        };
        table.comment = t.comment;
        table.view_definition = t.view_definition.map(|d| d.trim().to_string());
        for c in t.columns {
            table.columns.push(Column {
                name: c.name,
                data_type: c.data_type,
                nullable: c.nullable,
                default: c.default.map(|d| d.trim().to_string()),
                identity: match c.identity.as_deref() {
                    Some("ALWAYS") => Some(Identity::Always),
                    Some(_) => Some(Identity::ByDefault),
                    None => None,
                },
                generated: c.generated.map(|g| g.trim().to_string()),
                comment: c.comment,
            });
        }
        for con in t.constraints {
            match con.contype.as_str() {
                "P" => {
                    table.primary_key = Some(PrimaryKey {
                        name: con.name,
                        columns: con.columns,
                    })
                }
                "U" => table.unique_constraints.push(UniqueConstraint {
                    name: con.name,
                    columns: con.columns,
                }),
                "C" => table.check_constraints.push(CheckConstraint {
                    name: con.name,
                    expression: con.expression.unwrap_or_default(),
                }),
                "R" => table.foreign_keys.push(ForeignKey {
                    name: con.name,
                    columns: con.columns,
                    referenced_table: QualifiedName::new(
                        con.ref_schema.unwrap_or_default(),
                        con.ref_table.unwrap_or_default(),
                    ),
                    referenced_columns: con.ref_columns,
                    on_delete: fk_action(con.on_delete.as_deref()),
                    on_update: FkAction::NoAction,
                }),
                _ => {}
            }
        }
        for i in t.indexes {
            table.indexes.push(Index {
                name: i.name,
                columns: i.columns.into_iter().map(index_column).collect(),
                unique: i.unique,
                method: i.method,
                predicate: None,
            });
        }
        model.insert_table(table);
    }

    for u in doc.unrepresented {
        let table = match (u.table_schema, u.table_name) {
            (Some(s), Some(n)) => Some(QualifiedName::new(s, n)),
            _ => None,
        };
        model.unrepresented.push(UnrepresentedObject {
            kind: u.kind,
            schema: u.schema,
            name: u.name,
            table,
            detail: u.detail,
        });
    }
    Ok(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"schemas":["APP","SCHEMAHOUSE"],
      "tables":[
        {"schema":"SCHEMAHOUSE","name":"CUSTOMERS","kind":"table","comment":"Buyers",
         "view_definition":null,
         "columns":[
           {"name":"ID","data_type":"NUMBER","nullable":false,"default":null,"generated":null,
            "identity":"ALWAYS","comment":null},
           {"name":"EMAIL","data_type":"VARCHAR2(320 CHAR)","nullable":false,
            "default":"'x'  ","generated":null,"identity":null,"comment":"login"},
           {"name":"UPPER_EMAIL","data_type":"VARCHAR2(320)","nullable":true,"default":null,
            "generated":"UPPER(\"EMAIL\")","identity":null,"comment":null}],
         "constraints":[
           {"name":"CUSTOMERS_PK","type":"P","expression":null,"on_delete":null,
            "ref_schema":null,"ref_table":null,"columns":["ID"],"ref_columns":null},
           {"name":null,"type":"C","expression":"\"ID\" > 0","on_delete":null,
            "ref_schema":null,"ref_table":null,"columns":["ID"],"ref_columns":null},
           {"name":null,"type":"U","expression":null,"on_delete":null,
            "ref_schema":null,"ref_table":null,"columns":["EMAIL"],"ref_columns":null}],
         "indexes":[
           {"name":"CUST_EMAIL_DESC","unique":false,"method":"FUNCTION-BASED NORMAL",
            "columns":["\"EMAIL\" DESC","LOWER(\"EMAIL\")","ID"]}]},
        {"schema":"APP","name":"ORDERS","kind":"table","comment":null,"view_definition":null,
         "columns":[{"name":"CUSTOMER_ID","data_type":"NUMBER(10)","nullable":true,
                     "default":null,"generated":null,"identity":"BY DEFAULT","comment":null}],
         "constraints":[{"name":"ORDERS_CUST_FK","type":"R","expression":null,
            "on_delete":"SET NULL","ref_schema":"SCHEMAHOUSE","ref_table":"CUSTOMERS",
            "columns":["CUSTOMER_ID"],"ref_columns":["ID"]}],
         "indexes":null},
        {"schema":"SCHEMAHOUSE","name":"V","kind":"view","comment":null,
         "view_definition":"select 1 as x from dual\n","columns":null,"constraints":null,
         "indexes":null}],
      "unrepresented":[{"kind":"trigger","schema":"SCHEMAHOUSE","name":"TRG",
        "table_schema":"SCHEMAHOUSE","table_name":"CUSTOMERS","detail":"BEFORE EACH ROW INSERT"}]}"#;

    #[test]
    fn maps_every_part_of_the_document() {
        let m = parse(SAMPLE).unwrap();
        assert!(m.schemas.contains("APP"));
        let c = m
            .table(&QualifiedName::new("SCHEMAHOUSE", "CUSTOMERS"))
            .unwrap();
        assert_eq!(c.columns[0].identity, Some(Identity::Always));
        assert_eq!(c.columns[1].default.as_deref(), Some("'x'"));
        assert_eq!(c.columns[2].generated.as_deref(), Some("UPPER(\"EMAIL\")"));
        assert_eq!(
            c.primary_key.as_ref().unwrap().name.as_deref(),
            Some("CUSTOMERS_PK")
        );
        assert_eq!(c.check_constraints[0].name, None);
        assert_eq!(c.unique_constraints[0].columns, vec!["EMAIL"]);
        assert_eq!(
            c.indexes[0].columns,
            vec!["EMAIL DESC", "LOWER(\"EMAIL\")", "ID"]
        );
        let o = m.table(&QualifiedName::new("APP", "ORDERS")).unwrap();
        assert_eq!(o.columns[0].identity, Some(Identity::ByDefault));
        let fk = &o.foreign_keys[0];
        assert_eq!(fk.on_delete, FkAction::SetNull);
        assert_eq!(fk.on_update, FkAction::NoAction);
        assert_eq!(
            fk.referenced_table,
            QualifiedName::new("SCHEMAHOUSE", "CUSTOMERS")
        );
        let v = m.table(&QualifiedName::new("SCHEMAHOUSE", "V")).unwrap();
        assert_eq!(v.kind, TableKind::View);
        assert_eq!(
            v.view_definition.as_deref(),
            Some("select 1 as x from dual")
        );
        assert_eq!(m.unrepresented.len(), 1);
    }

    #[test]
    fn framed_chunks_are_restored_exactly() {
        let doc = SAMPLE.replace('\n', "");
        let mut out = String::from("\nSession altered.\n");
        let chars: Vec<char> = doc.chars().collect();
        for chunk in chars.chunks(11) {
            out.push('|');
            out.extend(chunk);
            out.push_str("|\r\n");
        }
        assert_eq!(unframe_chunks(&out), doc);
        assert_eq!(
            parse(&unframe_chunks(&out)).unwrap(),
            parse(SAMPLE).unwrap()
        );
    }

    #[test]
    fn null_lists_and_garbage() {
        let m = parse(r#"{"schemas":null,"tables":null,"unrepresented":null}"#).unwrap();
        assert!(m.tables.is_empty());
        assert!(parse("").is_err());
    }
}
