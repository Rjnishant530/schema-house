//! CockroachDB driver: the image's own `cockroach sql` client inside the
//! sandboxed single-node server (KTD5). CockroachDB speaks the PostgreSQL
//! dialect, so this driver follows the PostgreSQL one; the differences are
//! kept here and in `catalog/cockroach.sql`:
//!
//! - The server runs `start-single-node --insecure`, listening on loopback
//!   only, with its store on the size-capped tmpfs data directory. It gets
//!   at least 2 GiB of memory and a 1 GiB store, because Pebble preallocates
//!   ~350 MiB of write-ahead log right after start.
//! - Each unit is uploaded and run with `cockroach sql --insecure
//!   --set=errexit=true --file /tmp/<file>` against the fixed database
//!   `schemahouse` (KTD8). The client stops at the first error and exits 1.
//! - `transactional` is not applied: CockroachDB runs schema changes in
//!   explicit transactions with restrictions, so a wrapping transaction
//!   would change what a migration does.
//! - Introspection runs `catalog/cockroach.sql` (a PostgreSQL-catalog query
//!   adjusted for CockroachDB) and maps it with the PostgreSQL mapper.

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

const DATA_DIR: &str = "/cockroach/cockroach-data";
const HOST: &str = "127.0.0.1:26257";
/// Memory floor: the server needs ~600 MiB besides its tmpfs store (it was
/// OOM-killed under a 1 GiB limit with a 512 MiB store).
pub const MIN_MEMORY_BYTES: u64 = 2048 * 1024 * 1024;
/// Store floor: Pebble preallocates write-ahead-log files (~70 MiB each,
/// ~350 MiB right after start), which count against the tmpfs.
pub const MIN_DATA_BYTES: u64 = 1024 * 1024 * 1024;

/// CockroachDB throwaway database in a sandbox container.
#[derive(Debug)]
pub struct CockroachDriver {
    container: Option<SandboxContainer>,
    image: ImageRef,
    opts: SessionOptions,
    seq: usize,
}

/// The sandbox spec for a CockroachDB session.
pub fn sandbox_spec(rt: &DockerRuntime, image: &ImageRef, opts: &SessionOptions) -> SandboxSpec {
    let mut spec = SandboxSpec::new(image.clone(), rt.session_id());
    spec.limits.memory_bytes = opts.memory_bytes.max(MIN_MEMORY_BYTES);
    spec.data_tmpfs = Some(TmpfsMount {
        path: DATA_DIR.to_string(),
        size_bytes: opts.data_cap_bytes.max(MIN_DATA_BYTES),
    });
    spec.cmd = Some(
        [
            "start-single-node",
            "--insecure",
            "--listen-addr=127.0.0.1:26257",
            "--http-addr=127.0.0.1:8080",
            "--store=path=/cockroach/cockroach-data",
            // Keep the server well inside the container's memory limit,
            // which also holds the tmpfs store.
            "--cache=64MiB",
            "--max-sql-memory=192MiB",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    );
    spec.env.push(("LC_ALL".into(), "C".into()));
    spec
}

fn sql_request(args: &[&str], timeout: std::time::Duration) -> ExecRequest {
    let mut cmd = vec![
        "cockroach",
        "sql",
        "--insecure",
        "--host",
        HOST,
        "--set=errexit=true",
        "--set=show_times=false",
    ];
    cmd.extend_from_slice(args);
    ExecRequest::new(cmd, timeout)
        .env("LC_ALL", "C")
        .env("LC_MESSAGES", "C")
        .env("COCKROACH_SKIP_UPDATE_CHECK", "true")
}

/// TCP-loopback readiness probe.
pub fn readiness_probe(opts: &SessionOptions) -> ReadinessProbe {
    let mut probe = ReadinessProbe::new(
        [
            "cockroach",
            "sql",
            "--insecure",
            "--host",
            HOST,
            "-e",
            "SELECT 1",
        ],
        opts.ready_timeout,
    );
    probe.env.push(("LC_ALL".into(), "C".into()));
    probe
}

/// Extract the value printed by `cockroach sql --format=raw` for a
/// one-row, one-column result: the bytes after the `## <length>` line.
pub fn raw_single_value(stdout: &str) -> Option<&str> {
    let mut offset = 0;
    for line in stdout.split_inclusive('\n') {
        offset += line.len();
        if let Some(n) = line.trim_end().strip_prefix("## ")
            && let Ok(len) = n.trim().parse::<usize>()
        {
            return stdout.get(offset..offset + len);
        }
    }
    None
}

impl CockroachDriver {
    /// Ensure the image, start the sandbox, wait for TCP readiness and create
    /// the database.
    pub async fn start(rt: &DockerRuntime, opts: &SessionOptions) -> Result<Self, DriverError> {
        let image = opts
            .image
            .clone()
            .unwrap_or_else(|| default_image(ServerDialect::CockroachDb).image_ref());
        let container = start_container(
            rt,
            &image,
            &sandbox_spec(rt, &image, opts),
            &readiness_probe(opts),
        )
        .await?;
        let driver = CockroachDriver {
            container: Some(container),
            image,
            opts: opts.clone(),
            seq: 0,
        };
        let create = format!("CREATE DATABASE IF NOT EXISTS {DATABASE}");
        let out = driver
            .container()?
            .exec(&sql_request(&["-e", &create], opts.unit_timeout))
            .await;
        database_created(driver, out).await
    }

    pub fn container_id(&self) -> &str {
        self.container.as_ref().map_or("", SandboxContainer::id)
    }

    fn container(&self) -> Result<&SandboxContainer, DriverError> {
        self.container
            .as_ref()
            .ok_or_else(|| DriverError::InvalidState("the CockroachDB session has finished".into()))
    }
}

impl DialectDriver for CockroachDriver {
    fn dialect(&self) -> Dialect {
        Dialect::CockroachDb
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
            .exec(&sql_request(
                &["--database", DATABASE, "--file", &path],
                self.opts.unit_timeout,
            ))
            .await
            .map_err(|e| DriverError::from_engine_in_unit(&script.id, e))?;
        if out.success() && !out.stderr.lines().any(|l| l.starts_with("ERROR:")) {
            return Ok(());
        }
        Err(unit_failure(&script.id, out))
    }

    async fn introspect(&mut self) -> Result<SchemaModel, DriverError> {
        let c = self.container()?;
        let path = c
            .upload_script("schemahouse-catalog.sql", catalog::COCKROACH_SQL.as_bytes())
            .await
            .map_err(DriverError::from_engine_in_introspection)?;
        let out = c
            .exec(&sql_request(
                &["--database", DATABASE, "--format=raw", "--file", &path],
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
        let json = raw_single_value(&out.stdout).ok_or_else(|| {
            DriverError::Introspection("the catalog query printed no value".into())
        })?;
        let model = catalog::cockroach::parse(json)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_format_value_is_extracted_by_length() {
        let out = "# 1 column\n# row 1\n## 10\n{\"a\":\"\nb\"}\n# 1 row\n";
        assert_eq!(raw_single_value(out), Some("{\"a\":\"\nb\"}"));
        assert_eq!(raw_single_value("# 0 rows\n"), None);
        assert_eq!(raw_single_value("## 99\nshort"), None);
    }
}
