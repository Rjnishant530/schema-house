//! The dialect-neutral schema model produced by introspection (R8) and by
//! parse-only DDL import.
//!
//! Ordering rules (so the snapshot is byte-stable):
//! - tables, enums and composite types are keyed by [`QualifiedName`] in
//!   `BTreeMap`s and serialized as lists in key order;
//! - columns, enum values, composite fields and every column list inside a
//!   key or index keep their meaningful (ordinal) order;
//! - lists with no inherent order (foreign keys, unique and check
//!   constraints, indexes, unrepresented objects) are sorted by
//!   [`SchemaModel::normalize`], which the snapshot writer always applies.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::ident::QualifiedName;

/// The whole introspected schema.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaModel {
    /// Schema names present (exact spelling). Empty or `{""}` for schemaless
    /// dialects.
    #[serde(default)]
    pub schemas: BTreeSet<String>,
    /// Tables and views. Serialized as a list ordered by name.
    #[serde(default, with = "keyed_list")]
    pub tables: BTreeMap<QualifiedName, Table>,
    /// Enum types (PostgreSQL / CockroachDB `CREATE TYPE ... AS ENUM`).
    #[serde(
        default,
        with = "keyed_list",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub enums: BTreeMap<QualifiedName, EnumType>,
    /// Composite / user-defined record types.
    #[serde(
        default,
        with = "keyed_list",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub composites: BTreeMap<QualifiedName, CompositeType>,
    /// Objects the canvas cannot show, kept so they are never dropped
    /// silently (functions, triggers, partitions, engines, packages, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unrepresented: Vec<UnrepresentedObject>,
}

impl SchemaModel {
    pub fn new() -> Self {
        SchemaModel::default()
    }

    /// Looks a table or view up by exact name.
    pub fn table(&self, name: &QualifiedName) -> Option<&Table> {
        self.tables.get(name)
    }

    pub fn table_mut(&mut self, name: &QualifiedName) -> Option<&mut Table> {
        self.tables.get_mut(name)
    }

    /// Inserts a table under its own `name` (adding its schema to
    /// `schemas`), returning any table it replaced.
    pub fn insert_table(&mut self, table: Table) -> Option<Table> {
        self.schemas.insert(table.name.schema.clone());
        self.tables.insert(table.name.clone(), table)
    }

    pub fn insert_enum(&mut self, ty: EnumType) -> Option<EnumType> {
        self.enums.insert(ty.name.clone(), ty)
    }

    pub fn insert_composite(&mut self, ty: CompositeType) -> Option<CompositeType> {
        self.composites.insert(ty.name.clone(), ty)
    }

    /// Unrepresented objects attached to `table` (for the detail panel).
    pub fn unrepresented_for<'a>(
        &'a self,
        table: &'a QualifiedName,
    ) -> impl Iterator<Item = &'a UnrepresentedObject> + 'a {
        self.unrepresented
            .iter()
            .filter(move |o| o.table.as_ref() == Some(table))
    }

    /// Sorts every order-insensitive list into canonical order. Idempotent.
    pub fn normalize(&mut self) {
        for table in self.tables.values_mut() {
            table.normalize();
        }
        self.unrepresented.sort();
        self.unrepresented.dedup();
    }

    /// A normalized copy.
    pub fn normalized(&self) -> SchemaModel {
        let mut copy = self.clone();
        copy.normalize();
        copy
    }
}

/// Whether a [`Table`] is a base table or a view.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TableKind {
    #[default]
    Table,
    View,
    MaterializedView,
}

/// A table or view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    pub name: QualifiedName,
    #[serde(default)]
    pub kind: TableKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Columns in ordinal order.
    #[serde(default)]
    pub columns: Vec<Column>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_key: Option<PrimaryKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreign_keys: Vec<ForeignKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unique_constraints: Vec<UniqueConstraint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub check_constraints: Vec<CheckConstraint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<Index>,
    /// The view's defining query as the database reports it (views only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_definition: Option<String>,
}

impl Table {
    /// An empty base table.
    pub fn new(name: QualifiedName) -> Self {
        Table {
            name,
            kind: TableKind::Table,
            comment: None,
            columns: Vec::new(),
            primary_key: None,
            foreign_keys: Vec::new(),
            unique_constraints: Vec::new(),
            check_constraints: Vec::new(),
            indexes: Vec::new(),
            view_definition: None,
        }
    }

    pub fn is_view(&self) -> bool {
        matches!(self.kind, TableKind::View | TableKind::MaterializedView)
    }

    /// Looks a column up by exact name.
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }

    /// Whether `column` is part of the primary key.
    pub fn is_primary_key_column(&self, column: &str) -> bool {
        self.primary_key
            .as_ref()
            .is_some_and(|pk| pk.columns.iter().any(|c| c == column))
    }

    /// Sorts order-insensitive lists. Columns keep their ordinal order.
    pub fn normalize(&mut self) {
        self.foreign_keys.sort();
        self.foreign_keys.dedup();
        self.unique_constraints.sort();
        self.unique_constraints.dedup();
        self.check_constraints.sort();
        self.check_constraints.dedup();
        self.indexes.sort();
        self.indexes.dedup();
    }
}

/// A column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Column {
    pub name: String,
    /// The type exactly as the dialect spells it (`character varying(255)`,
    /// `int(11) unsigned`, `Nullable(String)`, ...).
    pub data_type: String,
    pub nullable: bool,
    /// Default expression as the database reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    /// Generation expression of a computed / generated column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

impl Column {
    /// A nullable column with no default, identity or comment.
    pub fn new(name: impl Into<String>, data_type: impl Into<String>) -> Self {
        Column {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            default: None,
            identity: None,
            generated: None,
            comment: None,
        }
    }
}

/// How a column is auto-numbered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Identity {
    /// `GENERATED ALWAYS AS IDENTITY`.
    Always,
    /// `GENERATED BY DEFAULT AS IDENTITY`, SQL Server `IDENTITY`.
    ByDefault,
    /// MySQL / MariaDB `AUTO_INCREMENT`, SQLite `AUTOINCREMENT`.
    AutoIncrement,
}

/// A primary key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrimaryKey {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Key columns in key order.
    pub columns: Vec<String>,
}

/// Referential action of a foreign key.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum FkAction {
    #[default]
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

impl FkAction {
    /// Map a catalog's referential rule text (`CASCADE`, `SET NULL`,
    /// `SET DEFAULT`, `RESTRICT`; case-insensitive) to an action. Anything
    /// else, including `NO ACTION`, is [`FkAction::NoAction`].
    pub fn from_rule(rule: &str) -> FkAction {
        match rule.to_ascii_uppercase().as_str() {
            "CASCADE" => FkAction::Cascade,
            "SET NULL" => FkAction::SetNull,
            "SET DEFAULT" => FkAction::SetDefault,
            "RESTRICT" => FkAction::Restrict,
            _ => FkAction::NoAction,
        }
    }
}

/// A (possibly multi-column) foreign key. `columns[i]` references
/// `referenced_columns[i]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForeignKey {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub referenced_table: QualifiedName,
    pub referenced_columns: Vec<String>,
    #[serde(default)]
    pub on_delete: FkAction,
    #[serde(default)]
    pub on_update: FkAction,
}

/// A unique constraint (as opposed to a unique index, see [`Index`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UniqueConstraint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub columns: Vec<String>,
}

/// A check constraint.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckConstraint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The check expression as the database reports it.
    pub expression: String,
}

/// An index.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub name: String,
    /// Indexed columns or expressions, in index order, as the database
    /// spells them (e.g. `email`, `lower(email)`, `created_at DESC`).
    pub columns: Vec<String>,
    #[serde(default)]
    pub unique: bool,
    /// Access method (`btree`, `gin`, `hash`, ...), when the dialect has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Partial-index predicate (`WHERE ...`), when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicate: Option<String>,
}

/// An enum type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumType {
    pub name: QualifiedName,
    /// Labels in declaration order.
    pub values: Vec<String>,
}

/// A composite (record) type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositeType {
    pub name: QualifiedName,
    /// Fields in declaration order.
    pub fields: Vec<CompositeField>,
}

/// One field of a [`CompositeType`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositeField {
    pub name: String,
    pub data_type: String,
}

/// A database object the diagram cannot draw, listed instead of dropped.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnrepresentedObject {
    /// Free-form lowercase kind: `function`, `trigger`, `sequence`,
    /// `partition`, `engine`, `package`, ...
    pub kind: String,
    pub schema: String,
    pub name: String,
    /// The table this object belongs to, if any (trigger, engine, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<QualifiedName>,
    /// Short human-readable detail (signature, engine clause, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Values that carry their own map key.
pub(crate) trait Keyed {
    fn key(&self) -> &QualifiedName;
    const WHAT: &'static str;
}

impl Keyed for Table {
    fn key(&self) -> &QualifiedName {
        &self.name
    }
    const WHAT: &'static str = "table";
}

impl Keyed for EnumType {
    fn key(&self) -> &QualifiedName {
        &self.name
    }
    const WHAT: &'static str = "enum";
}

impl Keyed for CompositeType {
    fn key(&self) -> &QualifiedName {
        &self.name
    }
    const WHAT: &'static str = "composite type";
}

/// Serializes `BTreeMap<QualifiedName, T>` as a list of `T` in key order
/// (JSON objects cannot have struct keys), rejecting duplicates on load.
mod keyed_list {
    use std::collections::BTreeMap;

    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::Keyed;
    use crate::ident::QualifiedName;

    pub fn serialize<T, S>(map: &BTreeMap<QualifiedName, T>, ser: S) -> Result<S::Ok, S::Error>
    where
        T: Serialize,
        S: Serializer,
    {
        ser.collect_seq(map.values())
    }

    pub fn deserialize<'de, T, D>(de: D) -> Result<BTreeMap<QualifiedName, T>, D::Error>
    where
        T: Deserialize<'de> + Keyed,
        D: Deserializer<'de>,
    {
        let items = Vec::<T>::deserialize(de)?;
        let mut map = BTreeMap::new();
        for item in items {
            let key = item.key().clone();
            if map.contains_key(&key) {
                return Err(D::Error::custom(format!(
                    "duplicate {} {}",
                    T::WHAT,
                    crate::limits::short(&key.to_string())
                )));
            }
            map.insert(key, item);
        }
        Ok(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fk_rules_map_case_insensitively_and_default_to_no_action() {
        assert_eq!(FkAction::from_rule("CASCADE"), FkAction::Cascade);
        assert_eq!(FkAction::from_rule("set null"), FkAction::SetNull);
        assert_eq!(FkAction::from_rule("Set Default"), FkAction::SetDefault);
        assert_eq!(FkAction::from_rule("restrict"), FkAction::Restrict);
        assert_eq!(FkAction::from_rule("NO ACTION"), FkAction::NoAction);
        assert_eq!(FkAction::from_rule(""), FkAction::NoAction);
        assert_eq!(FkAction::from_rule("SETNULL"), FkAction::NoAction);
    }
}
