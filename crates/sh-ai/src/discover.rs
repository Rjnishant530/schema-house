//! Binary resolution per KTD12.
//!
//! - Only absolute, non-empty PATH entries are searched (`.`, `bin`, `~/x` and `""` are
//!   dropped), so a binary planted in the current/project directory is never picked up via
//!   a relative PATH entry.
//! - Every candidate is canonicalized; one inside the opened project is refused and the
//!   search continues.
//! - On Windows a candidate must carry a spawnable extension (`.exe`, `.cmd`, `.bat`,
//!   `.com`); extensionless shell scripts next to a real binary are skipped.
//! - On macOS, [`DiscoveryContext::from_env`] also appends the PATH reported by a one-time
//!   login-shell probe (`$SHELL -l -c`, never `-i`, run from `$HOME` with a timeout and
//!   sentinel-delimited output), because Finder-launched apps do not inherit the shell PATH.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Marks the start of the PATH value in the login-shell probe output.
pub const LOGIN_SHELL_START: &str = "__SCHEMAHOUSE_PATH_START__";
/// Marks the end of the PATH value in the login-shell probe output.
pub const LOGIN_SHELL_END: &str = "__SCHEMAHOUSE_PATH_END__";
/// The static `-c` script of the login-shell probe.
pub const LOGIN_SHELL_SCRIPT: &str =
    "printf '__SCHEMAHOUSE_PATH_START__'; printf '%s' \"$PATH\"; printf '__SCHEMAHOUSE_PATH_END__'";

/// Why a CLI could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiscoveryError {
    #[error("`{name}` was not found on PATH (relative PATH entries are ignored)")]
    NotFound { name: String },
    #[error("`{name}` was only found inside the opened project ({path}); refusing to run it")]
    InsideProject { name: String, path: PathBuf },
}

/// Inputs to binary resolution. Build with [`DiscoveryContext::from_env`] in the app, or
/// [`DiscoveryContext::new`] in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryContext {
    /// PATH-style list (OS separator) to search.
    pub path_var: OsString,
    /// The opened project; binaries inside it are refused.
    pub project_root: Option<PathBuf>,
}

impl DiscoveryContext {
    pub fn new(path_var: impl Into<OsString>, project_root: Option<&Path>) -> Self {
        DiscoveryContext {
            path_var: path_var.into(),
            project_root: project_root.map(Path::to_path_buf),
        }
    }

    /// The process PATH (plus, on macOS, the login-shell PATH appended once per process).
    pub fn from_env(project_root: Option<&Path>) -> Self {
        let base = std::env::var_os("PATH").unwrap_or_default();
        #[cfg(target_os = "macos")]
        let base = match login_shell_path() {
            Some(extra) => merge_path_vars(&base, extra),
            None => base,
        };
        DiscoveryContext::new(base, project_root)
    }

    /// Absolute, non-empty, de-duplicated PATH entries, in order.
    pub fn search_dirs(&self) -> Vec<PathBuf> {
        filter_path_entries(&self.path_var)
    }

    /// PATH for the spawned CLI: [`Self::search_dirs`] minus directories inside the project.
    pub fn child_path(&self) -> Option<OsString> {
        let root = self.project_root.as_deref().map(canonical);
        let dirs: Vec<PathBuf> = self
            .search_dirs()
            .into_iter()
            .filter(|d| root.as_ref().is_none_or(|r| !canonical(d).starts_with(r)))
            .collect();
        std::env::join_paths(dirs).ok()
    }
}

/// Split a PATH value, keeping only absolute, non-empty entries (first occurrence wins).
pub fn filter_path_entries(path_var: &OsStr) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for entry in std::env::split_paths(path_var) {
        if entry.as_os_str().is_empty() || !entry.is_absolute() || out.contains(&entry) {
            continue;
        }
        out.push(entry);
    }
    out
}

/// Resolve `name` per KTD12. Returns the absolute path as found on PATH (not canonicalized,
/// so Settings shows the familiar location).
pub fn resolve_binary(name: &str, ctx: &DiscoveryContext) -> Result<PathBuf, DiscoveryError> {
    let dirs = ctx.search_dirs();
    let not_found = || DiscoveryError::NotFound {
        name: name.to_owned(),
    };
    if dirs.is_empty() {
        return Err(not_found());
    }
    let joined = std::env::join_paths(&dirs).map_err(|_| not_found())?;
    let candidates = which::which_in_global(name, Some(joined)).map_err(|_| not_found())?;
    let root = ctx.project_root.as_deref().map(canonical);
    let mut refused: Option<PathBuf> = None;
    for candidate in candidates {
        if !candidate.is_absolute() || !has_spawnable_extension(&candidate) {
            continue;
        }
        if let Some(root) = &root
            && canonical(&candidate).starts_with(root)
        {
            refused.get_or_insert(candidate);
            continue;
        }
        return Ok(candidate);
    }
    Err(match refused {
        Some(path) => DiscoveryError::InsideProject {
            name: name.to_owned(),
            path,
        },
        None => not_found(),
    })
}

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

#[cfg(windows)]
fn has_spawnable_extension(p: &Path) -> bool {
    p.extension().and_then(OsStr::to_str).is_some_and(|e| {
        ["exe", "cmd", "bat", "com"]
            .iter()
            .any(|x| e.eq_ignore_ascii_case(x))
    })
}

#[cfg(not(windows))]
fn has_spawnable_extension(_p: &Path) -> bool {
    true
}

/// Extract the PATH value between [`LOGIN_SHELL_START`] and [`LOGIN_SHELL_END`] from the
/// login-shell probe output (rc files may print noise before/after). Returns `None` if the
/// sentinels are missing or the value is empty.
pub fn parse_login_shell_output(output: &str) -> Option<String> {
    let start = output.find(LOGIN_SHELL_START)? + LOGIN_SHELL_START.len();
    let rest = &output[start..];
    let end = rest.find(LOGIN_SHELL_END)?;
    let value = rest[..end].trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// Append the entries of `extra` that `base` does not already contain.
pub fn merge_path_vars(base: &OsStr, extra: impl AsRef<OsStr>) -> OsString {
    let mut entries: Vec<PathBuf> = std::env::split_paths(base).collect();
    for e in std::env::split_paths(extra.as_ref()) {
        if !entries.contains(&e) {
            entries.push(e);
        }
    }
    std::env::join_paths(entries).unwrap_or_else(|_| base.to_os_string())
}

/// Run the macOS login-shell probe once per process and cache the result.
#[cfg(target_os = "macos")]
pub fn login_shell_path() -> Option<OsString> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Option<OsString>> = OnceLock::new();
    CACHE.get_or_init(probe_login_shell).clone()
}

#[cfg(target_os = "macos")]
fn probe_login_shell() -> Option<OsString> {
    use crate::process::{ProcessRequest, run_process};
    use std::time::Duration;
    let shell = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/bin/zsh"));
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let out = run_process(&ProcessRequest {
        program: &shell,
        args: &["-l", "-c", LOGIN_SHELL_SCRIPT],
        stdin: None,
        cwd: &home,
        timeout: Duration::from_secs(5),
        cancel: None,
        max_output_bytes: 256 * 1024,
        path_env: None,
    })
    .ok()?;
    parse_login_shell_output(&out.stdout).map(OsString::from)
}
