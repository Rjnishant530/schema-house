//! `export <folder>` (R13, R15, R16, KTD7): the committed view through the
//! shared export dispatch, written atomically to the named path. Reads only
//! the committed files and the migrations; never writes a SchemaHouse file.

use std::io::Write;
use std::path::Path;

use sh_model::{DBML_MIRROR_FILE_NAME, DIAGRAM_FILE_NAME, SNAPSHOT_FILE_NAME};
use sh_pipeline::{BuildInfo, ExportFailure, ExportFormat, ExportOptions, export_bytes};
use sh_project::SCRATCH_SUFFIX;
use sh_sources::Registry;

use crate::exit::Outcome;
use crate::open::open;

/// Exports the committed diagram at `folder` to `output`.
pub fn run(
    folder: &Path,
    registry: &Registry,
    format: ExportFormat,
    output: &Path,
    options: ExportOptions,
) -> Outcome {
    if is_schemahouse_file(output) {
        return Outcome::input_error(format!(
            "{} is a SchemaHouse file; export never writes one, choose another --output",
            output.display()
        ));
    }
    let committed = match open(folder, registry) {
        Ok(c) => c,
        Err(refused) => return refused,
    };
    let view = match committed.view() {
        Ok(v) => v,
        Err(refused) => return Outcome::input_error(refused),
    };
    let bytes = match export_bytes(&view.input(), format, &options) {
        Ok(b) => b,
        Err(e @ (ExportFailure::NoDialect | ExportFailure::Png(_))) => {
            return Outcome::input_error(e);
        }
    };
    if let Err(e) = write_atomic(output, &bytes) {
        return Outcome::internal(format!("could not write {}: {e}", output.display()));
    }
    Outcome::success(format!(
        "exported: {} ({})",
        output.display(),
        format.extension()
    ))
    .details(stale_warning(&view.meta.build))
}

/// The header's warning (R24), repeated in the log.
fn stale_warning(build: &BuildInfo) -> Option<String> {
    if build.history_rewritten {
        Some("warning: migrations the snapshot includes were edited or removed; the export shows the committed snapshot".into())
    } else if build.stale_count > 0 {
        Some(format!(
            "warning: {}; the export shows the committed snapshot",
            crate::check::count(build.stale_count, "migration")
        ))
    } else if build.stale {
        Some("warning: the diagram needs a rebuild; the export shows the committed snapshot".into())
    } else {
        None
    }
}

/// `path` names a SchemaHouse file (the toml, the snapshot, the DBML
/// mirror or a standalone document), directly or through a link. Matched
/// on the file name, case-insensitively, wherever it is.
fn is_schemahouse_file(path: &Path) -> bool {
    let named = |p: &Path| {
        p.file_name().is_some_and(|n| {
            let n = n.to_string_lossy().to_lowercase();
            [DIAGRAM_FILE_NAME, SNAPSHOT_FILE_NAME, DBML_MIRROR_FILE_NAME].contains(&n.as_str())
                || n.ends_with(SCRATCH_SUFFIX)
        })
    };
    named(path) || std::fs::canonicalize(path).is_ok_and(|real| named(&real))
}

/// Writes `bytes` to a new temp file next to `path`, then renames it over
/// `path`, so a reader never sees a partial file.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}
