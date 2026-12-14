//! Opening a project folder and classifying its state (R4, R6, R10, R17).
//!
//! The library holds no document state (KTD9): [`open`] returns a
//! [`Project`] handle (folder, adapter, file locations, trust key) plus a
//! [`ProjectStatus`] snapshot of what is on disk and what the app should do
//! next ([`ProjectState`]). The app owns the in-memory `DiagramDoc`, calls
//! back into [`Project`] to save, build, resolve conflicts and watch, and
//! re-runs [`Project::inspect`] after anything changed on disk.
//!
//! Every path into a build passes the folder-trust and image-trust gates
//! ([`Project::plan_build`]), whatever triggered it.

use std::path::{Path, PathBuf};

use sh_engine::{ImageDecision, ImageRef, SessionOptions};
use sh_model::{AcceptedChanges, DiagramDoc, Dialect, Placer, Snapshot, WriteOutcome};
use sh_sources::{
    AdapterError, AdapterMatch, DialectOutcome, MigrationAdapter, MigrationUnit, Registry,
    SourceFolder, Tool, context_fingerprint, infer_from_units,
    registry::{CandidateFolder, Detection, RefusedFolder},
};

use crate::build::{BuildInput, BuildResult};
use crate::conflict::{
    Conflicts, DiagramConflict, DiagramResolution, Side, SnapshotConflict, UnreadableConflict,
    backup_conflicted, split_conflict,
};
use crate::drift::{
    Drift, HistoryRewritten, NeedsRebuild, NewMigrations, detect_drift_with_context,
};
use crate::persist::{
    FileLoad, ParseOnlyPolicy, ProjectFiles, SaveReport, cap_for, file_label, read_capped,
};
use crate::trust::{LocalPrefs, PrefsTrust, ProjectKey};
use crate::update::{UpdatePreview, apply_update, first_build_doc};

/// Errors of the project service. Messages name files, never their content
/// or any credential.
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error(transparent)]
    Adapter(#[from] AdapterError),
    #[error("{}: {source}", file_label(path))]
    File {
        path: PathBuf,
        #[source]
        source: sh_model::Error,
    },
    #[error("{}: {source}", file_label(path))]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// R17: a file with git conflict markers is never overwritten; resolve
    /// the conflict first.
    #[error(
        "{} contains git conflict markers; resolve the conflict first",
        file_label(path)
    )]
    ConflictMarkers { path: PathBuf },
    /// R17/KTD7: a SchemaHouse file that exists but can't be read (newer
    /// format, unknown key, too large, not UTF-8, ...) is never overwritten.
    /// Fix or remove the file first.
    #[error(
        "{} can't be used, so it was not overwritten: {message}",
        file_label(path)
    )]
    FileUnusable { path: PathBuf, message: String },
    /// The file no longer holds what SchemaHouse last loaded or saved (a
    /// `git pull`, checkout or another editor changed it). Nothing was
    /// written: merge the change ([`crate::merge_external`]) and save again.
    #[error("{} changed on disk; nothing was written", file_label(path))]
    ChangedOnDisk { path: PathBuf },
    #[error("{} links to a location outside the repository", file_label(path))]
    OutsideRepo { path: PathBuf },
    #[error("unknown migration format \"{0}\"")]
    UnknownAdapter(String),
    /// The folder-trust gate (R10): "Run migrations from this folder?" has
    /// not been confirmed.
    #[error("running migrations from this folder has not been confirmed")]
    NotTrusted,
    /// The image-trust gate: the repo overrides the container image.
    #[error("the image \"{image}\" set in schemahouse.toml has not been trusted")]
    NeedsImageTrust { repo_id: String, image: String },
    #[error("invalid image in schemahouse.toml: {0}")]
    InvalidImage(String),
    #[error("{0}")]
    InvalidName(String),
    #[error("{} is not a pasted-SQL or DBML document", file_label(path))]
    NotScratch { path: PathBuf },
    /// `<stem>.schemahouse.toml` exists and is not the DBML document for
    /// this `.dbml` file, so it was not replaced.
    #[error(
        "{} already exists and does not belong to this DBML file",
        file_label(path)
    )]
    DbmlDocumentTaken { path: PathBuf },
    /// The DBML document's `.dbml` file does not exist (any more).
    #[error("{} was not found", file_label(path))]
    DbmlMissing { path: PathBuf },
    /// The `.dbml` file exists but could not be read (permissions, not
    /// UTF-8, ...). `message` never contains the file's content.
    #[error("{} could not be read: {message}", file_label(path))]
    DbmlUnreadable { path: PathBuf, message: String },
    /// The `.dbml` file is larger than `sh_dbml::MAX_DBML_BYTES`.
    #[error("{} is larger than {limit} bytes", file_label(path))]
    DbmlTooLarge { path: PathBuf, limit: u64 },
    /// The `.dbml` file is a link that resolves outside the document's
    /// folder (KTD4).
    #[error(
        "{} links to a file outside the folder of its diagram",
        file_label(path)
    )]
    DbmlOutsideFolder { path: PathBuf },
    #[error("the conflict backup {} is missing", file_label(path))]
    BackupMissing { path: PathBuf },
    /// The chosen conflict side could not be parsed.
    #[error("the {side} side of {} cannot be used: {message}", file_label(path))]
    SideUnavailable {
        path: PathBuf,
        side: String,
        message: String,
    },
    #[error("file watcher: {0}")]
    Watch(String),
}

/// Options for [`open_with`].
#[derive(Debug, Clone, Default)]
pub struct OpenOptions {
    /// The `$HOME` ceiling for upward searches; `None` uses the real one.
    pub home: Option<PathBuf>,
}

/// Whether opening and inspecting may write conflict backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectMode {
    /// The app's open: a conflicted SchemaHouse file is backed up
    /// (`<file>.conflict-<n>`) and split into sides for the resolver.
    #[default]
    Interactive,
    /// Headless callers (`check`, `build`, `export`; KTD3 of the viewer/CLI
    /// plan) write nothing. A conflicted file is classified the same way but
    /// reported in [`Conflicts::unreadable`] with no backup and no sides,
    /// because resolving belongs in the app.
    ReadOnly,
}

/// What opening a path produced.
#[derive(Debug)]
pub enum OpenOutcome {
    Opened(Box<OpenedProject>),
    /// No confident match in the opened folder; these sub-folders (or the
    /// folder itself, `relative == ""`) look like migration folders. Open
    /// the chosen one with [`open_candidate`]. `refused` lists folders in a
    /// layout SchemaHouse can't read, to show but never open.
    PickFolder {
        candidates: Vec<CandidateFolder>,
        refused: Vec<RefusedFolder>,
    },
    /// Several formats tie for the folder; open with [`open_folder`] and the
    /// chosen adapter id.
    PickAdapter {
        folder: SourceFolder,
        candidates: Vec<AdapterMatch>,
    },
    /// Nothing SchemaHouse can read was found (R5: a clear message, never
    /// a partial schema). `refused` lists the folders below in a layout
    /// SchemaHouse can't read (R3), if any.
    NoMigrationsFound {
        folder: PathBuf,
        refused: Vec<RefusedFolder>,
    },
    /// The opened folder is in the layout of a tool SchemaHouse doesn't
    /// read (R3, R4, R6); nothing is built.
    Unsupported {
        folder: PathBuf,
        tool: Tool,
        reason: String,
    },
    /// The opened folder is one migration of a per-folder project (or a
    /// tool config's folder whose migrations are elsewhere): offer to open
    /// `project` instead.
    MemberOfProject {
        folder: PathBuf,
        project: SourceFolder,
        tool: Tool,
    },
}

/// An opened project and its current status.
#[derive(Debug)]
pub struct OpenedProject {
    pub project: Project,
    pub status: ProjectStatus,
}

/// Opens `path` with the real `$HOME` ceiling. See [`open_with`].
pub fn open(
    path: &Path,
    registry: &Registry,
    prefs: &dyn LocalPrefs,
) -> Result<OpenOutcome, ProjectError> {
    open_with(path, registry, prefs, &OpenOptions::default())
}

/// Opens a folder: detects the adapter, loads both SchemaHouse files from
/// the adapter's sidecar location, reads the units and classifies the
/// state. Reads only, except that a conflicted SchemaHouse file is backed
/// up (`<file>.conflict-<n>`) before anything else happens (AE6).
pub fn open_with(
    path: &Path,
    registry: &Registry,
    prefs: &dyn LocalPrefs,
    options: &OpenOptions,
) -> Result<OpenOutcome, ProjectError> {
    open_with_mode(path, registry, prefs, options, InspectMode::Interactive)
}

/// [`open_with`] in the given [`InspectMode`]. With
/// [`InspectMode::ReadOnly`] nothing in the folder is written.
pub fn open_with_mode(
    path: &Path,
    registry: &Registry,
    prefs: &dyn LocalPrefs,
    options: &OpenOptions,
    mode: InspectMode,
) -> Result<OpenOutcome, ProjectError> {
    let folder = match &options.home {
        Some(home) => SourceFolder::open_with_home(path, Some(home))?,
        None => SourceFolder::open(path)?,
    };
    match registry.detect_folder(&folder) {
        Detection::Detected {
            folder, adapter_id, ..
        } => open_folder_with(folder, adapter_id, registry, prefs, mode),
        Detection::Ambiguous { folder, candidates } => {
            // An existing schemahouse.toml settles the tie (also one read
            // only because it has keys this build does not know).
            let files = ProjectFiles::new(folder.dir(), folder.bound());
            if let FileLoad::Loaded(doc) | FileLoad::LoadedReadOnly { value: doc, .. } =
                files.load_diagram()
                && let Some(m) = candidates
                    .iter()
                    .find(|m| m.adapter_id == doc.source.adapter)
            {
                return open_folder_with(folder, m.adapter_id, registry, prefs, mode);
            }
            Ok(OpenOutcome::PickAdapter { folder, candidates })
        }
        Detection::Unsupported {
            folder,
            tool,
            reason,
        } => Ok(OpenOutcome::Unsupported {
            folder,
            tool,
            reason,
        }),
        Detection::MemberOfProject { project, tool } => Ok(OpenOutcome::MemberOfProject {
            folder: folder.dir().to_path_buf(),
            project,
            tool,
        }),
        Detection::NotFound {
            candidate_folders,
            refused,
        } => match candidate_folders.as_slice() {
            [] => Ok(OpenOutcome::NoMigrationsFound {
                folder: folder.dir().to_path_buf(),
                refused,
            }),
            [only] => open_candidate_with(only, registry, prefs, mode),
            _ => Ok(OpenOutcome::PickFolder {
                candidates: candidate_folders,
                refused,
            }),
        },
    }
}

/// Opens a folder picked from [`OpenOutcome::PickFolder`] with its best
/// adapter.
pub fn open_candidate(
    candidate: &CandidateFolder,
    registry: &Registry,
    prefs: &dyn LocalPrefs,
) -> Result<OpenOutcome, ProjectError> {
    open_candidate_with(candidate, registry, prefs, InspectMode::Interactive)
}

fn open_candidate_with(
    candidate: &CandidateFolder,
    registry: &Registry,
    prefs: &dyn LocalPrefs,
    mode: InspectMode,
) -> Result<OpenOutcome, ProjectError> {
    open_folder_with(
        candidate.folder.clone(),
        candidate.best().adapter_id,
        registry,
        prefs,
        mode,
    )
}

/// Opens `folder` with a known adapter (e.g. after [`OpenOutcome::PickAdapter`]).
pub fn open_folder(
    folder: SourceFolder,
    adapter_id: &str,
    registry: &Registry,
    prefs: &dyn LocalPrefs,
) -> Result<OpenOutcome, ProjectError> {
    open_folder_with(
        folder,
        adapter_id,
        registry,
        prefs,
        InspectMode::Interactive,
    )
}

fn open_folder_with(
    folder: SourceFolder,
    adapter_id: &str,
    registry: &Registry,
    prefs: &dyn LocalPrefs,
    mode: InspectMode,
) -> Result<OpenOutcome, ProjectError> {
    let project = Project::new(folder, adapter_id, registry)?;
    let status = project.inspect_with(registry, prefs, mode)?;
    Ok(OpenOutcome::Opened(Box::new(OpenedProject {
        project,
        status,
    })))
}

/// An opened folder: where its migrations and SchemaHouse files are, and
/// its key in local preferences. Cheap to clone; holds no document.
#[derive(Debug, Clone)]
pub struct Project {
    folder: SourceFolder,
    adapter_id: String,
    files: ProjectFiles,
    key: ProjectKey,
}

impl Project {
    /// A handle for `folder` read through `adapter_id`. The sidecar location
    /// must stay inside the repo bound (KTD6, KTD17).
    pub fn new(
        folder: SourceFolder,
        adapter_id: &str,
        registry: &Registry,
    ) -> Result<Self, ProjectError> {
        let adapter = registry
            .get(adapter_id)
            .ok_or_else(|| ProjectError::UnknownAdapter(adapter_id.to_string()))?;
        let sidecar = folder.sidecar_dir(adapter.sidecar_location(&folder))?;
        let files = ProjectFiles::new(&sidecar, folder.bound());
        let key = ProjectKey {
            folder: folder.dir().to_string_lossy().into_owned(),
            repo: folder.bound().to_string_lossy().into_owned(),
        };
        Ok(Project {
            folder,
            adapter_id: adapter_id.to_string(),
            files,
            key,
        })
    }

    pub fn folder(&self) -> &SourceFolder {
        &self.folder
    }

    pub fn adapter_id(&self) -> &str {
        &self.adapter_id
    }

    pub fn adapter<'r>(
        &self,
        registry: &'r Registry,
    ) -> Result<&'r dyn MigrationAdapter, ProjectError> {
        registry
            .get(&self.adapter_id)
            .ok_or_else(|| ProjectError::UnknownAdapter(self.adapter_id.clone()))
    }

    pub fn files(&self) -> &ProjectFiles {
        &self.files
    }

    /// Reads the migration units now on disk (in apply order), e.g. for
    /// [`crate::prepare_update`] right after a build.
    pub fn units(&self, registry: &Registry) -> Result<Vec<MigrationUnit>, ProjectError> {
        Ok(self.adapter(registry)?.units(&self.folder)?)
    }

    /// The key for [`crate::TrustPrefs`] (folder trust, image trust,
    /// "Always run", env values).
    pub fn key(&self) -> &ProjectKey {
        &self.key
    }

    /// Reloads both files and the units and classifies the project. Run it
    /// on open, after a watcher event, after resolving a conflict and after
    /// choosing a dialect. Writes only conflict backups.
    pub fn inspect(
        &self,
        registry: &Registry,
        prefs: &dyn LocalPrefs,
    ) -> Result<ProjectStatus, ProjectError> {
        self.inspect_with(registry, prefs, InspectMode::Interactive)
    }

    /// [`Project::inspect`] in the given [`InspectMode`]: with
    /// [`InspectMode::ReadOnly`] it writes nothing at all.
    pub fn inspect_with(
        &self,
        registry: &Registry,
        prefs: &dyn LocalPrefs,
        mode: InspectMode,
    ) -> Result<ProjectStatus, ProjectError> {
        let adapter = self.adapter(registry)?;
        let mut conflicts = Conflicts::default();
        let mut file_errors = Vec::new();
        let mut read_only = Vec::new();

        let doc = match self.files.load_diagram() {
            FileLoad::Loaded(d) => Some(d),
            FileLoad::LoadedReadOnly { value, message } => {
                read_only.push(FileError {
                    path: self.files.diagram_path().to_path_buf(),
                    message,
                });
                Some(value)
            }
            FileLoad::Missing => None,
            FileLoad::Invalid { message } => {
                file_errors.push(FileError {
                    path: self.files.diagram_path().to_path_buf(),
                    message,
                });
                None
            }
            FileLoad::Conflicted { text } => {
                let path = self.files.diagram_path().to_path_buf();
                match conflict_sides(&path, &text, mode) {
                    Ok((backup, sides)) => {
                        conflicts.diagram = Some(DiagramConflict::from_sides(path, backup, &sides));
                    }
                    Err(u) => conflicts.unreadable.push(u),
                }
                None
            }
        };
        let snapshot = match self.files.load_snapshot() {
            FileLoad::Loaded(s) => Some(s),
            FileLoad::LoadedReadOnly { value, message } => {
                read_only.push(FileError {
                    path: self.files.snapshot_path().to_path_buf(),
                    message,
                });
                Some(value)
            }
            FileLoad::Missing => None,
            FileLoad::Invalid { message } => {
                file_errors.push(FileError {
                    path: self.files.snapshot_path().to_path_buf(),
                    message,
                });
                None
            }
            FileLoad::Conflicted { text } => {
                let path = self.files.snapshot_path().to_path_buf();
                match conflict_sides(&path, &text, mode) {
                    Ok((backup, sides)) => {
                        conflicts.snapshot =
                            Some(SnapshotConflict::from_sides(path, backup, &sides));
                    }
                    Err(u) => conflicts.unreadable.push(u),
                }
                None
            }
        };

        let (units, mut source) = match adapter.units(&self.folder) {
            Ok(units) => (units, SourceStatus::Ok),
            Err(AdapterError::NoMigrations { .. }) => (Vec::new(), SourceStatus::NoMigrations),
            Err(e @ AdapterError::Unsupported { .. }) => (
                Vec::new(),
                SourceStatus::Unsupported {
                    reason: e.to_string(),
                },
            ),
            Err(e) => (
                Vec::new(),
                SourceStatus::Error {
                    message: e.to_string(),
                },
            ),
        };

        let mut hint_problems = Vec::new();
        let dialect = if let Some(d) = doc.as_ref().and_then(|d| d.source.dialect) {
            DialectStatus::Configured(d)
        } else if let Some(s) = &snapshot {
            DialectStatus::FromSnapshot(s.provenance.dialect)
        } else {
            let hints = adapter.dialect_hints(&self.folder);
            hint_problems = hints.problems.iter().map(ToString::to_string).collect();
            let inference = infer_from_units(&hints.hints, &units);
            match inference.outcome {
                DialectOutcome::Decided {
                    dialect,
                    confidence,
                } => DialectStatus::Inferred {
                    dialect,
                    confidence,
                },
                DialectOutcome::Ambiguous { candidates } => DialectStatus::Ambiguous {
                    candidates: if candidates.is_empty() {
                        Dialect::ALL.to_vec()
                    } else {
                        candidates
                    },
                },
            }
        };

        // KTD9: a diagram saved under another adapter is rebuilt, not
        // compared unit by unit (its ids may mean something else now).
        let format_changed_from = doc
            .as_ref()
            .map(|d| &d.source.adapter)
            .filter(|stored| **stored != self.adapter_id)
            .cloned();
        let drift = match (&snapshot, &source) {
            (Some(s), SourceStatus::Ok | SourceStatus::NoMigrations)
                if format_changed_from.is_none() =>
            {
                match self.context_fingerprint(adapter) {
                    Ok(current) => Some(detect_drift_with_context(
                        &s.built_from,
                        &units,
                        s.provenance.context_fingerprint.as_deref(),
                        current.as_deref(),
                    )),
                    Err(e) => {
                        source = SourceStatus::Error {
                            message: e.to_string(),
                        };
                        None
                    }
                }
            }
            _ => None,
        };

        let mut status = ProjectStatus {
            doc,
            snapshot,
            units,
            source,
            dialect,
            hint_problems,
            conflicts,
            file_errors,
            read_only,
            drift,
            format_changed_from,
            state: ProjectState::InSync,
        };
        status.reclassify(self, prefs);
        Ok(status)
    }

    /// The fingerprint of the adapter's context files now on disk (KTD14).
    fn context_fingerprint(
        &self,
        adapter: &dyn MigrationAdapter,
    ) -> Result<Option<String>, AdapterError> {
        let files = adapter.context_files(&self.folder)?;
        context_fingerprint(&self.folder, &files)
    }

    /// Stores the chosen dialect in `schemahouse.toml` `[source] dialect`
    /// (R6: asked once). Creates the file when there is none yet. Returns
    /// the updated document.
    pub fn set_dialect(
        &self,
        doc: Option<&DiagramDoc>,
        dialect: Dialect,
    ) -> Result<DiagramDoc, ProjectError> {
        let mut doc = doc
            .cloned()
            .unwrap_or_else(|| DiagramDoc::new(&self.adapter_id, None));
        doc.source.dialect = Some(dialect);
        self.files.save_diagram(&doc)?;
        Ok(doc)
    }

    /// The trust gates (R10, AE8): the folder must be trusted, and a repo
    /// image override must be trusted for this repo. Returns the image to
    /// run (`None` = digest-pinned default, or SQLite).
    pub fn check_gates(
        &self,
        doc: Option<&DiagramDoc>,
        dialect: Dialect,
        prefs: &dyn LocalPrefs,
    ) -> Result<Option<ImageRef>, ProjectError> {
        if !prefs.is_folder_trusted(&self.key) {
            return Err(ProjectError::NotTrusted);
        }
        self.image_gate(doc, dialect, prefs)
    }

    fn image_gate(
        &self,
        doc: Option<&DiagramDoc>,
        dialect: Dialect,
        prefs: &dyn LocalPrefs,
    ) -> Result<Option<ImageRef>, ProjectError> {
        let Some(server) = sh_engine::drivers::server_dialect(dialect) else {
            return Ok(None);
        };
        let image = doc.and_then(|d| d.source.image.as_deref());
        let trust = PrefsTrust {
            prefs,
            key: &self.key,
        };
        let decision = sh_engine::decide_image(server, image, &self.key.repo, &trust)
            .map_err(|e| ProjectError::InvalidImage(e.to_string()))?;
        match decision {
            ImageDecision::Default(_) => Ok(None),
            ImageDecision::Override(r) => Ok(Some(r)),
            ImageDecision::NeedsTrust { repo_id, image } => {
                Err(ProjectError::NeedsImageTrust { repo_id, image })
            }
        }
    }

    /// Passes the trust gates and returns everything a build needs, with
    /// the folder's local placeholder values (KTD7). Use the
    /// plan's [`BuildPlan::session_options`] for `SessionEngine::new`, then
    /// call [`crate::build()`] with `plan.input`.
    pub fn plan_build<'r>(
        &self,
        registry: &'r Registry,
        doc: Option<&DiagramDoc>,
        dialect: Dialect,
        prefs: &dyn LocalPrefs,
    ) -> Result<BuildPlan<'r>, ProjectError> {
        let adapter = self.adapter(registry)?;
        let image = self.check_gates(doc, dialect, prefs)?;
        Ok(BuildPlan {
            input: BuildInput::migrations(self.folder.clone(), adapter, dialect)
                .with_values(prefs.env_values(&self.key)),
            image,
        })
    }

    /// Saves the outcome of a first build (no snapshot yet, or a diagram
    /// without one): every table laid out by `placer`, this project's
    /// adapter and the dialect written into `[source]`, both files saved
    /// under the parse-only rule.
    pub fn save_first_build(
        &self,
        existing: Option<&DiagramDoc>,
        result: &BuildResult,
        placer: &dyn Placer,
        policy: ParseOnlyPolicy,
    ) -> Result<SavedBuild, ProjectError> {
        let doc = first_build_doc(
            &self.adapter_id,
            result.provenance.dialect,
            existing,
            &result.schema,
            placer,
        );
        let snapshot = result.to_snapshot();
        let report = self.files.save_both(&doc, &snapshot, policy)?;
        Ok(SavedBuild {
            doc,
            snapshot,
            report,
        })
    }

    /// Applies an accepted diff preview to `doc` (the document as it is at
    /// Apply time) and saves both files. When the parse-only rule keeps the
    /// executed snapshot, nothing is written and `report.saved()` is false.
    /// The saved diagram names this project's adapter, so a rebuild after
    /// [`ProjectState::FormatChanged`] records the detected format (KTD9).
    pub fn save_update(
        &self,
        doc: &DiagramDoc,
        preview: &UpdatePreview,
        accepted: &AcceptedChanges,
        placer: &dyn Placer,
        policy: ParseOnlyPolicy,
    ) -> Result<SavedBuild, ProjectError> {
        let (mut doc, snapshot) = apply_update(doc, preview, accepted, placer);
        doc.source.adapter = self.adapter_id.clone();
        let report = self.files.save_both(&doc, &snapshot, policy)?;
        Ok(SavedBuild {
            doc,
            snapshot,
            report,
        })
    }

    /// Saves both files as given.
    pub fn save_build(
        &self,
        doc: &DiagramDoc,
        snapshot: &Snapshot,
        policy: ParseOnlyPolicy,
    ) -> Result<SaveReport, ProjectError> {
        self.files.save_both(doc, snapshot, policy)
    }

    /// Saves `schemahouse.toml` (layout autosave).
    pub fn save_diagram(&self, doc: &DiagramDoc) -> Result<WriteOutcome, ProjectError> {
        self.files.save_diagram(doc)
    }

    /// Saves `schemahouse.toml` only while it still holds `base` (the
    /// document last loaded or saved; `None` = there was no file). See
    /// [`ProjectFiles::save_diagram_if_unchanged`].
    pub fn save_diagram_if_unchanged(
        &self,
        doc: &DiagramDoc,
        base: Option<&DiagramDoc>,
    ) -> Result<WriteOutcome, ProjectError> {
        self.files.save_diagram_if_unchanged(doc, base)
    }

    /// Applies "Use mine", "Use theirs" or a per-table merge. The backup
    /// written on open must still exist. Returns the saved document.
    /// Refused when a side was written by a newer SchemaHouse
    /// ([`DiagramConflict::written_by_newer`]): any resolution would drop
    /// that side's unknown keys.
    pub fn resolve_diagram_conflict(
        &self,
        conflict: &DiagramConflict,
        resolution: DiagramResolution,
    ) -> Result<DiagramDoc, ProjectError> {
        if conflict.written_by_newer() {
            return Err(ProjectError::FileUnusable {
                path: conflict.path.clone(),
                message: "a side of the conflict was written by a newer SchemaHouse; \
                          update SchemaHouse to resolve it"
                    .into(),
            });
        }
        require_backup(&conflict.backup)?;
        let side = |r: &Result<DiagramDoc, String>, name: &str| {
            r.clone().map_err(|message| ProjectError::SideUnavailable {
                path: conflict.path.clone(),
                side: name.to_string(),
                message,
            })
        };
        let doc = match resolution {
            DiagramResolution::UseMine => side(&conflict.ours, &conflict.labels.ours)?,
            DiagramResolution::UseTheirs => side(&conflict.theirs, &conflict.labels.theirs)?,
            DiagramResolution::Merged(doc) => doc,
        };
        self.files.write_diagram(&doc)?;
        Ok(doc)
    }

    /// Takes one side of a conflicted snapshot (KTD6). Drift detection then
    /// offers the other side's migrations: run [`Project::inspect`].
    pub fn resolve_snapshot_conflict(
        &self,
        conflict: &SnapshotConflict,
        side: Side,
    ) -> Result<Snapshot, ProjectError> {
        require_backup(&conflict.backup)?;
        let (chosen, label) = match side {
            Side::Mine => (&conflict.ours, &conflict.labels.ours),
            Side::Theirs => (&conflict.theirs, &conflict.labels.theirs),
        };
        let snap = chosen
            .clone()
            .map_err(|message| ProjectError::SideUnavailable {
                path: conflict.path.clone(),
                side: label.clone(),
                message,
            })?;
        self.files.write_snapshot(&snap)?;
        Ok(snap)
    }
}

fn require_backup(backup: &Path) -> Result<(), ProjectError> {
    if backup.is_file() {
        Ok(())
    } else {
        Err(ProjectError::BackupMissing {
            path: backup.to_path_buf(),
        })
    }
}

/// The sides of a conflicted file for the resolver. Read-only inspection
/// writes no backup, so it reports the file without sides.
fn conflict_sides(
    path: &Path,
    text: &str,
    mode: InspectMode,
) -> Result<(PathBuf, crate::conflict::ConflictSides), UnreadableConflict> {
    match mode {
        InspectMode::Interactive => backed_up_sides(path, text),
        InspectMode::ReadOnly => Err(UnreadableConflict {
            path: path.to_path_buf(),
            backup: None,
            message: "contains git conflict markers; resolve the conflict in SchemaHouse".into(),
        }),
    }
}

/// Backs up a conflicted file, then splits it into sides.
fn backed_up_sides(
    path: &Path,
    text: &str,
) -> Result<(PathBuf, crate::conflict::ConflictSides), UnreadableConflict> {
    let unreadable = |backup: Option<PathBuf>, message: String| UnreadableConflict {
        path: path.to_path_buf(),
        backup,
        message,
    };
    let raw = match read_capped(path, cap_for(path)) {
        Ok(Some(raw)) => raw,
        Ok(None) => return Err(unreadable(None, "the file disappeared".into())),
        Err(e) => return Err(unreadable(None, e.to_string())),
    };
    let backup = backup_conflicted(path, &raw)
        .map_err(|e| unreadable(None, format!("could not write a backup: {e}")))?;
    let sides =
        split_conflict(text).map_err(|e| unreadable(Some(backup.clone()), e.to_string()))?;
    Ok((backup, sides))
}

/// Everything a build needs after the gates passed.
#[derive(Debug, Clone)]
pub struct BuildPlan<'r> {
    pub input: BuildInput<'r>,
    /// A trusted image override; `None` = the digest-pinned default.
    pub image: Option<ImageRef>,
}

impl BuildPlan<'_> {
    /// Default session options with this plan's image.
    pub fn session_options(&self) -> SessionOptions {
        SessionOptions {
            image: self.image.clone(),
            ..SessionOptions::default()
        }
    }
}

/// Both files after a build was saved (or kept back as a parse-only
/// preview: see `report`).
#[derive(Debug, Clone, PartialEq)]
pub struct SavedBuild {
    pub doc: DiagramDoc,
    pub snapshot: Snapshot,
    pub report: SaveReport,
}

/// A SchemaHouse file that exists but can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileError {
    pub path: PathBuf,
    pub message: String,
}

/// Whether the migrations could be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceStatus {
    Ok,
    /// The folder has no migrations yet.
    NoMigrations,
    /// R5: an unsupported or code-based format; never a partial schema.
    Unsupported {
        reason: String,
    },
    /// A migration could not be read (malformed, too large, outside the
    /// folder, ...). A saved diagram still renders.
    Error {
        message: String,
    },
}

/// Where the project's dialect comes from (R6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialectStatus {
    /// `schemahouse.toml` `[source] dialect`.
    Configured(Dialect),
    /// Not in `schemahouse.toml`; taken from the snapshot's provenance.
    FromSnapshot(Dialect),
    /// Inferred from project files without asking (written into
    /// `schemahouse.toml` by the first save).
    Inferred { dialect: Dialect, confidence: u8 },
    /// Ask the developer. Best first; every dialect when there was no
    /// evidence at all.
    Ambiguous { candidates: Vec<Dialect> },
}

impl DialectStatus {
    pub fn dialect(&self) -> Option<Dialect> {
        match self {
            DialectStatus::Configured(d) | DialectStatus::FromSnapshot(d) => Some(*d),
            DialectStatus::Inferred { dialect, .. } => Some(*dialect),
            DialectStatus::Ambiguous { .. } => None,
        }
    }
}

/// Why a build is wanted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildNeed {
    /// No snapshot yet.
    FirstBuild,
    NewMigrations(NewMigrations),
    /// The context files changed since the build (KTD14).
    NeedsRebuild(NeedsRebuild),
    HistoryRewritten(HistoryRewritten),
    /// `schemahouse.toml` names adapter `from`, the folder now reads as
    /// `to` (KTD9).
    FormatChanged {
        from: String,
        to: String,
    },
}

impl BuildNeed {
    /// The state shown once every gate has passed.
    pub fn into_state(self) -> ProjectState {
        match self {
            BuildNeed::FirstBuild => ProjectState::NeedsFirstBuild,
            BuildNeed::NewMigrations(n) => ProjectState::NewMigrations(n),
            BuildNeed::NeedsRebuild(n) => ProjectState::NeedsRebuild(n),
            BuildNeed::HistoryRewritten(h) => ProjectState::HistoryRewritten(h),
            BuildNeed::FormatChanged { from, to } => ProjectState::FormatChanged { from, to },
        }
    }
}

/// What the app should do next, in precedence order: conflicts and broken
/// files first, then unreadable sources, then (only when a build is
/// wanted) dialect, folder trust and image trust, then the build prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectState {
    /// Git conflict markers in a SchemaHouse file: show the resolver
    /// ([`ProjectStatus::conflicts`]). Backups are already written.
    Conflicted { diagram: bool, snapshot: bool },
    /// A SchemaHouse file exists but can't be loaded; it is not overwritten.
    FileError(FileError),
    /// R5: unsupported or code-based migration format.
    Unsupported { reason: String },
    /// The migrations could not be read; a saved diagram still renders.
    SourceError { message: String },
    /// No migrations and no snapshot.
    NoMigrations,
    /// The saved diagram matches the migrations; nothing to run (AE2).
    InSync,
    /// A build is wanted but the dialect is ambiguous: ask once, then
    /// [`Project::set_dialect`].
    NeedsDialect {
        candidates: Vec<Dialect>,
        need: BuildNeed,
    },
    /// A build is wanted: ask "Run migrations from this folder?" (R10).
    /// "Always run" is unavailable until this is confirmed (AE8).
    NeedsTrust { need: BuildNeed },
    /// A build is wanted and the repo overrides the image: ask to trust it.
    NeedsImageTrust {
        repo_id: String,
        image: String,
        need: BuildNeed,
    },
    /// The repo's image override is malformed.
    InvalidImage { message: String, need: BuildNeed },
    /// No snapshot yet: run the first build.
    NeedsFirstBuild,
    /// Prompt "Run / Later / Always run" (skipped when
    /// [`ProjectStatus::auto_run`]).
    NewMigrations(NewMigrations),
    /// Offer a rebuild: only a tool config (a context file, KTD14)
    /// changed, so the diagram may be stale; history is intact.
    NeedsRebuild(NeedsRebuild),
    /// Offer a full rebuild.
    HistoryRewritten(HistoryRewritten),
    /// KTD9: `schemahouse.toml` names adapter `from` but the folder is read
    /// as `to` now (for example a goose folder saved earlier as plain SQL).
    /// Drift is not computed. Offer a rebuild; saving after it writes `to`.
    /// Keeping the current diagram leaves it as built.
    FormatChanged { from: String, to: String },
}

impl ProjectState {
    /// The pending build reason, for gated states and the build states.
    pub fn build_need(&self) -> Option<BuildNeed> {
        match self {
            ProjectState::NeedsDialect { need, .. }
            | ProjectState::NeedsTrust { need }
            | ProjectState::NeedsImageTrust { need, .. }
            | ProjectState::InvalidImage { need, .. } => Some(need.clone()),
            ProjectState::NeedsFirstBuild => Some(BuildNeed::FirstBuild),
            ProjectState::NewMigrations(n) => Some(BuildNeed::NewMigrations(n.clone())),
            ProjectState::NeedsRebuild(n) => Some(BuildNeed::NeedsRebuild(n.clone())),
            ProjectState::HistoryRewritten(h) => Some(BuildNeed::HistoryRewritten(h.clone())),
            ProjectState::FormatChanged { from, to } => Some(BuildNeed::FormatChanged {
                from: from.clone(),
                to: to.clone(),
            }),
            _ => None,
        }
    }
}

/// What is on disk and what to do next. A value, not a live view: re-run
/// [`Project::inspect`] after files change, or [`ProjectStatus::reclassify`]
/// after a preference changed.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectStatus {
    /// `schemahouse.toml` (None when missing, conflicted or invalid). When
    /// it is listed in [`ProjectStatus::read_only`], this is the part this
    /// build understands, for display only: saving it is refused.
    pub doc: Option<DiagramDoc>,
    /// `schemahouse.snapshot.json` (None when missing, conflicted or
    /// invalid). Render from this without Docker (R15). When it is listed in
    /// [`ProjectStatus::read_only`], only a fresh build replaces it.
    pub snapshot: Option<Snapshot>,
    /// The units on disk, in apply order.
    pub units: Vec<MigrationUnit>,
    pub source: SourceStatus,
    pub dialect: DialectStatus,
    /// Problems with dialect hint files (redacted; no values).
    pub hint_problems: Vec<String>,
    pub conflicts: Conflicts,
    pub file_errors: Vec<FileError>,
    /// Files loaded read-only because they hold keys this build does not
    /// know (KTD1 of the schema-lint plan); `message` is the notice naming
    /// the first unknown key. They do not change [`ProjectStatus::state`].
    pub read_only: Vec<FileError>,
    /// Drift against the snapshot (None without a readable snapshot or
    /// readable migrations, and when the format changed).
    pub drift: Option<Drift>,
    /// The adapter id `schemahouse.toml` names, when it is not the one the
    /// folder is read with (KTD9).
    pub format_changed_from: Option<String>,
    pub state: ProjectState,
}

impl ProjectStatus {
    /// Recomputes [`ProjectStatus::state`] (e.g. after trusting the folder
    /// or an image).
    pub fn reclassify(&mut self, project: &Project, prefs: &dyn LocalPrefs) {
        self.state = self.classify(project, prefs);
    }

    /// The read-only notice for `path`, when that file loaded read-only.
    pub fn read_only_file(&self, path: &Path) -> Option<&FileError> {
        self.read_only.iter().find(|e| e.path == path)
    }

    /// The dialect to build with, if resolved.
    pub fn dialect(&self) -> Option<Dialect> {
        self.dialect.dialect()
    }

    /// "Always run for this project" applies (only for a trusted folder).
    pub fn auto_run(&self, project: &Project, prefs: &dyn LocalPrefs) -> bool {
        prefs.is_folder_trusted(project.key()) && prefs.auto_run(project.key())
    }

    fn classify(&self, project: &Project, prefs: &dyn LocalPrefs) -> ProjectState {
        if !self.conflicts.is_empty() {
            let is = |p: &Path| self.conflicts.unreadable.iter().any(|u| u.path == p);
            return ProjectState::Conflicted {
                diagram: self.conflicts.diagram.is_some() || is(project.files.diagram_path()),
                snapshot: self.conflicts.snapshot.is_some() || is(project.files.snapshot_path()),
            };
        }
        if let Some(e) = self.file_errors.first() {
            return ProjectState::FileError(e.clone());
        }
        match &self.source {
            SourceStatus::Unsupported { reason } => {
                return ProjectState::Unsupported {
                    reason: reason.clone(),
                };
            }
            SourceStatus::Error { message } => {
                return ProjectState::SourceError {
                    message: message.clone(),
                };
            }
            SourceStatus::Ok | SourceStatus::NoMigrations => {}
        }
        let need = match (&self.snapshot, &self.format_changed_from, &self.drift) {
            (None, _, _) if self.units.is_empty() => return ProjectState::NoMigrations,
            (None, _, _) => BuildNeed::FirstBuild,
            (Some(_), Some(from), _) => BuildNeed::FormatChanged {
                from: from.clone(),
                to: project.adapter_id.clone(),
            },
            (Some(_), _, Some(Drift::NewMigrations(n))) => BuildNeed::NewMigrations(n.clone()),
            (Some(_), _, Some(Drift::NeedsRebuild(n))) => BuildNeed::NeedsRebuild(n.clone()),
            (Some(_), _, Some(Drift::HistoryRewritten(h))) => {
                BuildNeed::HistoryRewritten(h.clone())
            }
            (Some(_), _, _) => return ProjectState::InSync,
        };
        let Some(dialect) = self.dialect.dialect() else {
            let candidates = match &self.dialect {
                DialectStatus::Ambiguous { candidates } => candidates.clone(),
                _ => Dialect::ALL.to_vec(),
            };
            return ProjectState::NeedsDialect { candidates, need };
        };
        if !prefs.is_folder_trusted(project.key()) {
            return ProjectState::NeedsTrust { need };
        }
        match project.image_gate(self.doc.as_ref(), dialect, prefs) {
            Ok(_) => need.into_state(),
            Err(ProjectError::NeedsImageTrust { repo_id, image }) => {
                ProjectState::NeedsImageTrust {
                    repo_id,
                    image,
                    need,
                }
            }
            Err(e) => ProjectState::InvalidImage {
                message: e.to_string(),
                need,
            },
        }
    }
}
