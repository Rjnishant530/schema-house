//! Database hints from `.env` and compose files, without keeping secrets
//! (R6, R10, KTD17).
//!
//! Project files often hold real credentials (`DATABASE_URL=postgres://u:pw@...`).
//! This module reads them in one streaming pass, line by line, and keeps only
//! what identifies the database *kind*:
//!
//! - the **scheme** of `DATABASE_URL` (`postgres`, `mysql`, `sqlite`, ...),
//! - the value of `DBMATE_DRIVER` (a driver name such as `postgres`),
//! - the database **image** of a compose service (`postgres:16`, `mariadb:11`).
//!
//! Which settings are read depends on the tool ([`KeySet`]): dbmate's
//! [`DBMATE_KEYS`], goose's [`GOOSE_KEYS`] (`GOOSE_DRIVER` and the scheme of
//! a URL-shaped `GOOSE_DBSTRING`), golang-migrate / sqlx's
//! [`GOLANG_MIGRATE_KEYS`], Atlas's [`ATLAS_KEYS`], Diesel's [`DIESEL_KEYS`]. Driver tables map each tool's own names
//! ([`classify_driver`], [`classify_goose_driver`],
//! [`classify_golang_migrate_scheme`],
//! [`classify_prisma_provider`], [`classify_drizzle_dialect`],
//! [`classify_atlas_scheme`], [`classify_diesel_scheme`]), JDBC subprotocols ([`classify_jdbc_url`]) and
//! Atlas URLs ([`classify_atlas_url`]) to a [`DbKind`].
//!
//! Every result is a fixed, compiled-in value ([`DbKind`] holds a
//! [`Dialect`] or a `&'static str` name), so no text read from a file can end
//! up in a returned struct, a log line or an error message. Problems are
//! reported as a line number plus a fixed reason ("value not shown"). A
//! scheme that is not one dbmate knows is reported as unrecognized without
//! echoing it, because a malformed value may itself be a secret.
//!
//! Limits of the line-based compose scan (no YAML parser on purpose):
//!
//! - recognized forms are `KEY: value` (map), `- KEY=value` and
//!   `- "KEY=value"` (list) and `image: name`, one per line;
//! - flow mappings (`environment: { DATABASE_URL: ... }`), block scalars
//!   (`DATABASE_URL: >-`) and multi-line quoted values are not read;
//! - `${VAR:-default}` / `${VAR-default}` use the default's scheme; other
//!   interpolations (`${VAR}`, `$VAR`) are skipped silently;
//! - YAML anchors, merges and `extends` are not followed;
//! - a tab in a line's indentation (invalid YAML) and an unterminated quote
//!   on a recognized line are reported as problems.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use sh_model::Dialect;

use crate::error::AdapterError;
use crate::paths::{MAX_PROJECT_FILE_BYTES, SourceFolder};

/// The variable holding dbmate's database URL.
pub const DATABASE_URL_KEY: &str = "DATABASE_URL";

/// The variable overriding dbmate's driver (instead of the URL scheme).
pub const DBMATE_DRIVER_KEY: &str = "DBMATE_DRIVER";

/// goose's driver variable (`postgres`, `mysql`, `sqlite3`, ...).
pub const GOOSE_DRIVER_KEY: &str = "GOOSE_DRIVER";

/// goose's connection string variable. Only the scheme of a URL-shaped
/// value is read; key-value DSNs (`user=... dbname=...`) are skipped.
pub const GOOSE_DBSTRING_KEY: &str = "GOOSE_DBSTRING";

/// What a driver name or URL scheme means. Holds no text from the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbKind {
    /// A database SchemaHouse supports.
    Supported(Dialect),
    /// A database the tool supports but SchemaHouse does not; the product
    /// name.
    Unsupported(&'static str),
    /// Not a driver or scheme the tool knows. The value is not kept.
    Unrecognized,
}

/// Which setting a [`Finding`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKey {
    /// `DBMATE_DRIVER`.
    DbmateDriver,
    /// `DATABASE_URL` (its scheme only).
    DatabaseUrl,
    /// `GOOSE_DRIVER`.
    GooseDriver,
    /// `GOOSE_DBSTRING` (the scheme of a URL-shaped value only).
    GooseDbString,
    /// `DATABASE_URL` as sqlx reads it for golang-migrate / sqlx up/down
    /// folders (its scheme only, classified by
    /// [`classify_golang_migrate_scheme`]).
    MigrateDatabaseUrl,
    /// `DATABASE_URL` as an Atlas project's convention (its scheme only,
    /// classified by [`classify_atlas_scheme`]).
    AtlasDatabaseUrl,
    /// `DATABASE_URL` as Diesel reads it: the scheme of a server URL, and
    /// any other value is a SQLite file ([`classify_diesel_scheme`]).
    DieselDatabaseUrl,
}

impl SettingKey {
    pub const fn name(self) -> &'static str {
        match self {
            SettingKey::DbmateDriver => DBMATE_DRIVER_KEY,
            SettingKey::DatabaseUrl
            | SettingKey::MigrateDatabaseUrl
            | SettingKey::AtlasDatabaseUrl
            | SettingKey::DieselDatabaseUrl => DATABASE_URL_KEY,
            SettingKey::GooseDriver => GOOSE_DRIVER_KEY,
            SettingKey::GooseDbString => GOOSE_DBSTRING_KEY,
        }
    }

    /// Whether the key names a driver (rather than holding a URL whose
    /// scheme is read).
    pub const fn is_driver(self) -> bool {
        matches!(self, SettingKey::DbmateDriver | SettingKey::GooseDriver)
    }

    /// What a driver name or scheme found under this key means.
    pub fn classify(self, token: &str) -> DbKind {
        match self {
            SettingKey::DbmateDriver | SettingKey::DatabaseUrl => classify_driver(token),
            SettingKey::GooseDriver | SettingKey::GooseDbString => classify_goose_driver(token),
            SettingKey::MigrateDatabaseUrl => classify_golang_migrate_scheme(token),
            SettingKey::AtlasDatabaseUrl => classify_atlas_scheme(token),
            SettingKey::DieselDatabaseUrl => classify_diesel_scheme(token),
        }
    }
}

/// The settings one tool reads from `.env` and compose files.
pub type KeySet = &'static [SettingKey];

/// dbmate: `DATABASE_URL` and `DBMATE_DRIVER`.
pub const DBMATE_KEYS: KeySet = &[SettingKey::DatabaseUrl, SettingKey::DbmateDriver];

/// goose: `GOOSE_DRIVER` and `GOOSE_DBSTRING`.
pub const GOOSE_KEYS: KeySet = &[SettingKey::GooseDriver, SettingKey::GooseDbString];

/// golang-migrate / sqlx up/down folders: `DATABASE_URL` (sqlx's convention).
pub const GOLANG_MIGRATE_KEYS: KeySet = &[SettingKey::MigrateDatabaseUrl];

/// Atlas: `DATABASE_URL`, the variable `atlas.hcl` files commonly read with
/// `getenv`.
pub const ATLAS_KEYS: KeySet = &[SettingKey::AtlasDatabaseUrl];

/// Diesel: `DATABASE_URL`, which diesel_cli and `diesel_migrations` read.
pub const DIESEL_KEYS: KeySet = &[SettingKey::DieselDatabaseUrl];

/// One piece of evidence found in a file, with its 1-based line number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finding {
    /// A `DBMATE_DRIVER` or `DATABASE_URL` setting.
    Setting {
        key: SettingKey,
        kind: DbKind,
        line: usize,
    },
    /// A compose service image naming a known database.
    Image { dialect: Dialect, line: usize },
}

/// Why a line could not be read. Fixed text only, never the line itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineProblemKind {
    /// A recognized setting whose value is not a URL with a scheme.
    NotAUrl(SettingKey),
    /// A recognized line with an opening quote but no closing one.
    UnterminatedQuote,
    /// A tab in the indentation of a compose file (invalid YAML).
    TabIndentation,
}

/// A redacted problem on one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineProblem {
    /// 1-based line number.
    pub line: usize,
    pub kind: LineProblemKind,
}

impl LineProblem {
    /// A description safe to show and log: it never contains file content.
    pub fn reason(&self) -> String {
        let what = match self.kind {
            LineProblemKind::NotAUrl(key) => {
                format!("{} is not a URL with a scheme", key.name())
            }
            LineProblemKind::UnterminatedQuote => "a quoted value is never closed".to_string(),
            LineProblemKind::TabIndentation => {
                "indented with a tab, which YAML does not allow".to_string()
            }
        };
        format!("line {}: {what} (value not shown)", self.line)
    }
}

/// The result of scanning one file: findings and problems in line order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub findings: Vec<Finding>,
    pub problems: Vec<LineProblem>,
}

impl ScanReport {
    /// The effective value of `key` in a `.env` file: the last assignment
    /// wins, as in dotenv. `None` when the key is absent or only
    /// interpolated.
    pub fn last_setting(&self, key: SettingKey) -> Option<(DbKind, usize)> {
        self.findings.iter().rev().find_map(|f| match *f {
            Finding::Setting { key: k, kind, line } if k == key => Some((kind, line)),
            _ => None,
        })
    }

    /// Appends each line problem as a redacted [`AdapterError::Malformed`]
    /// naming `path`.
    pub(crate) fn push_problems(&self, path: &Path, out: &mut Vec<AdapterError>) {
        for problem in &self.problems {
            out.push(AdapterError::Malformed {
                path: path.to_path_buf(),
                reason: problem.reason(),
            });
        }
    }
}

/// Maps a dbmate driver name or URL scheme (case-insensitive) to a
/// [`DbKind`]. The names are those dbmate registers (`pkg/driver/*`):
/// `postgres`, `postgresql`, `redshift`, `spanner-postgres`, `mysql`,
/// `sqlite`, `sqlite3`, `clickhouse`, `clickhouse+http`, `clickhouse+https`,
/// `bigquery`.
pub fn classify_driver(name: &str) -> DbKind {
    const TABLE: &[(&str, DbKind)] = &[
        ("postgres", DbKind::Supported(Dialect::PostgreSql)),
        ("postgresql", DbKind::Supported(Dialect::PostgreSql)),
        ("mysql", DbKind::Supported(Dialect::MySql)),
        ("sqlite", DbKind::Supported(Dialect::Sqlite)),
        ("sqlite3", DbKind::Supported(Dialect::Sqlite)),
        ("clickhouse", DbKind::Supported(Dialect::ClickHouse)),
        ("clickhouse+http", DbKind::Supported(Dialect::ClickHouse)),
        ("clickhouse+https", DbKind::Supported(Dialect::ClickHouse)),
        ("bigquery", DbKind::Unsupported("BigQuery")),
        (
            "spanner-postgres",
            DbKind::Unsupported("Spanner (PostgreSQL interface)"),
        ),
        ("redshift", DbKind::Unsupported("Amazon Redshift")),
    ];
    lookup(TABLE, name)
}

/// Looks `name` up (case-insensitively) in a driver table.
fn lookup(table: &[(&str, DbKind)], name: &str) -> DbKind {
    table
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map_or(DbKind::Unrecognized, |(_, kind)| *kind)
}

/// Maps a goose driver name (`GOOSE_DRIVER`, the `-driver` flag) or the
/// scheme of a `GOOSE_DBSTRING` URL to a [`DbKind`]. Names are goose's
/// dialects: `postgres`/`pgx`, `mysql`, `sqlite3`/`sqlite`,
/// `mssql`/`sqlserver`/`azuresql`, `clickhouse`, `turso` (libSQL, read as
/// SQLite), and the unsupported `redshift`, `tidb`, `vertica`, `ydb` and
/// `starrocks`.
pub fn classify_goose_driver(name: &str) -> DbKind {
    const TABLE: &[(&str, DbKind)] = &[
        ("postgres", DbKind::Supported(Dialect::PostgreSql)),
        ("postgresql", DbKind::Supported(Dialect::PostgreSql)),
        ("pgx", DbKind::Supported(Dialect::PostgreSql)),
        ("mysql", DbKind::Supported(Dialect::MySql)),
        ("sqlite3", DbKind::Supported(Dialect::Sqlite)),
        ("sqlite", DbKind::Supported(Dialect::Sqlite)),
        ("turso", DbKind::Supported(Dialect::Sqlite)),
        ("mssql", DbKind::Supported(Dialect::SqlServer)),
        ("sqlserver", DbKind::Supported(Dialect::SqlServer)),
        ("azuresql", DbKind::Supported(Dialect::SqlServer)),
        ("clickhouse", DbKind::Supported(Dialect::ClickHouse)),
        ("redshift", DbKind::Unsupported("Amazon Redshift")),
        ("tidb", DbKind::Unsupported("TiDB")),
        ("vertica", DbKind::Unsupported("Vertica")),
        ("ydb", DbKind::Unsupported("YDB")),
        ("starrocks", DbKind::Unsupported("StarRocks")),
    ];
    lookup(TABLE, name)
}

/// Maps a database URL scheme as golang-migrate (its registered database
/// drivers) or sqlx (`postgres`, `mysql`, `mariadb`, `sqlite`) reads it to
/// a [`DbKind`].
pub fn classify_golang_migrate_scheme(name: &str) -> DbKind {
    const TABLE: &[(&str, DbKind)] = &[
        ("postgres", DbKind::Supported(Dialect::PostgreSql)),
        ("postgresql", DbKind::Supported(Dialect::PostgreSql)),
        ("pgx", DbKind::Supported(Dialect::PostgreSql)),
        ("pgx4", DbKind::Supported(Dialect::PostgreSql)),
        ("pgx5", DbKind::Supported(Dialect::PostgreSql)),
        ("cockroach", DbKind::Supported(Dialect::CockroachDb)),
        ("cockroachdb", DbKind::Supported(Dialect::CockroachDb)),
        ("crdb-postgres", DbKind::Supported(Dialect::CockroachDb)),
        ("mysql", DbKind::Supported(Dialect::MySql)),
        ("mariadb", DbKind::Supported(Dialect::MariaDb)),
        ("sqlite", DbKind::Supported(Dialect::Sqlite)),
        ("sqlite3", DbKind::Supported(Dialect::Sqlite)),
        ("clickhouse", DbKind::Supported(Dialect::ClickHouse)),
        ("sqlserver", DbKind::Supported(Dialect::SqlServer)),
        ("redshift", DbKind::Unsupported("Amazon Redshift")),
        ("mongodb", DbKind::Unsupported("MongoDB")),
        ("mongodb+srv", DbKind::Unsupported("MongoDB")),
        ("cassandra", DbKind::Unsupported("Cassandra")),
        ("spanner", DbKind::Unsupported("Spanner")),
        ("snowflake", DbKind::Unsupported("Snowflake")),
        ("firebird", DbKind::Unsupported("Firebird")),
        ("firebirdsql", DbKind::Unsupported("Firebird")),
        ("neo4j", DbKind::Unsupported("Neo4j")),
        ("yugabyte", DbKind::Unsupported("YugabyteDB")),
        ("yugabytedb", DbKind::Unsupported("YugabyteDB")),
        ("ysql", DbKind::Unsupported("YugabyteDB")),
        ("rqlite", DbKind::Unsupported("rqlite")),
    ];
    lookup(TABLE, name)
}

/// Maps a Prisma datasource `provider` (as in `migration_lock.toml`) to a
/// [`DbKind`]. `mongodb` is unsupported (R9).
pub fn classify_prisma_provider(name: &str) -> DbKind {
    const TABLE: &[(&str, DbKind)] = &[
        ("postgresql", DbKind::Supported(Dialect::PostgreSql)),
        ("postgres", DbKind::Supported(Dialect::PostgreSql)),
        ("mysql", DbKind::Supported(Dialect::MySql)),
        ("sqlite", DbKind::Supported(Dialect::Sqlite)),
        ("sqlserver", DbKind::Supported(Dialect::SqlServer)),
        ("cockroachdb", DbKind::Supported(Dialect::CockroachDb)),
        ("mongodb", DbKind::Unsupported("MongoDB")),
    ];
    lookup(TABLE, name)
}

/// Maps a Drizzle Kit `dialect` (journal, snapshot or config) to a
/// [`DbKind`]. `pg` is what drizzle-kit before 0.21 wrote for PostgreSQL;
/// `turso` is libSQL, read as SQLite; `singlestore` and `gel` are
/// unsupported (R9).
pub fn classify_drizzle_dialect(name: &str) -> DbKind {
    const TABLE: &[(&str, DbKind)] = &[
        ("postgresql", DbKind::Supported(Dialect::PostgreSql)),
        ("pg", DbKind::Supported(Dialect::PostgreSql)),
        ("mysql", DbKind::Supported(Dialect::MySql)),
        ("sqlite", DbKind::Supported(Dialect::Sqlite)),
        ("turso", DbKind::Supported(Dialect::Sqlite)),
        ("mssql", DbKind::Supported(Dialect::SqlServer)),
        ("cockroach", DbKind::Supported(Dialect::CockroachDb)),
        ("singlestore", DbKind::Unsupported("SingleStore")),
        ("gel", DbKind::Unsupported("Gel")),
    ];
    lookup(TABLE, name)
}

/// Maps an Atlas URL scheme (its registered drivers, checked against Atlas
/// v1.4 on 2026-12-09) to a [`DbKind`]: `postgres`/`postgresql` (and the
/// `postgis` dev image), `mysql`,
/// `maria`/`mariadb`, `sqlite`/`libsql` (read as SQLite), `sqlserver`/
/// `azuresql`, `clickhouse`/`clickhouses`, `oracle`, each also with a `+unix`, `+ws`,
/// `+wss`, `+http` or `+https` transport suffix; and the unsupported
/// `redshift`, `tidb`, `spanner`, `snowflake`, `databricks`, `bigquery` and
/// `dsql` (Aurora DSQL). `docker` names no database by itself (see
/// [`classify_atlas_url`]).
pub fn classify_atlas_scheme(name: &str) -> DbKind {
    const TABLE: &[(&str, DbKind)] = &[
        ("postgres", DbKind::Supported(Dialect::PostgreSql)),
        ("postgresql", DbKind::Supported(Dialect::PostgreSql)),
        ("postgis", DbKind::Supported(Dialect::PostgreSql)),
        ("mysql", DbKind::Supported(Dialect::MySql)),
        ("maria", DbKind::Supported(Dialect::MariaDb)),
        ("mariadb", DbKind::Supported(Dialect::MariaDb)),
        ("sqlite", DbKind::Supported(Dialect::Sqlite)),
        ("libsql", DbKind::Supported(Dialect::Sqlite)),
        ("sqlserver", DbKind::Supported(Dialect::SqlServer)),
        ("azuresql", DbKind::Supported(Dialect::SqlServer)),
        ("clickhouse", DbKind::Supported(Dialect::ClickHouse)),
        ("clickhouses", DbKind::Supported(Dialect::ClickHouse)),
        ("oracle", DbKind::Supported(Dialect::Oracle)),
        ("redshift", DbKind::Unsupported("Amazon Redshift")),
        ("tidb", DbKind::Unsupported("TiDB")),
        ("spanner", DbKind::Unsupported("Spanner")),
        ("snowflake", DbKind::Unsupported("Snowflake")),
        ("databricks", DbKind::Unsupported("Databricks")),
        ("bigquery", DbKind::Unsupported("BigQuery")),
        ("dsql", DbKind::Unsupported("Aurora DSQL")),
    ];
    let base = name
        .split_once('+')
        .filter(|(_, transport)| {
            ["unix", "ws", "wss", "http", "https"]
                .iter()
                .any(|t| t.eq_ignore_ascii_case(transport))
        })
        .map_or(name, |(base, _)| base);
    lookup(TABLE, base)
}

/// Maps the backend Diesel picks for a `DATABASE_URL` to a [`DbKind`].
/// diesel_cli 2.4 (`Backend::for_url`) reads `postgres://` and
/// `postgresql://` as PostgreSQL, `mysql://` as MySQL, `mariadb://` as
/// MariaDB, and every other value as a SQLite file. `token` is the scheme
/// of a `<scheme>://` URL, or `sqlite` for a value without `://` (a path,
/// `file:...`); see [`SettingKey::DieselDatabaseUrl`]. `sqlite://` is
/// SQLite too. Another server scheme would be opened as a file name, which
/// is never what a project means, so it is [`DbKind::Unrecognized`].
pub fn classify_diesel_scheme(token: &str) -> DbKind {
    const TABLE: &[(&str, DbKind)] = &[
        ("postgres", DbKind::Supported(Dialect::PostgreSql)),
        ("postgresql", DbKind::Supported(Dialect::PostgreSql)),
        ("mysql", DbKind::Supported(Dialect::MySql)),
        ("mariadb", DbKind::Supported(Dialect::MariaDb)),
        ("sqlite", DbKind::Supported(Dialect::Sqlite)),
    ];
    lookup(TABLE, token)
}

/// Maps a whole Atlas URL (an `atlas.hcl` `url` or `dev`) to a [`DbKind`].
/// Only the scheme is read, and for Atlas's dev-database URLs
/// (`docker://postgres/16/dev`, `docker+postgres://<image>/dev`) the
/// database name after `docker://` or `docker+`; user, password, host and
/// path are never looked at, and nothing of the URL is kept. Not a URL:
/// [`DbKind::Unrecognized`].
pub fn classify_atlas_url(url: &str) -> DbKind {
    let Some((scheme, rest)) = url.trim().split_once("://") else {
        return DbKind::Unrecognized;
    };
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid {
        return DbKind::Unrecognized;
    }
    if scheme.eq_ignore_ascii_case("docker") {
        let driver = rest.split(['/', '?']).next().unwrap_or_default();
        return classify_atlas_scheme(driver);
    }
    match scheme.split_once('+') {
        Some((docker, driver)) if docker.eq_ignore_ascii_case("docker") => {
            classify_atlas_scheme(driver)
        }
        _ => classify_atlas_scheme(scheme),
    }
}

/// Maps a JDBC URL (Flyway's `url`) to a [`DbKind`] by its subprotocol, the
/// part after `jdbc:` (`jdbc:postgresql:`, `jdbc:oracle:thin:`, ...). Only
/// the subprotocol is looked at: host, user and password are never read,
/// and nothing of the URL is kept. Not a JDBC URL: [`DbKind::Unrecognized`].
pub fn classify_jdbc_url(url: &str) -> DbKind {
    const TABLE: &[(&str, DbKind)] = &[
        ("postgresql", DbKind::Supported(Dialect::PostgreSql)),
        ("mysql", DbKind::Supported(Dialect::MySql)),
        ("mariadb", DbKind::Supported(Dialect::MariaDb)),
        ("sqlserver", DbKind::Supported(Dialect::SqlServer)),
        ("jtds", DbKind::Supported(Dialect::SqlServer)),
        ("oracle", DbKind::Supported(Dialect::Oracle)),
        ("sqlite", DbKind::Supported(Dialect::Sqlite)),
        ("clickhouse", DbKind::Supported(Dialect::ClickHouse)),
        ("ch", DbKind::Supported(Dialect::ClickHouse)),
        ("h2", DbKind::Unsupported("H2")),
        ("db2", DbKind::Unsupported("Db2")),
        ("snowflake", DbKind::Unsupported("Snowflake")),
        ("hsqldb", DbKind::Unsupported("HSQLDB")),
        ("derby", DbKind::Unsupported("Apache Derby")),
        ("redshift", DbKind::Unsupported("Amazon Redshift")),
        ("firebirdsql", DbKind::Unsupported("Firebird")),
        ("sap", DbKind::Unsupported("SAP HANA")),
        ("bigquery", DbKind::Unsupported("BigQuery")),
        ("cloudspanner", DbKind::Unsupported("Spanner")),
        ("databricks", DbKind::Unsupported("Databricks")),
    ];
    let v = url.trim();
    let Some(prefix) = v.get(..5) else {
        return DbKind::Unrecognized;
    };
    if !prefix.eq_ignore_ascii_case("jdbc:") {
        return DbKind::Unrecognized;
    }
    let rest = &v[5..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(rest.len());
    if !rest[end..].starts_with(':') {
        return DbKind::Unrecognized;
    }
    lookup(TABLE, &rest[..end])
}

/// Maps a container image reference (`postgres:16`, `docker.io/library/
/// mariadb:11`, `mcr.microsoft.com/mssql/server:2022-latest`, ...) to the
/// database it runs, if it is a known database image.
pub fn classify_image(image: &str) -> Option<Dialect> {
    let image = image.trim();
    // Drop a digest, then a tag (a ':' after the last '/').
    let repo = image.split('@').next().unwrap_or(image);
    let repo = match (repo.rfind(':'), repo.rfind('/')) {
        (Some(colon), Some(slash)) if colon > slash => &repo[..colon],
        (Some(colon), None) => &repo[..colon],
        _ => repo,
    };
    let repo = repo.to_ascii_lowercase();
    let name = repo.rsplit('/').next().unwrap_or(&repo);
    if repo.starts_with("mcr.microsoft.com/mssql") || name == "azure-sql-edge" {
        return Some(Dialect::SqlServer);
    }
    if (repo.starts_with("gvenzl/") && name.starts_with("oracle"))
        || repo.starts_with("container-registry.oracle.com/database/")
    {
        return Some(Dialect::Oracle);
    }
    if repo.starts_with("cockroachdb/") || name == "cockroach" {
        return Some(Dialect::CockroachDb);
    }
    if repo.starts_with("clickhouse/") || name.starts_with("clickhouse") {
        return Some(Dialect::ClickHouse);
    }
    match name {
        "mariadb" => Some(Dialect::MariaDb),
        "mysql" | "mysql-server" => Some(Dialect::MySql),
        "postgres" | "postgresql" | "postgis" => Some(Dialect::PostgreSql),
        _ if name.starts_with("timescaledb") => Some(Dialect::PostgreSql),
        _ => None,
    }
}

/// Scans a dotenv file (`KEY=value`, `export KEY=value`, `KEY: value`,
/// optional quotes, `#` comments) for dbmate's settings ([`DBMATE_KEYS`]).
pub fn scan_env(reader: impl BufRead) -> io::Result<ScanReport> {
    scan_env_keys(reader, DBMATE_KEYS)
}

/// [`scan_env`] for another tool's settings.
pub fn scan_env_keys(reader: impl BufRead, keys: KeySet) -> io::Result<ScanReport> {
    scan_lines(reader, FileKind::Env, keys)
}

/// Scans a compose file for dbmate's environment entries ([`DBMATE_KEYS`])
/// and `image:` lines. See the module docs for the limits.
pub fn scan_compose(reader: impl BufRead) -> io::Result<ScanReport> {
    scan_compose_keys(reader, DBMATE_KEYS)
}

/// [`scan_compose`] for another tool's settings.
pub fn scan_compose_keys(reader: impl BufRead, keys: KeySet) -> io::Result<ScanReport> {
    scan_lines(reader, FileKind::Compose, keys)
}

/// [`scan_env`] on a file found inside `folder`'s bound (KTD17), capped at
/// [`MAX_PROJECT_FILE_BYTES`].
pub fn scan_env_file(folder: &SourceFolder, path: &Path) -> Result<ScanReport, AdapterError> {
    scan_env_file_keys(folder, path, DBMATE_KEYS)
}

/// [`scan_env_file`] for another tool's settings.
pub fn scan_env_file_keys(
    folder: &SourceFolder,
    path: &Path,
    keys: KeySet,
) -> Result<ScanReport, AdapterError> {
    let reader = open_capped(folder, path)?;
    scan_env_keys(reader, keys).map_err(|e| AdapterError::io(path, e))
}

/// [`scan_compose`] on a file found inside `folder`'s bound (KTD17), capped
/// at [`MAX_PROJECT_FILE_BYTES`].
pub fn scan_compose_file(folder: &SourceFolder, path: &Path) -> Result<ScanReport, AdapterError> {
    scan_compose_file_keys(folder, path, DBMATE_KEYS)
}

/// [`scan_compose_file`] for another tool's settings.
pub fn scan_compose_file_keys(
    folder: &SourceFolder,
    path: &Path,
    keys: KeySet,
) -> Result<ScanReport, AdapterError> {
    let reader = open_capped(folder, path)?;
    scan_compose_keys(reader, keys).map_err(|e| AdapterError::io(path, e))
}

/// Whether a file name is a dotenv file (`.env`, `.env.local`, `.envrc`, ...).
pub fn is_env_file_name(name: &str) -> bool {
    name.starts_with(".env")
}

/// Whether a file name is a compose file (`docker-compose*.yml`,
/// `compose*.yaml`, ...).
pub fn is_compose_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.starts_with("docker-compose") || lower.starts_with("compose"))
        && (lower.ends_with(".yml") || lower.ends_with(".yaml"))
}

/// A setting found by [`collect_project_files`].
pub(crate) struct FoundSetting {
    pub path: PathBuf,
    pub key: SettingKey,
    pub kind: DbKind,
    pub line: usize,
}

/// What the `.env*` and compose files above a folder say, for one tool's
/// keys. Each adapter decides what the settings and images weigh.
#[derive(Default)]
pub(crate) struct ProjectFileHints {
    /// `.env*` settings (the last assignment of each key per file, in `keys`
    /// order), then compose settings in line order.
    pub settings: Vec<FoundSetting>,
    /// Compose database images, once per dialect and file.
    pub images: Vec<(PathBuf, Dialect)>,
    /// Unreadable files and redacted line problems, in file order.
    pub problems: Vec<AdapterError>,
}

/// Scans every `.env*` file, then every compose file, found upward from
/// `folder` (within its bound) for `keys`.
pub(crate) fn collect_project_files(folder: &SourceFolder, keys: KeySet) -> ProjectFileHints {
    let mut out = ProjectFileHints::default();
    for path in folder.find_upward(is_env_file_name) {
        match scan_env_file_keys(folder, &path, keys) {
            Ok(report) => {
                // dotenv: the last assignment in a file wins.
                for &key in keys {
                    if let Some((kind, line)) = report.last_setting(key) {
                        out.settings.push(FoundSetting {
                            path: path.clone(),
                            key,
                            kind,
                            line,
                        });
                    }
                }
                report.push_problems(&path, &mut out.problems);
            }
            Err(e) => out.problems.push(e),
        }
    }
    for path in folder.find_upward(is_compose_file_name) {
        match scan_compose_file_keys(folder, &path, keys) {
            Ok(report) => {
                let mut seen_images = BTreeSet::new();
                for finding in &report.findings {
                    match *finding {
                        Finding::Setting { key, kind, line } => out.settings.push(FoundSetting {
                            path: path.clone(),
                            key,
                            kind,
                            line,
                        }),
                        Finding::Image { dialect, .. } => {
                            if seen_images.insert(dialect) {
                                out.images.push((path.clone(), dialect));
                            }
                        }
                    }
                }
                report.push_problems(&path, &mut out.problems);
            }
            Err(e) => out.problems.push(e),
        }
    }
    out
}

fn open_capped(folder: &SourceFolder, path: &Path) -> Result<impl BufRead, AdapterError> {
    let real = folder.resolve_in_repo(path)?;
    let file = File::open(&real).map_err(|e| AdapterError::io(path, e))?;
    let meta = file.metadata().map_err(|e| AdapterError::io(path, e))?;
    if !meta.is_file() {
        return Err(AdapterError::Malformed {
            path: path.to_path_buf(),
            reason: "not a regular file".into(),
        });
    }
    if meta.len() > MAX_PROJECT_FILE_BYTES {
        return Err(AdapterError::FileTooLarge {
            path: path.to_path_buf(),
            limit: MAX_PROJECT_FILE_BYTES,
            actual: meta.len(),
        });
    }
    Ok(BufReader::new(file.take(MAX_PROJECT_FILE_BYTES)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Env,
    Compose,
}

/// One pass over the lines. A single reused buffer holds the current line
/// only; it is cleared before the next line is read and dropped at the end.
fn scan_lines(mut reader: impl BufRead, kind: FileKind, keys: KeySet) -> io::Result<ScanReport> {
    let mut report = ScanReport::default();
    let mut buf: Vec<u8> = Vec::new();
    let mut line_no = 0usize;
    let mut tab_reported = false;
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        line_no += 1;
        // Keys and schemes are ASCII; a line that is not UTF-8 cannot hold
        // a setting we recognize.
        let Ok(line) = std::str::from_utf8(&buf) else {
            continue;
        };
        let line = sh_model::strip_bom(line);
        match kind {
            FileKind::Env => scan_env_line(line, line_no, keys, &mut report),
            FileKind::Compose => {
                if !tab_reported && has_tab_indentation(line) {
                    tab_reported = true;
                    report.problems.push(LineProblem {
                        line: line_no,
                        kind: LineProblemKind::TabIndentation,
                    });
                }
                scan_compose_line(line, line_no, keys, &mut report);
            }
        }
    }
    buf.clear();
    Ok(report)
}

fn has_tab_indentation(line: &str) -> bool {
    let indent_end = line
        .find(|c: char| c != ' ' && c != '\t')
        .unwrap_or(line.len());
    let rest = &line[indent_end..];
    let blank = rest.trim().is_empty();
    !blank && line[..indent_end].contains('\t')
}

fn scan_env_line(line: &str, line_no: usize, keys: KeySet, report: &mut ScanReport) {
    let t = line.trim_start();
    if t.is_empty() || t.starts_with('#') {
        return;
    }
    let t = match t.strip_prefix("export") {
        Some(rest) if rest.starts_with([' ', '\t']) => rest.trim_start(),
        _ => t,
    };
    let Some(sep) = t.find(['=', ':']) else {
        return;
    };
    let key = t[..sep].trim();
    let Some(key) = setting_key(key, keys) else {
        return;
    };
    let value = &t[sep + 1..];
    record_setting(key, value, line_no, report);
}

fn scan_compose_line(line: &str, line_no: usize, keys: KeySet, report: &mut ScanReport) {
    let t = line.trim_start();
    if t.is_empty() || t.starts_with('#') {
        return;
    }
    let t = match t.strip_prefix('-') {
        Some(rest) if rest.is_empty() || rest.starts_with([' ', '\t']) => rest.trim_start(),
        _ => t,
    };

    // `image: name`
    if let Some(rest) = t.strip_prefix("image:") {
        match unquote_single_line(rest) {
            Some(value) => {
                let value = value.split(" #").next().unwrap_or(value);
                if let Some(dialect) = classify_image(value) {
                    report.findings.push(Finding::Image {
                        dialect,
                        line: line_no,
                    });
                }
            }
            None => report.problems.push(LineProblem {
                line: line_no,
                kind: LineProblemKind::UnterminatedQuote,
            }),
        }
        return;
    }

    // List form, possibly quoted as a whole: `"DATABASE_URL=..."`.
    let (outer_quote, item) = match t.chars().next() {
        Some(q @ ('"' | '\'')) => (Some(q), &t[1..]),
        _ => (None, t),
    };
    let key_end = item
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(item.len());
    let Some(key) = setting_key(&item[..key_end], keys) else {
        return;
    };
    let after_key = &item[key_end..];
    let (value, item_quote) = if let Some(v) = after_key.strip_prefix('=') {
        // List form; an outer quote wraps the whole `KEY=value` item.
        (v, outer_quote)
    } else {
        // Map form; an outer quote can only wrap the key (`"KEY": value`).
        let rest = match outer_quote {
            Some(q) => match after_key.strip_prefix(q) {
                Some(rest) => rest,
                None => return,
            },
            None => after_key,
        };
        match rest.trim_start_matches(' ').strip_prefix(':') {
            Some(v) => (v, None),
            None => return,
        }
    };
    if let Some(q) = item_quote {
        if !value.contains(q) {
            report.problems.push(LineProblem {
                line: line_no,
                kind: LineProblemKind::UnterminatedQuote,
            });
            return;
        }
        record_setting(key, value, line_no, report);
        return;
    }
    if unquote_single_line(value).is_none() {
        report.problems.push(LineProblem {
            line: line_no,
            kind: LineProblemKind::UnterminatedQuote,
        });
        return;
    }
    record_setting(key, value, line_no, report);
}

fn setting_key(key: &str, keys: KeySet) -> Option<SettingKey> {
    keys.iter().copied().find(|k| k.name() == key)
}

/// The text inside a single-line quoted value, or the trimmed value when it
/// is not quoted. `None` when an opening quote is never closed on the line.
fn unquote_single_line(value: &str) -> Option<&str> {
    let v = value.trim();
    match v.chars().next() {
        Some(q @ ('"' | '\'')) => {
            let inner = &v[1..];
            inner.find(q).map(|end| &inner[..end])
        }
        _ => Some(v),
    }
}

/// What a raw value holds, borrowed only for the duration of the call.
enum ValueShape<'a> {
    /// Nothing usable but nothing wrong (empty, or an interpolation).
    Skip,
    /// A scheme or driver token.
    Token(&'a str),
    /// Not a URL with a scheme / not a driver name.
    Invalid,
}

fn record_setting(key: SettingKey, raw: &str, line: usize, report: &mut ScanReport) {
    let shape = match key {
        SettingKey::DatabaseUrl | SettingKey::MigrateDatabaseUrl | SettingKey::AtlasDatabaseUrl => {
            url_scheme(raw)
        }
        SettingKey::GooseDbString => match url_scheme(raw) {
            // A key-value or MySQL-style DSN is not a URL: nothing to read.
            ValueShape::Token(scheme) if has_authority(raw, scheme) => ValueShape::Token(scheme),
            _ => ValueShape::Skip,
        },
        SettingKey::DieselDatabaseUrl => match url_scheme(raw) {
            ValueShape::Skip => ValueShape::Skip,
            ValueShape::Token(scheme) if has_authority(raw, scheme) => ValueShape::Token(scheme),
            // Not a `<scheme>://` URL: Diesel opens it as a SQLite file.
            _ => ValueShape::Token("sqlite"),
        },
        SettingKey::DbmateDriver | SettingKey::GooseDriver => driver_token(raw),
    };
    match shape {
        ValueShape::Skip => {}
        ValueShape::Token(token) => report.findings.push(Finding::Setting {
            key,
            kind: key.classify(token),
            line,
        }),
        ValueShape::Invalid => report.problems.push(LineProblem {
            line,
            kind: LineProblemKind::NotAUrl(key),
        }),
    }
}

/// Whether `scheme` is followed by `://` in `raw` (a URL, not a DSN such as
/// `user:password@tcp(host)/db`, whose "scheme" would be the user name).
fn has_authority(raw: &str, scheme: &str) -> bool {
    raw.find(scheme)
        .is_some_and(|at| raw[at + scheme.len()..].starts_with("://"))
}

fn strip_open_quote(raw: &str) -> &str {
    let v = raw.trim_start();
    v.strip_prefix(['"', '\'']).unwrap_or(v)
}

/// `${VAR:-default}` / `${VAR-default}` -> `Some(default...)`; other
/// interpolations -> `None`.
fn interpolation_default(v: &str) -> Option<&str> {
    let inner = v.strip_prefix("${")?;
    let name_end = inner
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(inner.len());
    let rest = &inner[name_end..];
    rest.strip_prefix(":-").or_else(|| rest.strip_prefix('-'))
}

fn url_scheme(raw: &str) -> ValueShape<'_> {
    let mut v = strip_open_quote(raw);
    for _ in 0..4 {
        if !v.starts_with('$') {
            break;
        }
        match interpolation_default(v) {
            Some(default) => v = default,
            None => return ValueShape::Skip,
        }
    }
    let v = v.trim_end_matches(['\r', '\n']);
    if v.trim().is_empty() || v.starts_with(['"', '\'', '#']) {
        return ValueShape::Skip;
    }
    let end = v
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
        .unwrap_or(v.len());
    let scheme = &v[..end];
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && v[end..].starts_with(':')
        && scheme.len() <= 32;
    if valid {
        ValueShape::Token(scheme)
    } else {
        ValueShape::Invalid
    }
}

fn driver_token(raw: &str) -> ValueShape<'_> {
    let v = strip_open_quote(raw);
    if v.starts_with('$') {
        return match interpolation_default(v) {
            Some(default) => driver_token(default),
            None => ValueShape::Skip,
        };
    }
    let end = v
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '_')))
        .unwrap_or(v.len());
    let token = &v[..end];
    let rest = v[end..].trim_start();
    if token.is_empty() {
        return if rest.is_empty() || rest.starts_with(['#', '"', '\'', '}']) {
            ValueShape::Skip
        } else {
            ValueShape::Invalid
        };
    }
    if rest.is_empty() || rest.starts_with(['#', '"', '\'', '}']) {
        ValueShape::Token(token)
    } else {
        ValueShape::Invalid
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(text: &str) -> ScanReport {
        scan_env(text.as_bytes()).unwrap()
    }

    fn compose(text: &str) -> ScanReport {
        scan_compose(text.as_bytes()).unwrap()
    }

    fn url_kind(r: &ScanReport) -> Option<DbKind> {
        r.last_setting(SettingKey::DatabaseUrl).map(|(k, _)| k)
    }

    #[test]
    fn env_forms() {
        let pg = Some(DbKind::Supported(Dialect::PostgreSql));
        for line in [
            "DATABASE_URL=postgres://u:pw@h/db",
            "export DATABASE_URL=postgres://u:pw@h/db",
            "  DATABASE_URL = \"postgresql://u:pw@h/db\"",
            "DATABASE_URL='postgres://u:pw@h/db' # dev",
            "DATABASE_URL: postgres://u:pw@h/db",
            "DATABASE_URL=${DB:-postgres://u:pw@h/db}",
            "\u{feff}DATABASE_URL=postgres://h/db\r",
        ] {
            assert_eq!(url_kind(&env(line)), pg, "{line}");
        }
        assert_eq!(
            url_kind(&env("DATABASE_URL=sqlite:db/app.sqlite3")),
            Some(DbKind::Supported(Dialect::Sqlite))
        );
        assert_eq!(
            url_kind(&env("DATABASE_URL=CLICKHOUSE+HTTPS://h/db")),
            Some(DbKind::Supported(Dialect::ClickHouse))
        );
    }

    #[test]
    fn env_skips_comments_other_keys_and_interpolations() {
        let r = env(
            "# DATABASE_URL=mysql://x\nTEST_DATABASE_URL=mysql://x\nDATABASE_URL=$OTHER\n\
             DATABASE_URL=${OTHER}\nDATABASE_URL=\nDATABASE_URLX=mysql://x\n",
        );
        assert_eq!(r, ScanReport::default());
    }

    #[test]
    fn env_last_assignment_wins() {
        let r = env("DATABASE_URL=mysql://a\nDATABASE_URL=postgres://b\n");
        assert_eq!(
            r.last_setting(SettingKey::DatabaseUrl),
            Some((DbKind::Supported(Dialect::PostgreSql), 2))
        );
    }

    #[test]
    fn driver_setting() {
        let r = env("DBMATE_DRIVER=\"mysql\" # forced\n");
        assert_eq!(
            r.last_setting(SettingKey::DbmateDriver),
            Some((DbKind::Supported(Dialect::MySql), 1))
        );
        let r = env("DBMATE_DRIVER=spanner-postgres\n");
        assert_eq!(
            r.last_setting(SettingKey::DbmateDriver),
            Some((DbKind::Unsupported("Spanner (PostgreSQL interface)"), 1))
        );
    }

    #[test]
    fn invalid_and_unknown_values_are_redacted() {
        let r = env("DATABASE_URL=hunter2hunter2\nDATABASE_URL=weird://hunter2@h\n");
        assert_eq!(
            r.problems,
            [LineProblem {
                line: 1,
                kind: LineProblemKind::NotAUrl(SettingKey::DatabaseUrl)
            }]
        );
        assert_eq!(url_kind(&r), Some(DbKind::Unrecognized));
        let text = format!("{r:?} {}", r.problems[0].reason());
        assert!(!text.contains("hunter2"), "{text}");
        assert!(!text.contains("weird"), "{text}");
    }

    #[test]
    fn unsupported_schemes() {
        assert_eq!(classify_driver("bigquery"), DbKind::Unsupported("BigQuery"));
        assert_eq!(
            classify_driver("redshift"),
            DbKind::Unsupported("Amazon Redshift")
        );
        assert_eq!(classify_driver("mssql"), DbKind::Unrecognized);
    }

    #[test]
    fn jdbc_subprotocols() {
        for (url, kind) in [
            (
                "jdbc:postgresql://u:hunter2@h:5432/db",
                DbKind::Supported(Dialect::PostgreSql),
            ),
            (
                "jdbc:mysql://h/db?user=u&password=hunter2",
                DbKind::Supported(Dialect::MySql),
            ),
            ("jdbc:mariadb://h/db", DbKind::Supported(Dialect::MariaDb)),
            (
                "jdbc:sqlserver://h;user=u;password=hunter2",
                DbKind::Supported(Dialect::SqlServer),
            ),
            (
                "jdbc:oracle:thin:u/hunter2@h:1521/xe",
                DbKind::Supported(Dialect::Oracle),
            ),
            ("jdbc:sqlite:app.db", DbKind::Supported(Dialect::Sqlite)),
            (
                "JDBC:ClickHouse://h:8123/db",
                DbKind::Supported(Dialect::ClickHouse),
            ),
            ("jdbc:h2:mem:test", DbKind::Unsupported("H2")),
            ("jdbc:db2://h:50000/db", DbKind::Unsupported("Db2")),
            (
                "jdbc:snowflake://acct.snowflakecomputing.com",
                DbKind::Unsupported("Snowflake"),
            ),
            ("jdbc:weird://u:hunter2@h", DbKind::Unrecognized),
            ("postgresql://u:hunter2@h/db", DbKind::Unrecognized),
            ("jdbc:", DbKind::Unrecognized),
            ("jdbc:postgresql", DbKind::Unrecognized),
            ("", DbKind::Unrecognized),
        ] {
            let got = classify_jdbc_url(url);
            assert_eq!(got, kind, "{url}");
            // DbKind holds fixed text only: no credential can leak.
            assert!(!format!("{got:?}").contains("hunter2"));
        }
    }

    #[test]
    fn goose_drivers() {
        for (name, kind) in [
            ("postgres", DbKind::Supported(Dialect::PostgreSql)),
            ("pgx", DbKind::Supported(Dialect::PostgreSql)),
            ("mysql", DbKind::Supported(Dialect::MySql)),
            ("sqlite3", DbKind::Supported(Dialect::Sqlite)),
            ("MSSQL", DbKind::Supported(Dialect::SqlServer)),
            ("clickhouse", DbKind::Supported(Dialect::ClickHouse)),
            ("vertica", DbKind::Unsupported("Vertica")),
            ("ydb", DbKind::Unsupported("YDB")),
            ("starrocks", DbKind::Unsupported("StarRocks")),
            ("redshift", DbKind::Unsupported("Amazon Redshift")),
            ("oracle", DbKind::Unrecognized),
        ] {
            assert_eq!(classify_goose_driver(name), kind, "{name}");
        }
    }

    #[test]
    fn prisma_providers_and_drizzle_dialects() {
        assert_eq!(
            classify_prisma_provider("postgresql"),
            DbKind::Supported(Dialect::PostgreSql)
        );
        assert_eq!(
            classify_prisma_provider("cockroachdb"),
            DbKind::Supported(Dialect::CockroachDb)
        );
        assert_eq!(
            classify_prisma_provider("mongodb"),
            DbKind::Unsupported("MongoDB")
        );
        assert_eq!(
            classify_drizzle_dialect("postgresql"),
            DbKind::Supported(Dialect::PostgreSql)
        );
        assert_eq!(
            classify_drizzle_dialect("pg"),
            DbKind::Supported(Dialect::PostgreSql)
        );
        assert_eq!(
            classify_drizzle_dialect("turso"),
            DbKind::Supported(Dialect::Sqlite)
        );
        assert_eq!(
            classify_drizzle_dialect("singlestore"),
            DbKind::Unsupported("SingleStore")
        );
        assert_eq!(classify_drizzle_dialect("gel"), DbKind::Unsupported("Gel"));
    }

    #[test]
    fn goose_keys_read_driver_and_url_shaped_dbstring_only() {
        let text = "GOOSE_DRIVER=postgres\nGOOSE_DBSTRING=\"user=u password=hunter2 dbname=x\"\n\
                    GOOSE_DBSTRING=u:hunter2@tcp(h:3306)/db\n\
                    GOOSE_DBSTRING=clickhouse://u:hunter2@h/db\nDATABASE_URL=mysql://u@h/db\n";
        let r = scan_env_keys(text.as_bytes(), GOOSE_KEYS).unwrap();
        assert_eq!(r.problems, []);
        assert_eq!(
            r.findings,
            [
                Finding::Setting {
                    key: SettingKey::GooseDriver,
                    kind: DbKind::Supported(Dialect::PostgreSql),
                    line: 1
                },
                Finding::Setting {
                    key: SettingKey::GooseDbString,
                    kind: DbKind::Supported(Dialect::ClickHouse),
                    line: 4
                },
            ]
        );
        assert!(!format!("{r:?}").contains("hunter2"));
        // dbmate's keys are untouched by goose's set, and vice versa.
        let dbmate = scan_env(text.as_bytes()).unwrap();
        assert_eq!(
            dbmate.last_setting(SettingKey::DatabaseUrl),
            Some((DbKind::Supported(Dialect::MySql), 5))
        );
        assert_eq!(dbmate.last_setting(SettingKey::GooseDriver), None);
        let compose = scan_compose_keys(
            "services:\n  app:\n    environment:\n      - GOOSE_DRIVER=vertica\n".as_bytes(),
            GOOSE_KEYS,
        )
        .unwrap();
        assert_eq!(
            compose.last_setting(SettingKey::GooseDriver),
            Some((DbKind::Unsupported("Vertica"), 4))
        );
    }

    #[test]
    fn compose_forms() {
        let r = compose(
            "services:\n  db:\n    image: \"mariadb:11\"\n  app:\n    image: ghcr.io/acme/app:1\n    \
             environment:\n      - DATABASE_URL=mysql://u:pw@db/app\n      - \"DBMATE_DRIVER=mysql\"\n  \
             other:\n    environment:\n      DATABASE_URL: \"postgres://u:pw@pg/x\"\n      \
             \"DATABASE_URL\": ${URL:-sqlite:x.db}\n",
        );
        assert_eq!(r.problems, []);
        assert_eq!(
            r.findings,
            [
                Finding::Image {
                    dialect: Dialect::MariaDb,
                    line: 3
                },
                Finding::Setting {
                    key: SettingKey::DatabaseUrl,
                    kind: DbKind::Supported(Dialect::MySql),
                    line: 7
                },
                Finding::Setting {
                    key: SettingKey::DbmateDriver,
                    kind: DbKind::Supported(Dialect::MySql),
                    line: 8
                },
                Finding::Setting {
                    key: SettingKey::DatabaseUrl,
                    kind: DbKind::Supported(Dialect::PostgreSql),
                    line: 11
                },
                Finding::Setting {
                    key: SettingKey::DatabaseUrl,
                    kind: DbKind::Supported(Dialect::Sqlite),
                    line: 12
                },
            ]
        );
    }

    #[test]
    fn compose_problems() {
        let r = compose(
            "services:\n\tdb:\n    environment:\n      DATABASE_URL: \"postgres://u:hunter2@h/db\n      \
             - 'DATABASE_URL=mysql://u:hunter2@h/db\n    image: 'postgres:16\n",
        );
        let kinds: Vec<(usize, LineProblemKind)> =
            r.problems.iter().map(|p| (p.line, p.kind)).collect();
        assert_eq!(
            kinds,
            [
                (2, LineProblemKind::TabIndentation),
                (4, LineProblemKind::UnterminatedQuote),
                (5, LineProblemKind::UnterminatedQuote),
                (6, LineProblemKind::UnterminatedQuote),
            ]
        );
        assert_eq!(r.findings, []);
        let text: String = r.problems.iter().map(|p| p.reason()).collect();
        assert!(!text.contains("hunter2"), "{text}");
    }

    #[test]
    fn images() {
        for (image, dialect) in [
            ("postgres", Some(Dialect::PostgreSql)),
            ("postgres:16-alpine", Some(Dialect::PostgreSql)),
            ("docker.io/library/postgres:16", Some(Dialect::PostgreSql)),
            ("postgis/postgis:16-3.4", Some(Dialect::PostgreSql)),
            (
                "timescale/timescaledb:latest-pg16",
                Some(Dialect::PostgreSql),
            ),
            ("mysql:8.4", Some(Dialect::MySql)),
            ("MariaDB:11", Some(Dialect::MariaDb)),
            ("clickhouse/clickhouse-server:24", Some(Dialect::ClickHouse)),
            ("cockroachdb/cockroach:v24.1.0", Some(Dialect::CockroachDb)),
            (
                "mcr.microsoft.com/mssql/server:2022-latest",
                Some(Dialect::SqlServer),
            ),
            ("gvenzl/oracle-free:23-slim", Some(Dialect::Oracle)),
            ("postgres@sha256:abcd", Some(Dialect::PostgreSql)),
            ("localhost:5000/postgres", Some(Dialect::PostgreSql)),
            ("redis:7", None),
            ("ghcr.io/acme/postgres-backup:1", None),
        ] {
            assert_eq!(classify_image(image), dialect, "{image}");
        }
    }

    #[test]
    fn file_names() {
        for n in [".env", ".env.local", ".envrc"] {
            assert!(is_env_file_name(n), "{n}");
        }
        assert!(!is_env_file_name("env"));
        for n in [
            "docker-compose.yml",
            "docker-compose.dev.yaml",
            "compose.yaml",
            "compose.override.yml",
        ] {
            assert!(is_compose_file_name(n), "{n}");
        }
        assert!(!is_compose_file_name("compose.json"));
        assert!(!is_compose_file_name("my-compose.yml"));
    }
}
