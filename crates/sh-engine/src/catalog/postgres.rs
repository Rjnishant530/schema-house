//! Map the output of `postgres.sql` onto a [`SchemaModel`].

use serde::Deserialize;
use sh_model::{
    CheckConstraint, Column, CompositeField, CompositeType, EnumType, FkAction, ForeignKey,
    Identity, Index, PrimaryKey, QualifiedName, SchemaModel, Table, TableKind, UniqueConstraint,
    UnrepresentedObject,
};

use super::{CatalogError, parse_json};

#[derive(Debug, Deserialize)]
struct Doc {
    schemas: Vec<String>,
    tables: Vec<PgTable>,
    enums: Vec<PgEnum>,
    composites: Vec<PgComposite>,
    unrepresented: Vec<PgUnrepresented>,
}

#[derive(Debug, Deserialize)]
struct PgTable {
    schema: String,
    name: String,
    kind: String,
    comment: Option<String>,
    view_definition: Option<String>,
    columns: Vec<PgColumn>,
    constraints: Vec<PgConstraint>,
    indexes: Vec<PgIndex>,
}

#[derive(Debug, Deserialize)]
struct PgColumn {
    name: String,
    data_type: String,
    not_null: bool,
    default: Option<String>,
    generated: Option<String>,
    identity: Option<String>,
    comment: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PgConstraint {
    name: String,
    #[serde(rename = "type")]
    contype: String,
    columns: Vec<String>,
    ref_schema: Option<String>,
    ref_table: Option<String>,
    ref_columns: Option<Vec<String>>,
    on_delete: Option<String>,
    on_update: Option<String>,
    expression: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PgIndex {
    name: String,
    unique: bool,
    method: Option<String>,
    predicate: Option<String>,
    columns: Vec<Option<String>>,
}

#[derive(Debug, Deserialize)]
struct PgEnum {
    schema: String,
    name: String,
    values: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct PgComposite {
    schema: String,
    name: String,
    fields: Vec<PgField>,
}

#[derive(Debug, Deserialize)]
struct PgField {
    name: String,
    data_type: String,
}

#[derive(Debug, Deserialize)]
struct PgUnrepresented {
    kind: String,
    schema: String,
    name: String,
    table_schema: Option<String>,
    table_name: Option<String>,
    detail: Option<String>,
}

/// `pg_constraint.confdeltype` / `confupdtype` codes.
fn fk_action(code: Option<&str>) -> FkAction {
    match code {
        Some("r") => FkAction::Restrict,
        Some("c") => FkAction::Cascade,
        Some("n") => FkAction::SetNull,
        Some("d") => FkAction::SetDefault,
        _ => FkAction::NoAction,
    }
}

/// Parse the catalog document into a (not yet normalized) model.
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
                nullable: !c.not_null,
                default: c.default,
                identity: match c.identity.as_deref() {
                    Some("a") => Some(Identity::Always),
                    Some("d") => Some(Identity::ByDefault),
                    _ => None,
                },
                generated: c.generated,
                comment: c.comment,
            });
        }
        for con in t.constraints {
            match con.contype.as_str() {
                "p" => {
                    table.primary_key = Some(PrimaryKey {
                        name: Some(con.name),
                        columns: con.columns,
                    })
                }
                "u" => table.unique_constraints.push(UniqueConstraint {
                    name: Some(con.name),
                    columns: con.columns,
                }),
                "c" => table.check_constraints.push(CheckConstraint {
                    name: Some(con.name),
                    expression: con.expression.unwrap_or_default(),
                }),
                "f" => table.foreign_keys.push(ForeignKey {
                    name: Some(con.name),
                    columns: con.columns,
                    referenced_table: QualifiedName::new(
                        con.ref_schema.unwrap_or_default(),
                        con.ref_table.unwrap_or_default(),
                    ),
                    referenced_columns: con.ref_columns.unwrap_or_default(),
                    on_delete: fk_action(con.on_delete.as_deref()),
                    on_update: fk_action(con.on_update.as_deref()),
                }),
                _ => {}
            }
        }
        for i in t.indexes {
            table.indexes.push(Index {
                name: i.name,
                columns: i
                    .columns
                    .into_iter()
                    .map(Option::unwrap_or_default)
                    .collect(),
                unique: i.unique,
                method: i.method,
                predicate: i.predicate,
            });
        }
        model.insert_table(table);
    }

    for e in doc.enums {
        model.insert_enum(EnumType {
            name: QualifiedName::new(e.schema, e.name),
            values: e.values,
        });
    }
    for c in doc.composites {
        model.insert_composite(CompositeType {
            name: QualifiedName::new(c.schema, c.name),
            fields: c
                .fields
                .into_iter()
                .map(|f| CompositeField {
                    name: f.name,
                    data_type: f.data_type,
                })
                .collect(),
        });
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

    const SAMPLE: &str = r#"{
      "schemas": ["public", "sales"],
      "tables": [
        {"schema": "public", "name": "Users", "kind": "table", "comment": "line1\nline2",
         "view_definition": null,
         "columns": [
           {"name": "id", "data_type": "bigint", "not_null": true, "default": null,
            "generated": null, "identity": "a", "comment": null},
           {"name": "total", "data_type": "numeric(12,2)", "not_null": false, "default": null,
            "generated": "(a * b)", "identity": null, "comment": "c"}
         ],
         "constraints": [
           {"name": "users_pkey", "type": "p", "columns": ["id"], "ref_schema": null,
            "ref_table": null, "ref_columns": null, "on_delete": null, "on_update": null,
            "expression": null},
           {"name": "fk2", "type": "f", "columns": ["a", "b"], "ref_schema": "sales",
            "ref_table": "items", "ref_columns": ["x", "y"], "on_delete": "c",
            "on_update": "r", "expression": null},
           {"name": "chk", "type": "c", "columns": ["total"], "ref_schema": null,
            "ref_table": null, "ref_columns": null, "on_delete": null, "on_update": null,
            "expression": "(total > 0)"}
         ],
         "indexes": [
           {"name": "i1", "unique": true, "method": "btree", "predicate": "(x IS NULL)",
            "columns": ["id", "lower(email)"]}
         ]},
        {"schema": "sales", "name": "v", "kind": "materialized_view", "comment": null,
         "view_definition": " SELECT 1;", "columns": [], "constraints": [], "indexes": []}
      ],
      "enums": [{"schema": "public", "name": "mood", "values": ["sad", "ok"]}],
      "composites": [{"schema": "public", "name": "pair",
                      "fields": [{"name": "a", "data_type": "integer"}]}],
      "unrepresented": [
        {"kind": "trigger", "schema": "public", "name": "t1", "table_schema": "public",
         "table_name": "Users", "detail": "CREATE TRIGGER ..."},
        {"kind": "function", "schema": "public", "name": "f", "table_schema": null,
         "table_name": null, "detail": "()"}
      ]
    }"#;

    #[test]
    fn maps_every_part_of_the_document() {
        let m = parse(SAMPLE).unwrap();
        let users = m.table(&QualifiedName::new("public", "Users")).unwrap();
        assert_eq!(users.comment.as_deref(), Some("line1\nline2"));
        assert_eq!(users.columns[0].identity, Some(Identity::Always));
        assert!(!users.columns[0].nullable);
        assert_eq!(users.columns[1].generated.as_deref(), Some("(a * b)"));
        assert_eq!(users.primary_key.as_ref().unwrap().columns, vec!["id"]);
        let fk = &users.foreign_keys[0];
        assert_eq!(fk.referenced_table, QualifiedName::new("sales", "items"));
        assert_eq!(fk.referenced_columns, vec!["x", "y"]);
        assert_eq!(fk.on_delete, FkAction::Cascade);
        assert_eq!(fk.on_update, FkAction::Restrict);
        assert_eq!(users.check_constraints[0].expression, "(total > 0)");
        assert_eq!(users.indexes[0].columns, vec!["id", "lower(email)"]);
        assert_eq!(users.indexes[0].predicate.as_deref(), Some("(x IS NULL)"));
        let v = m.table(&QualifiedName::new("sales", "v")).unwrap();
        assert_eq!(v.kind, TableKind::MaterializedView);
        assert_eq!(v.view_definition.as_deref(), Some("SELECT 1;"));
        assert_eq!(m.enums.len(), 1);
        assert_eq!(m.composites.len(), 1);
        assert_eq!(
            m.unrepresented_for(&QualifiedName::new("public", "Users"))
                .count(),
            1
        );
        assert!(m.schemas.contains("sales"));
    }

    #[test]
    fn rejects_garbage_without_echoing_it() {
        let err = parse("not json postgres://u:pw@h/db").unwrap_err();
        assert!(!err.0.contains("pw@"), "{}", err.0);
        assert!(parse("").is_err());
        assert!(parse(r#"{"schemas": []}"#).is_err());
    }
}
