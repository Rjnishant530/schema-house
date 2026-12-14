//! Map the output of `mysql.sql` / `mariadb.sql` onto a [`SchemaModel`].
//!
//! MySQL and MariaDB have no schema level inside the fixed throwaway
//! database, so every name uses an empty schema component (KTD8).

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use sh_model::{
    CheckConstraint, Column, FkAction, ForeignKey, Identity, Index, PrimaryKey, QualifiedName,
    SchemaModel, Table, TableKind, UniqueConstraint, UnrepresentedObject,
};

use super::{CatalogError, non_empty, parse_json};

/// Which server produced the document (their INFORMATION_SCHEMA differs in
/// details such as `COLUMN_DEFAULT` quoting).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    MySql,
    MariaDb,
}

#[derive(Debug, Deserialize)]
struct Doc {
    tables: Vec<MyTable>,
    columns: Vec<MyColumn>,
    constraints: Vec<MyConstraint>,
    key_columns: Vec<MyKeyColumn>,
    referential: Vec<MyReferential>,
    checks: Vec<MyCheck>,
    index_columns: Vec<MyIndexColumn>,
    views: Vec<MyView>,
    triggers: Vec<MyTrigger>,
    routines: Vec<MyRoutine>,
    events: Vec<MyEvent>,
}

#[derive(Debug, Deserialize)]
struct MyTable {
    name: String,
    #[serde(rename = "type")]
    table_type: String,
    comment: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MyColumn {
    table: String,
    name: String,
    position: u64,
    data_type: String,
    nullable: String,
    default: Option<String>,
    extra: Option<String>,
    generation: Option<String>,
    comment: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MyConstraint {
    table: String,
    name: String,
    #[serde(rename = "type")]
    constraint_type: String,
}

#[derive(Debug, Deserialize)]
struct MyKeyColumn {
    table: String,
    constraint: String,
    column: String,
    position: u64,
    ref_table: Option<String>,
    ref_column: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MyReferential {
    table: String,
    name: String,
    ref_table: Option<String>,
    update_rule: Option<String>,
    delete_rule: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MyCheck {
    table: String,
    name: String,
    clause: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MyIndexColumn {
    table: String,
    name: String,
    position: u64,
    column: Option<String>,
    expression: Option<String>,
    sub_part: Option<u64>,
    non_unique: i64,
    index_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MyView {
    name: String,
    definition: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MyTrigger {
    name: String,
    table: String,
    timing: Option<String>,
    event: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MyRoutine {
    name: String,
    #[serde(rename = "type")]
    routine_type: String,
}

#[derive(Debug, Deserialize)]
struct MyEvent {
    name: String,
}

fn fk_action(rule: Option<&str>) -> FkAction {
    rule.map_or(FkAction::NoAction, FkAction::from_rule)
}

/// Parse the catalog document into a (not yet normalized) model.
pub fn parse(json: &str, flavor: Flavor) -> Result<SchemaModel, CatalogError> {
    let doc: Doc = parse_json(json)?;
    let mut model = SchemaModel::new();
    model.schemas.insert(String::new());

    let views: BTreeMap<&str, Option<&str>> = doc
        .views
        .iter()
        .map(|v| (v.name.as_str(), v.definition.as_deref()))
        .collect();

    let mut tables: BTreeMap<String, Table> = BTreeMap::new();
    for t in &doc.tables {
        match t.table_type.as_str() {
            "SEQUENCE" => {
                model.unrepresented.push(UnrepresentedObject {
                    kind: "sequence".into(),
                    schema: String::new(),
                    name: t.name.clone(),
                    table: None,
                    detail: None,
                });
                continue;
            }
            "BASE TABLE" | "SYSTEM VERSIONED" | "VIEW" => {}
            _ => continue,
        }
        let is_view = t.table_type == "VIEW";
        let mut table = Table::new(QualifiedName::unqualified(&t.name));
        if is_view {
            table.kind = TableKind::View;
            table.view_definition = views
                .get(t.name.as_str())
                .copied()
                .flatten()
                .map(str::to_string);
        } else {
            table.comment = non_empty(t.comment.clone());
        }
        tables.insert(t.name.clone(), table);
    }

    let mut columns: Vec<&MyColumn> = doc.columns.iter().collect();
    columns.sort_by(|a, b| (&a.table, a.position).cmp(&(&b.table, b.position)));
    for c in columns {
        let Some(table) = tables.get_mut(&c.table) else {
            continue;
        };
        let extra = c.extra.as_deref().unwrap_or_default().to_ascii_lowercase();
        let generated = non_empty(c.generation.clone());
        let mut default = c.default.clone();
        if flavor == Flavor::MariaDb && default.as_deref() == Some("NULL") {
            // MariaDB spells "no default / DEFAULT NULL" as the text NULL;
            // string literals arrive quoted ('NULL'), so this is unambiguous.
            default = None;
        }
        if generated.is_some() {
            default = None;
        }
        table.columns.push(Column {
            name: c.name.clone(),
            data_type: c.data_type.clone(),
            nullable: c.nullable.eq_ignore_ascii_case("YES"),
            default,
            identity: extra
                .contains("auto_increment")
                .then_some(Identity::AutoIncrement),
            generated,
            comment: non_empty(c.comment.clone()),
        });
    }

    // Key columns per (table, constraint), ordered by position.
    let mut keys: BTreeMap<(&str, &str), Vec<&MyKeyColumn>> = BTreeMap::new();
    for k in &doc.key_columns {
        keys.entry((k.table.as_str(), k.constraint.as_str()))
            .or_default()
            .push(k);
    }
    for list in keys.values_mut() {
        list.sort_by_key(|k| k.position);
    }
    let key_names = |table: &str, name: &str| -> Vec<String> {
        keys.get(&(table, name))
            .map(|l| l.iter().map(|k| k.column.clone()).collect())
            .unwrap_or_default()
    };
    let referential: BTreeMap<(&str, &str), &MyReferential> = doc
        .referential
        .iter()
        .map(|r| ((r.table.as_str(), r.name.as_str()), r))
        .collect();

    let mut unique_names: BTreeSet<(String, String)> = BTreeSet::new();
    for con in &doc.constraints {
        let Some(table) = tables.get_mut(&con.table) else {
            continue;
        };
        match con.constraint_type.as_str() {
            "PRIMARY KEY" => {
                table.primary_key = Some(PrimaryKey {
                    name: None, // always `PRIMARY`
                    columns: key_names(&con.table, &con.name),
                });
            }
            "UNIQUE" => {
                unique_names.insert((con.table.clone(), con.name.clone()));
                table.unique_constraints.push(UniqueConstraint {
                    name: Some(con.name.clone()),
                    columns: key_names(&con.table, &con.name),
                });
            }
            "FOREIGN KEY" => {
                let cols = keys
                    .get(&(con.table.as_str(), con.name.as_str()))
                    .cloned()
                    .unwrap_or_default();
                let rc = referential.get(&(con.table.as_str(), con.name.as_str()));
                let ref_table = cols
                    .iter()
                    .find_map(|k| k.ref_table.clone())
                    .or_else(|| rc.and_then(|r| r.ref_table.clone()))
                    .unwrap_or_default();
                table.foreign_keys.push(ForeignKey {
                    name: Some(con.name.clone()),
                    columns: cols.iter().map(|k| k.column.clone()).collect(),
                    referenced_table: QualifiedName::unqualified(&ref_table),
                    referenced_columns: cols
                        .iter()
                        .map(|k| k.ref_column.clone().unwrap_or_default())
                        .collect(),
                    on_delete: fk_action(rc.and_then(|r| r.delete_rule.as_deref())),
                    on_update: fk_action(rc.and_then(|r| r.update_rule.as_deref())),
                });
            }
            _ => {}
        }
    }
    for chk in &doc.checks {
        if let Some(table) = tables.get_mut(&chk.table) {
            table.check_constraints.push(CheckConstraint {
                name: Some(chk.name.clone()),
                expression: chk.clause.clone().unwrap_or_default(),
            });
        }
    }

    // Indexes, excluding PRIMARY and those backing UNIQUE constraints.
    let mut index_cols: BTreeMap<(&str, &str), Vec<&MyIndexColumn>> = BTreeMap::new();
    for ic in &doc.index_columns {
        index_cols
            .entry((ic.table.as_str(), ic.name.as_str()))
            .or_default()
            .push(ic);
    }
    for ((tname, iname), mut cols) in index_cols {
        if iname == "PRIMARY" || unique_names.contains(&(tname.to_string(), iname.to_string())) {
            continue;
        }
        let Some(table) = tables.get_mut(tname) else {
            continue;
        };
        cols.sort_by_key(|c| c.position);
        let first = cols[0];
        table.indexes.push(Index {
            name: iname.to_string(),
            columns: cols
                .iter()
                .map(|c| match (&c.column, &c.expression) {
                    (Some(col), _) => match c.sub_part {
                        Some(n) => format!("{col}({n})"),
                        None => col.clone(),
                    },
                    (None, Some(expr)) => expr.clone(),
                    (None, None) => String::new(),
                })
                .collect(),
            unique: first.non_unique == 0,
            method: first.index_type.clone(),
            predicate: None,
        });
    }

    for table in tables.into_values() {
        model.insert_table(table);
    }

    for t in &doc.triggers {
        let detail = match (&t.timing, &t.event) {
            (Some(a), Some(b)) => Some(format!("{a} {b}")),
            _ => None,
        };
        model.unrepresented.push(UnrepresentedObject {
            kind: "trigger".into(),
            schema: String::new(),
            name: t.name.clone(),
            table: Some(QualifiedName::unqualified(&t.table)),
            detail,
        });
    }
    for r in &doc.routines {
        model.unrepresented.push(UnrepresentedObject {
            kind: r.routine_type.to_ascii_lowercase(),
            schema: String::new(),
            name: r.name.clone(),
            table: None,
            detail: None,
        });
    }
    for e in &doc.events {
        model.unrepresented.push(UnrepresentedObject {
            kind: "event".into(),
            schema: String::new(),
            name: e.name.clone(),
            table: None,
            detail: None,
        });
    }
    Ok(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"tables":[
        {"name":"products","type":"BASE TABLE","comment":"Things\nwe sell"},
        {"name":"v","type":"VIEW","comment":"VIEW"},
        {"name":"s1","type":"SEQUENCE","comment":""}],
      "columns":[
        {"table":"products","name":"name","position":2,"data_type":"varchar(200)","nullable":"NO",
         "default":"NULL","extra":"","generation":"","comment":"multi\nline"},
        {"table":"products","name":"id","position":1,"data_type":"int","nullable":"NO",
         "default":null,"extra":"auto_increment","generation":null,"comment":""},
        {"table":"products","name":"total","position":3,"data_type":"int","nullable":"YES",
         "default":null,"extra":"STORED GENERATED","generation":"(`a` * `b`)","comment":""}],
      "constraints":[
        {"table":"products","name":"PRIMARY","type":"PRIMARY KEY"},
        {"table":"products","name":"sku_u","type":"UNIQUE"},
        {"table":"products","name":"cat_fk","type":"FOREIGN KEY"},
        {"table":"products","name":"price_ck","type":"CHECK"}],
      "key_columns":[
        {"table":"products","constraint":"PRIMARY","column":"id","position":1,"ref_table":null,"ref_column":null},
        {"table":"products","constraint":"cat_fk","column":"b","position":2,"ref_table":"cats","ref_column":"y"},
        {"table":"products","constraint":"cat_fk","column":"a","position":1,"ref_table":"cats","ref_column":"x"},
        {"table":"products","constraint":"sku_u","column":"sku","position":1,"ref_table":null,"ref_column":null}],
      "referential":[{"table":"products","name":"cat_fk","ref_table":"cats","update_rule":"CASCADE","delete_rule":"SET NULL"}],
      "checks":[{"table":"products","name":"price_ck","clause":"(`price` >= 0)"}],
      "index_columns":[
        {"table":"products","name":"PRIMARY","position":1,"column":"id","expression":null,"sub_part":null,"non_unique":0,"index_type":"BTREE"},
        {"table":"products","name":"sku_u","position":1,"column":"sku","expression":null,"sub_part":null,"non_unique":0,"index_type":"BTREE"},
        {"table":"products","name":"name_idx","position":1,"column":"name","expression":null,"sub_part":40,"non_unique":1,"index_type":"BTREE"},
        {"table":"products","name":"fn_idx","position":1,"column":null,"expression":"lower(`name`)","sub_part":null,"non_unique":1,"index_type":"BTREE"}],
      "views":[{"name":"v","definition":"select 1"}],
      "triggers":[{"name":"t1","table":"products","timing":"BEFORE","event":"UPDATE"}],
      "routines":[{"name":"p1","type":"PROCEDURE"}],
      "events":[]}"#;

    #[test]
    fn maps_mysql_document() {
        let m = parse(SAMPLE, Flavor::MariaDb).unwrap();
        let p = m.table(&QualifiedName::unqualified("products")).unwrap();
        assert_eq!(p.comment.as_deref(), Some("Things\nwe sell"));
        let names: Vec<_> = p.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["id", "name", "total"]);
        assert_eq!(p.columns[0].identity, Some(Identity::AutoIncrement));
        assert_eq!(p.columns[1].default, None, "MariaDB NULL default");
        assert_eq!(p.columns[1].comment.as_deref(), Some("multi\nline"));
        assert_eq!(p.columns[2].generated.as_deref(), Some("(`a` * `b`)"));
        assert_eq!(p.primary_key.as_ref().unwrap().columns, vec!["id"]);
        assert_eq!(p.unique_constraints[0].columns, vec!["sku"]);
        let fk = &p.foreign_keys[0];
        assert_eq!(fk.columns, vec!["a", "b"]);
        assert_eq!(fk.referenced_columns, vec!["x", "y"]);
        assert_eq!(fk.on_delete, FkAction::SetNull);
        assert_eq!(fk.on_update, FkAction::Cascade);
        assert_eq!(p.check_constraints[0].expression, "(`price` >= 0)");
        let idx: Vec<_> = p.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(idx, vec!["fn_idx", "name_idx"]);
        assert_eq!(p.indexes[1].columns, vec!["name(40)"]);
        assert_eq!(p.indexes[0].columns, vec!["lower(`name`)"]);
        let v = m.table(&QualifiedName::unqualified("v")).unwrap();
        assert_eq!(v.kind, TableKind::View);
        assert_eq!(v.comment, None);
        assert_eq!(v.view_definition.as_deref(), Some("select 1"));
        let kinds: Vec<_> = m.unrepresented.iter().map(|u| u.kind.as_str()).collect();
        assert_eq!(kinds, vec!["sequence", "trigger", "procedure"]);
        assert_eq!(m.schemas, BTreeSet::from([String::new()]));
    }

    #[test]
    fn mysql_keeps_null_text_default() {
        let m = parse(SAMPLE, Flavor::MySql).unwrap();
        let p = m.table(&QualifiedName::unqualified("products")).unwrap();
        assert_eq!(p.columns[1].default.as_deref(), Some("NULL"));
    }
}
