//! Standalone documents: a `<name>.schemahouse.toml` holding a layout and
//! the source it is drawn from. No snapshot file is kept: the source is the
//! source of truth.
//!
//! - Pasted-DDL sessions (R7, adapter [`SCRATCH_ADAPTER_ID`]) store the DDL
//!   in `[source] ddl`. Parsing is the default (no Docker); "Verify in
//!   database" builds the same input in a throwaway database.
//! - DBML documents (adapter [`DBML_ADAPTER_ID`], KTD4/KTD5 of the DBML
//!   plan) name a sibling `.dbml` file in `[source] dbml`. SchemaHouse only
//!   ever reads that file ([`ScratchSession::read_dbml`]); the app parses it
//!   with `sh_dbml` and applies the result with
//!   [`ScratchSession::apply_dbml`]. They never build.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use sh_dbml::{DbmlImport, GroupHint};
use sh_model::limits::{self, FileNameProblem};
use sh_model::{Area, DiagramDoc, Dialect, Placer, QualifiedName, SchemaModel, WriteOutcome};

use crate::build::BuildInput;
use crate::persist::read_capped;
use crate::project::ProjectError;
use crate::update::layout_missing;
use crate::watch::same_file_name;

/// `[source] adapter` of pasted-SQL documents.
pub const SCRATCH_ADAPTER_ID: &str = "pasted-ddl";

/// `[source] adapter` of DBML documents.
pub const DBML_ADAPTER_ID: &str = "dbml";

/// File-name suffix of pasted-SQL and DBML documents.
pub const SCRATCH_SUFFIX: &str = ".schemahouse.toml";

/// Longest accepted session name (characters).
pub const MAX_SCRATCH_NAME_CHARS: usize = 120;

/// A pasted-DDL or DBML document and where it lives.
#[derive(Debug, Clone, PartialEq)]
pub struct ScratchSession {
    pub path: PathBuf,
    pub doc: DiagramDoc,
}

/// Where a [`ScratchSession`]'s schema comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScratchKind {
    /// DDL embedded in `[source] ddl`.
    PastedDdl,
    /// The sibling `.dbml` file named by `[source] dbml`.
    Dbml,
}

/// What [`ScratchSession::apply_dbml`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DbmlApply {
    /// Tables that had no layout entry before this apply (now placed).
    pub new_tables: BTreeSet<QualifiedName>,
    /// `TableGroup`s whose members are all in `new_tables`, in declaration
    /// order. The app lays each one out and adds it with
    /// [`add_group_area`]. A group with any member that already had a
    /// layout entry is never reported, so an area the user deleted stays
    /// deleted.
    pub new_groups: Vec<GroupHint>,
    /// The dialect named by a supported `Project { database_type }`, now
    /// stored in `[source] dialect`; `None` when the file names none or an
    /// unsupported one (the stored dialect is kept).
    pub dialect: Option<Dialect>,
}

/// `<dir>/<name>.schemahouse.toml`, after checking that `name` is a plain,
/// portable file name.
pub fn scratch_path(dir: &Path, name: &str) -> Result<PathBuf, ProjectError> {
    let bad = |why: &str| ProjectError::InvalidName(format!("invalid diagram name: {why}"));
    let name = name.trim();
    if name.is_empty() {
        return Err(bad("it is empty"));
    }
    if name.chars().count() > MAX_SCRATCH_NAME_CHARS {
        return Err(bad("it is too long"));
    }
    match limits::portable_file_name_problem(name) {
        Some(FileNameProblem::ForbiddenChar) => Err(bad(
            "it contains a character that can't be used in file names",
        )),
        Some(FileNameProblem::EdgeDot) => Err(bad("it must not start or end with a dot")),
        Some(FileNameProblem::ReservedDevice) => {
            Err(bad("it is a reserved device name on Windows"))
        }
        None => Ok(dir.join(format!("{name}{SCRATCH_SUFFIX}"))),
    }
}

/// The DBML document for the `.dbml` file `dbml`: `<stem>.schemahouse.toml`
/// in the same folder ([`scratch_path`] of the name without `.dbml`, in
/// any case). Errors when the file name is not text or lacks the suffix.
pub fn dbml_document_path(dbml: &Path) -> Result<PathBuf, ProjectError> {
    let file_name = dbml_file_name_of(dbml)?;
    let stem = file_name
        .len()
        .checked_sub(".dbml".len())
        .filter(|&i| file_name.is_char_boundary(i) && file_name[i..].eq_ignore_ascii_case(".dbml"))
        .map(|i| &file_name[..i])
        .ok_or_else(|| {
            ProjectError::InvalidName("invalid DBML file name: it must end in .dbml".into())
        })?;
    scratch_path(parent_or_dot(dbml), stem)
}

/// Reads a `.dbml` file at most `sh_dbml::MAX_DBML_BYTES` long, without
/// [`ScratchSession::read_dbml`]'s folder check. Errors:
/// [`ProjectError::DbmlMissing`], [`ProjectError::DbmlUnreadable`] or
/// [`ProjectError::DbmlTooLarge`], none containing the file's content.
pub fn read_dbml_file(path: &Path) -> Result<String, ProjectError> {
    read_dbml_at(path, path)
}

/// Reads `real`, naming `shown` in errors.
fn read_dbml_at(real: &Path, shown: &Path) -> Result<String, ProjectError> {
    let unreadable = |message: String| ProjectError::DbmlUnreadable {
        path: shown.to_path_buf(),
        message,
    };
    let limit = sh_dbml::MAX_DBML_BYTES as u64;
    let bytes = match read_capped(real, limit) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            return Err(ProjectError::DbmlMissing {
                path: shown.to_path_buf(),
            });
        }
        Err(sh_model::Error::FileTooLarge { .. }) => {
            return Err(ProjectError::DbmlTooLarge {
                path: shown.to_path_buf(),
                limit,
            });
        }
        // Not `e.to_string()`: `Error::Io`'s Display starts with the path
        // read (canonical for `read_dbml`); the message carries only the OS error.
        Err(sh_model::Error::Io { source, .. }) => return Err(unreadable(source.to_string())),
        Err(e) => return Err(unreadable(e.to_string())),
    };
    String::from_utf8(bytes).map_err(|_| unreadable(sh_model::Error::NotUtf8.to_string()))
}

/// The folder holding `path`: its parent, or `.` for a bare file name.
pub fn parent_or_dot(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// The file name of a `.dbml` path, as text.
fn dbml_file_name_of(dbml: &Path) -> Result<&str, ProjectError> {
    dbml.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        ProjectError::InvalidName("invalid DBML file name: it is not valid text".into())
    })
}

impl ScratchSession {
    /// Creates `<dir>/<name>.schemahouse.toml` holding `ddl`. Refuses to
    /// replace an existing file.
    pub fn create(
        dir: &Path,
        name: &str,
        ddl: &str,
        dialect: Dialect,
    ) -> Result<Self, ProjectError> {
        let path = scratch_path(dir, name)?;
        if std::fs::symlink_metadata(&path).is_ok() {
            return Err(ProjectError::InvalidName(format!(
                "{} already exists",
                path.file_name().unwrap_or_default().to_string_lossy()
            )));
        }
        let mut doc = DiagramDoc::new(SCRATCH_ADAPTER_ID, Some(dialect));
        doc.source.ddl = Some(ddl.to_string());
        let session = ScratchSession { path, doc };
        session.save()?;
        Ok(session)
    }

    /// Creates (or opens) the DBML document for `dbml_path`:
    /// `<stem>.schemahouse.toml` in the same folder, with adapter
    /// [`DBML_ADAPTER_ID`], `[source] dbml` = the file name and `dialect`.
    /// When that file already exists and is the DBML document for this
    /// `.dbml`, it is loaded instead (`dialect` is then ignored); any other
    /// existing file is refused ([`ProjectError::DbmlDocumentTaken`]). The
    /// `.dbml` file itself is never written, and need not exist yet.
    pub fn create_dbml(dbml_path: &Path, dialect: Dialect) -> Result<Self, ProjectError> {
        let file_name = dbml_file_name_of(dbml_path)?;
        let mut doc = DiagramDoc::new(DBML_ADAPTER_ID, Some(dialect));
        doc.source.dbml = Some(file_name.to_string());
        limits::check_diagram(&doc).map_err(|e| ProjectError::InvalidName(e.to_string()))?;
        // `check_diagram` guarantees the `.dbml` suffix this needs.
        let path = dbml_document_path(dbml_path)?;
        if std::fs::symlink_metadata(&path).is_ok() {
            return match Self::load(&path) {
                Ok(existing)
                    if existing
                        .dbml_file_name()
                        .is_some_and(|n| same_file_name(n.as_ref(), file_name.as_ref())) =>
                {
                    Ok(existing)
                }
                Ok(_) | Err(ProjectError::NotScratch { .. }) => {
                    Err(ProjectError::DbmlDocumentTaken { path })
                }
                Err(e) => Err(e),
            };
        }
        let session = ScratchSession { path, doc };
        session.save()?;
        Ok(session)
    }

    /// Loads a pasted-SQL document (it must embed DDL) or a DBML document
    /// (adapter [`DBML_ADAPTER_ID`] with `[source] dbml`). Strict: a
    /// document with keys this build does not know is refused with
    /// [`sh_model::Error::UnknownKeys`] ("may come from a newer
    /// SchemaHouse"), because several scratch writers save without the
    /// app's blocked-save gate (KTD1 point 3 of the schema-lint plan).
    pub fn load(path: &Path) -> Result<Self, ProjectError> {
        let read = sh_model::toml_io::load_diagram_lenient(path).and_then(|r| r.into_strict());
        let doc = read.map_err(|source| match source {
            sh_model::Error::ConflictMarkers { .. } => ProjectError::ConflictMarkers {
                path: path.to_path_buf(),
            },
            source => ProjectError::File {
                path: path.to_path_buf(),
                source,
            },
        })?;
        let session = ScratchSession {
            path: path.to_path_buf(),
            doc,
        };
        if session.kind().is_none() {
            return Err(ProjectError::NotScratch {
                path: path.to_path_buf(),
            });
        }
        Ok(session)
    }

    /// The document's kind; `None` for a document that is neither (never
    /// the case for one returned by [`ScratchSession::load`]).
    pub fn kind(&self) -> Option<ScratchKind> {
        let src = &self.doc.source;
        if src.adapter == DBML_ADAPTER_ID && src.dbml.is_some() {
            Some(ScratchKind::Dbml)
        } else if src.ddl.is_some() && src.dbml.is_none() {
            Some(ScratchKind::PastedDdl)
        } else {
            None
        }
    }

    /// Whether this is a DBML document.
    pub fn is_dbml(&self) -> bool {
        self.kind() == Some(ScratchKind::Dbml)
    }

    /// `[source] dbml` of a DBML document.
    fn dbml_file_name(&self) -> Option<&str> {
        if self.is_dbml() {
            self.doc.source.dbml.as_deref()
        } else {
            None
        }
    }

    /// The `.dbml` file a DBML document reads (next to the document).
    pub fn dbml_path(&self) -> Option<PathBuf> {
        let name = self.dbml_file_name()?;
        Some(self.dir().join(name))
    }

    /// The folder holding the document.
    fn dir(&self) -> &Path {
        parent_or_dot(&self.path)
    }

    /// Reads the DBML document's `.dbml` file (KTD4). The file, after
    /// resolving links, must be in the document's own folder and at most
    /// `sh_dbml::MAX_DBML_BYTES` long. Errors: [`ProjectError::DbmlMissing`],
    /// [`ProjectError::DbmlUnreadable`], [`ProjectError::DbmlTooLarge`],
    /// [`ProjectError::DbmlOutsideFolder`], or [`ProjectError::NotScratch`]
    /// for a pasted-SQL document. None of them contains the file's content.
    /// Never writes.
    pub fn read_dbml(&self) -> Result<String, ProjectError> {
        let path = self.dbml_path().ok_or_else(|| ProjectError::NotScratch {
            path: self.path.clone(),
        })?;
        let unreadable = |message: String| ProjectError::DbmlUnreadable {
            path: path.clone(),
            message,
        };
        let real = match std::fs::canonicalize(&path) {
            Ok(real) => real,
            // Missing, or a link whose target is missing.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ProjectError::DbmlMissing { path });
            }
            Err(e) => return Err(unreadable(e.to_string())),
        };
        // Both sides canonical: on Windows both carry the verbatim prefix.
        let dir = std::fs::canonicalize(self.dir()).map_err(|e| unreadable(e.to_string()))?;
        if real.parent() != Some(dir.as_path()) {
            return Err(ProjectError::DbmlOutsideFolder { path });
        }
        read_dbml_at(&real, &path)
    }

    /// Updates the layout for a (re)parsed DBML file (KTD5): new tables are
    /// placed by `placer`, tables gone from the file lose their entry, the
    /// others keep their position and colour. `headercolor` hints apply only
    /// to tables that had no entry before this call, and a supported
    /// `database_type` becomes the stored dialect. Group areas are left to
    /// the caller ([`DbmlApply::new_groups`], [`add_group_area`]).
    pub fn apply_dbml(&mut self, import: &DbmlImport, placer: &dyn Placer) -> DbmlApply {
        // Recorded before `layout_missing`, which gives every table an entry.
        let new_tables: BTreeSet<QualifiedName> = import
            .schema
            .tables
            .keys()
            .filter(|t| !self.doc.tables.contains_key(*t))
            .cloned()
            .collect();
        let mut doc = layout_missing(&self.doc, &import.schema, placer);
        // `sh_dbml` only reports valid colours; re-checked against hand-built `Hints`.
        for (table, color) in &import.hints.table_colors {
            if !new_tables.contains(table) || !limits::is_valid_color(color) {
                continue;
            }
            if let Some(t) = doc.tables.get_mut(table) {
                t.color = Some(color.clone());
            }
        }
        let dialect = import
            .project
            .database_type
            .as_deref()
            .and_then(sh_dbml::dialect_from_database_type);
        if let Some(d) = dialect {
            doc.source.dialect = Some(d);
        }
        self.doc = doc;
        let new_groups = import
            .hints
            .groups
            .iter()
            .filter(|g| !g.tables.is_empty() && g.tables.iter().all(|t| new_tables.contains(t)))
            .cloned()
            .collect();
        DbmlApply {
            new_tables,
            new_groups,
            dialect,
        }
    }

    /// Saves atomically (refuses to overwrite a conflicted file).
    pub fn save(&self) -> Result<WriteOutcome, ProjectError> {
        save_doc(&self.path, &self.doc)
    }

    /// The embedded DDL (empty for a DBML document).
    pub fn ddl(&self) -> &str {
        self.doc.source.ddl.as_deref().unwrap_or("")
    }

    pub fn set_ddl(&mut self, ddl: &str) {
        self.doc.source.ddl = Some(ddl.to_string());
    }

    /// The session's dialect (always set by [`ScratchSession::create`] and
    /// [`ScratchSession::create_dbml`]).
    pub fn dialect(&self) -> Option<Dialect> {
        self.doc.source.dialect
    }

    /// The build input: parse-only by default (`BuildMode::ParseOnly`), or
    /// `BuildMode::Auto` for "Verify in database". `None` for a DBML
    /// document, which never builds, and without a dialect.
    pub fn build_input(&self) -> Option<BuildInput<'static>> {
        if self.kind() != Some(ScratchKind::PastedDdl) {
            return None;
        }
        Some(BuildInput::inline_ddl(self.ddl(), self.dialect()?))
    }

    /// Updates the layout for a (re)parsed schema: new tables are placed by
    /// `placer`, tables gone from the DDL lose their entry, others keep
    /// their position.
    pub fn apply_schema(&mut self, schema: &SchemaModel, placer: &dyn Placer) {
        self.doc = layout_missing(&self.doc, schema, placer);
    }
}

/// The area id for a `TableGroup` named `group_name`: a lowercase ASCII
/// slug of the name (`"group"` when nothing is left), with `-2`, `-3`, ...
/// appended until `doc` has no area with that id.
pub fn area_id_for_group(doc: &DiagramDoc, group_name: &str) -> String {
    const MAX_SLUG_CHARS: usize = 64;
    let mut slug = String::new();
    for c in group_name.chars() {
        if slug.len() >= MAX_SLUG_CHARS {
            break;
        }
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let base = if slug.is_empty() { "group" } else { slug };
    let mut id = base.to_string();
    let mut n = 2;
    while doc.areas.contains_key(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// Adds the area for a `TableGroup` reported by
/// [`ScratchSession::apply_dbml`] at the given rectangle (clamped), labelled
/// with the group name (cut to the label limit) and coloured with the
/// group's colour when that is valid, and puts the group's tables that have
/// a layout entry in it. Returns the new area id, or `None` when the
/// document already has the most areas allowed.
pub fn add_group_area(
    doc: &mut DiagramDoc,
    hint: &GroupHint,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Option<String> {
    if doc.areas.len() >= limits::MAX_AREAS {
        return None;
    }
    let id = area_id_for_group(doc, &hint.name);
    let mut label = hint.name.trim();
    if label.len() > limits::MAX_IDENT_BYTES {
        let mut end = limits::MAX_IDENT_BYTES;
        while !label.is_char_boundary(end) {
            end -= 1;
        }
        label = &label[..end];
    }
    let label = if label.is_empty() { "Group" } else { label };
    let area = Area {
        x: limits::clamp_coord(i64::from(x)),
        y: limits::clamp_coord(i64::from(y)),
        w: limits::clamp_size(i64::from(w)),
        h: limits::clamp_size(i64::from(h)),
        label: label.to_string(),
        // Defensive against hand-built `GroupHint`s (the parser only reports valid ones).
        color: hint.color.clone().filter(|c| limits::is_valid_color(c)),
    };
    doc.areas.insert(id.clone(), area);
    for table in &hint.tables {
        if let Some(t) = doc.tables.get_mut(table) {
            t.area = Some(id.clone());
        }
    }
    Some(id)
}

fn save_doc(path: &Path, doc: &DiagramDoc) -> Result<WriteOutcome, ProjectError> {
    if let Ok(Some(bytes)) = read_capped(path, sh_model::limits::MAX_DIAGRAM_FILE_BYTES) {
        let text = sh_model::normalize_for_fingerprint(&String::from_utf8_lossy(&bytes));
        if sh_model::toml_io::check_conflict_markers(&text).is_err() {
            return Err(ProjectError::ConflictMarkers {
                path: path.to_path_buf(),
            });
        }
    }
    sh_model::save_diagram(path, doc).map_err(|source| ProjectError::File {
        path: path.to_path_buf(),
        source,
    })
}
