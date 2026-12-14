//! Shared reading of one-folder-per-migration layouts (KTD4): Prisma,
//! Drizzle's folder layout and Diesel.
//!
//! A per-folder project is a migrations folder whose subfolders are the
//! migrations, each holding one SQL file the tool applies
//! (`<name>/migration.sql`, `<name>/up.sql`). The unit's `id` is the
//! subfolder name and its `source_path` the inner file, so drift,
//! `built_from` and history stay one unit per migration. Everything is read
//! through [`SourceFolder`], so the KTD17 rules hold inside subfolders too.

use std::path::PathBuf;

use crate::error::AdapterError;
use crate::paths::{EntryKind, FolderEntry, MAX_UNITS, SourceFolder};

/// One migration subfolder and the migration file found in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MigrationFolder {
    /// The subfolder as listed (its `name` is the unit id).
    pub dir: FolderEntry,
    /// `<dir>/<file name>` when that file exists (a file or a link to one
    /// inside the folder); `None` when the subfolder lacks it.
    pub file: Option<PathBuf>,
    /// Everything in the subfolder, hidden entries included, sorted by name.
    pub entries: Vec<FolderEntry>,
}

/// The real, non-hidden subfolders of `folder`, sorted by name (byte
/// order), each with its `file_name` if present. Links to folders are
/// skipped, as the tools' own directory walks skip them. More than
/// [`MAX_UNITS`] subfolders is [`AdapterError::TooMany`].
pub(crate) fn migration_folders(
    folder: &SourceFolder,
    file_name: &str,
) -> Result<Vec<MigrationFolder>, AdapterError> {
    let mut out = Vec::new();
    for dir in folder.entries()? {
        if dir.kind != EntryKind::Dir || dir.name.starts_with('.') {
            continue;
        }
        if out.len() >= MAX_UNITS {
            return Err(AdapterError::TooMany {
                what: "migration folders",
                limit: MAX_UNITS as u64,
            });
        }
        let entries = folder.child_entries(&dir.path)?;
        let file = entries
            .iter()
            .find(|e| e.name == file_name && matches!(e.kind, EntryKind::File | EntryKind::Symlink))
            .map(|e| e.path.clone());
        out.push(MigrationFolder { dir, file, entries });
    }
    Ok(out)
}
