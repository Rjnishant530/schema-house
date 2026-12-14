//! Shared builders for the sh-lint integration tests.
#![allow(dead_code)]

use sh_model::{
    Column, ForeignKey, Index, PrimaryKey, QualifiedName, SchemaModel, Table, TableKind,
    UniqueConstraint,
};

pub fn qn(schema: &str, name: &str) -> QualifiedName {
    QualifiedName::new(schema, name)
}

/// `public.<name>` with one `text` column per name in `cols`.
pub fn table(name: &str, cols: &[&str]) -> Table {
    let mut t = Table::new(qn("public", name));
    t.columns = cols.iter().map(|c| Column::new(*c, "text")).collect();
    t
}

/// `public.<name>` with `(column, type)` columns.
pub fn typed(name: &str, cols: &[(&str, &str)]) -> Table {
    let mut t = Table::new(qn("public", name));
    t.columns = cols.iter().map(|(c, ty)| Column::new(*c, *ty)).collect();
    t
}

pub fn view(name: &str) -> Table {
    let mut t = table(name, &["id"]);
    t.kind = TableKind::View;
    t
}

pub fn with_pk(mut t: Table, cols: &[&str]) -> Table {
    t.primary_key = Some(PrimaryKey {
        name: None,
        columns: strings(cols),
    });
    t
}

pub fn with_unique(mut t: Table, cols: &[&str]) -> Table {
    t.unique_constraints.push(UniqueConstraint {
        name: None,
        columns: strings(cols),
    });
    t
}

/// A foreign key from `cols` to `public.<to>` (`ref_cols`).
pub fn with_fk(mut t: Table, cols: &[&str], to: &str, ref_cols: &[&str]) -> Table {
    t.foreign_keys.push(ForeignKey {
        name: None,
        columns: strings(cols),
        referenced_table: qn("public", to),
        referenced_columns: strings(ref_cols),
        on_delete: Default::default(),
        on_update: Default::default(),
    });
    t
}

pub fn index(name: &str, cols: &[&str]) -> Index {
    Index {
        name: name.into(),
        columns: strings(cols),
        unique: false,
        method: None,
        predicate: None,
    }
}

pub fn with_index(mut t: Table, ix: Index) -> Table {
    t.indexes.push(ix);
    t
}

pub fn model(tables: Vec<Table>) -> SchemaModel {
    let mut m = SchemaModel::new();
    for t in tables {
        m.insert_table(t);
    }
    m
}

pub fn strings(cols: &[&str]) -> Vec<String> {
    cols.iter().map(|c| (*c).to_owned()).collect()
}

pub fn golden_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(name)
}

/// Compares `actual` with a golden file. With `SH_UPDATE_GOLDEN=1` the
/// golden is (re)written instead.
pub fn assert_golden(name: &str, actual: &str) {
    let path = golden_path(name);
    if std::env::var_os("SH_UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("missing golden {}: {e}", path.display()))
        .replace("\r\n", "\n");
    assert!(
        expected == actual,
        "golden {name} differs.\n--- expected ---\n{expected}\n--- actual ---\n{actual}"
    );
}
