//! Migration unit fingerprints (KTD6).
//!
//! A thin wrapper so every adapter hashes the same way: the unit's `up_sql`
//! with one leading BOM stripped and CRLF/CR converted to LF, SHA-256, lower
//! hex. The normalization is for comparison only; `up_sql` is never altered.
//! The implementation lives in `sh_model::fingerprint`, shared with the
//! snapshot's `built_from` comparison.
//!
//! [`context_fingerprint`] covers an adapter's context files (KTD14) the
//! same way, so editing a tool config prompts a rebuild.

use std::io;
use std::path::{Component, Path, PathBuf};

use crate::error::AdapterError;
use crate::paths::{MAX_PROJECT_FILE_BYTES, SourceFolder};

/// Fingerprint of a unit's `up_sql`.
pub fn unit_fingerprint(up_sql: &str) -> String {
    sh_model::fingerprint(up_sql)
}

/// One fingerprint over the committed content of `files` (an adapter's
/// [`crate::MigrationAdapter::context_files`]), recorded in the snapshot
/// (KTD14). `None` when `files` is empty, so formats without context files
/// never gain the snapshot field.
///
/// Each file contributes its path relative to `folder`'s bound (with `/`
/// separators) and its BOM-stripped, LF-normalized text, in sorted path
/// order; a missing file contributes its path and an "absent" mark, so
/// deleting one changes the fingerprint too. Every file must lie inside the
/// bound and is read with the project-file cap ([`MAX_PROJECT_FILE_BYTES`]).
pub fn context_fingerprint(
    folder: &SourceFolder,
    files: &[PathBuf],
) -> Result<Option<String>, AdapterError> {
    if files.is_empty() {
        return Ok(None);
    }
    let mut entries = Vec::with_capacity(files.len());
    for path in files {
        let rel = relative_to_bound(folder, path)?;
        let text = match folder.read_repo_file(path, MAX_PROJECT_FILE_BYTES) {
            Ok(text) => Some(text),
            Err(AdapterError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                None
            }
            Err(e) => return Err(e),
        };
        entries.push((rel, text));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.dedup_by(|a, b| a.0 == b.0);
    let mut combined = String::new();
    for (rel, text) in &entries {
        combined.push_str(rel);
        combined.push('\0');
        match text {
            Some(text) => {
                let body = sh_model::normalize_for_fingerprint(text);
                combined.push_str(&format!("present {}\0", body.len()));
                combined.push_str(&body);
            }
            None => combined.push_str("absent\0"),
        }
    }
    Ok(Some(sh_model::fingerprint(&combined)))
}

/// `path` relative to the bound, `/`-separated. Lexical: the file may not
/// exist, and a link is fingerprinted by its own path.
fn relative_to_bound(folder: &SourceFolder, path: &Path) -> Result<String, AdapterError> {
    let outside = || AdapterError::OutsideFolder {
        path: path.to_path_buf(),
        bound: folder.bound().to_path_buf(),
    };
    let rel = path.strip_prefix(folder.bound()).map_err(|_| outside())?;
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            _ => return Err(outside()),
        }
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crlf_and_bom_do_not_change_the_fingerprint() {
        let lf = "CREATE TABLE a (id int);\nCREATE TABLE b (id int);\n";
        let crlf_bom = "\u{feff}CREATE TABLE a (id int);\r\nCREATE TABLE b (id int);\r\n";
        assert_eq!(unit_fingerprint(lf), unit_fingerprint(crlf_bom));
        assert_ne!(
            unit_fingerprint(lf),
            unit_fingerprint("CREATE TABLE c ();\n")
        );
    }
}
