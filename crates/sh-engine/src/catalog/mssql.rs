//! Map the output of `mssql.sql` onto a [`SchemaModel`].
//!
//! `sqlcmd` prints a `FOR JSON` result split into rows of about 2,033
//! characters; [`join_for_json_rows`] glues them back together before
//! parsing (KTD5). Mapping choices:
//!
//! - Keys are `(schema, name)` in exact spelling; `dbo` is always a schema.
//! - `IDENTITY` columns map to [`Identity::Always`] (explicit values need
//!   `IDENTITY_INSERT`); computed columns are `generated`.
//! - Constraint names are kept unless SQL Server generated them (then
//!   `None`: they contain a random part). Indexes exclude the
//!   ones backing those constraints; the method is `type_desc`
//!   (`NONCLUSTERED`, `CLUSTERED COLUMNSTORE`, ...); descending key columns
//!   carry a ` DESC` suffix; filtered indexes keep `filter_definition`.
//! - `MS_Description` extended properties are comments.
//! - View definitions are the full module text (`CREATE VIEW ...`).
//! - Procedures, functions, triggers, sequences, synonyms and user-defined
//!   types are unrepresented objects.

use serde::Deserialize;
use sh_model::{
    CheckConstraint, Column, FkAction, ForeignKey, Identity, Index, PrimaryKey, QualifiedName,
    SchemaModel, Table, TableKind, UniqueConstraint, UnrepresentedObject,
};

use super::{CatalogError, parse_json};

#[derive(Debug, Deserialize)]
struct Doc {
    #[serde(default)]
    schemas: Vec<Named>,
    #[serde(default)]
    tables: Vec<MsTable>,
    #[serde(default)]
    unrepresented: Vec<MsUnrepresented>,
}

#[derive(Debug, Deserialize)]
struct Named {
    name: String,
}

#[derive(Debug, Deserialize)]
struct MsTable {
    schema: String,
    name: String,
    kind: String,
    comment: Option<String>,
    view_definition: Option<String>,
    #[serde(default)]
    columns: Vec<MsColumn>,
    #[serde(default)]
    keys: Vec<MsKey>,
    #[serde(default)]
    foreign_keys: Vec<MsForeignKey>,
    #[serde(default)]
    checks: Vec<MsCheck>,
    #[serde(default)]
    indexes: Vec<MsIndex>,
}

#[derive(Debug, Deserialize)]
struct MsColumn {
    name: String,
    data_type: String,
    nullable: bool,
    default: Option<String>,
    #[serde(default)]
    identity: bool,
    generated: Option<String>,
    comment: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MsKey {
    name: Option<String>,
    #[serde(rename = "type")]
    key_type: String,
    #[serde(default)]
    columns: Vec<Named>,
}

#[derive(Debug, Deserialize)]
struct MsForeignKey {
    name: Option<String>,
    ref_schema: String,
    ref_table: String,
    on_delete: u8,
    on_update: u8,
    #[serde(default)]
    columns: Vec<MsFkColumn>,
}

#[derive(Debug, Deserialize)]
struct MsFkColumn {
    name: String,
    #[serde(rename = "ref")]
    referenced: String,
}

#[derive(Debug, Deserialize)]
struct MsCheck {
    name: Option<String>,
    expression: String,
}

#[derive(Debug, Deserialize)]
struct MsIndex {
    name: String,
    unique: bool,
    method: Option<String>,
    predicate: Option<String>,
    #[serde(default)]
    columns: Vec<Named>,
}

#[derive(Debug, Deserialize)]
struct MsUnrepresented {
    kind: String,
    schema: String,
    name: String,
    table_schema: Option<String>,
    table_name: Option<String>,
    detail: Option<String>,
}

/// `sys.foreign_keys.*_referential_action` codes.
fn fk_action(code: u8) -> FkAction {
    match code {
        1 => FkAction::Cascade,
        2 => FkAction::SetNull,
        3 => FkAction::SetDefault,
        _ => FkAction::NoAction,
    }
}

/// Concatenate the rows `sqlcmd` prints for one `FOR JSON` result. The JSON
/// text itself never contains a raw line break (FOR JSON escapes them), so
/// every line break in the output is a row boundary.
pub fn join_for_json_rows(stdout: &str) -> String {
    let mut lines: Vec<&str> = stdout
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    // A column header, if sqlcmd printed one: the generated FOR JSON column
    // name and its dashed underline.
    if lines
        .first()
        .is_some_and(|l| l.starts_with("JSON_F52E2B61-18A1-11d1-B105-00805F49916B"))
        && lines
            .get(1)
            .is_some_and(|l| !l.is_empty() && l.chars().all(|c| c == '-'))
    {
        lines.drain(..2);
    }
    lines.concat()
}

/// Parse the catalog document (already joined) into a (not yet normalized)
/// model.
pub fn parse(json: &str) -> Result<SchemaModel, CatalogError> {
    let doc: Doc = parse_json(json)?;
    let mut model = SchemaModel::new();
    model
        .schemas
        .extend(doc.schemas.into_iter().map(|s| s.name));

    for t in doc.tables {
        let mut table = Table::new(QualifiedName::new(t.schema, t.name));
        table.kind = if t.kind == "view" {
            TableKind::View
        } else {
            TableKind::Table
        };
        table.comment = t.comment;
        table.view_definition = t.view_definition.map(|d| d.trim().to_string());
        for c in t.columns {
            table.columns.push(Column {
                name: c.name,
                data_type: c.data_type,
                nullable: c.nullable,
                default: c.default,
                identity: c.identity.then_some(Identity::Always),
                generated: c.generated,
                comment: c.comment,
            });
        }
        for k in t.keys {
            let columns = k.columns.into_iter().map(|c| c.name).collect();
            match k.key_type.as_str() {
                "PK" => {
                    table.primary_key = Some(PrimaryKey {
                        name: k.name,
                        columns,
                    })
                }
                _ => table.unique_constraints.push(UniqueConstraint {
                    name: k.name,
                    columns,
                }),
            }
        }
        for fk in t.foreign_keys {
            let (columns, referenced_columns) = fk
                .columns
                .into_iter()
                .map(|c| (c.name, c.referenced))
                .unzip();
            table.foreign_keys.push(ForeignKey {
                name: fk.name,
                columns,
                referenced_table: QualifiedName::new(fk.ref_schema, fk.ref_table),
                referenced_columns,
                on_delete: fk_action(fk.on_delete),
                on_update: fk_action(fk.on_update),
            });
        }
        for ck in t.checks {
            table.check_constraints.push(CheckConstraint {
                name: ck.name,
                expression: ck.expression,
            });
        }
        for i in t.indexes {
            table.indexes.push(Index {
                name: i.name,
                columns: i.columns.into_iter().map(|c| c.name).collect(),
                unique: i.unique,
                method: i.method,
                predicate: i.predicate,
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

    const SAMPLE: &str = r#"{"schemas":[{"name":"dbo"},{"name":"sales"}],
      "tables":[
        {"schema":"dbo","name":"Users","kind":"table","comment":"People",
         "columns":[
           {"name":"id","data_type":"int","nullable":false,"identity":true},
           {"name":"email","data_type":"nvarchar(320)","nullable":false,"identity":false,
            "comment":"login"},
           {"name":"created","data_type":"datetime2(7)","nullable":true,"identity":false,
            "default":"(sysutcdatetime())"},
           {"name":"total","data_type":"decimal(10,2)","nullable":true,"identity":false,
            "generated":"([a]*[b])"}],
         "keys":[{"name":"PK_Users","type":"PK","columns":[{"name":"id"}]},
                 {"name":"UQ_Users_email","type":"UQ","columns":[{"name":"email"}]}],
         "checks":[{"expression":"([total]>(0))"}],
         "indexes":[{"name":"IX_created","unique":false,"method":"NONCLUSTERED",
                     "predicate":"([created] IS NOT NULL)",
                     "columns":[{"name":"created DESC"}]}]},
        {"schema":"sales","name":"orders","kind":"table",
         "columns":[{"name":"user_id","data_type":"int","nullable":false,"identity":false}],
         "foreign_keys":[{"name":"FK_orders_users","ref_schema":"dbo","ref_table":"Users",
                          "on_delete":1,"on_update":0,
                          "columns":[{"name":"user_id","ref":"id"}]}]},
        {"schema":"dbo","name":"v","kind":"view","view_definition":"\r\nCREATE VIEW v AS SELECT 1 AS x\r\n",
         "columns":[{"name":"x","data_type":"int","nullable":false,"identity":false}]}],
      "unrepresented":[{"kind":"trigger","schema":"dbo","name":"trg","table_schema":"dbo",
                        "table_name":"Users","detail":"SQL_TRIGGER"},
                       {"kind":"sequence","schema":"sales","name":"seq","detail":"bigint"}]}"#;

    #[test]
    fn maps_every_part_of_the_document() {
        let m = parse(SAMPLE).unwrap();
        assert!(m.schemas.contains("dbo") && m.schemas.contains("sales"));
        let u = m.table(&QualifiedName::new("dbo", "Users")).unwrap();
        assert_eq!(u.comment.as_deref(), Some("People"));
        assert_eq!(u.columns[0].identity, Some(Identity::Always));
        assert!(!u.columns[0].nullable);
        assert_eq!(u.columns[1].comment.as_deref(), Some("login"));
        assert_eq!(u.columns[2].default.as_deref(), Some("(sysutcdatetime())"));
        assert_eq!(u.columns[3].generated.as_deref(), Some("([a]*[b])"));
        assert_eq!(
            u.primary_key.as_ref().unwrap().name.as_deref(),
            Some("PK_Users")
        );
        assert_eq!(u.unique_constraints[0].columns, vec!["email"]);
        assert_eq!(u.check_constraints[0].expression, "([total]>(0))");
        assert_eq!(u.check_constraints[0].name, None);
        assert_eq!(u.indexes[0].columns, vec!["created DESC"]);
        assert_eq!(u.indexes[0].method.as_deref(), Some("NONCLUSTERED"));
        let o = m.table(&QualifiedName::new("sales", "orders")).unwrap();
        let fk = &o.foreign_keys[0];
        assert_eq!(fk.referenced_table, QualifiedName::new("dbo", "Users"));
        assert_eq!(fk.referenced_columns, vec!["id"]);
        assert_eq!(fk.on_delete, FkAction::Cascade);
        assert_eq!(fk.on_update, FkAction::NoAction);
        let v = m.table(&QualifiedName::new("dbo", "v")).unwrap();
        assert_eq!(v.kind, TableKind::View);
        assert_eq!(
            v.view_definition.as_deref(),
            Some("CREATE VIEW v AS SELECT 1 AS x")
        );
        assert_eq!(
            m.unrepresented_for(&QualifiedName::new("dbo", "Users"))
                .count(),
            1
        );
        assert_eq!(m.unrepresented.len(), 2);
    }

    #[test]
    fn rows_split_mid_token_are_rejoined() {
        let json = SAMPLE.replace('\n', "");
        // sqlcmd breaks the result every ~2,033 characters, even inside strings.
        let mut printed = String::new();
        for (i, ch) in json.chars().enumerate() {
            if i > 0 && i % 37 == 0 {
                printed.push_str("\r\n");
            }
            printed.push(ch);
        }
        printed.push_str("\r\n");
        let joined = join_for_json_rows(&printed);
        assert_eq!(joined, json);
        assert_eq!(parse(&joined).unwrap(), parse(SAMPLE).unwrap());
    }

    #[test]
    fn a_printed_column_header_is_dropped() {
        let out =
            "JSON_F52E2B61-18A1-11d1-B105-00805F49916B\r\n-----------\r\n{\"schemas\":[]\r\n}\r\n";
        assert_eq!(join_for_json_rows(out), "{\"schemas\":[]}");
    }

    #[test]
    fn empty_lists_may_be_missing() {
        let m = parse(r#"{"schemas":[{"name":"dbo"}]}"#).unwrap();
        assert!(m.tables.is_empty());
        assert!(parse("").is_err());
    }
}
