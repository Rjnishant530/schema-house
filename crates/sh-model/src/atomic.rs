//! Atomic file replacement (KTD7).
//!
//! 1. If the existing file already holds the same bytes modulo line endings
//!    and a BOM, nothing is written ([`WriteOutcome::Unchanged`]).
//! 2. The bytes go to a brand-new temp file in the same directory, created
//!    with `create_new` (which never follows a symlink planted at that path;
//!    on Windows the reparse point itself is opened, not its target), then
//!    flushed to disk.
//! 3. The temp file is renamed over the destination. On Windows a rename
//!    blocked by another process holding the file open (an editor, an
//!    indexer, antivirus) is retried for about a second.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::fingerprint::normalize_bytes;

/// What [`write_atomic`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The file was (re)written.
    Written,
    /// The existing file already had this content; it was left untouched.
    Unchanged,
}

/// Atomically replaces `path` with `bytes` (see the module docs).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<WriteOutcome> {
    write_atomic_with_hooks(path, bytes, WriteHooks::default())
}

/// Callback run by [`WriteHooks::after_temp_written`] with the temp path.
#[doc(hidden)]
pub type AfterTempWritten<'a> = Box<dyn FnOnce(&Path) -> io::Result<()> + 'a>;

/// Test hooks for [`write_atomic_with_hooks`]. Not for production use.
#[doc(hidden)]
#[derive(Default)]
pub struct WriteHooks<'a> {
    /// Use this file name (in the destination's directory) for the first
    /// temp-file attempt instead of a generated one.
    pub temp_name: Option<OsString>,
    /// Runs after the temp file is written and synced, before the rename.
    /// Returning `Err` simulates a crash: the function returns that error
    /// immediately, leaving the temp file behind and the destination as it
    /// was.
    pub after_temp_written: Option<AfterTempWritten<'a>>,
}

/// [`write_atomic`] with test hooks.
#[doc(hidden)]
pub fn write_atomic_with_hooks(
    path: &Path,
    bytes: &[u8],
    hooks: WriteHooks<'_>,
) -> io::Result<WriteOutcome> {
    if existing_matches(path, bytes)? {
        return Ok(WriteOutcome::Unchanged);
    }

    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination has no file name")
    })?;

    let (temp_path, mut file) = create_temp(&dir, file_name, hooks.temp_name)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(e);
    }

    if let Some(hook) = hooks.after_temp_written {
        // Simulated crash: leave everything exactly as a dead process would.
        hook(&temp_path)?;
    }

    if let Err(e) = rename_with_retry(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(e);
    }
    sync_dir(&dir);
    Ok(WriteOutcome::Written)
}

/// Whether `path` exists and holds `bytes` modulo line endings / BOM.
fn existing_matches(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    // Missing, unreadable or a directory: let the write path create it or report the problem.
    let Ok(file) = File::open(path) else {
        return Ok(false);
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(false);
    }
    // Normalization only removes bytes (CR, BOM), and at most one per LF plus
    // the 3-byte BOM, so anything much longer cannot be equal.
    let wanted = normalize_bytes(bytes);
    if meta.len() > (wanted.len() as u64) * 2 + 3 {
        return Ok(false);
    }
    let mut existing = Vec::with_capacity(meta.len() as usize);
    file.take(meta.len() + 1).read_to_end(&mut existing)?;
    Ok(normalize_bytes(&existing) == wanted)
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn generated_name(file_name: &OsStr) -> OsString {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let mut name = OsString::from(".");
    name.push(file_name);
    name.push(format!(".{}-{n}-{nanos:08x}.tmp", std::process::id()));
    name
}

fn create_temp(
    dir: &Path,
    file_name: &OsStr,
    first: Option<OsString>,
) -> io::Result<(PathBuf, File)> {
    const ATTEMPTS: usize = 16;
    let mut first = first;
    let mut last_err = None;
    for _ in 0..ATTEMPTS {
        let name = first.take().unwrap_or_else(|| generated_name(file_name));
        let candidate = dir.join(name);
        match open_new(&candidate) {
            Ok(f) => return Ok((candidate, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last_err = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("could not create a temp file")))
}

fn open_new(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: never resolve a symlink/junction at
        // this path; combined with CREATE_NEW an existing link makes the
        // open fail instead of writing through it.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_CREAT|O_EXCL already refuses symlinks; this documents intent.
        opts.mode(0o644);
    }
    opts.open(path)
}

fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    const RETRIES: u32 = 10;
    let mut attempt = 0;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < RETRIES && is_transient(&e) => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(20 * u64::from(attempt)));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Windows errors raised while another process holds the destination open.
fn is_transient(e: &io::Error) -> bool {
    if !cfg!(windows) {
        return false;
    }
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    e.kind() == io::ErrorKind::PermissionDenied
        || matches!(
            e.raw_os_error(),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        )
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}
