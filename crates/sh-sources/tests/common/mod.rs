//! Shared helpers for the sh-sources integration tests.
#![allow(dead_code)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use sh_sources::dialect::{DialectOutcome, infer_from_units};
use sh_sources::{Detection, HintOrigin, MigrationUnit, SourceFolder, default_registry};

/// The ids of `units`, in order.
pub fn ids(units: &[MigrationUnit]) -> Vec<&str> {
    units.iter().map(|u| u.id.as_str()).collect()
}

/// The file name of `p` (which must have one).
pub fn file_name(p: &Path) -> String {
    p.file_name().unwrap().to_string_lossy().into_owned()
}

/// A stable tag for a dialect hint's origin (goldens).
pub fn origin_tag(o: &HintOrigin) -> String {
    match o {
        HintOrigin::DriverSetting { file } => format!("driver-setting({})", file_name(file)),
        HintOrigin::UrlScheme { file } => format!("url-scheme({})", file_name(file)),
        HintOrigin::ComposeImage { file } => format!("compose-image({})", file_name(file)),
        HintOrigin::SchemaDump { file } => format!("schema-dump({})", file_name(file)),
        HintOrigin::SqlMarker {
            marker,
            occurrences,
        } => format!("sql-marker({marker} x{occurrences})"),
    }
}

/// `<repo>/fixtures/<rel>`.
pub fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(rel)
}

/// `tests/golden/<name>`.
pub fn golden_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

/// Compares `actual` with a golden file. With `SH_UPDATE_GOLDEN=1` the
/// golden is (re)written instead.
pub fn assert_golden(name: &str, actual: &str) {
    let path = golden_path(name);
    if std::env::var_os("SH_UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected =
        std::fs::read(&path).unwrap_or_else(|e| panic!("missing golden {}: {e}", path.display()));
    assert!(
        expected == actual.as_bytes(),
        "golden {name} differs.\n--- expected ---\n{}\n--- actual ---\n{actual}",
        String::from_utf8_lossy(&expected)
    );
}

/// Detects, reads and infers a fixture folder through the default registry
/// and renders the result as stable text: adapter, ordered unit ids with
/// fingerprints, and the inferred dialect. Errors render as their variant
/// and the offending file name (absolute paths would not be stable).
pub fn render_fixture(rel: &str) -> String {
    let registry = default_registry();
    let mut out = String::new();
    writeln!(out, "fixture: {rel}").unwrap();
    let detection = registry.detect(&fixture(rel)).expect("open fixture");
    let Detection::Detected {
        folder,
        adapter_id,
        confidence,
    } = detection
    else {
        panic!("{rel}: expected a detected format, got {detection:?}");
    };
    writeln!(out, "adapter: {adapter_id} ({confidence:?})").unwrap();
    let adapter = registry.get(adapter_id).unwrap();
    match adapter.units(&folder) {
        Err(e) => {
            writeln!(out, "error: {}", error_tag(&e)).unwrap();
        }
        Ok(units) => {
            writeln!(out, "units:").unwrap();
            for u in &units {
                let tx = if u.transactional { "tx" } else { "no-tx" };
                writeln!(out, "  {} {tx} {}", u.id, u.fingerprint).unwrap();
            }
            let hints = adapter.dialect_hints(&folder);
            let inference = infer_from_units(&hints.hints, &units);
            match &inference.outcome {
                DialectOutcome::Decided {
                    dialect,
                    confidence,
                } => writeln!(out, "dialect: {dialect} (confidence {confidence})").unwrap(),
                DialectOutcome::Ambiguous { candidates } => {
                    let c: Vec<String> = candidates.iter().map(|d| d.to_string()).collect();
                    writeln!(out, "dialect: ambiguous [{}]", c.join(", ")).unwrap()
                }
            }
            let ranked: Vec<String> = inference
                .ranked
                .iter()
                .map(|s| format!("{}={}", s.dialect, s.score))
                .collect();
            writeln!(out, "ranked: [{}]", ranked.join(", ")).unwrap();
        }
    }
    out
}

/// `Variant(file name)` for an adapter error.
pub fn error_tag(e: &sh_sources::AdapterError) -> String {
    use sh_sources::AdapterError as E;
    let name = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    match e {
        E::Unsupported { path, .. } => format!("Unsupported({})", name(path)),
        E::NoMigrations { .. } => "NoMigrations".into(),
        E::FileTooLarge { path, .. } => format!("FileTooLarge({})", name(path)),
        E::TooMany { what, .. } => format!("TooMany({what})"),
        E::NotUtf8 { path } => format!("NotUtf8({})", name(path)),
        E::OutsideFolder { path, .. } => format!("OutsideFolder({})", name(path)),
        E::NotAFolder { path } => format!("NotAFolder({})", name(path)),
        E::Malformed { path, .. } => format!("Malformed({})", name(path)),
        E::UnsupportedDialect { path, .. } => format!("UnsupportedDialect({})", name(path)),
        E::Io { path, .. } => format!("Io({})", name(path)),
    }
}

/// Opens a temp folder with `home` as the `$HOME` ceiling.
pub fn open(path: &Path, home: &Path) -> SourceFolder {
    SourceFolder::open_with_home(path, Some(home)).expect("open folder")
}

/// Writes `contents` to `dir/name`, creating parent folders.
pub fn write(dir: &Path, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, contents).unwrap();
    path
}

/// Creates a file symlink, or returns `None` (with a printed note) when the
/// OS refuses (Windows without Developer Mode: os error 1314).
pub fn try_symlink_file(target: &Path, link: &Path) -> Option<()> {
    #[cfg(windows)]
    let r = std::os::windows::fs::symlink_file(target, link);
    #[cfg(unix)]
    let r = std::os::unix::fs::symlink(target, link);
    match r {
        Ok(()) => Some(()),
        Err(e) => {
            eprintln!(
                "SKIPPED symlink assertion: cannot create symlinks here ({e}); \
                 enable Developer Mode on Windows to run it"
            );
            None
        }
    }
}

/// Creates a directory link that needs no privilege: a junction on Windows
/// (`mklink /J`), a symlink elsewhere. `None` if that fails.
pub fn try_dir_link(target: &Path, link: &Path) -> Option<()> {
    #[cfg(windows)]
    {
        let ok = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !ok {
            eprintln!("SKIPPED junction assertion: mklink /J failed");
        }
        ok.then_some(())
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).ok()
    }
}
