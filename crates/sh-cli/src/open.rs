//! Opening `<folder>` read-only (KTD3), shared by every subcommand. Only
//! migrations projects are supported: DBML documents and pasted-SQL
//! sessions are refused.

use std::path::{Path, PathBuf};

use sh_model::DIAGRAM_FILE_NAME;
use sh_pipeline::{CommittedStatus, ReadStatus, read_status};
use sh_project::{OpenOptions, SCRATCH_SUFFIX};
use sh_sources::Registry;

use crate::exit::Outcome;

/// Reads the committed project at `folder` without writing anything.
pub fn open(folder: &Path, registry: &Registry) -> Result<CommittedStatus, Outcome> {
    let dir = resolve(folder)?;
    match read_status(&dir, registry, &OpenOptions::default()) {
        Ok(ReadStatus::Opened(s)) => Ok(*s),
        Ok(ReadStatus::NotOpened { .. }) if holds_documents(&dir) => Err(documents_refused()),
        Ok(ReadStatus::NotOpened { reason }) => Err(Outcome::input_error(reason)),
        Err(e) => Err(Outcome::input_error(e)),
    }
}

/// The folder to open: `folder` itself, or the folder of a
/// `schemahouse.toml` passed as a file.
fn resolve(folder: &Path) -> Result<PathBuf, Outcome> {
    if folder.is_dir() {
        return Ok(folder.to_path_buf());
    }
    if !folder.is_file() {
        return Err(Outcome::input_error(format!(
            "no such folder: {}",
            folder.display()
        )));
    }
    let name = file_name(folder);
    if name == DIAGRAM_FILE_NAME {
        let parent = folder.parent().filter(|p| !p.as_os_str().is_empty());
        return Ok(parent.unwrap_or(Path::new(".")).to_path_buf());
    }
    if is_document_name(&name) {
        return Err(documents_refused());
    }
    Err(Outcome::input_error(format!(
        "{} is not a folder; pass the folder that holds {DIAGRAM_FILE_NAME}",
        folder.display()
    )))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// A DBML document or pasted-SQL session file (or its `.dbml` source).
fn is_document_name(name: &str) -> bool {
    name.ends_with(SCRATCH_SUFFIX) || name.ends_with(".dbml")
}

/// The folder holds standalone documents (`<name>.schemahouse.toml`).
fn holds_documents(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .filter_map(Result::ok)
            .any(|e| file_name(&e.path()).ends_with(SCRATCH_SUFFIX))
    })
}

fn documents_refused() -> Outcome {
    Outcome::input_error(
        "DBML documents and pasted-SQL sessions are not supported; schemahouse-cli works on migrations projects only",
    )
}
