//! Catalog queries (authored from vendor docs, KTD2) and the mapping of their
//! one-document JSON output onto [`sh_model::SchemaModel`].
//!
//! Each `.sql` file cites its documentation sources at the top. The mapping
//! functions are pure, so they are unit-tested without a database.

pub mod clickhouse;
pub mod cockroach;
pub mod mssql;
pub mod mysql;
pub mod oracle;
pub mod postgres;

/// PostgreSQL catalog query (one JSON document).
pub const POSTGRES_SQL: &str = include_str!("postgres.sql");
/// MySQL catalog query (one JSON document).
pub const MYSQL_SQL: &str = include_str!("mysql.sql");
/// MariaDB catalog query (same output shape as [`MYSQL_SQL`]).
pub const MARIADB_SQL: &str = include_str!("mariadb.sql");
/// CockroachDB catalog query (same output shape as [`POSTGRES_SQL`]).
pub const COCKROACH_SQL: &str = include_str!("cockroach.sql");
/// ClickHouse catalog query (`FORMAT JSON`).
pub const CLICKHOUSE_SQL: &str = include_str!("clickhouse.sql");
/// SQL Server catalog query (`FOR JSON`).
pub const MSSQL_SQL: &str = include_str!("mssql.sql");
/// Oracle catalog script for SQL*Plus (framed CLOB chunks).
pub const ORACLE_SQL: &str = include_str!("oracle.sql");

/// Error turning catalog output into a model (message redacted and capped).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("catalog output is not valid: {0}")]
pub struct CatalogError(pub String);

pub(crate) fn parse_json<'a, T: serde::Deserialize<'a>>(text: &'a str) -> Result<T, CatalogError> {
    let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if trimmed.is_empty() {
        return Err(CatalogError("the catalog query returned nothing".into()));
    }
    serde_json::from_str(trimmed).map_err(|e| {
        CatalogError(crate::error::cap_with_ellipsis(
            crate::error::redact(&e.to_string()),
            300,
        ))
    })
}

/// Empty strings mean "none" in several catalog columns.
pub(crate) fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.is_empty())
}
