//! Map the output of `cockroach.sql` onto a [`SchemaModel`].
//!
//! `cockroach.sql` emits the same document shape as `postgres.sql`, so the
//! PostgreSQL mapper does the work.

use sh_model::SchemaModel;

use super::CatalogError;

/// Parse the catalog document into a (not yet normalized) model.
pub fn parse(json: &str) -> Result<SchemaModel, CatalogError> {
    super::postgres::parse(json)
}
