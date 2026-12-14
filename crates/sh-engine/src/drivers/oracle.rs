//! Oracle driver: SQL*Plus inside the sandboxed Oracle Database Free image
//! (`gvenzl/oracle-free:*-slim`), with the KTD5 sqlplus guardrails.
//!
//! - The image ships prebuilt data files, so the writable layer is polled
//!   during every unit (limit: its size at readiness plus `data_cap_bytes`).
//!   The container gets at least 4 GiB of memory: the first start
//!   decompresses the data files with 7-Zip, which was OOM-killed at 2 GiB.
//! - **Known limitation (verified with the pinned 23.26 image):** the
//!   database refuses to start in a container without a network interface
//!   (`ORA-00600: [ksipc: no private ips avail for use]`, `ORA-29701`). The
//!   sandbox uses `NetworkMode: none` (KTD4), so Oracle sessions fail at
//!   start-up with that message until the sandbox or image question is
//!   settled. Everything after start-up (user setup, wrapper, guardrails,
//!   catalog) was verified on the same image attached to an `--internal`
//!   network in a manual run.
//! - Start-up is slow: readiness uses [`SessionOptions::slow_ready_timeout`]
//!   and probes a TCP login to the `FREEPDB1` service (KTD4); running out of
//!   time is a [`DriverError::Engine`] timeout, never a unit failure.
//! - Migrations run as the user `SCHEMAHOUSE` (granted `DBA`, so scripts may
//!   create other users/schemas) in `FREEPDB1`. Passwords are random and live
//!   only in files inside the container, never on a command line.
//! - Each unit runs as `sqlplus -S -L /nolog @/tmp/<wrapper>`; the wrapper
//!   sets `WHENEVER SQLERROR EXIT FAILURE`, `WHENEVER OSERROR EXIT FAILURE`,
//!   `DEFINE OFF` (no `&` prompts), `SQLBLANKLINES ON`, connects, runs
//!   `@/tmp/<unit>` and appends `EXIT`. Output reporting an object "created
//!   with compilation errors" is a unit failure even though SQL*Plus exits 0.
//! - `transactional` is not applied (Oracle DDL commits implicitly).
//! - Introspection runs `catalog/oracle.sql` (JSON built as CLOB, printed as
//!   framed chunks).

use std::time::Duration;

use sh_model::{ApplyScript, Dialect, SchemaModel};

use super::{
    DialectDriver, DriverError, SessionOptions, clean_db_message, finish_model, unit_file_name,
};
use crate::catalog;
use crate::exec::{DiskWatch, ExecRequest, ReadinessProbe};
use crate::images::{ImageRef, ServerDialect, default_image};
use crate::runtime::{DockerRuntime, SandboxContainer};
use crate::sandbox::SandboxSpec;

/// The pluggable database migrations run in.
pub const SERVICE: &str = "FREEPDB1";
/// The user (schema) migrations run as.
pub const USER: &str = "SCHEMAHOUSE";
/// Memory floor (first-start 7-Zip decompression was OOM-killed at 2 GiB).
pub const MIN_MEMORY_BYTES: u64 = 4096 * 1024 * 1024;
/// The start-up failure of Oracle in a container without a network
/// interface.
pub const NO_NETWORK_MARKER: &str = "no private ips avail";
const CONNECT_HOST: &str = "//127.0.0.1:1521";
const PROBE_FILE: &str = "schemahouse-probe.sql";
const NLS_LANG: &str = "AMERICAN_AMERICA.AL32UTF8";

/// Oracle throwaway database in a sandbox container.
#[derive(Debug)]
pub struct OracleDriver {
    container: Option<SandboxContainer>,
    image: ImageRef,
    opts: SessionOptions,
    password: String,
    disk_limit: u64,
    seq: usize,
}

/// A random password (letters and digits, starting with a letter).
fn oracle_password() -> String {
    format!("Sh{}", super::throwaway_password())
}

/// `CONNECT user/"pw"@//127.0.0.1:1521/FREEPDB1`.
fn connect_line(user: &str, password: &str) -> String {
    format!("CONNECT {user}/\"{password}\"@{CONNECT_HOST}/{SERVICE}")
}

const GUARDRAILS: &str = "WHENEVER SQLERROR EXIT FAILURE\n\
                          WHENEVER OSERROR EXIT FAILURE\n\
                          SET DEFINE OFF\n\
                          SET SQLBLANKLINES ON\n\
                          SET ECHO OFF\n\
                          SET FEEDBACK ON\n\
                          SET SERVEROUTPUT OFF\n";

/// The wrapper SQL*Plus runs for one unit.
pub fn unit_wrapper(user: &str, password: &str, unit_path: &str) -> String {
    format!(
        "{GUARDRAILS}{}\n@{unit_path}\nEXIT\n",
        connect_line(user, password)
    )
}

/// The readiness probe script: a TCP login to the service.
fn probe_script(password: &str) -> String {
    format!(
        "WHENEVER SQLERROR EXIT FAILURE\nWHENEVER OSERROR EXIT FAILURE\n{}\nSELECT 1 FROM dual;\nEXIT\n",
        connect_line("SYSTEM", password)
    )
}

/// Whether SQL*Plus reported an object created or altered with compilation
/// errors (it exits 0 for those).
pub fn has_compilation_errors(stdout: &str) -> bool {
    stdout
        .to_ascii_lowercase()
        .contains("with compilation errors")
}

/// The part of SQL*Plus output that describes the failure: from the first
/// error/warning line to the end (SQL*Plus prints everything on stdout).
pub fn error_excerpt(stdout: &str) -> String {
    let lines: Vec<&str> = stdout.lines().collect();
    let start = lines.iter().position(|l| {
        let t = l.trim_start();
        t.starts_with("ERROR")
            || t.starts_with("ORA-")
            || t.starts_with("SP2-")
            || t.starts_with("PLS-")
            || t.starts_with("Warning:")
    });
    match start {
        Some(i) => lines[i..].join("\n"),
        None => stdout.to_string(),
    }
}

/// The sandbox spec for an Oracle session.
pub fn sandbox_spec(
    rt: &DockerRuntime,
    image: &ImageRef,
    opts: &SessionOptions,
    password: &str,
) -> SandboxSpec {
    let mut spec = SandboxSpec::new(image.clone(), rt.session_id());
    spec.limits.memory_bytes = opts.memory_bytes.max(MIN_MEMORY_BYTES);
    spec.limits.pids = spec.limits.pids.max(1024);
    spec.env
        .push(("ORACLE_PASSWORD".into(), password.to_string()));
    spec.env.push(("NLS_LANG".into(), NLS_LANG.into()));
    spec
}

fn sqlplus_request(script_path: &str, timeout: Duration) -> ExecRequest {
    ExecRequest::new(
        ["sqlplus", "-S", "-L", "/nolog", &format!("@{script_path}")],
        timeout,
    )
    .env("NLS_LANG", NLS_LANG)
    .env("LC_ALL", "C")
    .env("LC_MESSAGES", "C")
}

impl OracleDriver {
    /// Ensure the image, start the sandbox, wait for a TCP login to
    /// `FREEPDB1` and create the migration user.
    pub async fn start(rt: &DockerRuntime, opts: &SessionOptions) -> Result<Self, DriverError> {
        let image = opts
            .image
            .clone()
            .unwrap_or_else(|| default_image(ServerDialect::Oracle).image_ref());
        let password = oracle_password();
        let probe_path = format!("{}/{PROBE_FILE}", crate::exec::SCRIPT_DIR);
        let mut probe = ReadinessProbe::new(
            [
                "sqlplus".to_string(),
                "-S".into(),
                "-L".into(),
                "/nolog".into(),
                format!("@{probe_path}"),
            ],
            opts.slow_ready_timeout,
        );
        probe.env.push(("NLS_LANG".into(), NLS_LANG.into()));
        probe.interval = Duration::from_secs(2);
        probe.attempt_timeout = Duration::from_secs(30);
        let container = start_container_with_upload(
            rt,
            &image,
            &sandbox_spec(rt, &image, opts, &password),
            (PROBE_FILE, probe_script(&password)),
            &probe,
        )
        .await?;
        let mut driver = OracleDriver {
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
        let script = format!(
            "WHENEVER SQLERROR EXIT FAILURE\nWHENEVER OSERROR EXIT FAILURE\n{}\n\
             CREATE USER {USER} IDENTIFIED BY \"{pw}\" DEFAULT TABLESPACE users QUOTA UNLIMITED ON users;\n\
             GRANT DBA TO {USER};\n\
             EXIT\n",
            connect_line("SYSTEM", &self.password),
            pw = self.password
        );
        let c = self.container()?;
        let path = c
            .upload_script("0000-schemahouse-user.sql", script.as_bytes())
            .await?;
        let out = c
            .exec(&sqlplus_request(&path, self.opts.unit_timeout))
            .await?;
        if !out.success() {
            return Err(DriverError::Setup(format!(
                "creating the migration user failed: {}",
                clean_db_message(&error_excerpt(&out.stdout))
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
            .ok_or_else(|| DriverError::InvalidState("the Oracle session has finished".into()))
    }
}

/// Add the known cause to the "container exited" error Oracle gives when
/// it cannot start without a network interface.
pub fn explain_start_failure(e: crate::EngineError) -> crate::EngineError {
    match e {
        crate::EngineError::StartFailed { detail: msg } | crate::EngineError::Other(msg)
            if msg.contains(NO_NETWORK_MARKER) =>
        {
            crate::EngineError::StartFailed {
                detail: format!(
                    "Oracle Database cannot start inside the network-less sandbox (ORA-00600 ksipc: it needs a non-loopback network interface): {msg}"
                ),
            }
        }
        other => other,
    }
}

/// Like [`super::start_container`], but uploads a file (the probe script) right
/// after the container starts and before probing.
async fn start_container_with_upload(
    rt: &DockerRuntime,
    image: &ImageRef,
    spec: &SandboxSpec,
    (file, contents): (&str, String),
    probe: &ReadinessProbe,
) -> Result<SandboxContainer, DriverError> {
    rt.ensure_image(image, |_| {}).await?;
    let container = rt.start_sandbox(spec).await?;
    let ready = async {
        container.upload_script(file, contents.as_bytes()).await?;
        container.wait_ready(probe).await
    };
    if let Err(e) = ready.await {
        let _ = container.remove().await;
        return Err(explain_start_failure(e).into());
    }
    Ok(container)
}

impl DialectDriver for OracleDriver {
    fn dialect(&self) -> Dialect {
        Dialect::Oracle
    }

    fn image(&self) -> Option<&ImageRef> {
        Some(&self.image)
    }

    async fn apply(&mut self, script: &ApplyScript) -> Result<(), DriverError> {
        self.seq += 1;
        let file = unit_file_name(self.seq, &script.id);
        let wrapper_file = format!("{}.run.sql", file.trim_end_matches(".sql"));
        let c = self.container()?;
        let in_unit = |e| DriverError::from_engine_in_unit(&script.id, e);
        let unit_path = c
            .upload_script(&file, script.sql.as_bytes())
            .await
            .map_err(in_unit)?;
        let wrapper = unit_wrapper(USER, &self.password, &unit_path);
        let wrapper_path = c
            .upload_script(&wrapper_file, wrapper.as_bytes())
            .await
            .map_err(in_unit)?;
        let req = sqlplus_request(&wrapper_path, self.opts.unit_timeout).disk_watch(DiskWatch {
            limit_bytes: self.disk_limit,
            interval: Duration::from_secs(2),
        });
        let out = c.exec(&req).await.map_err(in_unit)?;
        if out.success() && !has_compilation_errors(&out.stdout) {
            c.check_disk(self.disk_limit).await.map_err(in_unit)?;
            return Ok(());
        }
        let text = format!("{}\n{}", out.stdout, out.stderr);
        if crate::exec::looks_like_disk_full(&text) || text.contains("ORA-01653") {
            return Err(DriverError::DiskLimitExceeded {
                unit_id: Some(script.id.clone()),
                detail: clean_db_message(&error_excerpt(&out.stdout)),
            });
        }
        let mut msg = error_excerpt(&out.stdout);
        if !out.stderr.trim().is_empty() {
            msg.push('\n');
            msg.push_str(&out.stderr);
        }
        if msg.trim().is_empty() {
            msg = format!(
                "sqlplus exited with code {}",
                out.exit_code
                    .map_or_else(|| "unknown".to_string(), |c| c.to_string())
            );
        }
        Err(DriverError::unit_failed(&script.id, &msg))
    }

    async fn introspect(&mut self) -> Result<SchemaModel, DriverError> {
        let script = format!(
            "WHENEVER SQLERROR EXIT FAILURE\nWHENEVER OSERROR EXIT FAILURE\n{}\n{}",
            connect_line(USER, &self.password),
            catalog::ORACLE_SQL
        );
        let c = self.container()?;
        let path = c
            .upload_script("schemahouse-catalog.sql", script.as_bytes())
            .await
            .map_err(DriverError::from_engine_in_introspection)?;
        let out = c
            .exec(&sqlplus_request(&path, self.opts.introspect_timeout))
            .await
            .map_err(DriverError::from_engine_in_introspection)?;
        if !out.success() {
            return Err(DriverError::Introspection(clean_db_message(
                &error_excerpt(&out.stdout),
            )));
        }
        super::ensure_catalog_complete(&out)?;
        let json = catalog::oracle::unframe_chunks(&out.stdout);
        let model =
            catalog::oracle::parse(&json).map_err(|e| DriverError::Introspection(e.to_string()))?;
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
    fn wrapper_applies_every_guardrail() {
        let w = unit_wrapper(USER, "pw", "/tmp/0001-a.sql");
        for needle in [
            "WHENEVER SQLERROR EXIT FAILURE",
            "WHENEVER OSERROR EXIT FAILURE",
            "SET DEFINE OFF",
            "CONNECT SCHEMAHOUSE/\"pw\"@//127.0.0.1:1521/FREEPDB1",
            "@/tmp/0001-a.sql\nEXIT\n",
        ] {
            assert!(w.contains(needle), "{needle}");
        }
        assert!(w.find("WHENEVER SQLERROR").unwrap() < w.find("CONNECT").unwrap());
    }

    #[test]
    fn compilation_errors_are_failures() {
        assert!(has_compilation_errors(
            "\nWarning: View created with compilation errors.\n"
        ));
        assert!(has_compilation_errors(
            "Warning: Procedure created with compilation errors."
        ));
        assert!(!has_compilation_errors("\nView created.\n"));
    }

    #[test]
    fn error_excerpt_starts_at_the_error() {
        let out = "\nTable created.\n\nCREATE TABLE t (id NUMBER)\n             *\nERROR at line 1:\nORA-00955: name is already used by an existing object\n";
        assert!(error_excerpt(out).starts_with("ERROR at line 1:\nORA-00955"));
        assert_eq!(error_excerpt("nothing"), "nothing");
    }

    #[test]
    fn the_no_network_start_failure_is_explained() {
        let e = explain_start_failure(crate::EngineError::start_failed(
            "container exited with code 88 before becoming ready:
ORA-00600: internal error code, arguments: [ksipc: no private ips avail for use]",
        ));
        assert!(e.to_string().contains("network-less sandbox"), "{e}");
        assert_eq!(e.kind(), "start_failed");
        let t = explain_start_failure(crate::EngineError::Timeout {
            what: "database readiness".into(),
            after: Duration::from_secs(1),
        });
        assert_eq!(t.kind(), "timeout");
    }

    #[test]
    fn oracle_catalog_ends_with_exit() {
        assert!(catalog::ORACLE_SQL.trim_end().ends_with("EXIT"));
        assert!(catalog::ORACLE_SQL.contains("RETURNING CLOB"));
    }
}
