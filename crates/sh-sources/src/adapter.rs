//! The migration adapter interface (R4, R5).
//!
//! Every migration format is a compiled-in [`MigrationAdapter`]. Adding a
//! format means writing one adapter and registering it in
//! [`crate::registry::default_registry`]; nothing else in the core changes.

use std::path::{Path, PathBuf};

use sh_model::{ApplyScript, Dialect};

use crate::env_hints::DbKind;
use crate::error::AdapterError;
use crate::fingerprint::unit_fingerprint;
use crate::paths::SourceFolder;
use crate::substitution::Substitution;

/// How sure an adapter is that a folder is in its format. Ordered: the
/// registry picks the highest; equal highest levels are a tie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Confidence {
    /// Not this format.
    NotDetected,
    /// Could be this format, but nothing format-specific was seen (for
    /// example a folder with a few unnumbered `.sql` files).
    Low,
    /// Looks like this format (for example numbered `.sql` files).
    Medium,
    /// Format-specific markers were found (for example dbmate's
    /// `-- migrate:up`).
    High,
}

impl Confidence {
    pub fn is_detected(self) -> bool {
        self > Confidence::NotDetected
    }
}

/// One migration unit, in apply order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationUnit {
    /// Stable identity within the folder (plain-SQL: the file name; dbmate:
    /// the version). Recorded in the snapshot's `built_from`.
    pub id: String,
    /// Byte-wise sortable key. Adapters return units sorted ascending by it,
    /// so callers can compare positions without knowing the format's sort.
    pub order_key: String,
    /// The file the unit came from, as seen inside the folder (a symlink is
    /// reported by its own path, never its target).
    pub source_path: PathBuf,
    /// The SQL exactly as on disk, including any BOM and CRLF. Never
    /// normalized: the engine applies it verbatim (KTD6).
    pub up_sql: String,
    /// Whether the engine should wrap the unit in a transaction.
    pub transactional: bool,
    /// [`unit_fingerprint`] of `up_sql` (BOM-stripped, LF-normalized SHA-256).
    pub fingerprint: String,
    /// The tool runs this unit again on every migrate (Flyway `R__` scripts
    /// and callbacks, KTD8), so its position comes from its kind, not a
    /// version. `false` for every other unit.
    pub repeatable: bool,
    /// How the tool fills placeholders into `up_sql` before running it
    /// (Flyway placeholders, goose `ENVSUB`). `up_sql` and the fingerprint
    /// stay the committed text; [`crate::substitution::render`] produces
    /// the applied SQL (KTD7). `None`: applied as written.
    pub substitution: Option<Substitution>,
}

impl MigrationUnit {
    /// Builds a unit and computes its fingerprint from `up_sql`.
    pub fn new(
        id: impl Into<String>,
        order_key: impl Into<String>,
        source_path: impl Into<PathBuf>,
        up_sql: impl Into<String>,
        transactional: bool,
    ) -> Self {
        let up_sql = up_sql.into();
        MigrationUnit {
            id: id.into(),
            order_key: order_key.into(),
            source_path: source_path.into(),
            fingerprint: unit_fingerprint(&up_sql),
            up_sql,
            transactional,
            repeatable: false,
            substitution: None,
        }
    }

    /// Marks the unit as repeatable (or not). See [`MigrationUnit::repeatable`].
    pub fn with_repeatable(mut self, repeatable: bool) -> Self {
        self.repeatable = repeatable;
        self
    }

    /// Sets how placeholders are rendered. See [`MigrationUnit::substitution`].
    pub fn with_substitution(mut self, substitution: Option<Substitution>) -> Self {
        self.substitution = substitution;
        self
    }

    /// The engine-neutral script for this unit (SQL unaltered, placeholders
    /// not rendered).
    pub fn apply_script(&self) -> ApplyScript {
        ApplyScript::new(&self.id, &self.up_sql, self.transactional)
    }
}

/// How much a [`DialectHint`] counts in dialect inference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HintStrength {
    /// Circumstantial (one SQL keyword, a container image name).
    Supporting,
    /// Strong but indirect (a schema-dump signature).
    Strong,
    /// The project says so explicitly (a driver setting, a URL scheme).
    Definitive,
}

impl HintStrength {
    /// Score added to the hinted dialect by [`crate::dialect::infer_dialect`].
    pub const fn weight(self) -> u32 {
        match self {
            HintStrength::Supporting => 30,
            HintStrength::Strong => 60,
            HintStrength::Definitive => 100,
        }
    }
}

/// Where a dialect hint came from, for explaining the inference in the UI.
/// Holds paths and fixed labels only, never file contents or URL values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HintOrigin {
    /// A driver setting such as dbmate's `DBMATE_DRIVER`.
    DriverSetting { file: PathBuf },
    /// The scheme (only) of a database URL.
    UrlScheme { file: PathBuf },
    /// A database container image name in a compose file.
    ComposeImage { file: PathBuf },
    /// The signature of a schema dump such as dbmate's `db/schema.sql`.
    SchemaDump { file: PathBuf },
    /// A dialect-specific marker in the migration SQL (see
    /// [`crate::dialect::scan_sql`]).
    SqlMarker {
        marker: &'static str,
        occurrences: usize,
    },
}

/// One piece of evidence for a dialect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialectHint {
    pub dialect: Dialect,
    /// Inference score; [`HintStrength::weight`] for adapter hints, the
    /// marker's weight for SQL markers.
    pub weight: u32,
    pub origin: HintOrigin,
}

impl DialectHint {
    pub fn new(dialect: Dialect, strength: HintStrength, origin: HintOrigin) -> Self {
        DialectHint {
            dialect,
            weight: strength.weight(),
            origin,
        }
    }
}

/// What [`MigrationAdapter::dialect_hints`] found. A problem in one project
/// file (unreadable, malformed, unsupported scheme) does not discard hints
/// found elsewhere; problems are reported next to them.
#[derive(Debug, Default)]
pub struct DialectHints {
    pub hints: Vec<DialectHint>,
    /// Redacted errors: they name files, never values read from them.
    pub problems: Vec<AdapterError>,
}

impl DialectHints {
    /// Records what a setting in `path` names: a hint with `strength` and
    /// `origin` for a supported database, an
    /// [`AdapterError::UnsupportedDialect`] for an unsupported one, and for
    /// an unrecognized one a [`AdapterError::Malformed`] with the
    /// `unrecognized` reason (nothing when `None`).
    pub(crate) fn push_db_kind(
        &mut self,
        path: PathBuf,
        kind: DbKind,
        strength: HintStrength,
        origin: impl FnOnce(PathBuf) -> HintOrigin,
        unrecognized: Option<String>,
    ) {
        match kind {
            DbKind::Supported(dialect) => {
                self.hints
                    .push(DialectHint::new(dialect, strength, origin(path)))
            }
            DbKind::Unsupported(database) => self
                .problems
                .push(AdapterError::UnsupportedDialect { path, database }),
            DbKind::Unrecognized => {
                if let Some(reason) = unrecognized {
                    self.problems.push(AdapterError::Malformed { path, reason });
                }
            }
        }
    }
}

/// Where `schemahouse.toml` and `schemahouse.snapshot.json` live (KTD6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidecarLocation {
    /// In the opened migrations folder.
    Folder,
    /// In its parent, because the format's tool would mis-read extra files in
    /// the migrations folder. Resolved with [`SourceFolder::sidecar_dir`],
    /// which keeps it inside the repo (KTD17).
    Parent,
}

/// Which files the watcher looks at for [`MigrationAdapter::is_migration_file`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WatchMode {
    /// Migrations are the folder's direct children (plain SQL, dbmate).
    #[default]
    DirectChildren,
    /// Migrations live in subfolders too (one folder per migration, KTD4),
    /// so a migration added in a new subfolder is noticed.
    Recursive,
}

/// A schema dump the format keeps next to its migrations (dbmate's
/// `db/schema.sql`), used for the parse-only fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaDump {
    pub path: PathBuf,
    /// The dump's SQL exactly as on disk.
    pub sql: String,
    /// Migration versions the dump says it includes, in file order.
    pub recorded_versions: Vec<String>,
}

/// SQL a build runs for the format that is not a migration unit (Flyway's
/// schema setup, U8). It is not fingerprinted: it comes from tool config,
/// which the context fingerprint covers (KTD14). Any replay outside the
/// build (schema history, migration review) must apply it too.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preamble {
    /// Run once, as its own script, before the first unit (for example
    /// `CREATE SCHEMA IF NOT EXISTS`). May be empty.
    pub setup: String,
    /// Session settings every unit runs under (for example `SET
    /// search_path`). One line without a line break, ending in a space: the
    /// build prepends it to each unit's first line, because the engines run
    /// every unit in a fresh client session and line numbers in errors must
    /// stay the unit's own. May be empty.
    pub session: String,
}

/// A compiled-in migration format. Object-safe: the registry holds
/// `Box<dyn MigrationAdapter>`.
///
/// Every method takes a [`SourceFolder`], whose helpers canonicalize paths,
/// refuse symlinks leaving the folder and cap file sizes (KTD17); adapters
/// must read files only through them.
pub trait MigrationAdapter: Send + Sync {
    /// Stable id written to `schemahouse.toml` (`"plain-sql"`, `"dbmate"`).
    fn id(&self) -> &'static str;

    /// Name for the UI.
    fn display_name(&self) -> &'static str;

    /// How sure this adapter is that `folder` is in its format. Must be cheap
    /// and must not fail: unreadable folders are [`Confidence::NotDetected`].
    fn detect(&self, folder: &SourceFolder) -> Confidence;

    /// Whether [`MigrationAdapter::detect`] can find only folders that
    /// [`crate::layouts::recognize`] recognizes. The registry then skips the
    /// adapter for folders the layout table does not recognize.
    fn detects_only_recognized(&self) -> bool {
        false
    }

    /// Every migration unit, in apply order (ascending `order_key`). Fails on
    /// the first unsupported, unreadable, oversized or escaping file, and
    /// with [`AdapterError::NoMigrations`] when there is nothing to apply.
    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError>;

    /// Dialect evidence from project files (not from the SQL itself, which
    /// [`crate::dialect::infer_dialect`] scans).
    fn dialect_hints(&self, folder: &SourceFolder) -> DialectHints;

    /// Where the SchemaHouse files live for this format.
    fn sidecar_location(&self, folder: &SourceFolder) -> SidecarLocation;

    /// Whether a change to `path` can change [`MigrationAdapter::units`]
    /// (the file watcher's filter). Looks at the path only.
    fn is_migration_file(&self, path: &Path) -> bool;

    /// The format's schema dump, if it keeps one.
    fn schema_dump(&self, folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError>;

    /// Committed project files whose content can change [`MigrationAdapter::units`]
    /// or the replayed SQL without changing a migration file (KTD6): a tool
    /// config with placeholder defaults, a per-script transaction setting.
    /// Paths are as seen inside `folder`'s bound, never resolved. A listed
    /// file may be missing; its absence is part of the
    /// [`crate::context_fingerprint`]. Files that only supply dialect hints
    /// (`.env*`, compose files) are not context files. Default: none.
    fn context_files(&self, folder: &SourceFolder) -> Result<Vec<PathBuf>, AdapterError> {
        let _ = folder;
        Ok(Vec::new())
    }

    /// How deep the watcher looks for migration files. Default: the
    /// folder's direct children.
    fn watch_mode(&self) -> WatchMode {
        WatchMode::DirectChildren
    }

    /// SQL the build applies around the units on `dialect` (see
    /// [`Preamble`]). Fails, before any database starts, when the format's
    /// settings need something SchemaHouse cannot mirror on that dialect.
    /// Default: none.
    fn preamble(
        &self,
        folder: &SourceFolder,
        dialect: Dialect,
    ) -> Result<Option<Preamble>, AdapterError> {
        let _ = (folder, dialect);
        Ok(None)
    }
}
