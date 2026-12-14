//! Build-and-apply (KTD4): the app's "Run" then "Apply" with the diff
//! preview's default selections, shared by the app and `schemahouse-cli`.
//!
//! The steps are public because the app runs them apart, with its dialogs
//! in between: [`gate_build`] before a build starts, then [`save_first`] or
//! [`prepare_preview`] when it finished, and [`apply_preview`] on "Apply".
//! [`build_and_apply`] runs them in one go with the suggested selections.
//! Nothing is written before a build succeeded.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use sh_engine::SessionOptions;
use sh_model::{AcceptedChanges, DiagramDoc, Dialect, Snapshot, WriteOutcome};
use sh_project::{
    BuildError, BuildInput, BuildMode, BuildProgress, BuildResult, CancelToken,
    DEFAULT_BUILD_TIMEOUT, DialectStatus, FileError, LocalPrefs, ParseOnlyPolicy, Project,
    ProjectError, SavedBuild, SnapshotSave, UpdatePreview, prepare_update,
};
use sh_sources::Registry;

use crate::engine::EngineFactory;
use crate::placement::canonical_placer;
use crate::status::{CommittedStatus, StatusClass};

/// What a project build is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// No snapshot yet: lay out every table.
    First,
    /// Compare with the snapshot and reconcile the layout.
    Update,
}

impl Purpose {
    pub fn of(snapshot: Option<&Snapshot>) -> Self {
        if snapshot.is_some() {
            Purpose::Update
        } else {
            Purpose::First
        }
    }
}

/// Why a build was not started. Nothing was written and no engine made.
#[derive(Debug)]
pub enum Refusal {
    /// The committed files can't be built from: conflicted, unreadable or
    /// missing `schemahouse.toml`, or unreadable migrations (R6).
    Status(StatusClass),
    /// `schemahouse.toml` holds keys this SchemaHouse does not know, so it
    /// is never written.
    ReadOnly(FileError),
    /// No dialect is recorded or inferable; one of `candidates` must be
    /// chosen (R11).
    AmbiguousDialect { candidates: Vec<Dialect> },
    /// The requested dialect is not the one the committed files record.
    DialectMismatch {
        recorded: Dialect,
        requested: Dialect,
    },
    /// SQL Server's EULA was not accepted.
    EulaNotAccepted,
    /// The folder-trust or image gate (R9): `NotTrusted`,
    /// `NeedsImageTrust`, `InvalidImage`.
    Gate(ProjectError),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Status(class) => write!(f, "{}", status_message(class)),
            Refusal::ReadOnly(e) => write!(f, "{}", e.message),
            Refusal::AmbiguousDialect { candidates } => write!(
                f,
                "the dialect could not be inferred; choose one of {}",
                candidates
                    .iter()
                    .map(|d| d.id())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Refusal::DialectMismatch {
                recorded,
                requested,
            } => write!(
                f,
                "the diagram records the dialect {}, not {}",
                recorded.id(),
                requested.id()
            ),
            Refusal::EulaNotAccepted => write!(
                f,
                "building SQL Server migrations needs the SQL Server EULA to be accepted"
            ),
            Refusal::Gate(e) => write!(f, "{e}"),
        }
    }
}

pub(crate) fn status_message(class: &StatusClass) -> String {
    match class {
        StatusClass::Conflicted { .. } => {
            "a SchemaHouse file contains git conflict markers; resolve the conflict first".into()
        }
        StatusClass::Unreadable { files } => files
            .iter()
            .map(|e| e.message.clone())
            .collect::<Vec<_>>()
            .join("; "),
        StatusClass::NoDiagram => {
            "there is no schemahouse.toml; create the diagram in the SchemaHouse app first".into()
        }
        StatusClass::Unsupported { reason } => reason.clone(),
        StatusClass::SourceError { message } => message.clone(),
        _ => "the diagram can't be built".into(),
    }
}

/// The settings of one build-and-apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintainOptions {
    /// The dialect to build with when none is recorded (R11). Must equal a
    /// recorded one.
    pub dialect: Option<Dialect>,
    /// `ParseOnly` never replaces an executed snapshot (R12).
    pub mode: BuildMode,
    /// The whole build's wall clock.
    pub timeout: Duration,
    pub accept_mssql_eula: bool,
}

impl Default for MaintainOptions {
    fn default() -> Self {
        MaintainOptions {
            dialect: None,
            mode: BuildMode::Auto,
            timeout: DEFAULT_BUILD_TIMEOUT,
            accept_mssql_eula: false,
        }
    }
}

/// What [`build_and_apply`] did.
#[derive(Debug)]
pub enum MaintainOutcome {
    /// The diagram is in sync; nothing ran and nothing was written.
    NothingToDo,
    /// The build succeeded and `files` were written (unchanged files are
    /// not listed).
    Written {
        purpose: Purpose,
        files: Vec<PathBuf>,
        saved: Box<SavedBuild>,
    },
    /// A parse-only result over an executed snapshot: nothing was written.
    KeptExecuted,
    Refused(Refusal),
    /// The build failed, was cancelled or timed out; nothing was written.
    Failed(BuildError),
    /// The build succeeded but reading the migrations again or writing a
    /// file failed.
    NotSaved(ProjectError),
}

/// A build that passed every gate.
#[derive(Debug)]
pub struct GatedBuild<'r> {
    pub input: BuildInput<'r>,
    pub options: SessionOptions,
}

/// The gates every project build passes, in the app's order: SQL Server's
/// EULA (for a database build), then folder trust and the image gate
/// (`Project::plan_build`). Nothing contacts Docker.
pub fn gate_build<'r>(
    project: &Project,
    registry: &'r Registry,
    doc: Option<&DiagramDoc>,
    dialect: Dialect,
    mode: BuildMode,
    prefs: &dyn LocalPrefs,
    accept_mssql_eula: bool,
) -> Result<GatedBuild<'r>, Refusal> {
    if mode == BuildMode::Auto && dialect == Dialect::SqlServer && !accept_mssql_eula {
        return Err(Refusal::EulaNotAccepted);
    }
    let plan = project
        .plan_build(registry, doc, dialect, prefs)
        .map_err(Refusal::Gate)?;
    let options = SessionOptions {
        accept_mssql_eula,
        ..plan.session_options()
    };
    Ok(GatedBuild {
        input: plan.input,
        options,
    })
}

/// Saves a first build: every table laid out by the canonical placer,
/// `existing`'s settings kept (KTD1).
pub fn save_first(
    project: &Project,
    existing: Option<&DiagramDoc>,
    result: &BuildResult,
) -> Result<SavedBuild, ProjectError> {
    project.save_first_build(
        existing,
        result,
        &canonical_placer(),
        ParseOnlyPolicy::KeepExecuted,
    )
}

/// The diff preview of an update build against the snapshot `old`.
pub fn prepare_preview(
    project: &Project,
    registry: &Registry,
    old: &Snapshot,
    result: &BuildResult,
) -> Result<UpdatePreview, ProjectError> {
    let units = project.units(registry)?;
    Ok(prepare_update(old, result, &units))
}

/// "Apply": reconciles `doc` with the accepted changes (new tables placed
/// by the canonical placer) and saves the files under the parse-only rule.
pub fn apply_preview(
    project: &Project,
    doc: &DiagramDoc,
    preview: &UpdatePreview,
    accepted: &AcceptedChanges,
) -> Result<SavedBuild, ProjectError> {
    project.save_update(
        doc,
        preview,
        accepted,
        &canonical_placer(),
        ParseOnlyPolicy::KeepExecuted,
    )
}

/// The dialect to build with, and the document to save, given an optional
/// requested dialect (KTD4: applied in memory, never written ahead).
fn resolve_dialect(
    status: &DialectStatus,
    requested: Option<Dialect>,
    doc: Option<&DiagramDoc>,
) -> Result<(Dialect, Option<DiagramDoc>), Refusal> {
    match (status, requested) {
        (DialectStatus::Configured(d) | DialectStatus::FromSnapshot(d), Some(r)) if *d != r => {
            Err(Refusal::DialectMismatch {
                recorded: *d,
                requested: r,
            })
        }
        (DialectStatus::Inferred { .. } | DialectStatus::Ambiguous { .. }, Some(r)) => {
            let doc = doc.cloned().map(|mut d| {
                d.source.dialect = Some(r);
                d
            });
            Ok((r, doc))
        }
        (DialectStatus::Ambiguous { candidates }, None) => Err(Refusal::AmbiguousDialect {
            candidates: if candidates.is_empty() {
                Dialect::ALL.to_vec()
            } else {
                candidates.clone()
            },
        }),
        (status, _) => {
            let d = status.dialect().expect("resolved above");
            Ok((d, doc.cloned()))
        }
    }
}

/// The app's "Run" then "Apply" with the default selections, for a project
/// read with [`crate::read_status`]. `doc` is the document to reconcile:
/// the committed view ([`CommittedStatus::document`]) for the CLI. The
/// status, dialect and gates are checked before `engines` is asked for an
/// engine; the files are written only after the build succeeded.
#[allow(clippy::too_many_arguments)]
pub async fn build_and_apply<F: EngineFactory>(
    committed: &CommittedStatus,
    doc: Option<&DiagramDoc>,
    registry: &Registry,
    prefs: &dyn LocalPrefs,
    options: &MaintainOptions,
    engines: &F,
    cancel: &CancelToken,
    progress: impl Fn(BuildProgress) + Send + Sync,
) -> MaintainOutcome {
    let project = &committed.project;
    let status = &committed.status;
    if committed.class == StatusClass::InSync {
        return MaintainOutcome::NothingToDo;
    }
    if committed.class.is_unbuildable() {
        return MaintainOutcome::Refused(Refusal::Status(committed.class.clone()));
    }
    if let Some(e) = status.read_only_file(project.files().diagram_path()) {
        return MaintainOutcome::Refused(Refusal::ReadOnly(e.clone()));
    }
    let purpose = Purpose::of(status.snapshot.as_ref());
    if purpose == Purpose::Update && doc.is_none() {
        // An update reconciles a document; there is none to keep.
        return MaintainOutcome::Refused(Refusal::Status(StatusClass::NoDiagram));
    }
    let (dialect, doc) = match resolve_dialect(&status.dialect, options.dialect, doc) {
        Ok(r) => r,
        Err(r) => return MaintainOutcome::Refused(r),
    };
    let gated = match gate_build(
        project,
        registry,
        doc.as_ref(),
        dialect,
        options.mode,
        prefs,
        options.accept_mssql_eula,
    ) {
        Ok(g) => g,
        Err(r) => return MaintainOutcome::Refused(r),
    };
    let input = gated.input.with_timeout(options.timeout);
    let engine = engines.engine(dialect, options.mode, gated.options).await;
    let result = match sh_project::build(&input, options.mode, &engine, cancel, progress).await {
        Ok(r) => r,
        Err(e) => return MaintainOutcome::Failed(e),
    };
    let saved = match (&status.snapshot, &doc) {
        (Some(old), Some(doc)) => prepare_preview(project, registry, old, &result)
            .and_then(|preview| apply_preview(project, doc, &preview, &preview.suggested)),
        _ => save_first(project, doc.as_ref(), &result),
    };
    let saved = match saved {
        Ok(s) => s,
        Err(e) => return MaintainOutcome::NotSaved(e),
    };
    if !saved.report.saved() {
        return MaintainOutcome::KeptExecuted;
    }
    let files = written_files(project, &saved);
    MaintainOutcome::Written {
        purpose,
        files,
        saved: Box::new(saved),
    }
}

/// The files a save wrote (unchanged ones and a failed mirror left out).
fn written_files(project: &Project, saved: &SavedBuild) -> Vec<PathBuf> {
    let files = project.files();
    let report = &saved.report;
    let mut out = Vec::new();
    if report.snapshot == SnapshotSave::Written {
        out.push(files.snapshot_path().to_path_buf());
    }
    if report.diagram == Some(WriteOutcome::Written) {
        out.push(files.diagram_path().to_path_buf());
    }
    if matches!(report.mirror, Some(Ok(WriteOutcome::Written))) {
        out.push(files.mirror_path().to_path_buf());
    }
    out
}
