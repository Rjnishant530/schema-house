//! What the SchemaHouse app and `schemahouse-cli` must do identically
//! (KTD2). Egui-free: the app and the CLI call the same functions, so
//! their output is equal by construction rather than kept in step.
//!
//! - [`placement`]: the canonical layout metric (KTD1). Every coordinate a
//!   document stores is computed with it.
//! - [`status`]: read-only project status (KTD3) for `check`, `build` and
//!   `export`; nothing is written.
//! - [`render`]: the committed view, with tables the layout lacks placed in
//!   memory (R16).
//! - [`maintain`]: build-and-apply, the app's Run then Apply (KTD4).
//! - [`engine`]: engine construction and container cleanup (KTD6).
//! - [`export`]: export dispatch and the committed view (KTD7).

pub mod engine;
pub mod export;
pub mod maintain;
pub mod placement;
pub mod render;
pub mod status;

pub use engine::{
    EngineFactory, EngineSettings, Owner, is_own_session, needs_docker, reap_expired_cli,
    sweep_session,
};
pub use export::{
    BuildInfo, CommittedView, DBML_FALLBACK_DIALECT, ExportFailure, ExportFormat, ExportInput,
    ExportOptions, ViewMeta, ViewRefused, build_info, export_bytes, project_title,
};
pub use maintain::{
    GatedBuild, MaintainOptions, MaintainOutcome, Purpose, Refusal, apply_preview, build_and_apply,
    gate_build, prepare_preview, save_first,
};
pub use placement::{
    canonical_chain, canonical_ghosts, canonical_layout, canonical_placer, layout_metrics,
};
pub use render::render_doc;
pub use status::{CommittedStatus, ReadStatus, StatusClass, read_status};
