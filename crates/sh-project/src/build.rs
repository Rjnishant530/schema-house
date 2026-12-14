//! The build orchestrator (U10): migration source → throwaway database →
//! introspected schema with provenance, or a parse-only model (R8, R11,
//! KTD6, KTD9).
//!
//! ```text
//! build(input, mode, engine, cancel, progress)
//!   units from the adapter (or the pasted DDL as one unit)
//!   placeholders rendered with the input's values (KTD7), or NeedsValues
//!   the adapter's preamble: setup as a first script, session settings
//!   prepended to every unit (Flyway schemas)
//!   Auto:      engine.start → prepare → apply × N → introspect → finish
//!   ParseOnly: current schema dump, else every unit's up_sql, through sh-ddl
//!   → BuildResult { schema, built_from, provenance, warnings }
//! ```
//!
//! A build never writes files: persisting the result is the caller's job
//! (the project service), so a failed, cancelled or timed-out build leaves the diagram and
//! snapshot untouched. Cancellation is checked between steps (and while the
//! database starts); a whole-build wall clock bounds every step. Whatever
//! happens after the database started, it is released with `finish`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use sh_model::{
    ApplyScript, BuiltFrom, Dialect, Provenance, SchemaModel, Snapshot, SourceKind, fingerprint,
    strip_bom,
};
use sh_sources::{
    AdapterError, MigrationAdapter, MigrationUnit, Registry, RenderEnv, SourceFolder,
    SubstitutionError, context_fingerprint, render, render_all,
};
use tokio::time::Instant;

use crate::engine::{BuildEngine, EngineSession};
use crate::errors::BuildError;
use crate::progress::{BuildProgress, CancelToken, ProgressFn};

/// Default wall clock for a whole build.
pub const DEFAULT_BUILD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// The deadline used when a timeout is too large for the clock: about 30
/// years, as tokio's own timers do.
const FAR_FUTURE: Duration = Duration::from_secs(30 * 365 * 24 * 3600);

/// Unit id of pasted DDL run as a single unit ("Verify in database", R7).
pub const INLINE_DDL_UNIT_ID: &str = "pasted-ddl";

/// Script id of the adapter's preamble setup ([`sh_sources::Preamble`]),
/// applied before the first unit and never part of `built_from`.
pub const PREAMBLE_UNIT_ID: &str = "preamble";

/// `Provenance::introspector_version` of parse-only results.
pub const PARSER_VERSION: &str = "sh-ddl/0.1+sqlparser.0.64";

/// How long releasing the database may take after the build itself.
const FINISH_TIMEOUT: Duration = Duration::from_secs(120);

/// Execute in a real database, or parse without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildMode {
    /// Apply every unit to a throwaway database and introspect it (Docker
    /// for server dialects, in-process for SQLite). Fails with
    /// `EngineUnavailable` when Docker can't be used; the caller may then
    /// offer `ParseOnly`.
    Auto,
    /// No database: parse the schema dump when it is current, otherwise the
    /// concatenated migrations. The result says `executed: false`.
    ParseOnly,
}

/// Where the schema comes from.
#[derive(Clone)]
pub enum BuildSource<'a> {
    /// A migrations folder read by a format adapter.
    Migrations {
        folder: SourceFolder,
        adapter: &'a dyn MigrationAdapter,
    },
    /// Pasted DDL (R7), run as a single unit ([`INLINE_DDL_UNIT_ID`]).
    InlineDdl { sql: String },
}

impl<'a> BuildSource<'a> {
    /// A migrations source using the registry's adapter `adapter_id`.
    pub fn from_registry(
        registry: &'a Registry,
        adapter_id: &str,
        folder: SourceFolder,
    ) -> Result<Self, BuildError> {
        let adapter = registry.get(adapter_id).ok_or_else(|| {
            BuildError::Adapter(AdapterError::Unsupported {
                path: folder.dir().to_path_buf(),
                reason: format!("unknown migration format \"{adapter_id}\""),
            })
        })?;
        Ok(BuildSource::Migrations { folder, adapter })
    }
}

impl fmt::Debug for BuildSource<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildSource::Migrations { folder, adapter } => f
                .debug_struct("Migrations")
                .field("folder", &folder.dir())
                .field("adapter", &adapter.id())
                .finish(),
            BuildSource::InlineDdl { sql } => f
                .debug_struct("InlineDdl")
                .field("bytes", &sql.len())
                .finish(),
        }
    }
}

/// Everything a build needs. The dialect is resolved by the caller.
#[derive(Debug, Clone)]
pub struct BuildInput<'a> {
    pub source: BuildSource<'a>,
    pub dialect: Dialect,
    /// Wall clock for the whole build ([`DEFAULT_BUILD_TIMEOUT`]).
    pub timeout: Duration,
    /// Local throwaway values for placeholders (name -> value), from
    /// [`crate::LocalPrefs::env_values`]. Rendered into the applied
    /// scripts only, never into fingerprints (R11).
    pub values: BTreeMap<String, String>,
}

impl<'a> BuildInput<'a> {
    pub fn new(source: BuildSource<'a>, dialect: Dialect) -> Self {
        BuildInput {
            source,
            dialect,
            timeout: DEFAULT_BUILD_TIMEOUT,
            values: BTreeMap::new(),
        }
    }

    pub fn migrations(
        folder: SourceFolder,
        adapter: &'a dyn MigrationAdapter,
        dialect: Dialect,
    ) -> Self {
        Self::new(BuildSource::Migrations { folder, adapter }, dialect)
    }

    pub fn inline_ddl(sql: impl Into<String>, dialect: Dialect) -> Self {
        Self::new(BuildSource::InlineDdl { sql: sql.into() }, dialect)
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_values(mut self, values: BTreeMap<String, String>) -> Self {
        self.values = values;
        self
    }
}

/// A non-fatal problem found while building (parse-only replay mostly).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildWarning {
    /// The migration unit the warning is about, if it can be attributed.
    pub unit_id: Option<String>,
    /// The file the warning is about (migration file or schema dump).
    pub file: Option<PathBuf>,
    /// 1-based line in `file` (or in the pasted DDL); 0 = not line-specific.
    pub line: usize,
    pub message: String,
}

impl BuildWarning {
    fn general(message: impl Into<String>) -> Self {
        BuildWarning {
            unit_id: None,
            file: None,
            line: 0,
            message: message.into(),
        }
    }
}

impl fmt::Display for BuildWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let file = self
            .file
            .as_deref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        match (&file, &self.unit_id) {
            (Some(name), _) => write!(f, "{name}")?,
            (None, Some(id)) => write!(f, "{id}")?,
            (None, None) => {}
        }
        if self.line > 0 {
            write!(f, ":{}", self.line)?;
        }
        if file.is_some() || self.unit_id.is_some() || self.line > 0 {
            f.write_str(": ")?;
        }
        f.write_str(&self.message)
    }
}

/// A successful build: directly convertible into a [`Snapshot`].
#[derive(Debug, Clone, PartialEq)]
pub struct BuildResult {
    pub schema: SchemaModel,
    /// Every unit, in apply order, with its normalized fingerprint (KTD6).
    pub built_from: Vec<BuiltFrom>,
    pub provenance: Provenance,
    pub warnings: Vec<BuildWarning>,
}

impl BuildResult {
    pub fn executed(&self) -> bool {
        self.provenance.executed
    }

    pub fn to_snapshot(&self) -> Snapshot {
        Snapshot {
            provenance: self.provenance.clone(),
            built_from: self.built_from.clone(),
            schema: self.schema.clone(),
        }
    }

    pub fn into_snapshot(self) -> Snapshot {
        Snapshot {
            provenance: self.provenance,
            built_from: self.built_from,
            schema: self.schema,
        }
    }
}

impl From<BuildResult> for Snapshot {
    fn from(r: BuildResult) -> Snapshot {
        r.into_snapshot()
    }
}

/// One unit as the orchestrator handles it.
struct PlannedUnit {
    script: ApplyScript,
    file: Option<PathBuf>,
    fingerprint: String,
}

/// Run a build. See the module docs for the pipeline.
///
/// Adapter errors (including `Unsupported`) and missing placeholder values
/// ([`BuildError::NeedsValues`]) surface before any database starts.
/// Nothing is written to disk.
pub async fn build<E: BuildEngine>(
    input: &BuildInput<'_>,
    mode: BuildMode,
    engine: &E,
    cancel: &CancelToken,
    progress: impl Fn(BuildProgress) + Send + Sync,
) -> Result<BuildResult, BuildError> {
    let now = Instant::now();
    let deadline = now
        .checked_add(input.timeout)
        .unwrap_or_else(|| now + FAR_FUTURE);
    if cancel.is_cancelled() {
        return Err(BuildError::Cancelled);
    }
    let Plan {
        preamble,
        units,
        adapter_units,
    } = plan_units(input)?;
    let context = context_of(&input.source)?;
    let built_from: Vec<BuiltFrom> = units
        .iter()
        .map(|u| BuiltFrom {
            unit_id: u.script.id.clone(),
            fingerprint: u.fingerprint.clone(),
        })
        .collect();
    let ctx = Ctx {
        preamble: preamble.as_ref(),
        units: &units,
        dialect: input.dialect,
        timeout: input.timeout,
        deadline,
        cancel,
        progress: &progress,
    };
    let (schema, mut provenance, warnings) = match mode {
        BuildMode::Auto => ctx.execute(engine).await?,
        BuildMode::ParseOnly => ctx.parse_only(&input.source, &adapter_units).await?,
    };
    provenance.context_fingerprint = context;
    sh_model::limits::check_schema(&schema)
        .map_err(|e| BuildError::Limits(sh_engine::redact(&e.to_string())))?;
    progress(BuildProgress::Done);
    Ok(BuildResult {
        schema,
        built_from,
        provenance,
        warnings,
    })
}

/// What a build applies.
struct Plan {
    /// The adapter's preamble setup, applied before the first unit.
    preamble: Option<PlannedUnit>,
    /// Units in apply order, placeholders rendered and the preamble's
    /// session settings prepended.
    units: Vec<PlannedUnit>,
    /// The adapter's own units (for dump freshness).
    adapter_units: Vec<MigrationUnit>,
}

/// Units in apply order with their placeholders rendered and the adapter's
/// preamble applied, plus the adapter's own units. Fingerprints come from
/// the committed `up_sql`; the rendered text is only applied or parsed
/// (R11).
fn plan_units(input: &BuildInput<'_>) -> Result<Plan, BuildError> {
    match &input.source {
        BuildSource::Migrations { folder, adapter } => {
            let prepared = prepare_units(
                folder,
                *adapter,
                input.dialect,
                &input.values,
                MissingValues::Fail,
            )?;
            let planned = prepared
                .units
                .iter()
                .map(|p| PlannedUnit {
                    script: ApplyScript::new(&p.unit.id, p.sql.clone(), p.unit.transactional),
                    file: Some(p.unit.source_path.clone()),
                    fingerprint: p.unit.fingerprint.clone(),
                })
                .collect();
            let setup = (!prepared.setup.is_empty()).then(|| PlannedUnit {
                fingerprint: fingerprint(&prepared.setup),
                script: ApplyScript::new(PREAMBLE_UNIT_ID, prepared.setup, true),
                file: None,
            });
            Ok(Plan {
                preamble: setup,
                units: planned,
                adapter_units: prepared.units.into_iter().map(|p| p.unit).collect(),
            })
        }
        BuildSource::InlineDdl { sql } => Ok(Plan {
            preamble: None,
            units: vec![PlannedUnit {
                script: ApplyScript::new(INLINE_DDL_UNIT_ID, sql.clone(), true),
                file: None,
                fingerprint: fingerprint(sql),
            }],
            adapter_units: Vec::new(),
        }),
    }
}

/// What [`prepare_units`] does with a placeholder that has no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingValues {
    /// Fail with [`BuildError::NeedsValues`] naming every missing value
    /// (a build: nothing may run with a placeholder left in).
    Fail,
    /// Keep the committed text of each unit that misses a value (readers
    /// that only parse, such as migration provenance, which must not fail
    /// because a teammate has not entered local values yet).
    KeepText,
}

/// A migration unit with the SQL a build applies for it.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedUnit {
    pub unit: MigrationUnit,
    /// The unit's text with its placeholders rendered and the adapter's
    /// preamble session settings prepended on its first line (so line
    /// numbers stay the unit's own).
    pub sql: String,
}

/// The scripts a build applies for a migrations folder, in apply order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PreparedUnits {
    /// The adapter's preamble setup, applied once before the first unit
    /// (empty when there is none).
    pub setup: String,
    pub units: Vec<PreparedUnit>,
}

/// The adapter's units with exactly the text a build applies: placeholders
/// rendered with `values` (local throwaway values) and the built-ins of the
/// throwaway database, and the adapter's preamble applied. Anything that
/// replays migrations without a database (migration provenance, schema
/// history) reads them through this, so it sees what the build saw.
pub fn prepare_units(
    folder: &SourceFolder,
    adapter: &dyn MigrationAdapter,
    dialect: Dialect,
    values: &BTreeMap<String, String>,
    missing: MissingValues,
) -> Result<PreparedUnits, BuildError> {
    let units = adapter.units(folder)?;
    let preamble = adapter.preamble(folder, dialect)?.unwrap_or_default();
    let env = render_env(dialect, folder);
    let rendered = match missing {
        MissingValues::Fail => render_all(&units, values, &env)?,
        MissingValues::KeepText => units
            .iter()
            .map(|u| match render(u, values, &env) {
                Ok(sql) => Ok(sql),
                Err(SubstitutionError::NeedsValues { .. }) => Ok(u.up_sql.clone()),
                Err(e) => Err(e),
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    let units = units
        .into_iter()
        .zip(rendered)
        .map(|(unit, sql)| {
            // On the unit's first line, so its line numbers keep.
            let sql = if preamble.session.is_empty() {
                sql
            } else {
                format!("{}{}", preamble.session, strip_bom(&sql))
            };
            PreparedUnit { unit, sql }
        })
        .collect();
    Ok(PreparedUnits {
        setup: preamble.setup,
        units,
    })
}

/// The throwaway database scripts are rendered for (Flyway built-ins). The
/// users are the ones `sh-engine`'s drivers apply migrations as.
fn render_env(dialect: Dialect, folder: &SourceFolder) -> RenderEnv {
    let user = match dialect {
        Dialect::PostgreSql => "postgres",
        Dialect::MySql | Dialect::MariaDb | Dialect::CockroachDb => "root",
        Dialect::ClickHouse => "default",
        Dialect::SqlServer => "sa",
        Dialect::Oracle => sh_engine::drivers::oracle::USER,
        Dialect::Sqlite => "",
    };
    let database = match dialect {
        Dialect::Sqlite => "main",
        _ => sh_engine::drivers::DATABASE,
    };
    RenderEnv {
        dialect,
        database: database.to_string(),
        user: user.to_string(),
        working_directory: folder
            .dir()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

/// The fingerprint of the adapter's context files (KTD14), recorded in the
/// provenance so a later edit to a tool config asks for a rebuild. `None`
/// for pasted DDL and for formats without context files.
fn context_of(source: &BuildSource<'_>) -> Result<Option<String>, BuildError> {
    match source {
        BuildSource::Migrations { folder, adapter } => {
            let files = adapter.context_files(folder)?;
            Ok(context_fingerprint(folder, &files)?)
        }
        BuildSource::InlineDdl { .. } => Ok(None),
    }
}

type Built = (SchemaModel, Provenance, Vec<BuildWarning>);

struct Ctx<'c> {
    preamble: Option<&'c PlannedUnit>,
    units: &'c [PlannedUnit],
    dialect: Dialect,
    timeout: Duration,
    deadline: Instant,
    cancel: &'c CancelToken,
    progress: ProgressFn<'c>,
}

impl Ctx<'_> {
    fn file_of(&self, unit_id: &str) -> Option<PathBuf> {
        self.units
            .iter()
            .find(|u| u.script.id == unit_id)
            .and_then(|u| u.file.clone())
    }

    fn map_driver(&self, err: sh_engine::DriverError) -> BuildError {
        BuildError::from_driver(err, |id| self.file_of(id))
    }

    /// The whole-build wall clock elapsed, while `unit` ran if given.
    fn build_timeout(&self, unit: Option<&PlannedUnit>) -> BuildError {
        BuildError::Timeout {
            unit_id: unit.map(|u| u.script.id.clone()),
            file: unit.and_then(|u| u.file.clone()),
            what: "the build".into(),
            after: self.timeout,
        }
    }

    /// Awaits one engine step within the whole-build deadline, abandoning
    /// it as soon as the build is cancelled; `unit` names the migration in
    /// a timeout error.
    async fn step<T>(
        &self,
        unit: Option<&PlannedUnit>,
        fut: impl std::future::Future<Output = Result<T, sh_engine::DriverError>>,
    ) -> Result<T, BuildError> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(BuildError::Cancelled),
            r = tokio::time::timeout_at(self.deadline, fut) => match r {
                Err(_) => Err(self.build_timeout(unit)),
                Ok(Err(e)) => Err(self.map_driver(e)),
                Ok(Ok(v)) => Ok(v),
            },
        }
    }

    async fn execute<E: BuildEngine>(&self, engine: &E) -> Result<Built, BuildError> {
        let mut session = self
            .step(None, engine.start(self.dialect, self.progress))
            .await?;
        (self.progress)(BuildProgress::Ready);
        let image_digest = session.image_digest();
        let introspector_version = session.introspector_version();
        let outcome = self.run(&mut session).await;
        let finished = tokio::time::timeout(FINISH_TIMEOUT, session.finish()).await;
        let schema = outcome?;
        let mut warnings = Vec::new();
        let finish_problem = match finished {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(sh_engine::redact(&e.to_string())),
            Err(_) => Some("timed out".to_string()),
        };
        if let Some(problem) = finish_problem {
            tracing::warn!(%problem, "releasing the throwaway database failed");
            warnings.push(BuildWarning::general(format!(
                "the throwaway database could not be removed ({problem}); \
                 SchemaHouse removes leftovers at its next start"
            )));
        }
        let provenance = Provenance {
            executed: true,
            source: SourceKind::Database,
            dialect: self.dialect,
            image_digest,
            introspector_version,
            context_fingerprint: None,
        };
        Ok((schema, provenance, warnings))
    }

    /// The preamble setup (if any), then the units.
    fn scripts(&self) -> impl Iterator<Item = &PlannedUnit> {
        self.preamble.into_iter().chain(self.units)
    }

    /// Prepare, apply the preamble and every unit, introspect. The caller
    /// finishes the session.
    async fn run<S: EngineSession>(&self, session: &mut S) -> Result<SchemaModel, BuildError> {
        let scripts: Vec<ApplyScript> = self.scripts().map(|u| u.script.clone()).collect();
        self.step(None, session.prepare(&scripts)).await?;
        if let Some(setup) = self.preamble {
            self.step(Some(setup), session.apply(&setup.script)).await?;
        }
        let total = self.units.len();
        for (i, unit) in self.units.iter().enumerate() {
            if self.cancel.is_cancelled() {
                return Err(BuildError::Cancelled);
            }
            (self.progress)(BuildProgress::Applying {
                n: i + 1,
                total,
                unit_id: unit.script.id.clone(),
            });
            self.step(Some(unit), session.apply(&unit.script)).await?;
        }
        if self.cancel.is_cancelled() {
            return Err(BuildError::Cancelled);
        }
        (self.progress)(BuildProgress::Introspecting);
        self.step(None, session.introspect()).await
    }

    async fn parse_only(
        &self,
        source: &BuildSource<'_>,
        adapter_units: &[MigrationUnit],
    ) -> Result<Built, BuildError> {
        let mut warnings = Vec::new();
        let (text, kind, segments) = match source {
            BuildSource::InlineDdl { sql } => (
                strip_bom(sql).to_string(),
                SourceKind::PastedDdl,
                vec![Segment {
                    start_line: 1,
                    unit_id: Some(INLINE_DDL_UNIT_ID.to_string()),
                    file: None,
                }],
            ),
            BuildSource::Migrations { folder, adapter } => {
                match current_dump(*adapter, folder, adapter_units, &mut warnings) {
                    Some(dump) => (
                        strip_bom(&dump.sql).to_string(),
                        SourceKind::SchemaDump,
                        vec![Segment {
                            start_line: 1,
                            unit_id: None,
                            file: Some(dump.path),
                        }],
                    ),
                    None => {
                        let (text, segments) = concatenate(self.scripts());
                        (text, SourceKind::MigrationReplay, segments)
                    }
                }
            }
        };
        (self.progress)(BuildProgress::Parsing { source: kind });
        let dialect = self.dialect;
        // sh-ddl needs >= 1 MiB of stack; blocking-pool threads have 2 MiB.
        let parse = tokio::task::spawn_blocking(move || sh_ddl::parse_ddl(&text, dialect));
        let parsed = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Err(BuildError::Cancelled),
            r = tokio::time::timeout_at(self.deadline, parse) => r,
        };
        let parsed = match parsed {
            Err(_) => return Err(self.build_timeout(None)),
            Ok(Err(join)) => {
                return Err(BuildError::Engine(format!(
                    "the SQL parser stopped unexpectedly: {join}"
                )));
            }
            Ok(Ok(p)) => p,
        };
        let mut schema = parsed.schema;
        if kind == SourceKind::SchemaDump {
            drop_bookkeeping_tables(&mut schema, self.units);
        }
        warnings.extend(
            parsed
                .warnings
                .into_iter()
                .map(|w| attribute_warning(&segments, w.line, &w.message)),
        );
        let provenance = Provenance {
            executed: false,
            source: kind,
            dialect: self.dialect,
            image_digest: None,
            introspector_version: PARSER_VERSION.to_string(),
            context_fingerprint: None,
        };
        Ok((schema, provenance, warnings))
    }
}

/// The adapter's schema dump if it records exactly the folder's units.
/// A stale or unreadable dump becomes a warning and `None` (replay instead).
fn current_dump(
    adapter: &dyn MigrationAdapter,
    folder: &SourceFolder,
    units: &[MigrationUnit],
    warnings: &mut Vec<BuildWarning>,
) -> Option<sh_sources::SchemaDump> {
    match adapter.schema_dump(folder) {
        Ok(None) => None,
        Ok(Some(dump)) => match dump.freshness(units) {
            sh_sources::DumpFreshness::Current => Some(dump),
            sh_sources::DumpFreshness::Stale {
                missing_from_dump,
                unknown_to_folder,
            } => {
                let mut why = Vec::new();
                if !missing_from_dump.is_empty() {
                    why.push(format!("missing {}", list(&missing_from_dump)));
                }
                if !unknown_to_folder.is_empty() {
                    why.push(format!(
                        "records {} not in the folder",
                        list(&unknown_to_folder)
                    ));
                }
                warnings.push(BuildWarning {
                    unit_id: None,
                    file: Some(dump.path),
                    line: 0,
                    message: format!(
                        "the schema dump is out of date ({}); replaying the migrations instead",
                        why.join("; ")
                    ),
                });
                None
            }
        },
        Err(e) => {
            warnings.push(BuildWarning::general(format!(
                "the schema dump could not be used ({e}); replaying the migrations instead"
            )));
            None
        }
    }
}

fn list(ids: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut s = ids
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if ids.len() > SHOWN {
        s.push_str(&format!(" and {} more", ids.len() - SHOWN));
    }
    s
}

/// Where a part of the parsed text came from.
struct Segment {
    /// 1-based first line of the part in the parsed text.
    start_line: usize,
    unit_id: Option<String>,
    file: Option<PathBuf>,
}

/// Every unit's SQL in order, each closed with a statement separator so a
/// missing final `;` cannot merge two units' statements.
fn concatenate<'u>(units: impl IntoIterator<Item = &'u PlannedUnit>) -> (String, Vec<Segment>) {
    let mut text = String::new();
    let mut segments = Vec::new();
    let mut line = 1;
    for unit in units {
        let sql = strip_bom(&unit.script.sql);
        segments.push(Segment {
            start_line: line,
            unit_id: Some(unit.script.id.clone()),
            file: unit.file.clone(),
        });
        text.push_str(sql);
        line += sql.matches('\n').count();
        if !sql.ends_with('\n') {
            text.push('\n');
            line += 1;
        }
        text.push_str(";\n");
        line += 1;
    }
    (text, segments)
}

/// Map a parser warning on the concatenated text back to its unit and line.
fn attribute_warning(segments: &[Segment], line: usize, message: &str) -> BuildWarning {
    if line == 0 {
        return BuildWarning::general(message);
    }
    let Some(seg) = segments.iter().rev().find(|s| s.start_line <= line) else {
        return BuildWarning::general(message);
    };
    let offset = seg.start_line - 1;
    BuildWarning {
        unit_id: seg.unit_id.clone(),
        file: seg.file.clone(),
        line: line - offset,
        message: rebase_line_numbers(message, offset),
    }
}

/// sqlparser messages say `Line: L`; make L relative to the unit's file.
fn rebase_line_numbers(message: &str, offset: usize) -> String {
    const KEY: &str = "Line: ";
    if offset == 0 {
        return message.to_string();
    }
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(pos) = rest.find(KEY) {
        let after = &rest[pos + KEY.len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        out.push_str(&rest[..pos + KEY.len()]);
        match after[..digits].parse::<usize>() {
            Ok(n) if n > offset => out.push_str(&(n - offset).to_string()),
            _ => out.push_str(&after[..digits]),
        }
        rest = &after[digits..];
    }
    out.push_str(rest);
    out
}

/// A dump made by the migration tool contains the tool's own version table
/// (`schema_migrations` for dbmate), which executed builds never show. Drop
/// it unless a migration itself mentions that table.
fn drop_bookkeeping_tables(schema: &mut SchemaModel, units: &[PlannedUnit]) {
    const BOOKKEEPING: &str = "schema_migrations";
    let mentioned = units
        .iter()
        .any(|u| u.script.sql.to_ascii_lowercase().contains(BOOKKEEPING));
    if !mentioned {
        schema.tables.retain(|qn, _| qn.name != BOOKKEEPING);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(id: &str, sql: &str) -> PlannedUnit {
        PlannedUnit {
            script: ApplyScript::new(id, sql, true),
            file: Some(PathBuf::from(format!("m/{id}.sql"))),
            fingerprint: fingerprint(sql),
        }
    }

    #[test]
    fn concatenation_keeps_units_apart_and_maps_lines_back() {
        let units = [
            unit("1", "\u{feff}CREATE TABLE a (id int)"),
            unit("2", "-- c\nCREATE TABLE b (id int);\n"),
        ];
        let (text, segs) = concatenate(&units);
        assert_eq!(
            text,
            "CREATE TABLE a (id int)\n;\n-- c\nCREATE TABLE b (id int);\n;\n"
        );
        assert_eq!(segs[0].start_line, 1);
        assert_eq!(segs[1].start_line, 3);
        let w = attribute_warning(&segs, 4, "bad at Line: 4, Column: 3");
        assert_eq!(w.unit_id.as_deref(), Some("2"));
        assert_eq!(w.line, 2);
        assert_eq!(w.message, "bad at Line: 2, Column: 3");
        assert_eq!(w.to_string(), "2.sql:2: bad at Line: 2, Column: 3");
        let g = attribute_warning(&segs, 0, "too big");
        assert_eq!(g.to_string(), "too big");
    }

    #[test]
    fn long_id_lists_are_shortened() {
        let ids: Vec<String> = (1..=7).map(|i| i.to_string()).collect();
        assert_eq!(list(&ids), "1, 2, 3, 4, 5 and 2 more");
    }
}
