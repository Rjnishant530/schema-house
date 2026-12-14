//! Read-only project status for `check`, `build` and `export` (KTD3, R5,
//! R6): the folder is opened with [`InspectMode::ReadOnly`], so nothing is
//! written (no conflict backups, no mirror repair). The class is computed
//! from the files and the migrations alone, before any trust gate, so it
//! never depends on local preferences.

use std::path::{Path, PathBuf};

use sh_model::DiagramDoc;
use sh_project::{
    Drift, FileError, HistoryRewritten, InspectMode, NeedsRebuild, NewMigrations, OpenOptions,
    OpenOutcome, Project, ProjectError, ProjectStatus, SourceStatus, TrustPrefs, open_with_mode,
};
use sh_sources::Registry;

use crate::render::render_doc;

/// What reading a path produced.
#[derive(Debug)]
pub enum ReadStatus {
    /// The path is not one migrations project SchemaHouse opens directly
    /// (no migrations, several folders or formats to choose from, a layout
    /// SchemaHouse can't read, or one folder of a larger project). `reason`
    /// is a one-line message naming no file content.
    NotOpened {
        reason: String,
    },
    Opened(Box<CommittedStatus>),
}

/// The committed project as read without writing anything.
#[derive(Debug)]
pub struct CommittedStatus {
    pub project: Project,
    /// Inspected read-only with no local preferences: its `state` reports
    /// the trust gates as unconfirmed. Reclassify with the caller's prefs
    /// (`status.reclassify`) before building.
    pub status: ProjectStatus,
    pub class: StatusClass,
}

impl CommittedStatus {
    /// The last unit the snapshot includes (`built_from.last()`), if any.
    pub fn last_included(&self) -> Option<&str> {
        last_included(&self.status)
    }

    /// The committed view: the saved layout with tables it lacks placed in
    /// memory (R16). `None` without a snapshot.
    pub fn render(&self) -> Option<DiagramDoc> {
        render_doc(&self.project, &self.status)
    }

    /// The document a build reconciles (KTD4): the committed view, or the
    /// toml as it is when there is no snapshot yet.
    pub fn document(&self) -> Option<DiagramDoc> {
        self.render().or_else(|| self.status.doc.clone())
    }
}

/// How the committed diagram compares with the folder, in precedence order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusClass {
    /// A SchemaHouse file holds git conflict markers (the toml, the
    /// snapshot or both). Resolve in the app.
    Conflicted {
        files: Vec<PathBuf>,
    },
    /// A SchemaHouse file exists but can't be read (invalid TOML or JSON,
    /// written by a newer SchemaHouse, too large, outside the repository).
    Unreadable {
        files: Vec<FileError>,
    },
    /// No `schemahouse.toml`: the diagram must first be created in the
    /// SchemaHouse app (R6, AE4).
    NoDiagram,
    /// The migrations are in a layout SchemaHouse can't read.
    Unsupported {
        reason: String,
    },
    /// A migration or tool config could not be read.
    SourceError {
        message: String,
    },
    /// A `schemahouse.toml` but no snapshot yet: a first build is due.
    NoSnapshot,
    InSync,
    NewMigrations(NewMigrations),
    /// Only a tool config or a repeatable migration changed.
    NeedsRebuild(NeedsRebuild),
    HistoryRewritten(HistoryRewritten),
    /// The toml names adapter `from`; the folder reads as `to` now.
    FormatChanged {
        from: String,
        to: String,
    },
}

/// The last unit `status`'s snapshot includes, if any.
pub(crate) fn last_included(status: &ProjectStatus) -> Option<&str> {
    let snap = status.snapshot.as_ref()?;
    snap.built_from.last().map(|b| b.unit_id.as_str())
}

impl StatusClass {
    /// The committed files can't be built from: a SchemaHouse file is
    /// conflicted or unreadable, there is no toml, or the migrations can't
    /// be read (R6).
    pub fn is_unbuildable(&self) -> bool {
        matches!(
            self,
            StatusClass::Conflicted { .. }
                | StatusClass::Unreadable { .. }
                | StatusClass::NoDiagram
                | StatusClass::Unsupported { .. }
                | StatusClass::SourceError { .. }
        )
    }

    /// The diagram is behind the migrations: a build would change it.
    pub fn is_stale(&self) -> bool {
        matches!(
            self,
            StatusClass::NoSnapshot
                | StatusClass::NewMigrations(_)
                | StatusClass::NeedsRebuild(_)
                | StatusClass::HistoryRewritten(_)
                | StatusClass::FormatChanged { .. }
        )
    }
}

/// Opens `path` the way the app does, but read-only (KTD3), and classifies
/// the committed diagram. Errors are those of opening (an unreadable
/// folder, a sidecar outside the repository).
pub fn read_status(
    path: &Path,
    registry: &Registry,
    options: &OpenOptions,
) -> Result<ReadStatus, ProjectError> {
    let no_prefs = TrustPrefs::new();
    let outcome = open_with_mode(path, registry, &no_prefs, options, InspectMode::ReadOnly)?;
    let reason = match outcome {
        OpenOutcome::Opened(o) => {
            let class = classify(&o.project, &o.status);
            return Ok(ReadStatus::Opened(Box::new(CommittedStatus {
                project: o.project,
                status: o.status,
                class,
            })));
        }
        OpenOutcome::PickFolder { candidates, .. } => {
            let names: Vec<_> = candidates
                .iter()
                .map(|c| c.relative.to_string_lossy().into_owned())
                .collect();
            format!(
                "several migration folders were found ({}); pass one of them",
                names.join(", ")
            )
        }
        OpenOutcome::PickAdapter { candidates, .. } => {
            let ids: Vec<_> = candidates.iter().map(|m| m.adapter_id).collect();
            format!(
                "the migrations match several formats ({}); open the folder in SchemaHouse once to choose one",
                ids.join(", ")
            )
        }
        OpenOutcome::NoMigrationsFound { .. } => "no migrations found".to_string(),
        OpenOutcome::Unsupported { reason, .. } => reason,
        OpenOutcome::MemberOfProject { tool, .. } => {
            format!(
                "this folder is part of a larger {} project; pass its migrations folder",
                tool.display_name()
            )
        }
    };
    Ok(ReadStatus::NotOpened { reason })
}

pub(crate) fn classify(project: &Project, status: &ProjectStatus) -> StatusClass {
    let c = &status.conflicts;
    if !c.is_empty() {
        let files = c
            .diagram
            .iter()
            .map(|d| d.path.clone())
            .chain(c.snapshot.iter().map(|s| s.path.clone()))
            .chain(c.unreadable.iter().map(|u| u.path.clone()))
            .collect();
        return StatusClass::Conflicted { files };
    }
    if !status.file_errors.is_empty() {
        return StatusClass::Unreadable {
            files: status.file_errors.clone(),
        };
    }
    if status.doc.is_none() {
        return StatusClass::NoDiagram;
    }
    match &status.source {
        SourceStatus::Unsupported { reason } => {
            return StatusClass::Unsupported {
                reason: reason.clone(),
            };
        }
        SourceStatus::Error { message } => {
            return StatusClass::SourceError {
                message: message.clone(),
            };
        }
        SourceStatus::Ok | SourceStatus::NoMigrations => {}
    }
    if status.snapshot.is_none() {
        return StatusClass::NoSnapshot;
    }
    if let Some(from) = &status.format_changed_from {
        return StatusClass::FormatChanged {
            from: from.clone(),
            to: project.adapter_id().to_string(),
        };
    }
    match &status.drift {
        Some(Drift::NewMigrations(n)) => StatusClass::NewMigrations(n.clone()),
        Some(Drift::NeedsRebuild(n)) => StatusClass::NeedsRebuild(n.clone()),
        Some(Drift::HistoryRewritten(h)) => StatusClass::HistoryRewritten(h.clone()),
        Some(Drift::InSync) | None => StatusClass::InSync,
    }
}
