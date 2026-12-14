//! Watching a project folder (R16, R17, KTD9).
//!
//! `notify-debouncer-full` reports each changed file after it has been quiet
//! for half the configured window; a grouping thread then waits until no
//! further file has been reported for the other half and emits one event
//! per kind for the whole group, so a `git pull` that adds three migrations
//! produces a single [`WatchEvent::MigrationsChanged`].
//!
//! Filtering: migration files go through the adapter's `is_migration_file`;
//! the two SchemaHouse files are recognized by path, and the derived
//! `schemahouse.dbml` mirror is ignored. Editor swap/backup files and
//! SchemaHouse's own atomic-write temp files are ignored, and a SchemaHouse
//! file whose content equals SchemaHouse's own last write is dropped (no
//! self-triggered reloads).
//!
//! Depth follows the adapter's `watch_mode` (KTD6): plain SQL and dbmate
//! read the folder's direct children, so it is watched non-recursively;
//! per-folder formats are watched recursively, with `is_migration_file`
//! applied to nested paths, so a migration added in a new subfolder is
//! reported. The adapter's context files (tool configs, KTD14) are watched
//! through non-recursive watches on their folders, filtered to exactly
//! those files; an edit is reported as [`WatchEvent::MigrationsChanged`]
//! naming the file, so `Project::inspect` can report "needs rebuild". The
//! context-file list is taken when watching starts.
//!
//! [`watch_file`] watches a single file the same way (a DBML document's
//! `.dbml`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Duration;

use notify_debouncer_full::notify::{EventKind, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};
use sh_sources::{Registry, WatchMode};

use crate::persist::ProjectFiles;
use crate::project::{Project, ProjectError};
use crate::scratch::parent_or_dot;

/// Watcher timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchConfig {
    /// Quiet time before a group of changes is reported (about 2 s).
    pub quiet: Duration,
}

impl Default for WatchConfig {
    fn default() -> Self {
        WatchConfig {
            quiet: Duration::from_secs(2),
        }
    }
}

/// A debounced, filtered change in the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// Migration files (or the adapter's context files) were added,
    /// edited, renamed or removed. Run `Project::inspect` and look at the
    /// drift.
    MigrationsChanged { paths: Vec<PathBuf> },
    /// `schemahouse.toml` changed outside SchemaHouse: reload it, merging a
    /// pending local save with `merge_external`.
    DiagramFileChanged,
    /// `schemahouse.snapshot.json` changed outside SchemaHouse.
    SnapshotFileChanged,
    /// The platform watcher reported errors (watching may be incomplete).
    Error { message: String },
}

/// A running watcher. Dropping it stops watching.
pub struct ProjectWatcher {
    debouncer: Option<Debouncer<RecommendedWatcher, RecommendedCache>>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ProjectWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectWatcher").finish_non_exhaustive()
    }
}

impl Drop for ProjectWatcher {
    fn drop(&mut self) {
        // Stopping the debouncer drops its sender, which ends the thread.
        if let Some(d) = self.debouncer.take() {
            d.stop();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Starts watching `project`; `sink` receives every [`WatchEvent`] on the
/// watcher's own thread (send it to the UI and request a repaint).
pub fn watch(
    project: &Project,
    registry: Arc<Registry>,
    config: WatchConfig,
    sink: impl FnMut(WatchEvent) + Send + 'static,
) -> Result<ProjectWatcher, ProjectError> {
    let adapter = project.adapter(&registry)?;
    let recursive = adapter.watch_mode() == WatchMode::Recursive;
    let context_files = adapter.context_files(project.folder())?;
    let half = (config.quiet / 2).max(Duration::from_millis(20));
    let (tx, rx) = mpsc::channel::<DebounceEventResult>();
    let mut debouncer =
        new_debouncer(half, None, tx).map_err(|e| ProjectError::Watch(e.to_string()))?;

    let migrations_dir = project.folder().dir().to_path_buf();
    let sidecar_dir = project.files().dir().to_path_buf();
    let mode = if recursive {
        RecursiveMode::Recursive
    } else {
        RecursiveMode::NonRecursive
    };
    debouncer
        .watch(&migrations_dir, mode)
        .map_err(|e| ProjectError::Watch(e.to_string()))?;
    let covered =
        |dir: &Path| dir == migrations_dir || (recursive && dir.starts_with(&migrations_dir));
    let mut watched: BTreeSet<PathBuf> = BTreeSet::new();
    if !covered(&sidecar_dir) {
        debouncer
            .watch(&sidecar_dir, RecursiveMode::NonRecursive)
            .map_err(|e| ProjectError::Watch(e.to_string()))?;
        watched.insert(sidecar_dir.clone());
    }
    for file in &context_files {
        let dir = parent_or_dot(file).to_path_buf();
        if covered(&dir) || watched.contains(&dir) {
            continue;
        }
        if !dir.is_dir() {
            // Nothing to watch until the folder exists (the next open
            // reports the context change).
            tracing::debug!(dir = %dir.display(), "context file folder does not exist");
            continue;
        }
        debouncer
            .watch(&dir, RecursiveMode::NonRecursive)
            .map_err(|e| ProjectError::Watch(e.to_string()))?;
        watched.insert(dir);
    }

    let filter = Filter {
        registry,
        adapter_id: project.adapter_id().to_string(),
        migrations_dir,
        recursive,
        context_files,
        files: project.files().clone(),
    };
    let thread = std::thread::Builder::new()
        .name("schemahouse-watch".into())
        .spawn(move || group_loop(rx, half, filter, sink))
        .map_err(|e| ProjectError::Watch(e.to_string()))?;
    Ok(ProjectWatcher {
        debouncer: Some(debouncer),
        thread: Some(thread),
    })
}

/// [`watch`] delivering events over a channel.
pub fn watch_channel(
    project: &Project,
    registry: Arc<Registry>,
    config: WatchConfig,
) -> Result<(ProjectWatcher, mpsc::Receiver<WatchEvent>), ProjectError> {
    let (tx, rx) = mpsc::channel();
    let w = watch(project, registry, config, move |e| {
        let _ = tx.send(e);
    })?;
    Ok((w, rx))
}

/// A debounced change to the one file [`watch_file`] watches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileWatchEvent {
    /// The file was written, replaced, renamed or removed: read it again.
    Changed { path: PathBuf },
    /// The platform watcher reported errors (watching may be incomplete).
    Error { message: String },
}

/// Starts watching one file, e.g. a DBML document's `.dbml` (KTD6 of the
/// DBML plan): its folder is watched non-recursively and only events for
/// that exact file name are kept, debounced and grouped like [`watch`] (one
/// [`FileWatchEvent::Changed`] per quiet period). Editor swap and temp files
/// never match. There is no self-write suppression: SchemaHouse never
/// writes the watched file. Dropping the returned watcher stops watching.
pub fn watch_file(
    path: &Path,
    config: WatchConfig,
    mut sink: impl FnMut(FileWatchEvent) + Send + 'static,
) -> Result<ProjectWatcher, ProjectError> {
    let bad = || ProjectError::Watch(format!("{} is not a file path", path.display()));
    let name = path.file_name().ok_or_else(bad)?.to_os_string();
    let parent = parent_or_dot(path);
    // Canonical, so `same_dir` matches what the platform reports.
    let dir = std::fs::canonicalize(parent).map_err(|e| ProjectError::Watch(e.to_string()))?;
    let half = (config.quiet / 2).max(Duration::from_millis(20));
    let (tx, rx) = mpsc::channel::<DebounceEventResult>();
    let mut debouncer =
        new_debouncer(half, None, tx).map_err(|e| ProjectError::Watch(e.to_string()))?;
    debouncer
        .watch(&dir, RecursiveMode::NonRecursive)
        .map_err(|e| ProjectError::Watch(e.to_string()))?;

    let reported = path.to_path_buf();
    let matches = move |p: &Path| {
        let Some(n) = p.file_name() else {
            return false;
        };
        let ignored = n.to_str().is_some_and(is_ignored_name);
        !ignored && same_file_name(n, &name) && same_dir(p.parent().unwrap_or(Path::new("")), &dir)
    };
    let thread = std::thread::Builder::new()
        .name("schemahouse-watch-file".into())
        .spawn(move || {
            let mut changed = false;
            let mut errors: Vec<String> = Vec::new();
            loop {
                let next = if !changed && errors.is_empty() {
                    rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                } else {
                    rx.recv_timeout(half)
                };
                match next {
                    Ok(Ok(events)) => {
                        changed |= events.iter().any(|e| {
                            !matches!(e.kind, EventKind::Access(_))
                                && e.paths.iter().any(|p| matches(p))
                        });
                    }
                    Ok(Err(errs)) => errors.extend(errs.into_iter().map(|e| e.to_string())),
                    Err(RecvTimeoutError::Timeout) => {
                        if std::mem::take(&mut changed) {
                            sink(FileWatchEvent::Changed {
                                path: reported.clone(),
                            });
                        }
                        if !errors.is_empty() {
                            sink(FileWatchEvent::Error {
                                message: std::mem::take(&mut errors).join("; "),
                            });
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        })
        .map_err(|e| ProjectError::Watch(e.to_string()))?;
    Ok(ProjectWatcher {
        debouncer: Some(debouncer),
        thread: Some(thread),
    })
}

/// [`watch_file`] delivering events over a channel.
pub fn watch_file_channel(
    path: &Path,
    config: WatchConfig,
) -> Result<(ProjectWatcher, mpsc::Receiver<FileWatchEvent>), ProjectError> {
    let (tx, rx) = mpsc::channel();
    let w = watch_file(path, config, move |e| {
        let _ = tx.send(e);
    })?;
    Ok((w, rx))
}

/// File-name equality as the platform's file system sees it.
pub(crate) fn same_file_name(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        match (a.to_str(), b.to_str()) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => a == b,
        }
    } else {
        a == b
    }
}

struct Filter {
    registry: Arc<Registry>,
    adapter_id: String,
    migrations_dir: PathBuf,
    /// The adapter reads subfolders too ([`WatchMode::Recursive`]).
    recursive: bool,
    /// The adapter's context files (KTD14), as it listed them.
    context_files: Vec<PathBuf>,
    /// Shares the project's record of its own writes, so self-writes are suppressed.
    files: ProjectFiles,
}

#[derive(Default)]
struct Pending {
    migrations: BTreeSet<PathBuf>,
    diagram: bool,
    snapshot: bool,
    errors: Vec<String>,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.migrations.is_empty() && !self.diagram && !self.snapshot && self.errors.is_empty()
    }
}

fn group_loop(
    rx: mpsc::Receiver<DebounceEventResult>,
    settle: Duration,
    filter: Filter,
    mut sink: impl FnMut(WatchEvent),
) {
    let mut pending = Pending::default();
    loop {
        let next = if pending.is_empty() {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(settle)
        };
        match next {
            Ok(Ok(events)) => {
                for event in events {
                    if matches!(event.kind, EventKind::Access(_)) {
                        continue;
                    }
                    for path in &event.paths {
                        filter.classify(path, &mut pending);
                    }
                }
            }
            Ok(Err(errors)) => pending
                .errors
                .extend(errors.into_iter().map(|e| e.to_string())),
            Err(RecvTimeoutError::Timeout) => {
                flush(&filter, std::mem::take(&mut pending), &mut sink);
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn flush(filter: &Filter, pending: Pending, sink: &mut impl FnMut(WatchEvent)) {
    let files = &filter.files;
    if pending.diagram && !files.is_own_write(files.diagram_path()) {
        sink(WatchEvent::DiagramFileChanged);
    }
    if pending.snapshot && !files.is_own_write(files.snapshot_path()) {
        sink(WatchEvent::SnapshotFileChanged);
    }
    if !pending.migrations.is_empty() {
        sink(WatchEvent::MigrationsChanged {
            paths: pending.migrations.into_iter().collect(),
        });
    }
    if !pending.errors.is_empty() {
        sink(WatchEvent::Error {
            message: pending.errors.join("; "),
        });
    }
}

impl Filter {
    fn classify(&self, path: &Path, pending: &mut Pending) {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        if is_ignored_name(name) {
            return;
        }
        let parent = path.parent().unwrap_or(Path::new(""));
        if same_dir(parent, self.files.dir()) {
            if path.file_name() == self.files.diagram_path().file_name() {
                pending.diagram = true;
                return;
            }
            if path.file_name() == self.files.snapshot_path().file_name() {
                pending.snapshot = true;
                return;
            }
            // The DBML mirror is derived output, never reloaded.
            if path.file_name() == self.files.mirror_path().file_name() {
                return;
            }
        }
        if let Some(file) = self.context_files.iter().find(|f| {
            f.file_name()
                .is_some_and(|n| same_file_name(n, std::ffi::OsStr::new(name)))
                && same_dir(parent, parent_or_dot(f))
        }) {
            pending.migrations.insert(file.clone());
            return;
        }
        // Folders named like migrations are not units (a deleted path can't
        // be checked and is reported).
        let is_dir = std::fs::metadata(path).is_ok_and(|m| m.is_dir());
        if is_dir {
            return;
        }
        let Some(inside) = self.inside_migrations(path) else {
            return;
        };
        if self
            .registry
            .get(&self.adapter_id)
            .is_some_and(|a| a.is_migration_file(path))
        {
            pending.migrations.insert(inside);
        }
    }

    /// `path` re-rooted at the migrations folder when the adapter reads it:
    /// a direct child, or (recursive adapters) any file below the folder.
    fn inside_migrations(&self, path: &Path) -> Option<PathBuf> {
        let parent = path.parent()?;
        if same_dir(parent, &self.migrations_dir) {
            return Some(self.migrations_dir.join(path.file_name()?));
        }
        if !self.recursive {
            return None;
        }
        let ancestor = parent
            .ancestors()
            .skip(1)
            .find(|a| same_dir(a, &self.migrations_dir))?;
        let rel = path.strip_prefix(ancestor).ok()?;
        Some(self.migrations_dir.join(rel))
    }
}

/// Compares directories as reported by the platform watcher with ours
/// (canonical). Falls back to canonicalizing the reported one.
fn same_dir(reported: &Path, ours: &Path) -> bool {
    reported == ours || std::fs::canonicalize(reported).is_ok_and(|c| c == ours)
}

/// Editor swap, backup and lock files, and temp files (including
/// SchemaHouse's own atomic-write temp files `.<name>.<..>.tmp`).
pub fn is_ignored_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.')
        || name.starts_with('#')
        || name.starts_with('~')
        || name.ends_with('~')
        || name.ends_with('#')
        || name == "4913"
        || name.contains("___jb_")
        || [
            ".swp", ".swo", ".swx", ".tmp", ".temp", ".bak", ".orig", ".crswap",
        ]
        .iter()
        .any(|ext| lower.ends_with(ext))
}
