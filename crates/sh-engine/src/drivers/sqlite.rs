//! SQLite driver: in-process `rusqlite` (bundled) against a temp file,
//! hardened against untrusted migrations (KTD5):
//!
//! - `SQLITE_LIMIT_ATTACHED = 0` and an authorizer that denies `ATTACH`;
//!   `VACUUM` (which the authorizer never sees) is refused before it runs;
//! - defensive mode, `trusted_schema` off, extension loading off (C API flag
//!   and the `load_extension()` SQL function), `fts3_tokenizer` off;
//! - a progress-handler wall-clock timeout per unit;
//! - a hard heap limit, `SQLITE_LIMIT_LENGTH`, and `max_page_count` on the
//!   temp database; temp storage is kept in memory (under the heap limit);
//! - the authorizer denies PRAGMAs that would loosen those limits
//!   (`max_page_count`, `page_size`, `trusted_schema`, `temp_store`,
//!   `temp_store_directory`, `data_store_directory`, `mmap_size`,
//!   `hard_heap_limit`, `soft_heap_limit`, `writable_schema`) while allowing
//!   ordinary migration PRAGMAs such as `foreign_keys`.
//!
//! Introspection uses `pragma_table_list`, `pragma_table_xinfo`,
//! `pragma_foreign_key_list`, `pragma_index_list` / `pragma_index_xinfo`, plus
//! `sqlite_schema` for views, triggers, CHECKs and index expressions.
//! Docs: <https://www.sqlite.org/pragma.html>, <https://www.sqlite.org/c3ref/set_authorizer.html>,
//! <https://www.sqlite.org/security.html>.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::{Connection, OpenFlags, config::DbConfig};
use sh_model::{
    ApplyScript, CheckConstraint, Column, Dialect, FkAction, ForeignKey, Identity, Index,
    PrimaryKey, QualifiedName, SchemaModel, Table, TableKind, UniqueConstraint,
    UnrepresentedObject,
};

use super::sqlite_sql::{self, ConstraintKind};
use super::{DialectDriver, DriverError, SessionOptions, finish_model};
use crate::images::ImageRef;

const MIB: u64 = 1024 * 1024;

/// Process-wide SQLite heap ceiling. `sqlite3_hard_heap_limit64` is global to
/// the process, so it is a constant rather than a per-session option.
pub const HARD_HEAP_LIMIT_BYTES: i64 = 512 * 1024 * 1024;

/// PRAGMAs a migration may not run (they would loosen the sandbox).
pub const DENIED_PRAGMAS: &[&str] = &[
    "max_page_count",
    "page_size",
    "trusted_schema",
    "temp_store",
    "temp_store_directory",
    "data_store_directory",
    "mmap_size",
    "hard_heap_limit",
    "soft_heap_limit",
    "writable_schema",
];

/// SQL functions a migration may not call.
pub const DENIED_FUNCTIONS: &[&str] = &["load_extension", "fts3_tokenizer"];

/// Per-session SQLite limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqliteLimits {
    /// Largest string/blob/row (`SQLITE_LIMIT_LENGTH`), also used for SQL text.
    pub max_length: i32,
    /// `max_page_count` of the temp database (pages of 4096 bytes).
    pub max_page_count: u32,
    /// VM instructions between progress-handler checks.
    pub progress_ops: i32,
}

impl Default for SqliteLimits {
    fn default() -> Self {
        SqliteLimits {
            max_length: (64 * MIB) as i32,
            // 64 Ki pages x 4 KiB = 256 MiB.
            max_page_count: 65_536,
            progress_ops: 10_000,
        }
    }
}

struct Inner {
    conn: Connection,
}

/// Deadline shared with the progress handler.
#[derive(Default)]
struct Watchdog {
    deadline: Mutex<Option<Instant>>,
    fired: AtomicBool,
}

impl Watchdog {
    fn arm(&self, timeout: Duration) {
        self.fired.store(false, Ordering::SeqCst);
        *self.deadline.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + timeout);
    }

    fn disarm(&self) {
        *self.deadline.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Called by SQLite every `progress_ops` instructions; `true` interrupts.
    fn expired(&self) -> bool {
        let expired = self
            .deadline
            .lock()
            .map(|d| d.is_some_and(|d| Instant::now() >= d))
            .unwrap_or(true);
        if expired {
            self.fired.store(true, Ordering::SeqCst);
        }
        expired
    }
}

/// In-process SQLite throwaway database.
pub struct SqliteDriver {
    inner: Option<Arc<Mutex<Inner>>>,
    watchdog: Arc<Watchdog>,
    path: PathBuf,
    unit_timeout: Duration,
    introspect_timeout: Duration,
}

impl std::fmt::Debug for SqliteDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteDriver")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

fn sqlite_err(e: &rusqlite::Error) -> String {
    e.to_string()
}

fn setup_err(e: rusqlite::Error) -> DriverError {
    DriverError::Setup(super::clean_db_message(&sqlite_err(&e)))
}

fn introspect_err(e: rusqlite::Error) -> DriverError {
    DriverError::Introspection(super::clean_db_message(&sqlite_err(&e)))
}

static HEAP_LIMIT: Once = Once::new();

fn set_global_heap_limit() {
    HEAP_LIMIT.call_once(|| {
        // SAFETY: plain C call with an integer argument; thread-safe in a
        // SQLITE_THREADSAFE=1 build (the bundled default).
        unsafe {
            rusqlite::ffi::sqlite3_hard_heap_limit64(HARD_HEAP_LIMIT_BYTES);
        }
    });
}

fn authorize(ctx: AuthContext<'_>) -> Authorization {
    match ctx.action {
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        AuthAction::Pragma { pragma_name, .. }
            if DENIED_PRAGMAS
                .iter()
                .any(|p| p.eq_ignore_ascii_case(pragma_name)) =>
        {
            Authorization::Deny
        }
        AuthAction::Function { function_name }
            if DENIED_FUNCTIONS
                .iter()
                .any(|f| f.eq_ignore_ascii_case(function_name)) =>
        {
            Authorization::Deny
        }
        _ => Authorization::Allow,
    }
}

/// Open and harden a connection on `path` (KTD5).
fn open_hardened(
    path: &Path,
    limits: &SqliteLimits,
    watchdog: Arc<Watchdog>,
) -> Result<Connection, DriverError> {
    set_global_heap_limit();
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_EXRESCODE;
    let mut conn = Connection::open_with_flags(path, flags).map_err(setup_err)?;

    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(setup_err)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)
        .map_err(setup_err)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER, false)
        .map_err(setup_err)?;
    // SAFETY: `handle()` is the live connection owned by `conn`; the call
    // takes (int, int*) varargs as documented for this op.
    let rc = unsafe {
        rusqlite::ffi::sqlite3_db_config(
            conn.handle(),
            rusqlite::ffi::SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION,
            0 as std::ffi::c_int,
            std::ptr::null_mut::<std::ffi::c_int>(),
        )
    };
    if rc != rusqlite::ffi::SQLITE_OK {
        return Err(DriverError::Setup(format!(
            "cannot disable extension loading (code {rc})"
        )));
    }

    conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)
        .map_err(setup_err)?;
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, limits.max_length)
        .map_err(setup_err)?;
    conn.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, limits.max_length)
        .map_err(setup_err)?;

    // Settings the authorizer will protect from now on. The bundled build
    // enables foreign keys by default; stock SQLite (and dbmate) do not.
    conn.execute_batch(&format!(
        "PRAGMA max_page_count = {};\nPRAGMA temp_store = MEMORY;\nPRAGMA foreign_keys = OFF;",
        limits.max_page_count
    ))
    .map_err(setup_err)?;

    conn.progress_handler(limits.progress_ops.max(1), Some(move || watchdog.expired()))
        .map_err(setup_err)?;
    conn.authorizer(Some(authorize)).map_err(setup_err)?;
    Ok(conn)
}

/// Run every statement of `sql`, refusing `VACUUM`.
fn run_script(conn: &Connection, sql: &str) -> rusqlite::Result<()> {
    use rusqlite::fallible_iterator::FallibleIterator;
    let mut batch = rusqlite::Batch::new(conn, sql);
    while let Some(mut stmt) = batch.next()? {
        if stmt
            .expanded_sql()
            .is_some_and(|s| sqlite_sql::is_vacuum(&s))
        {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_AUTH),
                Some("VACUUM is not allowed in a SchemaHouse build".to_string()),
            ));
        }
        let mut rows = stmt.raw_query();
        while rows.next()?.is_some() {}
    }
    Ok(())
}

impl SqliteDriver {
    /// Create the temp database and harden the connection.
    pub async fn start(opts: &SessionOptions) -> Result<SqliteDriver, DriverError> {
        let path = std::env::temp_dir().join(format!(
            "schemahouse-{}.sqlite3",
            uuid::Uuid::new_v4().simple()
        ));
        let watchdog = Arc::new(Watchdog::default());
        let limits = opts.sqlite;
        let (p, w) = (path.clone(), watchdog.clone());
        let conn = tokio::task::spawn_blocking(move || open_hardened(&p, &limits, w))
            .await
            .map_err(|e| DriverError::Setup(format!("SQLite setup task failed: {e}")))?;
        let conn = match conn {
            Ok(c) => c,
            Err(e) => {
                remove_db_files(&path);
                return Err(e);
            }
        };
        Ok(SqliteDriver {
            inner: Some(Arc::new(Mutex::new(Inner { conn }))),
            watchdog,
            path,
            unit_timeout: opts.unit_timeout,
            introspect_timeout: opts.introspect_timeout,
        })
    }

    /// Path of the temp database file (removed by `finish` / drop).
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn inner(&self) -> Result<Arc<Mutex<Inner>>, DriverError> {
        self.inner
            .clone()
            .ok_or_else(|| DriverError::InvalidState("the SQLite session has finished".into()))
    }

    /// Run `f` on a blocking thread with the connection locked and the
    /// watchdog armed for `timeout`.
    async fn with_conn<T: Send + 'static>(
        &self,
        timeout: Duration,
        f: impl FnOnce(&Connection) -> T + Send + 'static,
    ) -> Result<(T, bool), DriverError> {
        let inner = self.inner()?;
        let watchdog = self.watchdog.clone();
        tokio::task::spawn_blocking(move || {
            let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
            watchdog.arm(timeout);
            let out = f(&guard.conn);
            watchdog.disarm();
            (out, watchdog.fired.load(Ordering::SeqCst))
        })
        .await
        .map_err(|e| DriverError::InvalidState(format!("SQLite task failed: {e}")))
    }
}

fn remove_db_files(path: &Path) {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }
}

impl Drop for SqliteDriver {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            drop(inner);
            remove_db_files(&self.path);
        }
    }
}

impl DialectDriver for SqliteDriver {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn image(&self) -> Option<&ImageRef> {
        None
    }

    async fn apply(&mut self, script: &ApplyScript) -> Result<(), DriverError> {
        let sql = sh_model::strip_bom(&script.sql).to_string();
        let transactional = script.transactional;
        let timeout = self.unit_timeout;
        let (result, fired) = self
            .with_conn(timeout, move |conn| {
                if transactional {
                    conn.execute_batch("BEGIN")?;
                    match run_script(conn, &sql) {
                        Ok(()) => conn.execute_batch("COMMIT"),
                        Err(e) => {
                            if !conn.is_autocommit() {
                                let _ = conn.execute_batch("ROLLBACK");
                            }
                            Err(e)
                        }
                    }
                } else {
                    run_script(conn, &sql)
                }
            })
            .await?;
        match result {
            Ok(()) => Ok(()),
            Err(_) if fired => Err(DriverError::Timeout {
                unit_id: Some(script.id.clone()),
                what: format!("migration {}", script.id),
                after: timeout,
            }),
            Err(e) => Err(DriverError::unit_failed(&script.id, &sqlite_err(&e))),
        }
    }

    async fn introspect(&mut self) -> Result<SchemaModel, DriverError> {
        let timeout = self.introspect_timeout;
        let (result, fired) = self.with_conn(timeout, introspect).await?;
        match result {
            Ok(model) => finish_model(model),
            Err(_) if fired => Err(DriverError::Timeout {
                unit_id: None,
                what: "introspection".into(),
                after: timeout,
            }),
            Err(e) => Err(introspect_err(e)),
        }
    }

    async fn finish(mut self) -> Result<(), DriverError> {
        if let Some(inner) = self.inner.take() {
            let path = self.path.clone();
            tokio::task::spawn_blocking(move || {
                drop(inner);
                remove_db_files(&path);
            })
            .await
            .map_err(|e| DriverError::InvalidState(format!("SQLite cleanup failed: {e}")))?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- introspection

/// One foreign key from `pragma_foreign_key_list`: referenced table, (from, to)
/// column pairs, ON UPDATE, ON DELETE.
type FkRows = (String, Vec<(String, Option<String>)>, String, String);

struct XColumn {
    name: String,
    data_type: String,
    notnull: bool,
    default: Option<String>,
    pk: i64,
    hidden: i64,
}

fn introspect(conn: &Connection) -> rusqlite::Result<SchemaModel> {
    let mut model = SchemaModel::new();
    model.schemas.insert(String::new());

    // Stored CREATE statements by (type, name).
    let mut schema_sql: BTreeMap<(String, String), (String, Option<String>)> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT type, name, tbl_name, sql FROM main.sqlite_schema ORDER BY type, name",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let ty: String = r.get(0)?;
            let name: String = r.get(1)?;
            let tbl: String = r.get(2)?;
            let sql: Option<String> = r.get(3)?;
            schema_sql.insert((ty, name), (tbl, sql));
        }
    }
    let sql_of = |ty: &str, name: &str| -> Option<&str> {
        schema_sql
            .get(&(ty.to_string(), name.to_string()))
            .and_then(|(_, s)| s.as_deref())
    };

    let mut tables: Vec<(String, String)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT name, type FROM pragma_table_list WHERE schema = 'main' ORDER BY name",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            tables.push((r.get(0)?, r.get(1)?));
        }
    }

    for (name, ty) in &tables {
        if name.starts_with("sqlite_") {
            continue;
        }
        match ty.as_str() {
            "table" | "view" => {}
            "virtual" => {
                model.unrepresented.push(UnrepresentedObject {
                    kind: "virtual_table".into(),
                    schema: String::new(),
                    name: name.clone(),
                    table: None,
                    detail: sql_of("table", name).map(str::to_string),
                });
                continue;
            }
            _ => continue, // shadow tables of virtual tables
        }
        let is_view = ty == "view";
        let mut table = Table::new(QualifiedName::unqualified(name));
        table.kind = if is_view {
            TableKind::View
        } else {
            TableKind::Table
        };
        let create_sql = sql_of(ty, name).unwrap_or_default().to_string();
        if is_view {
            table.view_definition = sqlite_sql::view_query(&create_sql);
        }
        let parsed = if is_view {
            sqlite_sql::TableSql::default()
        } else {
            sqlite_sql::parse_create_table(&create_sql)
        };

        // Columns.
        let mut xcols = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT name, type, \"notnull\", dflt_value, pk, hidden \
                 FROM pragma_table_xinfo(?1) ORDER BY cid",
            )?;
            let mut rows = stmt.query([name])?;
            while let Some(r) = rows.next()? {
                xcols.push(XColumn {
                    name: r.get(0)?,
                    data_type: r.get(1)?,
                    notnull: r.get::<_, i64>(2)? != 0,
                    default: r.get(3)?,
                    pk: r.get(4)?,
                    hidden: r.get(5)?,
                });
            }
        }
        let pk_cols: Vec<&XColumn> = {
            let mut v: Vec<&XColumn> = xcols.iter().filter(|c| c.pk > 0).collect();
            v.sort_by_key(|c| c.pk);
            v
        };
        let rowid_alias =
            pk_cols.len() == 1 && pk_cols[0].data_type.eq_ignore_ascii_case("INTEGER");
        for c in &xcols {
            if c.hidden == 1 {
                continue; // hidden column of a virtual table
            }
            let sql_col = parsed.column(&c.name);
            let mut col = Column::new(c.name.clone(), c.data_type.clone());
            col.nullable = !(c.notnull || (rowid_alias && c.pk == 1));
            col.default = c.default.clone();
            if matches!(c.hidden, 2 | 3) {
                col.generated = Some(
                    sql_col
                        .and_then(|s| s.generated.clone())
                        .unwrap_or_default(),
                );
            }
            if sql_col.is_some_and(|s| s.autoincrement) {
                col.identity = Some(Identity::AutoIncrement);
            }
            table.columns.push(col);
        }
        if !is_view && !pk_cols.is_empty() {
            let columns: Vec<String> = pk_cols.iter().map(|c| c.name.clone()).collect();
            table.primary_key = Some(PrimaryKey {
                name: parsed.constraint_name(ConstraintKind::PrimaryKey, &columns),
                columns,
            });
        }

        if !is_view {
            // Foreign keys, grouped by id, columns ordered by seq.
            let mut fks: BTreeMap<i64, FkRows> = BTreeMap::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT id, seq, \"table\", \"from\", \"to\", on_update, on_delete \
                     FROM pragma_foreign_key_list(?1) ORDER BY id, seq",
                )?;
                let mut rows = stmt.query([name])?;
                while let Some(r) = rows.next()? {
                    let id: i64 = r.get(0)?;
                    let entry = fks.entry(id).or_insert_with(|| {
                        (String::new(), Vec::new(), String::new(), String::new())
                    });
                    entry.0 = r.get(2)?;
                    entry.1.push((r.get(3)?, r.get(4)?));
                    entry.2 = r.get(5)?;
                    entry.3 = r.get(6)?;
                }
            }
            for (_, (ref_table, pairs, on_update, on_delete)) in fks {
                let columns: Vec<String> = pairs.iter().map(|(f, _)| f.clone()).collect();
                let mut referenced: Vec<String> =
                    pairs.iter().filter_map(|(_, t)| t.clone()).collect();
                if referenced.len() != columns.len() {
                    referenced = primary_key_of(conn, &ref_table)?;
                }
                table.foreign_keys.push(ForeignKey {
                    name: parsed.constraint_name(ConstraintKind::ForeignKey, &columns),
                    columns,
                    referenced_table: QualifiedName::unqualified(&ref_table),
                    referenced_columns: referenced,
                    on_delete: FkAction::from_rule(&on_delete),
                    on_update: FkAction::from_rule(&on_update),
                });
            }

            for (cname, expr) in &parsed.checks {
                table.check_constraints.push(CheckConstraint {
                    name: cname.clone(),
                    expression: expr.clone(),
                });
            }
        }

        // Indexes and UNIQUE constraints.
        let mut index_list: Vec<(String, bool, String, bool)> = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1) ORDER BY name",
            )?;
            let mut rows = stmt.query([name])?;
            while let Some(r) = rows.next()? {
                index_list.push((
                    r.get(0)?,
                    r.get::<_, i64>(1)? != 0,
                    r.get(2)?,
                    r.get::<_, i64>(3)? != 0,
                ));
            }
        }
        for (iname, unique, origin, partial) in index_list {
            if origin == "pk" {
                continue;
            }
            let index_sql = sql_of("index", &iname)
                .map(sqlite_sql::parse_create_index)
                .unwrap_or_default();
            let mut columns = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT seqno, cid, name FROM pragma_index_xinfo(?1) WHERE key = 1 ORDER BY seqno",
                )?;
                let mut rows = stmt.query([&iname])?;
                while let Some(r) = rows.next()? {
                    let seqno: i64 = r.get(0)?;
                    let cid: i64 = r.get(1)?;
                    let cname: Option<String> = r.get(2)?;
                    let col = match (cid, cname) {
                        (-2, _) => index_sql
                            .terms
                            .get(usize::try_from(seqno).unwrap_or(usize::MAX))
                            .cloned()
                            .unwrap_or_else(|| "<expression>".to_string()),
                        (-1, _) => "rowid".to_string(),
                        (_, Some(n)) => n,
                        (_, None) => "<expression>".to_string(),
                    };
                    columns.push(col);
                }
            }
            if origin == "u" {
                table.unique_constraints.push(UniqueConstraint {
                    name: parsed.constraint_name(ConstraintKind::Unique, &columns),
                    columns,
                });
            } else {
                table.indexes.push(Index {
                    name: iname,
                    columns,
                    unique,
                    method: None,
                    predicate: if partial { index_sql.predicate } else { None },
                });
            }
        }
        model.insert_table(table);
    }

    // Triggers.
    for ((ty, name), (tbl, sql)) in &schema_sql {
        if ty == "trigger" {
            model.unrepresented.push(UnrepresentedObject {
                kind: "trigger".into(),
                schema: String::new(),
                name: name.clone(),
                table: Some(QualifiedName::unqualified(tbl)),
                detail: sql.as_deref().and_then(trigger_timing),
            });
        }
    }
    Ok(model)
}

/// "BEFORE UPDATE"-style summary of a trigger definition.
fn trigger_timing(sql: &str) -> Option<String> {
    let tokens = super::sql_lex::tokenize(sql, super::sql_lex::Flavor::SQLITE);
    let mut parts = Vec::new();
    for t in &tokens {
        let w = t.text(sql).to_ascii_uppercase();
        match w.as_str() {
            "BEFORE" | "AFTER" | "INSTEAD" if parts.is_empty() => parts.push(w),
            "OF" if parts.len() == 1 && parts[0] == "INSTEAD" => parts.push(w),
            "INSERT" | "UPDATE" | "DELETE" => {
                parts.push(w);
                break;
            }
            "ON" => break,
            _ => {}
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn primary_key_of(conn: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT name FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk")?;
    let names = stmt
        .query_map([table], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_timing_summaries() {
        assert_eq!(
            trigger_timing("CREATE TRIGGER t BEFORE UPDATE OF a ON b BEGIN SELECT 1; END")
                .as_deref(),
            Some("BEFORE UPDATE")
        );
        assert_eq!(
            trigger_timing("CREATE TRIGGER t INSTEAD OF INSERT ON v BEGIN SELECT 1; END")
                .as_deref(),
            Some("INSTEAD OF INSERT")
        );
        assert_eq!(
            trigger_timing("CREATE TRIGGER t DELETE ON b BEGIN SELECT 1; END").as_deref(),
            Some("DELETE")
        );
    }

    #[test]
    fn authorizer_denies_listed_pragmas_and_functions() {
        let deny = |action| {
            authorize(AuthContext {
                action,
                database_name: None,
                accessor: None,
            })
        };
        assert_eq!(
            deny(AuthAction::Pragma {
                pragma_name: "MAX_PAGE_COUNT",
                pragma_value: Some("1")
            }),
            Authorization::Deny
        );
        assert_eq!(
            deny(AuthAction::Pragma {
                pragma_name: "foreign_keys",
                pragma_value: Some("ON")
            }),
            Authorization::Allow
        );
        assert_eq!(
            deny(AuthAction::Function {
                function_name: "load_extension"
            }),
            Authorization::Deny
        );
        assert_eq!(
            deny(AuthAction::Attach { filename: "x" }),
            Authorization::Deny
        );
    }
}
