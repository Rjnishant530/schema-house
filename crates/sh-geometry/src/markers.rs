//! Cardinality markers derived from foreign-key nullability and uniqueness.
//!
//! Mapping (`fk_cardinality`):
//!
//! | End | Condition | Marker |
//! |---|---|---|
//! | target (referenced table) | every FK column is NOT NULL (or in the PK) | [`Cardinality::ExactlyOne`] |
//! | target | any FK column nullable, or not found in the table | [`Cardinality::ZeroOrOne`] |
//! | source (referencing table) | some unique key ⊆ FK columns (PK, unique constraint, or non-partial unique index) | [`Cardinality::ZeroOrOne`] (one-to-one) |
//! | source | otherwise | [`Cardinality::Many`] |
//!
//! The source end of a one-to-one is `ZeroOrOne` because a referenced row need not be
//! referenced at all; for the same reason a schema can never prove "at least one", so
//! `Many` is drawn as a plain crow's foot. `ZeroOrMany` is never produced by
//! [`fk_cardinality`]; it exists for legends and future explicit overrides.

use sh_model::{ForeignKey, Table};

/// The marker drawn at one end of a relationship line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cardinality {
    /// `||` — exactly one.
    ExactlyOne,
    /// `o|` — zero or one.
    ZeroOrOne,
    /// Crow's foot — many.
    Many,
    /// `o<` — zero or many.
    ZeroOrMany,
}

impl Cardinality {
    pub fn is_one(self) -> bool {
        matches!(self, Cardinality::ExactlyOne | Cardinality::ZeroOrOne)
    }

    pub fn is_many(self) -> bool {
        !self.is_one()
    }

    /// Has the "zero" (optional) circle.
    pub fn is_optional(self) -> bool {
        matches!(self, Cardinality::ZeroOrOne | Cardinality::ZeroOrMany)
    }
}

/// Markers for both ends of one foreign key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FkCardinality {
    /// At the referencing (child) table.
    pub source: Cardinality,
    /// At the referenced (parent) table.
    pub target: Cardinality,
}

/// Cardinality of `fk`, which must belong to `table` (the referencing table).
pub fn fk_cardinality(table: &Table, fk: &ForeignKey) -> FkCardinality {
    let nullable = fk.columns.is_empty()
        || fk.columns.iter().any(|name| {
            !table.is_primary_key_column(name) && table.column(name).is_none_or(|c| c.nullable)
        });
    let target = if nullable {
        Cardinality::ZeroOrOne
    } else {
        Cardinality::ExactlyOne
    };
    let source = if fk_columns_unique(table, fk) {
        Cardinality::ZeroOrOne
    } else {
        Cardinality::Many
    };
    FkCardinality { source, target }
}

/// True if some unique key of `table` is a non-empty subset of the FK columns: then no
/// two rows can share the same FK value tuple.
fn fk_columns_unique(table: &Table, fk: &ForeignKey) -> bool {
    let covered = |key: &[String]| !key.is_empty() && key.iter().all(|k| fk.columns.contains(k));
    table
        .primary_key
        .as_ref()
        .is_some_and(|pk| covered(&pk.columns))
        || table.unique_constraints.iter().any(|u| covered(&u.columns))
        || table
            .indexes
            .iter()
            .any(|ix| ix.unique && ix.predicate.is_none() && covered(&ix.columns))
}
