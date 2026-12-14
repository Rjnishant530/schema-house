//! SQL Server driver: `sqlcmd` (mssql-tools18) inside the sandboxed official
//! image (KTD4, KTD5).
//!
//! - The image's EULA must be accepted in the app
//!   ([`SessionOptions::accept_mssql_eula`]); without it, starting fails
//!   with [`EngineError::EulaNotAccepted`] before any image work.
//! - The container gets at least 2 GiB of memory (SQL Server refuses to
//!   start with less). The server binary is started from a copy without its
//!   file capability ([`SERVER_CMD`]), so the image runs under the default
//!   sandbox capability allowlist. Its data files live in the writable layer, so the
//!   layer is polled during every unit and fails as "disk limit exceeded"
//!   when it grows more than `data_cap_bytes` past its size at readiness.
//! - The `sa` password is random and reaches `sqlcmd` through the
//!   `SQLCMDPASSWORD` exec environment, never the command line.
//! - Each unit runs in one `sqlcmd` session (so `SET` options and temp tables
//!   carry across `GO` batches as in production): `sqlcmd -b -r0 -I -y 0
//!   -f 65001 -C -i /tmp/<file>`. The uploaded file is the unit with a
//!   `PRINT` marker batch before each `GO` batch ([`super::mssql_batches`]),
//!   so a failure names the batch it happened in.
//! - `transactional` is not applied (DDL batches commit as sqlcmd runs them).
//! - Introspection runs `catalog/mssql.sql` (`FOR JSON`) and joins the rows
//!   sqlcmd splits the result into.

use std::time::Duration;

use sh_model::{ApplyScript, Dialect, SchemaModel};

use super::mssql_batches::{instrument, last_marker, split_batches};
use super::{
    DATABASE, DialectDriver, DriverError, SessionOptions, clean_db_message, finish_model,
    start_container, unit_failure, unit_file_name,
};
use crate::catalog;
use crate::error::EngineError;
use crate::exec::{DiskWatch, ExecRequest, ReadinessProbe};
use crate::images::{ImageRef, ServerDialect, default_image};
use crate::runtime::{DockerRuntime, SandboxContainer};
use crate::sandbox::SandboxSpec;
/// `sqlcmd` from mssql-tools18 as shipped in the image.
pub const SQLCMD: &str = "/opt/mssql-tools18/bin/sqlcmd";
/// SQL Server's documented minimum memory.
pub const MIN_MEMORY_BYTES: u64 = 2048 * 1024 * 1024;
const SERVER: &str = "127.0.0.1,1433";

/// The server command (the image's entrypoint script still runs first).
///
/// `/opt/mssql/bin/sqlservr` carries the file capability
/// `cap_net_bind_service=ep`. The sandbox drops every capability outside its
/// allowlist, and the kernel refuses to exec a binary whose file
/// capabilities exceed the bounding set ("Operation not permitted"). A plain
/// copy has no file capabilities (they live in an xattr `cp` does not keep)
/// and the server never binds a port below 1024, so the copy runs fine.
pub const SERVER_CMD: &str = "mkdir -p /tmp/schemahouse-mssql/bin     && cp /opt/mssql/bin/sqlservr /tmp/schemahouse-mssql/bin/sqlservr     && ln -sfn /opt/mssql/lib /tmp/schemahouse-mssql/lib     && exec /tmp/schemahouse-mssql/bin/sqlservr";

/// SQL Server throwaway database in a sandbox container.
#[derive(Debug)]
pub struct MssqlDriver {
    container: Option<SandboxContainer>,
    image: ImageRef,
    opts: SessionOptions,
    password: String,
    disk_limit: u64,
    seq: usize,
}

/// Fail unless the SQL Server EULA was accepted (checked before any pull).
pub fn check_eula(opts: &SessionOptions) -> Result<(), DriverError> {
    if opts.accept_mssql_eula {
        Ok(())
    } else {
        Err(DriverError::Engine(EngineError::EulaNotAccepted {
            product: "Microsoft SQL Server".into(),
        }))
    }
}

/// A random `sa` password meeting SQL Server's complexity rules (upper,
/// lower, digit and symbol).
fn sa_password() -> String {
    format!("Sh{}!a9", super::throwaway_password())
}

/// The sandbox spec for a SQL Server session.
pub fn sandbox_spec(
    rt: &DockerRuntime,
    image: &ImageRef,
    opts: &SessionOptions,
    password: &str,
) -> SandboxSpec {
    let mut spec = SandboxSpec::new(image.clone(), rt.session_id());
    spec.limits.memory_bytes = opts.memory_bytes.max(MIN_MEMORY_BYTES);
    // sqlservr runs many worker threads.
    spec.limits.pids = spec.limits.pids.max(1024);
    // Leave headroom below the cgroup limit for the process itself.
    let limit_mb = spec.limits.memory_bytes / (1024 * 1024) * 3 / 4;
    spec.env.push(("ACCEPT_EULA".into(), "Y".into()));
    spec.env.push(("MSSQL_PID".into(), "Developer".into()));
    spec.env
        .push(("MSSQL_SA_PASSWORD".into(), password.to_string()));
    spec.env
        .push(("MSSQL_MEMORY_LIMIT_MB".into(), limit_mb.to_string()));
    spec.env.push(("LC_ALL".into(), "C".into()));
    spec.cmd = Some(vec!["/bin/sh".into(), "-c".into(), SERVER_CMD.into()]);
    spec
}

fn sqlcmd_args(database: Option<&str>) -> Vec<String> {
    let mut cmd: Vec<String> = [SQLCMD, "-S", SERVER, "-U", "sa", "-C", "-b", "-l", "10"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    if let Some(db) = database {
        cmd.push("-d".into());
        cmd.push(db.into());
    }
    cmd
}

fn sqlcmd_request(cmd: Vec<String>, password: &str, timeout: Duration) -> ExecRequest {
    ExecRequest::new(cmd, timeout)
        .env("SQLCMDPASSWORD", password)
        .env("LC_ALL", "C")
        .env("LC_MESSAGES", "C")
}

/// TCP-loopback readiness probe.
pub fn readiness_probe(opts: &SessionOptions, password: &str) -> ReadinessProbe {
    let mut cmd = sqlcmd_args(None);
    cmd.extend(["-Q".to_string(), "SET NOCOUNT ON; SELECT 1".to_string()]);
    let mut probe = ReadinessProbe::new(cmd, opts.ready_timeout);
    probe.env.push(("SQLCMDPASSWORD".into(), password.into()));
    probe.env.push(("LC_ALL".into(), "C".into()));
    probe
}

impl MssqlDriver {
    /// Check the EULA, ensure the image, start the sandbox, wait for TCP
    /// readiness and create the database.
    pub async fn start(rt: &DockerRuntime, opts: &SessionOptions) -> Result<Self, DriverError> {
        check_eula(opts)?;
        let image = opts
            .image
            .clone()
            .unwrap_or_else(|| default_image(ServerDialect::SqlServer).image_ref());
        let password = sa_password();
        let container = start_container(
            rt,
            &image,
            &sandbox_spec(rt, &image, opts, &password),
            &readiness_probe(opts, &password),
        )
        .await?;
        let mut driver = MssqlDriver {
            container: Some(container),
            image,
            opts: opts.clone(),
            password,
            disk_limit: u64::MAX,
            seq: 0,
        };
        if let Err(e) = driver.init().await {
            driver.finish().await.ok();
            return Err(e);
        }
        Ok(driver)
    }

    async fn init(&mut self) -> Result<(), DriverError> {
        let mut cmd = sqlcmd_args(None);
        cmd.extend([
            "-Q".to_string(),
            format!("SET NOCOUNT ON; CREATE DATABASE [{DATABASE}];"),
        ]);
        let c = self.container()?;
        let out = c
            .exec(&sqlcmd_request(cmd, &self.password, self.opts.unit_timeout))
            .await?;
        if !out.success() {
            return Err(DriverError::Setup(format!(
                "creating the database failed: {}",
                clean_db_message(&format!("{}{}", out.stdout, out.stderr))
            )));
        }
        let baseline = c.writable_layer_size().await?;
        self.disk_limit = baseline.saturating_add(self.opts.data_cap_bytes);
        Ok(())
    }

    pub fn container_id(&self) -> &str {
        self.container.as_ref().map_or("", SandboxContainer::id)
    }

    fn container(&self) -> Result<&SandboxContainer, DriverError> {
        self.container
            .as_ref()
            .ok_or_else(|| DriverError::InvalidState("the SQL Server session has finished".into()))
    }

    fn disk_watch(&self) -> DiskWatch {
        DiskWatch {
            limit_bytes: self.disk_limit,
            interval: Duration::from_secs(2),
        }
    }
}

impl DialectDriver for MssqlDriver {
    fn dialect(&self) -> Dialect {
        Dialect::SqlServer
    }

    fn image(&self) -> Option<&ImageRef> {
        Some(&self.image)
    }

    async fn apply(&mut self, script: &ApplyScript) -> Result<(), DriverError> {
        self.seq += 1;
        let file = unit_file_name(self.seq, &script.id);
        let batches = split_batches(&script.sql);
        let instrumented = instrument(&batches);
        let c = self.container()?;
        let path = c
            .upload_script(&file, instrumented.as_bytes())
            .await
            .map_err(|e| DriverError::from_engine_in_unit(&script.id, e))?;
        let mut cmd = sqlcmd_args(Some(DATABASE));
        cmd.extend(
            ["-r0", "-I", "-y", "0", "-f", "65001", "-i", &path]
                .iter()
                .map(|s| s.to_string()),
        );
        let req = sqlcmd_request(cmd, &self.password, self.opts.unit_timeout)
            .disk_watch(self.disk_watch());
        let out = c
            .exec(&req)
            .await
            .map_err(|e| DriverError::from_engine_in_unit(&script.id, e))?;
        if out.success() {
            c.check_disk(self.disk_limit)
                .await
                .map_err(|e| DriverError::from_engine_in_unit(&script.id, e))?;
            return Ok(());
        }
        let batch = last_marker(&out.stdout);
        let mut err = unit_failure(&script.id, out);
        if let (DriverError::UnitFailed { db_message, .. }, Some(n)) = (&mut err, batch)
            && let Some(b) = batches.get(n - 1)
        {
            *db_message = clean_db_message(&format!(
                "batch {n} of {} (starting at line {}): {db_message}",
                batches.len(),
                b.start_line
            ));
        }
        Err(err)
    }

    async fn introspect(&mut self) -> Result<SchemaModel, DriverError> {
        let c = self.container()?;
        let path = c
            .upload_script("schemahouse-catalog.sql", catalog::MSSQL_SQL.as_bytes())
            .await
            .map_err(DriverError::from_engine_in_introspection)?;
        let mut cmd = sqlcmd_args(Some(DATABASE));
        cmd.extend(
            ["-r0", "-I", "-y", "0", "-f", "65001", "-i", &path]
                .iter()
                .map(|s| s.to_string()),
        );
        let out = c
            .exec(&sqlcmd_request(
                cmd,
                &self.password,
                self.opts.introspect_timeout,
            ))
            .await
            .map_err(DriverError::from_engine_in_introspection)?;
        if !out.success() {
            return Err(DriverError::Introspection(clean_db_message(&format!(
                "{}{}",
                out.stderr, out.stdout
            ))));
        }
        super::ensure_catalog_complete(&out)?;
        let json = catalog::mssql::join_for_json_rows(&out.stdout);
        let model =
            catalog::mssql::parse(&json).map_err(|e| DriverError::Introspection(e.to_string()))?;
        finish_model(model)
    }

    async fn finish(mut self) -> Result<(), DriverError> {
        if let Some(c) = self.container.take() {
            c.remove().await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eula_gate() {
        let err = check_eula(&SessionOptions::default()).unwrap_err();
        assert_eq!(err.kind(), "eula_not_accepted");
        assert!(err.to_string().contains("EULA"), "{err}");
        let opts = SessionOptions {
            accept_mssql_eula: true,
            ..SessionOptions::default()
        };
        assert!(check_eula(&opts).is_ok());
    }

    #[test]
    fn sa_password_is_complex() {
        let p = sa_password();
        assert!(p.len() >= 8);
        assert!(p.chars().any(|c| c.is_ascii_uppercase()));
        assert!(p.chars().any(|c| c.is_ascii_lowercase()));
        assert!(p.chars().any(|c| c.is_ascii_digit()));
        assert!(p.chars().any(|c| !c.is_ascii_alphanumeric()));
    }

    #[test]
    fn the_password_never_reaches_the_command_line() {
        let req = sqlcmd_request(
            sqlcmd_args(Some(DATABASE)),
            "Secret!1",
            Duration::from_secs(1),
        );
        assert!(!req.cmd.iter().any(|a| a.contains("Secret")));
        assert!(
            req.env
                .iter()
                .any(|(k, v)| k == "SQLCMDPASSWORD" && v == "Secret!1")
        );
    }
}
