//! Migration sources: the adapter interface and registry (R4, R5), the
//! layout table of known migration tools (KTD1), the plain-SQL, dbmate,
//! golang-migrate / sqlx up/down, goose, Prisma, Drizzle, Flyway, Atlas and
//! Diesel adapters, dialect inference (R6), unit and context-file
//! fingerprints (KTD6, KTD14), capped tool-config readers (KTD5),
//! placeholder rendering (KTD7) and the untrusted-folder path rules (KTD17).
//!
//! Typical use:
//!
//! 1. [`default_registry`]`().detect(path)` -> [`Detection`];
//! 2. `registry.get(adapter_id)` -> `&dyn` [`MigrationAdapter`];
//! 3. `adapter.units(&folder)` and `adapter.dialect_hints(&folder)`;
//! 4. [`infer_from_units`] -> [`DialectInference`] (ask when ambiguous).

pub mod adapter;
pub mod atlas;
pub mod dbmate;
pub mod dialect;
pub mod diesel;
pub mod drizzle;
pub mod env_hints;
pub mod error;
pub mod fingerprint;
pub mod flyway;
pub mod golang_migrate;
pub mod goose;
pub mod layouts;
pub mod paths;
mod per_folder;
pub mod plain_sql;
pub mod prisma;
pub mod project_files;
pub mod registry;
pub mod substitution;

pub use adapter::{
    Confidence, DialectHint, DialectHints, HintOrigin, HintStrength, MigrationAdapter,
    MigrationUnit, Preamble, SchemaDump, SidecarLocation, WatchMode,
};
pub use atlas::AtlasAdapter;
pub use dbmate::{DbmateAdapter, DumpFreshness};
pub use dialect::{
    DialectInference, DialectOutcome, DialectScore, infer_dialect, infer_from_units,
};
pub use diesel::DieselAdapter;
pub use drizzle::DrizzleAdapter;
pub use error::AdapterError;
pub use fingerprint::{context_fingerprint, unit_fingerprint};
pub use flyway::FlywayAdapter;
pub use golang_migrate::GolangMigrateAdapter;
pub use goose::GooseAdapter;
pub use layouts::{LayoutStatus, Recognition, Refusal, RefusalClass, Tool, recognize};
pub use paths::SourceFolder;
pub use plain_sql::PlainSqlAdapter;
pub use prisma::PrismaAdapter;
pub use registry::{
    AdapterMatch, CandidateFolder, Detection, RefusedFolder, Registry, ScanResult, default_registry,
};
pub use substitution::{
    FlywayPlaceholders, PlaceholderSyntax, RenderEnv, Substitution, SubstitutionError, render,
    render_all, required_values, uses_substitution,
};
