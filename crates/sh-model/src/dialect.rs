//! The database dialects SchemaHouse supports (R9).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// A supported database dialect. The serde form is the stable lowercase id
/// used in `schemahouse.toml` and the snapshot (see [`Dialect::id`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dialect {
    PostgreSql,
    MySql,
    MariaDb,
    Sqlite,
    CockroachDb,
    ClickHouse,
    SqlServer,
    Oracle,
}

impl Dialect {
    /// Every dialect, in a fixed order.
    pub const ALL: [Dialect; 8] = [
        Dialect::PostgreSql,
        Dialect::MySql,
        Dialect::MariaDb,
        Dialect::Sqlite,
        Dialect::CockroachDb,
        Dialect::ClickHouse,
        Dialect::SqlServer,
        Dialect::Oracle,
    ];

    /// Stable lowercase id written to files. Never change these.
    pub const fn id(self) -> &'static str {
        match self {
            Dialect::PostgreSql => "postgresql",
            Dialect::MySql => "mysql",
            Dialect::MariaDb => "mariadb",
            Dialect::Sqlite => "sqlite",
            Dialect::CockroachDb => "cockroachdb",
            Dialect::ClickHouse => "clickhouse",
            Dialect::SqlServer => "sqlserver",
            Dialect::Oracle => "oracle",
        }
    }

    /// Product name for the UI.
    pub const fn display_name(self) -> &'static str {
        match self {
            Dialect::PostgreSql => "PostgreSQL",
            Dialect::MySql => "MySQL",
            Dialect::MariaDb => "MariaDB",
            Dialect::Sqlite => "SQLite",
            Dialect::CockroachDb => "CockroachDB",
            Dialect::ClickHouse => "ClickHouse",
            Dialect::SqlServer => "SQL Server",
            Dialect::Oracle => "Oracle",
        }
    }

    /// Whether [`crate::QualifiedName::schema`] carries a real schema for this
    /// dialect. `false` for MySQL, MariaDB, SQLite and ClickHouse, whose keys
    /// use an empty schema component (KTD8).
    pub const fn uses_schemas(self) -> bool {
        !matches!(
            self,
            Dialect::MySql | Dialect::MariaDb | Dialect::Sqlite | Dialect::ClickHouse
        )
    }

    /// PostgreSQL, or CockroachDB (which speaks PostgreSQL's SQL).
    pub const fn is_postgres_family(self) -> bool {
        matches!(self, Dialect::PostgreSql | Dialect::CockroachDb)
    }

    /// MySQL or MariaDB.
    pub const fn is_mysql_family(self) -> bool {
        matches!(self, Dialect::MySql | Dialect::MariaDb)
    }

    /// The schema unqualified names resolve to, when it is fixed by the
    /// dialect: `public` (PostgreSQL, CockroachDB), `dbo` (SQL Server), the
    /// empty string for schemaless dialects. `None` for Oracle, where it is
    /// the connecting user and therefore chosen by the engine driver.
    pub const fn default_schema(self) -> Option<&'static str> {
        match self {
            Dialect::PostgreSql | Dialect::CockroachDb => Some("public"),
            Dialect::SqlServer => Some("dbo"),
            Dialect::Oracle => None,
            Dialect::MySql | Dialect::MariaDb | Dialect::Sqlite | Dialect::ClickHouse => Some(""),
        }
    }
}

impl fmt::Display for Dialect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// Returned by [`Dialect::from_str`] for an unknown id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown dialect `{0}`")]
pub struct UnknownDialect(pub String);

impl FromStr for Dialect {
    type Err = UnknownDialect;

    /// Accepts exactly the ids from [`Dialect::id`].
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Dialect::ALL
            .into_iter()
            .find(|d| d.id() == s)
            .ok_or_else(|| UnknownDialect(s.chars().take(64).collect()))
    }
}
