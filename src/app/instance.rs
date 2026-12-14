//! Per-user directories, the single-instance guard and the startup reaper.
//!
//! A second SchemaHouse instance is allowed to start (refusing would be
//! hostile when the first one hangs), but only the instance holding the
//! lock reaps containers of other sessions at startup: a second instance
//! must not remove the first one's running build.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sh_engine::{DiscoveryEnv, DockerRuntime, EngineConfig};
use uuid::Uuid;

/// Containers younger than this are never reaped at startup (a build of a
/// crashed run that is still being torn down, clock skew).
pub const REAPER_MIN_AGE: Duration = Duration::from_secs(30);

/// The reaper waits this long after launch so it doesn't compete with the
/// first frame.
pub const REAPER_DELAY: Duration = Duration::from_secs(3);

/// File name of the lock inside the data directory.
pub const LOCK_FILE: &str = "instance.lock";

/// The per-user data directory (logs, lock, launch settings). Never inside
/// a repository.
pub fn data_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", super::APP_TITLE)
        .map(|d| d.data_local_dir().to_path_buf())
}

/// Held for the whole run by the first instance.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// Tries to become the primary instance. `Ok(None)` = another instance
/// holds the lock.
pub fn acquire(dir: &Path) -> io::Result<Option<InstanceLock>> {
    std::fs::create_dir_all(dir)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(InstanceLock { _file: file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Removes orphaned SchemaHouse containers of earlier runs (R10). Runs in
/// the background; a missing Docker is not an error.
pub fn spawn_reaper(runtime: &tokio::runtime::Handle, session_id: Uuid, allow_remote: bool) {
    runtime.spawn(async move {
        tokio::time::sleep(REAPER_DELAY).await;
        let cfg = EngineConfig {
            allow_remote,
            ..EngineConfig::default()
        };
        match DockerRuntime::connect(&DiscoveryEnv::from_process(), &cfg, session_id).await {
            Ok(rt) => match rt.reap_orphans(REAPER_MIN_AGE).await {
                Ok(r) => tracing::info!(
                    removed = r.removed.len(),
                    failed = r.failed.len(),
                    "startup reaper"
                ),
                Err(e) => tracing::warn!(error = %e, "startup reaper failed"),
            },
            Err(e) => tracing::info!(kind = e.kind(), "startup reaper skipped: no Docker"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_is_refused_until_released() {
        let dir = tempfile::tempdir().unwrap();
        let first = acquire(dir.path()).unwrap();
        assert!(first.is_some());
        assert!(acquire(dir.path()).unwrap().is_none());
        drop(first);
        assert!(acquire(dir.path()).unwrap().is_some());
    }
}
