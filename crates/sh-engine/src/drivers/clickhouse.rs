//! ClickHouse driver: the image's own `clickhouse-client` inside the
//! sandboxed server (KTD5).
//!
//! - The server keeps its data on the size-capped tmpfs data directory and
//!   gets a 2,048 process/thread limit (it runs ~680 threads idle). It
//!   runs without `IPC_LOCK`, `SYS_NICE` and `NET_ADMIN` (not in the sandbox
//!   allowlist); ClickHouse only logs that those optional features are off.
//! - Each unit is uploaded and run with `clickhouse-client --queries-file
//!   /tmp/<file>` against the fixed database `schemahouse` (KTD8). The client
//!   stops at the first failing query and exits non-zero.
//! - `transactional` is not applied: ClickHouse DDL is not transactional.
//! - Introspection runs `catalog/clickhouse.sql` (`FORMAT JSON`).

use sh_model::{ApplyScript, Dialect, SchemaModel};

use super::{
    DATABASE, DialectDriver, DriverError, SessionOptions, database_created, finish_model,
    start_container, unit_failure, unit_file_name,
};
use crate::catalog;
use crate::exec::{ExecRequest, ReadinessProbe};
use crate::images::{ImageRef, ServerDialect, default_image};
use crate::runtime::{DockerRuntime, SandboxContainer};
use crate::sandbox::{SandboxSpec, TmpfsMount};

const DATA_DIR: &str = "/var/lib/clickhouse";
/// Process/thread limit for the ClickHouse sandbox.
pub const PIDS: u64 = 2048;

/// ClickHouse throwaway database in a sandbox container.
#[derive(Debug)]
pub struct ClickHouseDriver {
    container: Option<SandboxContainer>,
    image: ImageRef,
    opts: SessionOptions,
    seq: usize,
}

/// The sandbox spec for a ClickHouse session.
pub fn sandbox_spec(rt: &DockerRuntime, image: &ImageRef, opts: &SessionOptions) -> SandboxSpec {
    let mut spec = SandboxSpec::new(image.clone(), rt.session_id());
    spec.limits.memory_bytes = opts.memory_bytes;
    // The server starts ~680 threads when idle (global thread pool,
    // background pools); 512 is not enough.
    spec.limits.pids = spec.limits.pids.max(PIDS);
    spec.data_tmpfs = Some(TmpfsMount {
        path: DATA_DIR.to_string(),
        size_bytes: opts.data_cap_bytes,
    });
    spec.env.push(("LC_ALL".into(), "C".into()));
    spec
}

fn client_request(args: &[&str], timeout: std::time::Duration) -> ExecRequest {
    let mut cmd = vec!["clickhouse-client", "--host", "127.0.0.1", "--port", "9000"];
    cmd.extend_from_slice(args);
    ExecRequest::new(cmd, timeout)
        .env("LC_ALL", "C")
        .env("LC_MESSAGES", "C")
}

/// TCP-loopback readiness probe.
pub fn readiness_probe(opts: &SessionOptions) -> ReadinessProbe {
    let mut probe = ReadinessProbe::new(
        [
            "clickhouse-client",
            "--host",
            "127.0.0.1",
            "--port",
            "9000",
            "--query",
            "SELECT 1",
        ],
        opts.ready_timeout,
    );
    probe.env.push(("LC_ALL".into(), "C".into()));
    probe
}

impl ClickHouseDriver {
    /// Ensure the image, start the sandbox, wait for TCP readiness and create
    /// the database.
    pub async fn start(rt: &DockerRuntime, opts: &SessionOptions) -> Result<Self, DriverError> {
        let image = opts
            .image
            .clone()
            .unwrap_or_else(|| default_image(ServerDialect::ClickHouse).image_ref());
        let container = start_container(
            rt,
            &image,
            &sandbox_spec(rt, &image, opts),
            &readiness_probe(opts),
        )
        .await?;
        let driver = ClickHouseDriver {
            container: Some(container),
            image,
            opts: opts.clone(),
            seq: 0,
        };
        let create = format!("CREATE DATABASE IF NOT EXISTS {DATABASE}");
        let out = driver
            .container()?
            .exec(&client_request(&["--query", &create], opts.unit_timeout))
            .await;
        database_created(driver, out).await
    }

    pub fn container_id(&self) -> &str {
        self.container.as_ref().map_or("", SandboxContainer::id)
    }

    fn container(&self) -> Result<&SandboxContainer, DriverError> {
        self.container
            .as_ref()
            .ok_or_else(|| DriverError::InvalidState("the ClickHouse session has finished".into()))
    }
}

impl DialectDriver for ClickHouseDriver {
    fn dialect(&self) -> Dialect {
        Dialect::ClickHouse
    }

    fn image(&self) -> Option<&ImageRef> {
        Some(&self.image)
    }

    async fn apply(&mut self, script: &ApplyScript) -> Result<(), DriverError> {
        self.seq += 1;
        let file = unit_file_name(self.seq, &script.id);
        let c = self.container()?;
        let path = c
            .upload_script(&file, script.sql.as_bytes())
            .await
            .map_err(|e| DriverError::from_engine_in_unit(&script.id, e))?;
        let out = c
            .exec(&client_request(
                &["--database", DATABASE, "--queries-file", &path],
                self.opts.unit_timeout,
            ))
            .await
            .map_err(|e| DriverError::from_engine_in_unit(&script.id, e))?;
        if out.success() {
            return Ok(());
        }
        Err(unit_failure(&script.id, out))
    }

    async fn introspect(&mut self) -> Result<SchemaModel, DriverError> {
        let c = self.container()?;
        let path = c
            .upload_script(
                "schemahouse-catalog.sql",
                catalog::CLICKHOUSE_SQL.as_bytes(),
            )
            .await
            .map_err(DriverError::from_engine_in_introspection)?;
        let out = c
            .exec(&client_request(
                &["--database", DATABASE, "--queries-file", &path],
                self.opts.introspect_timeout,
            ))
            .await
            .map_err(DriverError::from_engine_in_introspection)?;
        if !out.success() {
            return Err(DriverError::Introspection(super::clean_db_message(
                &out.stderr,
            )));
        }
        super::ensure_catalog_complete(&out)?;
        let model = catalog::clickhouse::parse(&out.stdout)
            .map_err(|e| DriverError::Introspection(e.to_string()))?;
        finish_model(model)
    }

    async fn finish(mut self) -> Result<(), DriverError> {
        if let Some(c) = self.container.take() {
            c.remove().await?;
        }
        Ok(())
    }
}
