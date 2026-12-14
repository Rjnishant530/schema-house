//! The derived snapshot, `schemahouse.snapshot.json` (KTD6).

use serde::{Deserialize, Serialize};

use crate::dialect::Dialect;
use crate::schema::SchemaModel;

/// The introspected schema plus where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub provenance: Provenance,
    /// Every migration unit the schema was built from, in apply order.
    #[serde(default)]
    pub built_from: Vec<BuiltFrom>,
    pub schema: SchemaModel,
}

impl Snapshot {
    /// Serializes to the canonical JSON text. See [`crate::json_io`].
    pub fn to_json_string(&self) -> String {
        crate::json_io::to_json_string(self)
    }

    /// Parses and validates JSON text. See [`crate::json_io`].
    pub fn from_json_str(text: &str) -> crate::Result<Snapshot> {
        crate::json_io::from_json_str(text)
    }

    /// Reads JSON text for display, skipping fields this build does not
    /// know (KTD1). See [`crate::json_io::from_json_str_lenient`].
    pub fn from_json_str_lenient(text: &str) -> crate::Result<crate::Lenient<Snapshot>> {
        crate::json_io::from_json_str_lenient(text)
    }
}

/// How the snapshot's schema was obtained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    /// `true` only when migrations really ran in a throwaway database.
    /// Parse-only results are `false` (R11, KTD6).
    pub executed: bool,
    pub source: SourceKind,
    pub dialect: Dialect,
    /// Digest of the container image used, when executed in Docker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_digest: Option<String>,
    /// Version tag of the introspector that produced `schema`.
    pub introspector_version: String,
    /// One fingerprint over the adapter's context files (tool configs whose
    /// edits change what is applied without changing a migration), taken
    /// at build time. Absent for formats without context files, and in
    /// snapshots written before the field existed; omitted when absent, so
    /// those snapshots stay byte-identical.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_fingerprint: Option<String>,
}

/// Where the schema came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// Migrations applied to a throwaway database, then introspected.
    Database,
    /// Parse-only: the adapter's schema dump (e.g. dbmate `db/schema.sql`).
    SchemaDump,
    /// Parse-only: the concatenated `up_sql` of every unit.
    MigrationReplay,
    /// Parse-only: pasted or imported DDL.
    PastedDdl,
}

/// One migration unit the snapshot was built from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuiltFrom {
    pub unit_id: String,
    /// [`crate::fingerprint`] of the unit's `up_sql`.
    pub fingerprint: String,
}
