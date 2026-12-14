//! PostgreSQL driver: `psql` inside the sandboxed official image (KTD5).
//!
//! - Each unit is uploaded and run with
//!   `psql -X -q -v ON_ERROR_STOP=1 [--single-transaction] -f /tmp/<file>`,
//!   with `PGCLIENTENCODING=UTF8` and `LC_MESSAGES=C`.
//! - Before the first unit, roles the migrations reference (`GRANT ... TO`,
//!   `REVOKE ... FROM`, `OWNER TO`, `SET ROLE`, `AUTHORIZATION`, ...) but never
//!   create are created as `NOLOGIN`, so grants to externally managed roles
//!   apply.
//! - A `CREATE EXTENSION` the image lacks is [`DriverError::ExtensionNotAvailable`].
//! - Introspection runs `catalog/postgres.sql`, which returns one JSON document.

use std::collections::BTreeSet;

use sh_model::{ApplyScript, Dialect, SchemaModel};

use super::sql_lex::{Flavor, Kind, Token, statements, tokenize};
use super::{
    DATABASE, DialectDriver, DriverError, SessionOptions, finish_model, start_container,
    throwaway_password, unit_file_name,
};
use crate::catalog;
use crate::exec::{ExecRequest, ReadinessProbe};
use crate::images::{ImageRef, ServerDialect, default_image};
use crate::runtime::{DockerRuntime, SandboxContainer};
use crate::sandbox::{SandboxSpec, TmpfsMount};
const SUPERUSER: &str = "postgres";
const DATA_DIR: &str = "/var/lib/postgresql/data";

/// PostgreSQL throwaway database in a sandbox container.
#[derive(Debug)]
pub struct PostgresDriver {
    container: Option<SandboxContainer>,
    image: ImageRef,
    opts: SessionOptions,
    seq: usize,
}

fn psql_request(args: &[&str], opts_timeout: std::time::Duration) -> ExecRequest {
    let mut cmd = vec![
        "psql",
        "-X",
        "-q",
        "-v",
        "ON_ERROR_STOP=1",
        "-U",
        SUPERUSER,
        "-d",
        DATABASE,
    ];
    cmd.extend_from_slice(args);
    ExecRequest::new(cmd, opts_timeout)
        .user("postgres")
        .env("PGCLIENTENCODING", "UTF8")
        .env("LC_MESSAGES", "C")
        .env("LC_ALL", "C")
}

/// The sandbox spec for a PostgreSQL session.
pub fn sandbox_spec(rt: &DockerRuntime, image: &ImageRef, opts: &SessionOptions) -> SandboxSpec {
    let mut spec = SandboxSpec::new(image.clone(), rt.session_id());
    spec.limits.memory_bytes = opts.memory_bytes;
    spec.data_tmpfs = Some(TmpfsMount {
        path: DATA_DIR.to_string(),
        size_bytes: opts.data_cap_bytes,
    });
    spec.env
        .push(("POSTGRES_PASSWORD".into(), throwaway_password()));
    spec.env.push(("POSTGRES_DB".into(), DATABASE.into()));
    spec.env.push(("LC_MESSAGES".into(), "C".into()));
    spec
}

/// TCP-loopback readiness probe (the init-time server is socket-only).
pub fn readiness_probe(opts: &SessionOptions) -> ReadinessProbe {
    ReadinessProbe::new(
        [
            "pg_isready",
            "-h",
            "127.0.0.1",
            "-p",
            "5432",
            "-U",
            SUPERUSER,
            "-d",
            DATABASE,
        ],
        opts.ready_timeout,
    )
}

impl PostgresDriver {
    /// Ensure the image, start the sandbox and wait until it accepts TCP.
    pub async fn start(rt: &DockerRuntime, opts: &SessionOptions) -> Result<Self, DriverError> {
        let image = opts
            .image
            .clone()
            .unwrap_or_else(|| default_image(ServerDialect::Postgres).image_ref());
        let container = start_container(
            rt,
            &image,
            &sandbox_spec(rt, &image, opts),
            &readiness_probe(opts),
        )
        .await?;
        Ok(PostgresDriver {
            container: Some(container),
            image,
            opts: opts.clone(),
            seq: 0,
        })
    }

    pub fn container_id(&self) -> &str {
        self.container.as_ref().map_or("", SandboxContainer::id)
    }

    fn container(&self) -> Result<&SandboxContainer, DriverError> {
        self.container
            .as_ref()
            .ok_or_else(|| DriverError::InvalidState("the PostgreSQL session has finished".into()))
    }
}

impl DialectDriver for PostgresDriver {
    fn dialect(&self) -> Dialect {
        Dialect::PostgreSql
    }

    fn image(&self) -> Option<&ImageRef> {
        Some(&self.image)
    }

    async fn prepare(&mut self, scripts: &[ApplyScript]) -> Result<(), DriverError> {
        let roles = external_roles(scripts.iter().map(|s| s.sql.as_str()));
        if roles.is_empty() {
            return Ok(());
        }
        let sql: String = roles
            .iter()
            .map(|r| format!("CREATE ROLE {} NOLOGIN;\n", quote_ident(r)))
            .collect();
        let c = self.container()?;
        let path = c
            .upload_script("0000-schemahouse-roles.sql", sql.as_bytes())
            .await?;
        let out = c
            .exec(&psql_request(&["-f", &path], self.opts.unit_timeout))
            .await?;
        if !out.success() {
            return Err(DriverError::Setup(format!(
                "creating referenced roles failed: {}",
                super::clean_db_message(&out.stderr)
            )));
        }
        Ok(())
    }

    async fn apply(&mut self, script: &ApplyScript) -> Result<(), DriverError> {
        self.seq += 1;
        let file = unit_file_name(self.seq, &script.id);
        let c = self.container()?;
        let path = c
            .upload_script(&file, script.sql.as_bytes())
            .await
            .map_err(|e| DriverError::from_engine_in_unit(&script.id, e))?;
        let mut args = vec!["-f", path.as_str()];
        if script.transactional {
            args.insert(0, "--single-transaction");
        }
        let out = c
            .exec(&psql_request(&args, self.opts.unit_timeout))
            .await
            .map_err(|e| DriverError::from_engine_in_unit(&script.id, e))?;
        if out.success() {
            return Ok(());
        }
        if let Some(name) = missing_extension(&out.stderr) {
            return Err(DriverError::ExtensionNotAvailable {
                unit_id: script.id.clone(),
                name,
            });
        }
        match out.into_result() {
            Err(crate::EngineError::DiskLimitExceeded { detail, .. }) => {
                Err(DriverError::DiskLimitExceeded {
                    unit_id: Some(script.id.clone()),
                    detail,
                })
            }
            Err(crate::EngineError::ExecFailed { stdout, stderr, .. }) => {
                let msg = if stderr.trim().is_empty() {
                    stdout
                } else {
                    stderr
                };
                Err(DriverError::unit_failed(&script.id, &msg))
            }
            Err(other) => Err(DriverError::from_engine_in_unit(&script.id, other)),
            Ok(_) => Ok(()),
        }
    }

    async fn introspect(&mut self) -> Result<SchemaModel, DriverError> {
        let c = self.container()?;
        let path = c
            .upload_script("schemahouse-catalog.sql", catalog::POSTGRES_SQL.as_bytes())
            .await
            .map_err(DriverError::from_engine_in_introspection)?;
        let out = c
            .exec(&psql_request(
                &["-A", "-t", "-f", &path],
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
        let model = catalog::postgres::parse(&out.stdout)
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

/// `"name"` with embedded quotes doubled.
pub(crate) fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Extension name from a psql error about a missing extension.
pub fn missing_extension(stderr: &str) -> Option<String> {
    // PostgreSQL 15+: `extension "postgis" is not available`.
    if let Some(pos) = stderr.find("extension \"") {
        let rest = &stderr[pos + "extension \"".len()..];
        if let Some(end) = rest.find('"')
            && rest[end..].starts_with("\" is not available")
        {
            return Some(rest[..end].to_string());
        }
    }
    // Older servers: `could not open extension control file ".../postgis.control"`.
    let marker = "could not open extension control file \"";
    if let Some(pos) = stderr.find(marker) {
        let rest = &stderr[pos + marker.len()..];
        let path = &rest[..rest.find('"')?];
        let file = path.rsplit('/').next()?;
        return file.strip_suffix(".control").map(str::to_string);
    }
    None
}

/// Roles that always exist or are not roles at all.
fn is_builtin_role(name: &str, quoted: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("pg_") {
        return true;
    }
    !quoted
        && matches!(
            lower.as_str(),
            "public" | "current_user" | "current_role" | "session_user" | "none" | "postgres"
        )
}

/// The role a token names: unquoted words fold to lower case.
fn role_name(sql: &str, t: &Token) -> Option<(String, bool)> {
    match &t.kind {
        Kind::Word => Some((t.text(sql).to_lowercase(), false)),
        Kind::Quoted(n) => Some((n.clone(), true)),
        _ => None,
    }
}

/// Parse `role [, role ...]` starting at `i` (an optional `GROUP` keyword
/// before each name is skipped).
fn role_list(sql: &str, toks: &[Token], mut i: usize, out: &mut Vec<(String, bool)>) {
    loop {
        if toks.get(i).is_some_and(|t| t.is_kw(sql, "GROUP")) {
            i += 1;
        }
        let Some(t) = toks.get(i) else { return };
        let Some(role) = role_name(sql, t) else {
            return;
        };
        out.push(role);
        if toks.get(i + 1).is_some_and(|t| t.is_punct(',')) {
            i += 2;
        } else {
            return;
        }
    }
}

/// Position of keyword `kw` at parenthesis depth 0 (first, or last).
fn find_top(sql: &str, toks: &[Token], kw: &str, last: bool) -> Option<usize> {
    let mut depth = 0i32;
    let mut found = None;
    for (i, t) in toks.iter().enumerate() {
        match t.kind {
            Kind::Punct('(') => depth += 1,
            Kind::Punct(')') => depth -= 1,
            _ if depth == 0 && t.is_kw(sql, kw) => {
                found = Some(i);
                if !last {
                    break;
                }
            }
            _ => {}
        }
    }
    found
}

/// Roles referenced by the scripts but never created by them, sorted.
/// Unquoted names are folded to lower case as PostgreSQL does.
pub fn external_roles<'a>(scripts: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut referenced: Vec<(String, bool)> = Vec::new();
    let mut created: BTreeSet<String> = BTreeSet::new();
    for sql in scripts {
        let sql = sh_model::strip_bom(sql);
        let tokens = tokenize(sql, Flavor::POSTGRES);
        for st in statements(&tokens) {
            scan_statement(sql, st, &mut referenced, &mut created);
        }
    }
    let mut out: BTreeSet<String> = BTreeSet::new();
    for (name, quoted) in referenced {
        if !is_builtin_role(&name, quoted) && !created.contains(&name) && !name.is_empty() {
            out.insert(name);
        }
    }
    out.into_iter().collect()
}

fn scan_statement(
    sql: &str,
    st: &[Token],
    referenced: &mut Vec<(String, bool)>,
    created: &mut BTreeSet<String>,
) {
    let kw = |i: usize, w: &str| st.get(i).is_some_and(|t| t.is_kw(sql, w));
    // CREATE ROLE / USER / GROUP <name>
    if kw(0, "CREATE")
        && (kw(1, "ROLE") || kw(1, "USER") || kw(1, "GROUP"))
        && !kw(2, "MAPPING")
        && let Some((name, _)) = st.get(2).and_then(|t| role_name(sql, t))
    {
        created.insert(name);
        return;
    }
    // ALTER ROLE / USER / GROUP <name> ...
    if kw(0, "ALTER") && (kw(1, "ROLE") || kw(1, "USER") || kw(1, "GROUP")) && !kw(2, "MAPPING") {
        role_list(sql, st, 2, referenced);
    }
    if kw(0, "GRANT")
        && let Some(to) = find_top(sql, st, "TO", true)
    {
        role_list(sql, st, to + 1, referenced);
        if find_top(sql, st, "ON", false).is_none_or(|on| on > to) {
            // Role membership: GRANT role [, ...] TO ...
            role_list(sql, st, 1, referenced);
        }
    }
    if kw(0, "REVOKE")
        && let Some(from) = find_top(sql, st, "FROM", true)
    {
        role_list(sql, st, from + 1, referenced);
        if find_top(sql, st, "ON", false).is_none_or(|on| on > from) {
            let mut i = 1;
            // REVOKE ADMIN|INHERIT|SET OPTION FOR role FROM ...
            if kw(2, "OPTION") && kw(3, "FOR") {
                i = 4;
            }
            role_list(sql, st, i, referenced);
        }
    }
    // ALTER DEFAULT PRIVILEGES ... GRANT ... TO role | REVOKE ... FROM role
    if kw(0, "ALTER") && kw(1, "DEFAULT") {
        for kw_name in ["TO", "FROM"] {
            if let Some(i) = find_top(sql, st, kw_name, true) {
                role_list(sql, st, i + 1, referenced);
            }
        }
    }
    if (kw(0, "CREATE") || kw(0, "ALTER"))
        && kw(1, "POLICY")
        && let Some(to) = find_top(sql, st, "TO", true)
    {
        role_list(sql, st, to + 1, referenced);
    }
    let default_privileges = kw(0, "ALTER") && kw(1, "DEFAULT");
    for i in 0..st.len() {
        // Two-keyword prefixes followed by a role list.
        let two_word = (kw(i, "OWNER") && kw(i + 1, "TO"))
            || (kw(i, "SET") && kw(i + 1, "ROLE"))
            || (kw(i, "GRANTED") && kw(i + 1, "BY"))
            || (kw(i, "OWNED") && kw(i + 1, "BY"))
            || (default_privileges && kw(i, "FOR") && (kw(i + 1, "ROLE") || kw(i + 1, "USER")));
        if two_word {
            role_list(sql, st, i + 2, referenced);
        } else if kw(i, "SET") && (kw(i + 1, "SESSION") || kw(i + 1, "LOCAL")) && kw(i + 2, "ROLE")
        {
            role_list(sql, st, i + 3, referenced);
        } else if kw(i, "AUTHORIZATION") && !kw(i + 1, "DEFAULT") {
            role_list(sql, st, i + 1, referenced);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_external_roles_and_skips_created_and_builtin_ones() {
        let scripts = [
            "CREATE ROLE app_writer NOLOGIN;\n\
             GRANT SELECT ON reports TO reporting_ro, \"Analytics Team\" WITH GRANT OPTION;\n\
             GRANT INSERT ON reports TO app_writer;\n\
             ALTER TABLE reports OWNER TO App_Owner;\n\
             REVOKE ALL ON reports FROM PUBLIC;\n\
             GRANT USAGE ON SCHEMA public TO CURRENT_USER, pg_read_all_data;",
            "SET ROLE migrator; RESET ROLE; SET ROLE NONE;\n\
             CREATE SCHEMA billing AUTHORIZATION billing_owner;\n\
             ALTER DEFAULT PRIVILEGES FOR ROLE deployer IN SCHEMA billing GRANT SELECT ON TABLES TO readers;\n\
             GRANT admins TO alice;\n\
             ALTER TABLE t RENAME TO t2; SET search_path TO billing;\n\
             CREATE POLICY p ON t TO auditors USING (true);",
            "CREATE FUNCTION f() RETURNS void LANGUAGE sql AS $$ GRANT x TO hidden_in_body; $$;\n\
             -- GRANT y TO hidden_in_comment;\n\
             SELECT 'GRANT z TO hidden_in_string';",
        ];
        assert_eq!(
            external_roles(scripts),
            vec![
                "Analytics Team",
                "admins",
                "alice",
                "app_owner",
                "auditors",
                "billing_owner",
                "deployer",
                "migrator",
                "readers",
                "reporting_ro",
            ]
        );
    }

    #[test]
    fn detects_missing_extensions() {
        let pg17 = "psql:/tmp/0001-x.sql:1: ERROR:  extension \"postgis\" is not available\n\
                    DETAIL:  Could not open extension control file \"/usr/local/share/postgresql/extension/postgis.control\": No such file or directory.\n\
                    HINT:  The extension must first be installed on the system where PostgreSQL is running.";
        assert_eq!(missing_extension(pg17).as_deref(), Some("postgis"));
        let old = "ERROR:  could not open extension control file \"/usr/share/postgresql/13/extension/pg_cron.control\": No such file or directory";
        assert_eq!(missing_extension(old).as_deref(), Some("pg_cron"));
        assert_eq!(missing_extension("ERROR:  syntax error"), None);
        assert_eq!(
            missing_extension("ERROR:  extension \"x\" already exists"),
            None
        );
    }

    #[test]
    fn quoting() {
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
    }
}
