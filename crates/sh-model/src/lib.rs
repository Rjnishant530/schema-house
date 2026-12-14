//! Dialect-neutral schema model, shared identifiers and the two committed
//! SchemaHouse file formats (`schemahouse.toml`, `schemahouse.snapshot.json`).
//!
//! Everything here is deterministic: maps are `BTreeMap`s, lists that have no
//! inherent order are sorted on write, and both serializers emit LF line
//! endings with a trailing newline and no timestamps (KTD7).

pub mod apply;
pub mod atomic;
pub mod diagram;
pub mod dialect;
pub mod diff;
pub mod error;
pub mod fingerprint;
pub mod fk_graph;
pub mod ident;
pub mod json_io;
mod known_keys;
pub mod limits;
pub mod placer;
pub mod process;
pub mod reconcile;
pub mod redact;
pub mod schema;
pub mod snapshot;
pub mod text;
pub mod toml_io;
pub mod viewpoint;

pub use apply::ApplyScript;
pub use atomic::{WriteOutcome, write_atomic};
pub use diagram::{
    Area, DiagramDoc, LintSettings, Note, SchemaLayout, SourceConfig, Suppression, SuppressionKey,
    SuppressionObject, TableLayout, Viewpoint, ViewpointTable,
};
pub use dialect::Dialect;
pub use diff::{
    AcceptedChanges, ChangeCounts, ChangeSet, ChangeSummary, ItemChange, RenameAlternative,
    RenameCandidate, RenameSource, TableChange, ValueChange, column_rename_line, diff, diff_table,
    table_rename_line,
};
pub use error::{Error, Lenient, Result};
pub use fingerprint::{fingerprint, normalize_for_fingerprint, strip_bom, strip_bom_bytes};
pub use fk_graph::{
    Direction, FkEdge, FkGraph, FkPath, Neighborhood, NeighborhoodQuery, PathQuery, PathSearch,
    PathStep,
};
pub use ident::QualifiedName;
pub use json_io::{load_snapshot, save_snapshot};
pub use placer::{GridPlacer, Placer};
pub use reconcile::reconcile;
pub use redact::redact;
pub use schema::{
    CheckConstraint, Column, CompositeField, CompositeType, EnumType, FkAction, ForeignKey,
    Identity, Index, PrimaryKey, SchemaModel, Table, TableKind, UniqueConstraint,
    UnrepresentedObject,
};
pub use snapshot::{BuiltFrom, Provenance, Snapshot, SourceKind};
pub use text::truncate_chars;
pub use toml_io::{load_diagram, save_diagram};

/// `format_version` written to (and the newest accepted from)
/// `schemahouse.toml`. Bumped only for a breaking change; new optional keys
/// never bump it (KTD1, see [`toml_io`]).
pub const DIAGRAM_FORMAT_VERSION: u32 = 1;

/// `format_version` written to (and the newest accepted from)
/// `schemahouse.snapshot.json`. Same policy as [`DIAGRAM_FORMAT_VERSION`],
/// versioned on its own so a bump of one file never locks out the other.
pub const SNAPSHOT_FORMAT_VERSION: u32 = 1;

/// Default file name of the authored diagram document.
pub const DIAGRAM_FILE_NAME: &str = "schemahouse.toml";

/// Default file name of the derived snapshot.
pub const SNAPSHOT_FILE_NAME: &str = "schemahouse.snapshot.json";

/// File name of the schema-only DBML mirror written next to the snapshot.
pub const DBML_MIRROR_FILE_NAME: &str = "schemahouse.dbml";
