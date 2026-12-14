//! The committed SchemaHouse files (KTD6, KTD7): loading, atomic saving,
//! the parse-only rule and self-write bookkeeping for the watcher (KTD9).
//!
//! `schemahouse.toml` and `schemahouse.snapshot.json`, plus the derived
//! `schemahouse.dbml` mirror (KTD7 of the DBML plan): the snapshot's schema
//! as DBML, rewritten whenever the snapshot is saved and never read back.
//!
//! All three live in the adapter's sidecar directory, which is inside the
//! repo bound (KTD17). Loads never write. Saves go through `sh_model`'s
//! atomic writer, refuse to overwrite a file that holds git conflict markers
//! or can't be loaded (R17), can refuse a diagram that changed on disk since
//! it was last loaded or saved ([`ProjectFiles::save_diagram_if_unchanged`]),
//! never write a diagram that holds keys this build does not know (the
//! format-version policy, KTD1 of the schema-lint plan: such a file loads
//! [`FileLoad::LoadedReadOnly`]), and remember a hash of what was written so the watcher can drop the
//! resulting events. Only the schema and layout are ever written: no
//! connection details exist in either model, so no credentials can leak.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use sh_model::{
    DBML_MIRROR_FILE_NAME, DIAGRAM_FILE_NAME, DiagramDoc, Lenient, SNAPSHOT_FILE_NAME, Snapshot,
    WriteOutcome, limits, normalize_for_fingerprint,
};

use crate::project::ProjectError;

/// The result of loading one SchemaHouse file. Never an I/O panic: every
/// failure is a value the caller can show.
#[derive(Debug, Clone, PartialEq)]
pub enum FileLoad<T> {
    /// The file does not exist.
    Missing,
    /// The file is clean: show and edit it.
    Loaded(T),
    /// The file holds keys this build does not know (KTD1): `value` is the
    /// part it understands, for display only. `message` names the file and
    /// the first unknown key. A diagram read this way is never written; a
    /// snapshot read this way is never written back, but a fresh build may
    /// replace it.
    LoadedReadOnly { value: T, message: String },
    /// The file holds git conflict markers. `text` is its LF-normalized
    /// content, ready for [`crate::conflict::split_conflict`].
    Conflicted { text: String },
    /// The file exists but cannot be used (syntax, limits, newer format,
    /// a link out of the repo, ...). It is never overwritten silently.
    Invalid { message: String },
}

impl<T> FileLoad<T> {
    /// The value of a clean load (the editable document); `None` otherwise,
    /// including [`FileLoad::LoadedReadOnly`].
    pub fn into_loaded(self) -> Option<T> {
        match self {
            FileLoad::Loaded(t) => Some(t),
            _ => None,
        }
    }
}

/// What happened to the parse-only rule (KTD6) on a snapshot save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseOnlyPolicy {
    /// A parse-only snapshot never replaces an executed one.
    KeepExecuted,
    /// The developer chose "Save parse-only diagram".
    ReplaceExecuted,
}

/// The outcome of saving the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotSave {
    Written,
    Unchanged,
    /// Not written: the result is parse-only and an executed snapshot is on
    /// disk. Show it as an unsaved "Not executed" preview.
    KeptExecuted,
}

/// The outcome of writing the `schemahouse.dbml` mirror: the write, or why
/// it failed (non-fatal: the snapshot was saved regardless).
pub type MirrorResult = Result<WriteOutcome, String>;

/// The outcome of saving both files (and the mirror).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveReport {
    pub snapshot: SnapshotSave,
    /// `None` when nothing was written because the snapshot was kept.
    pub diagram: Option<WriteOutcome>,
    /// The `schemahouse.dbml` mirror; `None` when the snapshot was kept. A
    /// failure does not make the save fail: log it and tell the developer.
    pub mirror: Option<MirrorResult>,
}

impl SaveReport {
    /// Whether both files now hold the given versions.
    pub fn saved(&self) -> bool {
        self.snapshot != SnapshotSave::KeptExecuted
    }
}

/// Hashes of SchemaHouse's own last write per file, shared with watchers.
#[derive(Debug, Clone, Default)]
pub(crate) struct OwnWrites(Arc<Mutex<BTreeMap<PathBuf, String>>>);

impl OwnWrites {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<PathBuf, String>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn record(&self, path: &Path, text: &str) {
        self.lock()
            .insert(path.to_path_buf(), sh_model::fingerprint(text));
    }

    /// Whether `bytes` equal (modulo BOM and line endings) the last content
    /// SchemaHouse wrote to `path`.
    pub(crate) fn matches(&self, path: &Path, bytes: &[u8]) -> bool {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return false;
        };
        let hash = sh_model::fingerprint(text);
        self.lock().get(path).is_some_and(|h| *h == hash)
    }
}

/// The SchemaHouse files of one project.
#[derive(Debug, Clone)]
pub struct ProjectFiles {
    dir: PathBuf,
    bound: PathBuf,
    diagram: PathBuf,
    snapshot: PathBuf,
    mirror: PathBuf,
    own: OwnWrites,
}

impl ProjectFiles {
    /// Files named [`DIAGRAM_FILE_NAME`], [`SNAPSHOT_FILE_NAME`] and
    /// [`DBML_MIRROR_FILE_NAME`] in `dir`, which must already be inside
    /// `bound` (the caller got it from `SourceFolder::sidecar_dir`).
    pub fn new(dir: &Path, bound: &Path) -> Self {
        ProjectFiles {
            dir: dir.to_path_buf(),
            bound: bound.to_path_buf(),
            diagram: dir.join(DIAGRAM_FILE_NAME),
            snapshot: dir.join(SNAPSHOT_FILE_NAME),
            mirror: dir.join(DBML_MIRROR_FILE_NAME),
            own: OwnWrites::default(),
        }
    }

    /// The sidecar directory holding the files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn diagram_path(&self) -> &Path {
        &self.diagram
    }

    pub fn snapshot_path(&self) -> &Path {
        &self.snapshot
    }

    /// `schemahouse.dbml`, the schema-only DBML mirror of the snapshot.
    pub fn mirror_path(&self) -> &Path {
        &self.mirror
    }

    /// Whether the file's current content is SchemaHouse's own last write.
    pub fn is_own_write(&self, path: &Path) -> bool {
        match read_capped(path, cap_for(path)) {
            Ok(Some(bytes)) => self.own.matches(path, &bytes),
            _ => false,
        }
    }

    /// Loads `schemahouse.toml`. Never writes. Unknown keys give
    /// [`FileLoad::LoadedReadOnly`].
    pub fn load_diagram(&self) -> FileLoad<DiagramDoc> {
        self.load(&self.diagram, limits::MAX_DIAGRAM_FILE_BYTES, |t| {
            DiagramDoc::from_toml_str_lenient(t)
        })
    }

    /// Loads `schemahouse.snapshot.json`. Never writes. Unknown fields give
    /// [`FileLoad::LoadedReadOnly`].
    pub fn load_snapshot(&self) -> FileLoad<Snapshot> {
        self.load(&self.snapshot, limits::MAX_SNAPSHOT_FILE_BYTES, |t| {
            Snapshot::from_json_str_lenient(t)
        })
    }

    fn load<T>(
        &self,
        path: &Path,
        cap: u64,
        parse: impl Fn(&str) -> sh_model::Result<Lenient<T>>,
    ) -> FileLoad<T> {
        if let Err(e) = self.check_link(path) {
            return FileLoad::Invalid {
                message: e.to_string(),
            };
        }
        let bytes = match read_capped(path, cap) {
            Ok(None) => return FileLoad::Missing,
            Ok(Some(b)) => b,
            Err(e) => {
                return FileLoad::Invalid {
                    message: format!("{}: {e}", file_label(path)),
                };
            }
        };
        let Ok(text) = String::from_utf8(bytes) else {
            return FileLoad::Invalid {
                message: format!("{}: {}", file_label(path), sh_model::Error::NotUtf8),
            };
        };
        match parse(&text) {
            Ok(read) if read.is_clean() => FileLoad::Loaded(read.value),
            Ok(read) => FileLoad::LoadedReadOnly {
                message: format!(
                    "{}: {}",
                    file_label(path),
                    sh_model::Error::UnknownKeys {
                        paths: read.unknown_keys
                    }
                ),
                value: read.value,
            },
            Err(sh_model::Error::ConflictMarkers { .. }) => FileLoad::Conflicted {
                text: normalize_for_fingerprint(&text),
            },
            Err(e) => FileLoad::Invalid {
                message: format!("{}: {e}", file_label(path)),
            },
        }
    }

    /// Saves `schemahouse.toml`. Refuses to overwrite a file holding
    /// conflict markers ([`ProjectError::ConflictMarkers`]), one that
    /// can't be loaded or holds keys this build does not know
    /// ([`ProjectError::FileUnusable`]).
    pub fn save_diagram(&self, doc: &DiagramDoc) -> Result<WriteOutcome, ProjectError> {
        self.current_diagram()?;
        self.write_diagram(doc)
    }

    /// [`ProjectFiles::save_diagram`] that also refuses when the file no
    /// longer holds `base`, the document last loaded or saved (`None` = no
    /// file existed): someone else changed it since, and writing would
    /// silently revert their change ([`ProjectError::ChangedOnDisk`], R17).
    /// A file that already equals `doc`, or that was deleted, is written.
    /// The comparison is by content, so formatting-only differences pass.
    pub fn save_diagram_if_unchanged(
        &self,
        doc: &DiagramDoc,
        base: Option<&DiagramDoc>,
    ) -> Result<WriteOutcome, ProjectError> {
        match self.current_diagram()? {
            Some(current) if Some(&current) != base && current != *doc => {
                Err(ProjectError::ChangedOnDisk {
                    path: self.diagram.clone(),
                })
            }
            _ => self.write_diagram(doc),
        }
    }

    /// Saves the snapshot under the parse-only rule (KTD6). A parse-only
    /// snapshot over an executed one is kept back unless `policy` is
    /// [`ParseOnlyPolicy::ReplaceExecuted`]; when no snapshot exists it is
    /// written with `executed: false`. Refuses to overwrite a snapshot that
    /// holds conflict markers or can't be loaded.
    /// The mirror is written with it ([`ProjectFiles::save_both`] reports
    /// how that went; here a mirror failure is only logged).
    pub fn save_snapshot(
        &self,
        snap: &Snapshot,
        policy: ParseOnlyPolicy,
    ) -> Result<SnapshotSave, ProjectError> {
        Ok(self.save_snapshot_and_mirror(snap, policy)?.0)
    }

    fn save_snapshot_and_mirror(
        &self,
        snap: &Snapshot,
        policy: ParseOnlyPolicy,
    ) -> Result<(SnapshotSave, Option<MirrorResult>), ProjectError> {
        let current = self.current_snapshot()?;
        let keeps_executed = !snap.provenance.executed
            && policy == ParseOnlyPolicy::KeepExecuted
            && current.is_some_and(|s| s.provenance.executed);
        if keeps_executed {
            return Ok((SnapshotSave::KeptExecuted, None));
        }
        let (saved, mirror) = self.write_snapshot_and_mirror(snap)?;
        Ok((saved, Some(mirror)))
    }

    /// Saves the snapshot, then the diagram. When the snapshot is kept back
    /// by the parse-only rule, neither file is written. Neither is written
    /// when either one holds conflict markers or can't be loaded.
    pub fn save_both(
        &self,
        doc: &DiagramDoc,
        snap: &Snapshot,
        policy: ParseOnlyPolicy,
    ) -> Result<SaveReport, ProjectError> {
        self.current_diagram()?;
        let (snapshot, mirror) = self.save_snapshot_and_mirror(snap, policy)?;
        if snapshot == SnapshotSave::KeptExecuted {
            return Ok(SaveReport {
                snapshot,
                diagram: None,
                mirror: None,
            });
        }
        let diagram = self.write_diagram(doc)?;
        Ok(SaveReport {
            snapshot,
            diagram: Some(diagram),
            mirror,
        })
    }

    /// The diagram on disk, when it may be overwritten: `Ok(None)` when
    /// there is none, an error when it holds conflict markers, can't be
    /// loaded (R17: such a file is never replaced silently) or holds keys
    /// this build does not know (KTD1: they would be dropped). Every write
    /// of the diagram, except a conflict resolution, passes through here.
    fn current_diagram(&self) -> Result<Option<DiagramDoc>, ProjectError> {
        self.check_link(&self.diagram)?;
        writable(&self.diagram, self.load_diagram(), ReadOnly::Refuse)
    }

    /// [`ProjectFiles::current_diagram`] for the snapshot, except that a
    /// snapshot with unknown fields may be replaced: it is derived data, and
    /// only a fresh build ever replaces it (KTD1 point 6).
    fn current_snapshot(&self) -> Result<Option<Snapshot>, ProjectError> {
        self.check_link(&self.snapshot)?;
        writable(&self.snapshot, self.load_snapshot(), ReadOnly::Replace)
    }

    /// Writes the diagram without the conflict-marker check (used after a
    /// conflict backup exists).
    pub(crate) fn write_diagram(&self, doc: &DiagramDoc) -> Result<WriteOutcome, ProjectError> {
        self.check_link(&self.diagram)?;
        let text = doc.to_toml_string();
        let out =
            sh_model::save_diagram(&self.diagram, doc).map_err(|source| ProjectError::File {
                path: self.diagram.clone(),
                source,
            })?;
        self.own.record(&self.diagram, &text);
        Ok(out)
    }

    /// Writes the snapshot without the conflict-marker check (used after a
    /// conflict backup exists), then the mirror. A mirror failure is only
    /// logged.
    pub(crate) fn write_snapshot(&self, snap: &Snapshot) -> Result<SnapshotSave, ProjectError> {
        Ok(self.write_snapshot_and_mirror(snap)?.0)
    }

    fn write_snapshot_and_mirror(
        &self,
        snap: &Snapshot,
    ) -> Result<(SnapshotSave, MirrorResult), ProjectError> {
        let saved = self.write_snapshot_file(snap)?;
        let mirror = self.write_mirror(snap).map_err(|e| {
            tracing::warn!(error = %e, "could not write the DBML mirror");
            e.to_string()
        });
        Ok((saved, mirror))
    }

    /// Writes `schemahouse.dbml` for the snapshot on disk when that snapshot
    /// is readable, clean (no unknown fields) and has no conflict markers,
    /// and the mirror is missing or differs (KTD7: run after a project opens or is re-inspected; the one
    /// write that can happen on open). `Ok(None)` when there is no usable
    /// snapshot on disk. The snapshot is loaded once.
    pub fn ensure_mirror(&self) -> Result<Option<WriteOutcome>, ProjectError> {
        match self.load_snapshot() {
            FileLoad::Loaded(snapshot) => self.write_mirror(&snapshot).map(Some),
            _ => Ok(None),
        }
    }

    /// Writes the mirror atomically when it is missing or differs. Its
    /// current content is never trusted (derived data): a conflicted or
    /// unreadable mirror is replaced.
    fn write_mirror(&self, snap: &Snapshot) -> Result<WriteOutcome, ProjectError> {
        self.check_link(&self.mirror)?;
        let text = sh_dbml::emit(&snap.schema, snap.provenance.dialect, None, None);
        let out = sh_model::write_atomic(&self.mirror, text.as_bytes()).map_err(|source| {
            ProjectError::Io {
                path: self.mirror.clone(),
                source,
            }
        })?;
        self.own.record(&self.mirror, &text);
        Ok(out)
    }

    fn write_snapshot_file(&self, snap: &Snapshot) -> Result<SnapshotSave, ProjectError> {
        self.check_link(&self.snapshot)?;
        let text = snap.to_json_string();
        let out =
            sh_model::save_snapshot(&self.snapshot, snap).map_err(|source| ProjectError::File {
                path: self.snapshot.clone(),
                source,
            })?;
        self.own.record(&self.snapshot, &text);
        Ok(match out {
            WriteOutcome::Written => SnapshotSave::Written,
            WriteOutcome::Unchanged => SnapshotSave::Unchanged,
        })
    }

    /// A SchemaHouse file that is a link must resolve inside the repo
    /// (KTD17). Writes replace the link itself, never its target.
    fn check_link(&self, path: &Path) -> Result<(), ProjectError> {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Ok(());
        };
        if !meta.file_type().is_symlink() {
            return Ok(());
        }
        match std::fs::canonicalize(path) {
            Ok(real) if real.starts_with(&self.bound) => Ok(()),
            _ => Err(ProjectError::OutsideRepo {
                path: path.to_path_buf(),
            }),
        }
    }
}

/// What [`writable`] does with a file that holds unknown keys.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadOnly {
    /// Refuse to overwrite it (authored data would be lost).
    Refuse,
    /// Let a freshly built value replace it (derived data).
    Replace,
}

/// Maps a load of the file about to be written to "may be overwritten"
/// (`Ok`, with its current content) or the refusal.
fn writable<T>(
    path: &Path,
    load: FileLoad<T>,
    read_only: ReadOnly,
) -> Result<Option<T>, ProjectError> {
    match load {
        FileLoad::Missing => Ok(None),
        FileLoad::Loaded(t) => Ok(Some(t)),
        FileLoad::LoadedReadOnly { value, .. } if read_only == ReadOnly::Replace => Ok(Some(value)),
        FileLoad::Conflicted { .. } => Err(ProjectError::ConflictMarkers {
            path: path.to_path_buf(),
        }),
        FileLoad::LoadedReadOnly { message, .. } | FileLoad::Invalid { message } => {
            // The load message starts with the file name; the error adds it.
            let label = format!("{}: ", file_label(path));
            Err(ProjectError::FileUnusable {
                path: path.to_path_buf(),
                message: message
                    .strip_prefix(&label)
                    .map_or(message.clone(), str::to_string),
            })
        }
    }
}

pub(crate) fn cap_for(path: &Path) -> u64 {
    match path.file_name().and_then(|n| n.to_str()) {
        // The mirror is derived from the snapshot and bounded like it.
        Some(SNAPSHOT_FILE_NAME | DBML_MIRROR_FILE_NAME) => limits::MAX_SNAPSHOT_FILE_BYTES,
        _ => limits::MAX_DIAGRAM_FILE_BYTES,
    }
}

/// Reads at most `cap` bytes; `Ok(None)` when the file does not exist.
pub(crate) fn read_capped(path: &Path, cap: u64) -> Result<Option<Vec<u8>>, sh_model::Error> {
    match limits::read_file_capped(path, cap) {
        Ok(b) => Ok(Some(b)),
        Err(sh_model::Error::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sh_model::{Dialect, Provenance, SchemaModel, SourceKind};

    fn files() -> (tempfile::TempDir, ProjectFiles) {
        let tmp = tempfile::tempdir().unwrap();
        let f = ProjectFiles::new(tmp.path(), tmp.path());
        (tmp, f)
    }

    fn doc(x: i32) -> DiagramDoc {
        let mut d = DiagramDoc::new("dbmate", Some(Dialect::Sqlite));
        d.tables
            .entry(sh_model::QualifiedName::unqualified("t"))
            .or_default()
            .x = x;
        d
    }

    fn snap(executed: bool) -> Snapshot {
        Snapshot {
            provenance: Provenance {
                executed,
                source: SourceKind::Database,
                dialect: Dialect::Sqlite,
                image_digest: None,
                introspector_version: "test".into(),
                context_fingerprint: None,
            },
            built_from: Vec::new(),
            schema: SchemaModel::default(),
        }
    }

    /// `text` with a `format_version` from the future.
    fn newer(text: &str) -> String {
        assert!(text.contains("format_version = 1") || text.contains("\"format_version\": 1"));
        text.replacen("format_version = 1", "format_version = 99", 1)
            .replacen("\"format_version\": 1", "\"format_version\": 99", 1)
    }

    #[test]
    fn save_diagram_refuses_a_file_it_cannot_read() {
        let (_tmp, f) = files();
        std::fs::write(f.diagram_path(), newer(&doc(1).to_toml_string())).unwrap();
        let before = std::fs::read(f.diagram_path()).unwrap();
        let e = f.save_diagram(&doc(2)).unwrap_err();
        assert!(matches!(e, ProjectError::FileUnusable { .. }), "{e:?}");
        assert!(e.to_string().contains("schemahouse.toml"), "{e}");
        assert!(e.to_string().contains("newer SchemaHouse"), "{e}");
        assert_eq!(std::fs::read(f.diagram_path()).unwrap(), before);
        // A conditional save refuses as well.
        assert!(matches!(
            f.save_diagram_if_unchanged(&doc(2), None),
            Err(ProjectError::FileUnusable { .. })
        ));
        assert_eq!(std::fs::read(f.diagram_path()).unwrap(), before);
    }

    #[test]
    fn save_diagram_refuses_an_oversized_file_even_with_markers() {
        let (_tmp, f) = files();
        let mut big = String::from("<<<<<<< HEAD\nformat_version = 1\n=======\n>>>>>>> x\n");
        big.push_str(&"#".repeat(limits::MAX_DIAGRAM_FILE_BYTES as usize + 1));
        std::fs::write(f.diagram_path(), &big).unwrap();
        assert!(matches!(
            f.save_diagram(&doc(2)),
            Err(ProjectError::FileUnusable { .. })
        ));
        assert_eq!(std::fs::read(f.diagram_path()).unwrap().len(), big.len());
    }

    #[test]
    fn save_both_refuses_an_unreadable_snapshot_or_diagram() {
        let (_tmp, f) = files();
        std::fs::write(f.snapshot_path(), newer(&snap(true).to_json_string())).unwrap();
        let snap_before = std::fs::read(f.snapshot_path()).unwrap();
        assert!(matches!(
            f.save_both(&doc(1), &snap(true), ParseOnlyPolicy::KeepExecuted),
            Err(ProjectError::FileUnusable { .. })
        ));
        assert_eq!(std::fs::read(f.snapshot_path()).unwrap(), snap_before);
        assert!(!f.diagram_path().exists(), "nothing written");

        let (_tmp, f) = files();
        std::fs::write(f.diagram_path(), newer(&doc(1).to_toml_string())).unwrap();
        let doc_before = std::fs::read(f.diagram_path()).unwrap();
        assert!(matches!(
            f.save_both(&doc(2), &snap(true), ParseOnlyPolicy::KeepExecuted),
            Err(ProjectError::FileUnusable { .. })
        ));
        assert_eq!(std::fs::read(f.diagram_path()).unwrap(), doc_before);
        assert!(!f.snapshot_path().exists(), "nothing written");
    }

    #[test]
    fn conditional_save_refuses_a_file_changed_since_the_base() {
        let (_tmp, f) = files();
        let base = doc(1);
        f.save_diagram(&base).unwrap();
        f.save_diagram_if_unchanged(&doc(2), Some(&base)).unwrap();
        assert_eq!(f.load_diagram(), FileLoad::Loaded(doc(2)));

        // Someone else writes 3: saving 4 over base 2 is refused.
        let theirs = doc(3).to_toml_string();
        std::fs::write(f.diagram_path(), &theirs).unwrap();
        assert!(matches!(
            f.save_diagram_if_unchanged(&doc(4), Some(&doc(2))),
            Err(ProjectError::ChangedOnDisk { .. })
        ));
        assert_eq!(std::fs::read_to_string(f.diagram_path()).unwrap(), theirs);

        // Already what we want to write: fine.
        f.save_diagram_if_unchanged(&doc(3), Some(&doc(2))).unwrap();
        // A file that appeared where there was none is not ours to replace.
        assert!(matches!(
            f.save_diagram_if_unchanged(&doc(5), None),
            Err(ProjectError::ChangedOnDisk { .. })
        ));
        // A deleted file is written again.
        std::fs::remove_file(f.diagram_path()).unwrap();
        f.save_diagram_if_unchanged(&doc(6), Some(&doc(3))).unwrap();
        assert_eq!(f.load_diagram(), FileLoad::Loaded(doc(6)));
    }

    #[test]
    fn conflicted_files_are_still_refused_with_conflict_markers() {
        let (_tmp, f) = files();
        let text = format!(
            "<<<<<<< HEAD
{}=======
{}>>>>>>> other
",
            doc(1).to_toml_string(),
            doc(2).to_toml_string()
        );
        std::fs::write(f.diagram_path(), &text).unwrap();
        assert!(matches!(
            f.save_diagram_if_unchanged(&doc(3), Some(&doc(1))),
            Err(ProjectError::ConflictMarkers { .. })
        ));
        assert_eq!(std::fs::read_to_string(f.diagram_path()).unwrap(), text);
    }
}
