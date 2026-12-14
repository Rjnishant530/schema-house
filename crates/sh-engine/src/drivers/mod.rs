//! Dialect drivers: apply migration scripts to a throwaway database and
//! introspect the result into a [`SchemaModel`] (R8, KTD5).
//!
//! Every dialect implements [`DialectDriver`]. The build orchestrator
//! talks to one [`Session`], which maps an [`sh_model::Dialect`] onto its
//! driver so all dialects are handled uniformly:
//!
//! ```text
//! Session::start(dialect, runtime, opts)   // container + readiness, or SQLite temp file
//!   .prepare(&all_scripts)                 // once, before the first unit (PG roles)
//!   .apply(&script) ... n times            // UnitFailed { unit_id, db_message } on error
//!   .introspect()                          // -> SchemaModel (normalized)
//!   .finish()                              // removes the container / temp file
//! ```
//!
//! Server dialects run in a sandbox from [`crate::runtime`]; SQLite runs
//! in-process with the KTD5 hardening ([`sqlite`]). The server dialects are
//! PostgreSQL ([`postgres`]), MySQL and MariaDB ([`mysql`]), CockroachDB
//! ([`cockroach`]), ClickHouse ([`clickhouse`]), SQL Server ([`mssql`], gated
//! on EULA acceptance) and Oracle ([`oracle`]).

pub mod clickhouse;
pub mod cockroach;
pub mod mssql;
pub mod mssql_batches;
pub mod mysql;
pub mod oracle;
pub mod postgres;
pub(crate) mod sql_lex;
pub mod sqlite;
mod sqlite_sql;

use std::future::Future;
use std::time::Duration;

use sh_model::{ApplyScript, Dialect, SchemaModel};

use crate::error::{EngineError, cap_with_ellipsis, redact};
use crate::exec::{ExecOutput, ReadinessProbe};
use crate::images::{ImageRef, ServerDialect};
use crate::runtime::{DockerRuntime, SandboxContainer};
use crate::sandbox::SandboxSpec;

pub use clickhouse::ClickHouseDriver;
pub use cockroach::CockroachDriver;
pub use mssql::MssqlDriver;
pub use mysql::{MySqlDriver, MySqlFlavor};
pub use oracle::OracleDriver;
pub use postgres::PostgresDriver;
pub use sqlite::{SqliteDriver, SqliteLimits};

/// Identifies the introspection logic that produced a model; recorded in the
/// snapshot provenance (`introspector_version`). Bump the catalog revision
/// whenever a catalog query or its mapping changes output.
pub const INTROSPECTOR_VERSION: &str =
    concat!("sh-engine/", env!("CARGO_PKG_VERSION"), "+catalog.2");

/// Largest database message kept in [`DriverError::UnitFailed`].
pub const MAX_DB_MESSAGE_BYTES: usize = 16 * 1024;

/// Classified driver failure. Every message is credential-redacted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DriverError {
    /// A Docker runtime failure outside any unit (engine, image, container
    /// start, readiness timeout, ...).
    #[error(transparent)]
    Engine(#[from] EngineError),
    /// The migration unit failed in the database; `db_message` is the
    /// database's (redacted) error text.
    #[error("migration {unit_id} failed: {db_message}")]
    UnitFailed { unit_id: String, db_message: String },
    /// `CREATE EXTENSION` named an extension the image does not ship.
    #[error("migration {unit_id} needs extension \"{name}\", which is not available in the image")]
    ExtensionNotAvailable { unit_id: String, name: String },
    /// A wall-clock limit elapsed; `unit_id` is set when a unit was running.
    #[error("{what} timed out after {}s", after.as_secs())]
    Timeout {
        unit_id: Option<String>,
        what: String,
        after: Duration,
    },
    /// The throwaway database ran out of its disk budget.
    #[error("disk limit exceeded{}: {detail}", unit_id.as_ref().map(|u| format!(" in migration {u}")).unwrap_or_default())]
    DiskLimitExceeded {
        unit_id: Option<String>,
        detail: String,
    },
    /// Setting up the database before the first unit failed (e.g. role pre-creation).
    #[error("database setup failed: {0}")]
    Setup(String),
    /// The catalog query or its result could not be turned into a model.
    #[error("introspection failed: {0}")]
    Introspection(String),
    /// The dialect has no driver ([`is_supported`] is `false`). Every
    /// current dialect has one; the variant guards dialects added later.
    #[error("dialect {0} is not supported yet")]
    UnsupportedDialect(Dialect),
    /// The session was used after `finish` or after a fatal error.
    #[error("{0}")]
    InvalidState(String),
}

impl DriverError {
    /// Short stable identifier for UI mapping and logs.
    pub fn kind(&self) -> &'static str {
        match self {
            DriverError::Engine(e) => e.kind(),
            DriverError::UnitFailed { .. } => "unit_failed",
            DriverError::ExtensionNotAvailable { .. } => "extension_not_available",
            DriverError::Timeout { .. } => "timeout",
            DriverError::DiskLimitExceeded { .. } => "disk_limit_exceeded",
            DriverError::Setup(_) => "setup_failed",
            DriverError::Introspection(_) => "introspection_failed",
            DriverError::UnsupportedDialect(_) => "unsupported_dialect",
            DriverError::InvalidState(_) => "invalid_state",
        }
    }

    /// The migration unit this error is attributed to, if any.
    pub fn unit_id(&self) -> Option<&str> {
        match self {
            DriverError::UnitFailed { unit_id, .. }
            | DriverError::ExtensionNotAvailable { unit_id, .. } => Some(unit_id),
            DriverError::Timeout { unit_id, .. }
            | DriverError::DiskLimitExceeded { unit_id, .. } => unit_id.as_deref(),
            _ => None,
        }
    }

    /// Build [`DriverError::UnitFailed`], redacting and capping the message.
    pub fn unit_failed(unit_id: impl Into<String>, db_message: &str) -> Self {
        DriverError::UnitFailed {
            unit_id: unit_id.into(),
            db_message: clean_db_message(db_message),
        }
    }

    /// Attribute a runtime error that happened while `unit_id` ran.
    pub(crate) fn from_engine_in_unit(unit_id: &str, err: EngineError) -> Self {
        match err {
            EngineError::Timeout { what, after } => DriverError::Timeout {
                unit_id: Some(unit_id.to_string()),
                what: format!("migration {unit_id} ({what})"),
                after,
            },
            EngineError::DiskLimitExceeded { detail, .. } => DriverError::DiskLimitExceeded {
                unit_id: Some(unit_id.to_string()),
                detail,
            },
            other => DriverError::Engine(other),
        }
    }

    /// Attribute a runtime error that happened during introspection.
    pub(crate) fn from_engine_in_introspection(err: EngineError) -> Self {
        match err {
            EngineError::Timeout { after, .. } => DriverError::Timeout {
                unit_id: None,
                what: "introspection".to_string(),
                after,
            },
            EngineError::DiskLimitExceeded { detail, .. } => DriverError::DiskLimitExceeded {
                unit_id: None,
                detail,
            },
            other => DriverError::Engine(other),
        }
    }
}

/// Redact, trim and cap a database message.
pub(crate) fn clean_db_message(msg: &str) -> String {
    cap_with_ellipsis(redact(msg.trim()), MAX_DB_MESSAGE_BYTES)
}

/// One dialect's apply-and-introspect contract (KTD5).
///
/// Call order: `prepare` once with every script (before the first `apply`),
/// `apply` per unit in order, `introspect`, then `finish`. After an error the
/// caller should still call `finish` to release the database; dropping a
/// driver also releases it (best effort).
pub trait DialectDriver: Send {
    /// The dialect this driver serves.
    fn dialect(&self) -> Dialect;

    /// The image the database runs from (`None` for in-process SQLite).
    fn image(&self) -> Option<&ImageRef>;

    /// One-time setup that needs to see every script, e.g. PostgreSQL's
    /// pre-creation of externally managed roles. Default: nothing.
    fn prepare(
        &mut self,
        scripts: &[ApplyScript],
    ) -> impl Future<Output = Result<(), DriverError>> + Send {
        let _ = scripts;
        async { Ok(()) }
    }

    /// Apply one migration unit. A database error is
    /// [`DriverError::UnitFailed`] for `script.id`.
    fn apply(
        &mut self,
        script: &ApplyScript,
    ) -> impl Future<Output = Result<(), DriverError>> + Send;

    /// Introspect the current schema (normalized).
    fn introspect(&mut self) -> impl Future<Output = Result<SchemaModel, DriverError>> + Send;

    /// Release the database: remove the container or delete the temp file.
    fn finish(self) -> impl Future<Output = Result<(), DriverError>> + Send
    where
        Self: Sized;
}

/// Resource and time limits for one build session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOptions {
    /// Image to run (server dialects). `None` uses the dialect's digest-pinned
    /// default. Overrides must already be trusted ([`crate::decide_image`]).
    pub image: Option<ImageRef>,
    /// Container memory limit (includes the data tmpfs).
    pub memory_bytes: u64,
    /// Size of the tmpfs data directory for images that initialize at start.
    pub data_cap_bytes: u64,
    /// Wall-clock limit for the database to become ready.
    pub ready_timeout: Duration,
    /// Readiness limit for the slow-starting images (SQL Server, Oracle).
    pub slow_ready_timeout: Duration,
    /// Wall-clock limit per migration unit.
    pub unit_timeout: Duration,
    /// Wall-clock limit for the catalog query.
    pub introspect_timeout: Duration,
    /// SQLite in-process limits.
    pub sqlite: SqliteLimits,
    /// The developer accepted the SQL Server EULA in the app (KTD4). Without
    /// it a SQL Server session fails before any image work.
    pub accept_mssql_eula: bool,
}

const MIB: u64 = 1024 * 1024;

impl Default for SessionOptions {
    fn default() -> Self {
        SessionOptions {
            image: None,
            memory_bytes: 1024 * MIB,
            data_cap_bytes: 512 * MIB,
            ready_timeout: Duration::from_secs(180),
            slow_ready_timeout: Duration::from_secs(600),
            unit_timeout: Duration::from_secs(300),
            introspect_timeout: Duration::from_secs(120),
            sqlite: SqliteLimits::default(),
            accept_mssql_eula: false,
        }
    }
}

/// The Docker dialect behind an [`sh_model::Dialect`], if it runs in Docker.
pub fn server_dialect(dialect: Dialect) -> Option<ServerDialect> {
    Some(match dialect {
        Dialect::PostgreSql => ServerDialect::Postgres,
        Dialect::MySql => ServerDialect::MySql,
        Dialect::MariaDb => ServerDialect::MariaDb,
        Dialect::CockroachDb => ServerDialect::CockroachDb,
        Dialect::ClickHouse => ServerDialect::ClickHouse,
        Dialect::SqlServer => ServerDialect::SqlServer,
        Dialect::Oracle => ServerDialect::Oracle,
        Dialect::Sqlite => return None,
    })
}

/// Whether [`Session::start`] has a driver for `dialect` (every R9 dialect does).
pub fn is_supported(dialect: Dialect) -> bool {
    match dialect {
        Dialect::PostgreSql
        | Dialect::MySql
        | Dialect::MariaDb
        | Dialect::Sqlite
        | Dialect::CockroachDb
        | Dialect::ClickHouse
        | Dialect::SqlServer
        | Dialect::Oracle => true,
    }
}

/// Checks that need no Docker and must pass before any image is inspected
/// or pulled: the SQL Server EULA (KTD4). [`Session::start`] runs
/// them itself; callers that pull images before starting a session (the
/// build orchestrator) should call this first.
pub fn preflight(dialect: Dialect, opts: &SessionOptions) -> Result<(), DriverError> {
    match dialect {
        Dialect::SqlServer => mssql::check_eula(opts),
        _ => Ok(()),
    }
}

/// Whether `dialect`'s default image runs under CPU emulation on a host of
/// architecture `host_arch` (as in [`std::env::consts::ARCH`]): SQL Server
/// and Oracle on `aarch64` (Apple silicon), where the UI flags them as
/// emulated (KTD4).
pub fn is_emulated_on(dialect: Dialect, host_arch: &str) -> bool {
    matches!(dialect, Dialect::SqlServer | Dialect::Oracle) && host_arch == "aarch64"
}

/// [`is_emulated_on`] for the machine SchemaHouse runs on.
pub fn is_emulated_here(dialect: Dialect) -> bool {
    is_emulated_on(dialect, std::env::consts::ARCH)
}

/// A running throwaway database of any dialect: the single entry point the
/// build orchestrator uses.
#[derive(Debug)]
pub enum Session {
    Postgres(PostgresDriver),
    MySql(MySqlDriver),
    Sqlite(SqliteDriver),
    Cockroach(CockroachDriver),
    ClickHouse(ClickHouseDriver),
    SqlServer(MssqlDriver),
    Oracle(OracleDriver),
}

impl Session {
    /// Start a throwaway database for `dialect`. Server dialects need a
    /// connected `runtime` (the image is inspected and pulled if missing);
    /// SQLite ignores it.
    pub async fn start(
        dialect: Dialect,
        runtime: Option<&DockerRuntime>,
        opts: &SessionOptions,
    ) -> Result<Session, DriverError> {
        preflight(dialect, opts)?;
        let need_runtime = || {
            runtime.ok_or_else(|| {
                DriverError::Engine(EngineError::EngineMissing(format!(
                    "{} needs Docker",
                    dialect.display_name()
                )))
            })
        };
        match dialect {
            Dialect::PostgreSql => Ok(Session::Postgres(
                PostgresDriver::start(need_runtime()?, opts).await?,
            )),
            Dialect::MySql => Ok(Session::MySql(
                MySqlDriver::start(need_runtime()?, MySqlFlavor::MySql, opts).await?,
            )),
            Dialect::MariaDb => Ok(Session::MySql(
                MySqlDriver::start(need_runtime()?, MySqlFlavor::MariaDb, opts).await?,
            )),
            Dialect::Sqlite => Ok(Session::Sqlite(SqliteDriver::start(opts).await?)),
            Dialect::CockroachDb => Ok(Session::Cockroach(
                CockroachDriver::start(need_runtime()?, opts).await?,
            )),
            Dialect::ClickHouse => Ok(Session::ClickHouse(
                ClickHouseDriver::start(need_runtime()?, opts).await?,
            )),
            Dialect::SqlServer => Ok(Session::SqlServer(
                MssqlDriver::start(need_runtime()?, opts).await?,
            )),
            Dialect::Oracle => Ok(Session::Oracle(
                OracleDriver::start(need_runtime()?, opts).await?,
            )),
        }
    }

    /// Container id (server dialects).
    pub fn container_id(&self) -> Option<&str> {
        match self {
            Session::Postgres(d) => Some(d.container_id()),
            Session::MySql(d) => Some(d.container_id()),
            Session::Sqlite(_) => None,
            Session::Cockroach(d) => Some(d.container_id()),
            Session::ClickHouse(d) => Some(d.container_id()),
            Session::SqlServer(d) => Some(d.container_id()),
            Session::Oracle(d) => Some(d.container_id()),
        }
    }
}

impl DialectDriver for Session {
    fn dialect(&self) -> Dialect {
        match self {
            Session::Postgres(d) => d.dialect(),
            Session::MySql(d) => d.dialect(),
            Session::Sqlite(d) => d.dialect(),
            Session::Cockroach(d) => d.dialect(),
            Session::ClickHouse(d) => d.dialect(),
            Session::SqlServer(d) => d.dialect(),
            Session::Oracle(d) => d.dialect(),
        }
    }

    fn image(&self) -> Option<&ImageRef> {
        match self {
            Session::Postgres(d) => d.image(),
            Session::MySql(d) => d.image(),
            Session::Sqlite(d) => d.image(),
            Session::Cockroach(d) => d.image(),
            Session::ClickHouse(d) => d.image(),
            Session::SqlServer(d) => d.image(),
            Session::Oracle(d) => d.image(),
        }
    }

    async fn prepare(&mut self, scripts: &[ApplyScript]) -> Result<(), DriverError> {
        match self {
            Session::Postgres(d) => d.prepare(scripts).await,
            Session::MySql(d) => d.prepare(scripts).await,
            Session::Sqlite(d) => d.prepare(scripts).await,
            Session::Cockroach(d) => d.prepare(scripts).await,
            Session::ClickHouse(d) => d.prepare(scripts).await,
            Session::SqlServer(d) => d.prepare(scripts).await,
            Session::Oracle(d) => d.prepare(scripts).await,
        }
    }

    async fn apply(&mut self, script: &ApplyScript) -> Result<(), DriverError> {
        match self {
            Session::Postgres(d) => d.apply(script).await,
            Session::MySql(d) => d.apply(script).await,
            Session::Sqlite(d) => d.apply(script).await,
            Session::Cockroach(d) => d.apply(script).await,
            Session::ClickHouse(d) => d.apply(script).await,
            Session::SqlServer(d) => d.apply(script).await,
            Session::Oracle(d) => d.apply(script).await,
        }
    }

    async fn introspect(&mut self) -> Result<SchemaModel, DriverError> {
        match self {
            Session::Postgres(d) => d.introspect().await,
            Session::MySql(d) => d.introspect().await,
            Session::Sqlite(d) => d.introspect().await,
            Session::Cockroach(d) => d.introspect().await,
            Session::ClickHouse(d) => d.introspect().await,
            Session::SqlServer(d) => d.introspect().await,
            Session::Oracle(d) => d.introspect().await,
        }
    }

    async fn finish(self) -> Result<(), DriverError> {
        match self {
            Session::Postgres(d) => d.finish().await,
            Session::MySql(d) => d.finish().await,
            Session::Sqlite(d) => d.finish().await,
            Session::Cockroach(d) => d.finish().await,
            Session::ClickHouse(d) => d.finish().await,
            Session::SqlServer(d) => d.finish().await,
            Session::Oracle(d) => d.finish().await,
        }
    }
}

/// File name for a unit uploaded into a container: `<seq>-<sanitized id>.sql`
/// using only `[A-Za-z0-9._-]`, so the database's error context still names
/// the migration.
pub(crate) fn unit_file_name(seq: usize, unit_id: &str) -> String {
    let mut clean: String = unit_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    if clean.to_ascii_lowercase().ends_with(".sql") {
        clean.truncate(clean.len() - 4);
    }
    format!("{seq:04}-{clean}.sql")
}

/// A random throwaway password for a sandbox superuser. The container has
/// no network, so this only keeps the images' entrypoints happy.
pub(crate) fn throwaway_password() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Ensure `image`, start a sandbox from `spec` and wait for `probe`; the
/// container is removed if it never becomes ready.
pub(crate) async fn start_container(
    rt: &DockerRuntime,
    image: &ImageRef,
    spec: &SandboxSpec,
    probe: &ReadinessProbe,
) -> Result<SandboxContainer, DriverError> {
    rt.ensure_image(image, |_| {}).await?;
    let container = rt.start_sandbox(spec).await?;
    if let Err(e) = container.wait_ready(probe).await {
        let _ = container.remove().await;
        return Err(e.into());
    }
    Ok(container)
}

/// Fixed throwaway database name (KTD8).
pub const DATABASE: &str = "schemahouse";

/// Checks the exec that created [`DATABASE`]: on failure the driver is finished (its
/// container removed) before the error is returned.
pub(crate) async fn database_created<D: DialectDriver>(
    driver: D,
    out: Result<ExecOutput, EngineError>,
) -> Result<D, DriverError> {
    let err = match out {
        Ok(o) if o.success() => return Ok(driver),
        Ok(o) => DriverError::Setup(format!(
            "creating the database failed: {}",
            clean_db_message(&o.stderr)
        )),
        Err(e) => e.into(),
    };
    driver.finish().await.ok();
    Err(err)
}

/// Fails when the catalog query's output was cut at the exec output limit.
pub(crate) fn ensure_catalog_complete(out: &ExecOutput) -> Result<(), DriverError> {
    if out.truncated {
        return Err(DriverError::Introspection(
            "catalog output exceeded the output limit".into(),
        ));
    }
    Ok(())
}

/// Classify a failed unit exec: a full disk budget, else
/// [`DriverError::UnitFailed`] with stderr (or stdout when stderr is empty).
pub(crate) fn unit_failure(unit_id: &str, out: ExecOutput) -> DriverError {
    if crate::exec::looks_like_disk_full(&out.stderr)
        || crate::exec::looks_like_disk_full(&out.stdout)
    {
        return DriverError::DiskLimitExceeded {
            unit_id: Some(unit_id.to_string()),
            detail: clean_db_message(&out.stderr),
        };
    }
    let msg = if !out.stderr.trim().is_empty() {
        out.stderr
    } else if !out.stdout.trim().is_empty() {
        out.stdout
    } else {
        format!(
            "the client exited with code {}",
            out.exit_code
                .map_or_else(|| "unknown".to_string(), |c| c.to_string())
        )
    };
    DriverError::unit_failed(unit_id, &msg)
}

/// Shared validation of finished introspection output.
pub(crate) fn finish_model(mut model: SchemaModel) -> Result<SchemaModel, DriverError> {
    model.normalize();
    sh_model::limits::check_schema(&model)
        .map_err(|e| DriverError::Introspection(redact(&e.to_string())))?;
    Ok(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_file_names_are_safe_and_recognizable() {
        assert_eq!(
            unit_file_name(12, "20240105090100_create_users.sql"),
            "0012-20240105090100_create_users.sql"
        );
        assert_eq!(unit_file_name(1, "a b/../c"), "0001-a_b_.._c.sql");
        assert_eq!(unit_file_name(3, ""), "0003-.sql");
        assert!(unit_file_name(1, &"x".repeat(500)).len() < 140);
    }

    #[test]
    fn unit_failed_redacts_and_caps() {
        let e = DriverError::unit_failed("7", "ERROR: bad postgres://u:hunter2@h/db\n");
        let DriverError::UnitFailed {
            unit_id,
            db_message,
        } = &e
        else {
            panic!()
        };
        assert_eq!(unit_id, "7");
        assert!(!db_message.contains("hunter2"), "{db_message}");
        assert_eq!(e.unit_id(), Some("7"));
        assert_eq!(e.kind(), "unit_failed");
        let big = DriverError::unit_failed("1", &"é".repeat(MAX_DB_MESSAGE_BYTES));
        let DriverError::UnitFailed { db_message, .. } = big else {
            panic!()
        };
        assert!(db_message.len() <= MAX_DB_MESSAGE_BYTES + 3);
    }

    #[test]
    fn engine_errors_in_units_keep_the_unit() {
        let e = DriverError::from_engine_in_unit(
            "u9",
            EngineError::Timeout {
                what: "command `psql`".into(),
                after: Duration::from_secs(3),
            },
        );
        assert_eq!(e.kind(), "timeout");
        assert_eq!(e.unit_id(), Some("u9"));
        let e = DriverError::from_engine_in_unit("u9", EngineError::other("boom"));
        assert_eq!(e.unit_id(), None);
    }

    #[test]
    fn dialect_mapping() {
        assert_eq!(server_dialect(Dialect::Sqlite), None);
        assert_eq!(
            server_dialect(Dialect::MariaDb),
            Some(ServerDialect::MariaDb)
        );
        assert!(Dialect::ALL.iter().all(|d| is_supported(*d)));
    }

    #[test]
    fn emulation_flags() {
        assert!(is_emulated_on(Dialect::SqlServer, "aarch64"));
        assert!(is_emulated_on(Dialect::Oracle, "aarch64"));
        assert!(!is_emulated_on(Dialect::PostgreSql, "aarch64"));
        assert!(!is_emulated_on(Dialect::SqlServer, "x86_64"));
        assert!(!is_emulated_on(Dialect::Oracle, "x86_64"));
    }

    #[test]
    fn unit_failure_prefers_stderr_and_detects_full_disks() {
        let out = |code, stdout: &str, stderr: &str| ExecOutput {
            exit_code: code,
            stdout: stdout.into(),
            stderr: stderr.into(),
            truncated: false,
        };
        let e = unit_failure("u", out(Some(1), "noise", "Code: 62. DB::Exception: x"));
        assert_eq!(e.kind(), "unit_failed");
        assert!(e.to_string().contains("Code: 62"));
        let e = unit_failure("u", out(Some(1), "ORA-00942", ""));
        assert!(e.to_string().contains("ORA-00942"));
        let e = unit_failure("u", out(None, "", ""));
        assert!(e.to_string().contains("unknown"), "{e}");
        let e = unit_failure("u", out(Some(1), "", "No space left on device"));
        assert_eq!(e.kind(), "disk_limit_exceeded");
        assert_eq!(e.unit_id(), Some("u"));
    }

    #[tokio::test]
    async fn server_dialects_need_docker_and_sql_server_needs_the_eula_first() {
        for d in [Dialect::Oracle, Dialect::ClickHouse, Dialect::CockroachDb] {
            let err = Session::start(d, None, &SessionOptions::default())
                .await
                .unwrap_err();
            assert_eq!(err.kind(), "engine_missing", "{d}");
        }
        // The EULA check comes before anything else, even the Docker check.
        let err = Session::start(Dialect::SqlServer, None, &SessionOptions::default())
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "eula_not_accepted");
        assert!(preflight(Dialect::SqlServer, &SessionOptions::default()).is_err());
        assert!(preflight(Dialect::Oracle, &SessionOptions::default()).is_ok());
        let accepted = SessionOptions {
            accept_mssql_eula: true,
            ..SessionOptions::default()
        };
        let err = Session::start(Dialect::SqlServer, None, &accepted)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "engine_missing");
        let err = Session::start(Dialect::PostgreSql, None, &SessionOptions::default())
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "engine_missing");
    }
}
