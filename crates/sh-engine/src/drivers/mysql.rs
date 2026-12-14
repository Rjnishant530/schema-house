//! MySQL and MariaDB driver: the image's own `mysql` / `mariadb` client
//! inside the sandbox (KTD5).
//!
//! - Units run with `source /tmp/<file>` (so `DELIMITER` works; MariaDB adds
//!   `--abort-source-on-error`, without which it continues after an error) against the
//!   fixed database `schemahouse` (KTD8), with `--raw
//!   --default-character-set=utf8mb4` and C-locale messages.
//! - Credentials and the TCP-loopback connection settings live in a client
//!   option file uploaded into the container; nothing goes on the command line.
//! - `transactional` is not applied: MySQL DDL commits implicitly, so a
//!   wrapping transaction would not make a unit atomic.
//! - Introspection runs `catalog/mysql.sql` or `catalog/mariadb.sql`.

use std::time::Duration;

use sh_model::{ApplyScript, Dialect, SchemaModel};

use super::{
    DATABASE, DialectDriver, DriverError, SessionOptions, finish_model, throwaway_password,
    unit_file_name,
};
use crate::catalog;
use crate::exec::{ExecRequest, ReadinessProbe};
use crate::images::{ImageRef, ServerDialect, default_image};
use crate::runtime::{DockerRuntime, SandboxContainer};
use crate::sandbox::{SandboxSpec, TmpfsMount};
const DATA_DIR: &str = "/var/lib/mysql";
const CLIENT_CNF_DIR: &str = "/tmp";
const CLIENT_CNF_FILE: &str = "schemahouse-client.cnf";

/// MySQL or MariaDB: same protocol, different binaries and catalog details.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MySqlFlavor {
    MySql,
    MariaDb,
}

impl MySqlFlavor {
    pub fn dialect(self) -> Dialect {
        match self {
            MySqlFlavor::MySql => Dialect::MySql,
            MySqlFlavor::MariaDb => Dialect::MariaDb,
        }
    }

    fn server_dialect(self) -> ServerDialect {
        match self {
            MySqlFlavor::MySql => ServerDialect::MySql,
            MySqlFlavor::MariaDb => ServerDialect::MariaDb,
        }
    }

    fn client(self) -> &'static str {
        match self {
            MySqlFlavor::MySql => "mysql",
            MySqlFlavor::MariaDb => "mariadb",
        }
    }

    fn admin(self) -> &'static str {
        match self {
            MySqlFlavor::MySql => "mysqladmin",
            MySqlFlavor::MariaDb => "mariadb-admin",
        }
    }

    fn env_prefix(self) -> &'static str {
        match self {
            MySqlFlavor::MySql => "MYSQL",
            MySqlFlavor::MariaDb => "MARIADB",
        }
    }

    fn catalog_sql(self) -> &'static str {
        match self {
            MySqlFlavor::MySql => catalog::MYSQL_SQL,
            MySqlFlavor::MariaDb => catalog::MARIADB_SQL,
        }
    }

    fn catalog_flavor(self) -> catalog::mysql::Flavor {
        match self {
            MySqlFlavor::MySql => catalog::mysql::Flavor::MySql,
            MySqlFlavor::MariaDb => catalog::mysql::Flavor::MariaDb,
        }
    }
}

/// MySQL / MariaDB throwaway database in a sandbox container.
#[derive(Debug)]
pub struct MySqlDriver {
    container: Option<SandboxContainer>,
    flavor: MySqlFlavor,
    image: ImageRef,
    opts: SessionOptions,
    cnf_path: String,
    seq: usize,
}

/// The sandbox spec for a MySQL / MariaDB session.
pub fn sandbox_spec(
    rt: &DockerRuntime,
    flavor: MySqlFlavor,
    image: &ImageRef,
    opts: &SessionOptions,
    password: &str,
) -> SandboxSpec {
    let mut spec = SandboxSpec::new(image.clone(), rt.session_id());
    spec.limits.memory_bytes = opts.memory_bytes;
    spec.data_tmpfs = Some(TmpfsMount {
        path: DATA_DIR.to_string(),
        size_bytes: opts.data_cap_bytes,
    });
    let p = flavor.env_prefix();
    spec.env
        .push((format!("{p}_ROOT_PASSWORD"), password.to_string()));
    spec.env
        .push((format!("{p}_DATABASE"), DATABASE.to_string()));
    spec.env.push(("LC_ALL".into(), "C".into()));
    // Arguments are appended to the server command by the entrypoint. No
    // binary log (it only grows), no performance schema (memory).
    let mut args = vec!["--performance-schema=OFF".to_string()];
    if flavor == MySqlFlavor::MySql {
        args.push("--skip-log-bin".to_string());
    }
    spec.cmd = Some(args);
    spec
}

fn client_cnf(flavor: MySqlFlavor, password: &str) -> String {
    let ssl = match flavor {
        // MySQL 8.4 root uses caching_sha2_password, which needs TLS (or an
        // RSA key exchange) even on loopback: keep the default PREFERRED.
        MySqlFlavor::MySql => "",
        MySqlFlavor::MariaDb => "skip-ssl",
    };
    format!(
        "[client]\nuser=root\npassword=\"{password}\"\nhost=127.0.0.1\nport=3306\nprotocol=TCP\n{ssl}\n"
    )
}

impl MySqlDriver {
    /// Ensure the image, start the sandbox and wait until it accepts TCP.
    pub async fn start(
        rt: &DockerRuntime,
        flavor: MySqlFlavor,
        opts: &SessionOptions,
    ) -> Result<Self, DriverError> {
        let image = opts
            .image
            .clone()
            .unwrap_or_else(|| default_image(flavor.server_dialect()).image_ref());
        rt.ensure_image(&image, |_| {}).await?;
        let password = throwaway_password();
        let container = rt
            .start_sandbox(&sandbox_spec(rt, flavor, &image, opts, &password))
            .await?;
        let mut driver = MySqlDriver {
            container: Some(container),
            flavor,
            image,
            opts: opts.clone(),
            cnf_path: format!("{CLIENT_CNF_DIR}/{CLIENT_CNF_FILE}"),
            seq: 0,
        };
        if let Err(e) = driver.init(&password).await {
            if let Some(c) = driver.container.take() {
                let _ = c.remove().await;
            }
            return Err(e);
        }
        Ok(driver)
    }

    async fn init(&mut self, password: &str) -> Result<(), DriverError> {
        let path = self
            .container()?
            .upload_file(
                CLIENT_CNF_DIR,
                CLIENT_CNF_FILE,
                client_cnf(self.flavor, password).as_bytes(),
            )
            .await?;
        self.cnf_path = path;
        let probe = self.readiness_probe();
        self.container()?.wait_ready(&probe).await?;
        Ok(())
    }

    /// TCP-loopback readiness probe (the init-time server has no networking).
    pub fn readiness_probe(&self) -> ReadinessProbe {
        let mut probe = ReadinessProbe::new(
            [
                self.flavor.admin().to_string(),
                format!("--defaults-extra-file={}", self.cnf_path),
                "ping".to_string(),
            ],
            self.opts.ready_timeout,
        );
        probe.env.push(("LC_ALL".into(), "C".into()));
        probe
    }

    pub fn flavor(&self) -> MySqlFlavor {
        self.flavor
    }

    pub fn container_id(&self) -> &str {
        self.container.as_ref().map_or("", SandboxContainer::id)
    }

    fn container(&self) -> Result<&SandboxContainer, DriverError> {
        self.container
            .as_ref()
            .ok_or_else(|| DriverError::InvalidState("the MySQL session has finished".into()))
    }

    fn client_request(&self, extra: &[&str], command: &str, timeout: Duration) -> ExecRequest {
        let mut cmd: Vec<String> = vec![
            self.flavor.client().to_string(),
            format!("--defaults-extra-file={}", self.cnf_path),
            "--raw".to_string(),
            "--default-character-set=utf8mb4".to_string(),
            "--batch".to_string(),
        ];
        if self.flavor == MySqlFlavor::MariaDb {
            // The MariaDB client otherwise keeps going after a failed
            // statement inside `source` (verified with mariadb:11.4).
            cmd.push("--abort-source-on-error".to_string());
        }
        cmd.extend(extra.iter().map(|s| s.to_string()));
        cmd.push(DATABASE.to_string());
        cmd.push("-e".to_string());
        cmd.push(command.to_string());
        ExecRequest::new(cmd, timeout)
            .env("LC_ALL", "C")
            .env("LC_MESSAGES", "C")
    }
}

impl DialectDriver for MySqlDriver {
    fn dialect(&self) -> Dialect {
        self.flavor.dialect()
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
        let req = self.client_request(&[], &format!("source {path}"), self.opts.unit_timeout);
        let out = c
            .exec(&req)
            .await
            .map_err(|e| DriverError::from_engine_in_unit(&script.id, e))?;
        // The client stops at the first failing statement and exits 1; an
        // ERROR line on stderr is also treated as failure, defensively.
        let stderr_error = out
            .stderr
            .lines()
            .any(|l| l.starts_with("ERROR ") || l.starts_with("ERROR:"));
        if out.success() && !stderr_error {
            return Ok(());
        }
        if crate::exec::looks_like_disk_full(&out.stderr) {
            return Err(DriverError::DiskLimitExceeded {
                unit_id: Some(script.id.clone()),
                detail: super::clean_db_message(&out.stderr),
            });
        }
        let msg = if out.stderr.trim().is_empty() {
            &out.stdout
        } else {
            &out.stderr
        };
        Err(DriverError::unit_failed(&script.id, msg))
    }

    async fn introspect(&mut self) -> Result<SchemaModel, DriverError> {
        let c = self.container()?;
        let path = c
            .upload_script(
                "schemahouse-catalog.sql",
                self.flavor.catalog_sql().as_bytes(),
            )
            .await
            .map_err(DriverError::from_engine_in_introspection)?;
        let req = self.client_request(
            &["--skip-column-names"],
            &format!("source {path}"),
            self.opts.introspect_timeout,
        );
        let out = c
            .exec(&req)
            .await
            .map_err(DriverError::from_engine_in_introspection)?;
        if !out.success() || out.stderr.lines().any(|l| l.starts_with("ERROR")) {
            return Err(DriverError::Introspection(super::clean_db_message(
                &out.stderr,
            )));
        }
        super::ensure_catalog_complete(&out)?;
        let model = catalog::mysql::parse(&out.stdout, self.flavor.catalog_flavor())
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
    fn client_option_file_never_needs_the_command_line() {
        let cnf = client_cnf(MySqlFlavor::MariaDb, "abc");
        assert!(cnf.starts_with("[client]\n"));
        assert!(cnf.contains("password=\"abc\""));
        assert!(cnf.contains("protocol=TCP"));
        assert!(cnf.contains("skip-ssl"));
        assert!(!client_cnf(MySqlFlavor::MySql, "x").contains("ssl"));
    }

    #[test]
    fn flavors_map_to_their_tools() {
        assert_eq!(MySqlFlavor::MariaDb.client(), "mariadb");
        assert_eq!(MySqlFlavor::MySql.admin(), "mysqladmin");
        assert_eq!(MySqlFlavor::MariaDb.dialect(), Dialect::MariaDb);
        assert!(MySqlFlavor::MariaDb.catalog_sql().contains("cc.TABLE_NAME"));
    }
}
