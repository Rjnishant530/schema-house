//! SchemaHouse project service.
//!
//! The build orchestrator: [`build()`] turns a migration
//! source into an introspected [`sh_model::SchemaModel`] with provenance
//! ([`BuildResult`], convertible into a [`sh_model::Snapshot`]), with typed
//! progress, cancellation, timeouts, classified failures ([`BuildError`])
//! and the parse-only fallback. The database side sits behind
//! [`BuildEngine`]; [`SessionEngine`] is the real one over `sh_engine`.
//!
//! The crate converts adapter `MigrationUnit`s into engine-neutral
//! `ApplyScript`s, so `sh-engine` never depends on `sh-sources`.
//!
//! The project service: [`open`] a folder and classify it
//! ([`ProjectState`]), the trust gates ([`TrustPrefs`],
//! [`Project::plan_build`]), the two SchemaHouse files ([`ProjectFiles`]),
//! drift ([`detect_drift`]), the watcher ([`watch()`]), the new-migration
//! flow ([`prepare_update`] / [`Project::save_update`]), conflicts and
//! external-change merges ([`conflict`]) and pasted-DDL and DBML sessions
//! ([`ScratchSession`]). The app owns the document (KTD9); this crate holds
//! no document state.
//!
//! The read-only git chip status is [`git_status`] (plumbing only, never
//! `git status`; see [`git`]). The hardened read-only reader for migration
//! review and schema history is [`GitReader`] ([`git_read`]); the review's
//! base side is [`load_base`] ([`review_base`]) and its freshness check
//! [`check_staleness`] ([`review_stale`]).

pub mod build;
pub mod conflict;
pub mod drift;
pub mod engine;
pub mod errors;
pub mod git;
pub mod git_read;
pub mod persist;
pub mod progress;
pub mod project;
pub mod review_base;
pub mod review_stale;
pub mod scratch;
#[doc(hidden)]
pub mod testing;
pub mod trust;
pub mod update;
pub mod watch;

pub use build::{
    BuildInput, BuildMode, BuildResult, BuildSource, BuildWarning, DEFAULT_BUILD_TIMEOUT,
    INLINE_DDL_UNIT_ID, MissingValues, PARSER_VERSION, PREAMBLE_UNIT_ID, PreparedUnit,
    PreparedUnits, build, prepare_units,
};
pub use conflict::{
    ConflictParseError, ConflictSides, Conflicts, DiagramConflict, DiagramResolution, MergeKey,
    MergeOutcome, Side, SideLabels, SnapshotConflict, UnreadableConflict, backup_conflicted,
    merge_external, merge_three_way, split_conflict,
};
pub use drift::{
    Drift, HistoryRewritten, NeedsRebuild, NewMigrations, UnitRef, detect_drift,
    detect_drift_with_context,
};
pub use engine::{BuildEngine, DatabaseSession, EngineSession, SessionEngine};
pub use errors::{BuildError, EngineUnavailableReason};
pub use git::{
    FileState, FileStatus, GitHead, GitLimits, GitRunner, GitStatus, ProcessGitRunner, RepoStatus,
    UnknownReason, git_add_command, git_status, git_status_with, is_copy_safe_path,
};
pub use git_read::{
    AddedCommit, AddedLog, BlobRead, Checkout, DirRead, FullRefName, GitReadError, GitReader,
    HeadInfo, LocalBranch, MergeBase, Oid, RefInfo, RefKind, TreeEntry, TreeEntryKind, TypedRef,
    UnavailableReason, Worktree, WorktreeHead,
};
pub use persist::{
    FileLoad, MirrorResult, ParseOnlyPolicy, ProjectFiles, SaveReport, SnapshotSave,
};
pub use progress::{BuildProgress, CancelToken, ProgressFn};
pub use project::{
    BuildNeed, BuildPlan, DialectStatus, FileError, InspectMode, OpenOptions, OpenOutcome,
    OpenedProject, Project, ProjectError, ProjectState, ProjectStatus, SavedBuild, SourceStatus,
    open, open_candidate, open_folder, open_with, open_with_mode,
};
pub use review_base::{
    BaseChoice, BaseError, BaseFacts, BaseMode, BaseNotice, HeadFacts, HeadSide, ProvenanceDiff,
    ReviewBase, ReviewPaths, head_renames, load_base, resolve_base,
};
pub use review_stale::{Staleness, check_staleness, check_staleness_in};
pub use scratch::{
    DBML_ADAPTER_ID, DbmlApply, SCRATCH_ADAPTER_ID, SCRATCH_SUFFIX, ScratchKind, ScratchSession,
    add_group_area, area_id_for_group, dbml_document_path, parent_or_dot, read_dbml_file,
    scratch_path,
};
pub use trust::{LocalPrefs, ProjectKey, TrustError, TrustPrefs};
pub use update::{
    UpdatePreview, apply_update, explicit_renames_in, first_build_doc, layout_missing, new_units,
    prepare_update,
};
pub use watch::{
    FileWatchEvent, ProjectWatcher, WatchConfig, WatchEvent, watch, watch_channel, watch_file,
    watch_file_channel,
};
