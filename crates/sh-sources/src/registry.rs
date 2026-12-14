//! The adapter registry and format detection (R4).
//!
//! [`Registry::detect`] first asks the layout table ([`crate::layouts`]):
//! a folder in a known tool's layout is read by that tool's adapter or
//! refused by name ([`Detection::Unsupported`]), and one migration of a
//! per-folder project points at the project ([`Detection::MemberOfProject`]).
//! Otherwise it runs every adapter's `detect` on the opened folder and picks
//! the highest confidence. It never guesses: a tie is
//! [`Detection::Ambiguous`], and when the opened folder has no confident
//! match the registry scans up to [`MAX_SCAN_DEPTH`] levels below it (plus
//! [`CONVENTIONAL_PATHS`]) and returns the candidate and refused folders
//! ([`Detection::NotFound`]), so opening a repo root leads to a pick list
//! (or straight in with one candidate).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::adapter::{Confidence, MigrationAdapter};
use crate::atlas::AtlasAdapter;
use crate::dbmate::DbmateAdapter;
use crate::diesel::DieselAdapter;
use crate::drizzle::DrizzleAdapter;
use crate::error::AdapterError;
use crate::flyway::FlywayAdapter;
use crate::golang_migrate::GolangMigrateAdapter;
use crate::goose::GooseAdapter;
use crate::layouts::{Recognition, Refusal, Tool, recognize};
use crate::paths::{MAX_DIR_ENTRIES, SourceFolder};
use crate::plain_sql::PlainSqlAdapter;
use crate::prisma::PrismaAdapter;

/// Levels below the opened folder searched for candidate folders.
pub const MAX_SCAN_DEPTH: usize = 3;

/// Most folders visited by one candidate scan.
pub const MAX_SCAN_DIRS: usize = 10_000;

/// Folder names never scanned for candidates (besides hidden folders).
/// `build` is Gradle's output folder, which holds copies of resources.
pub const SKIPPED_DIRS: &[&str] = &["target", "node_modules", "vendor", "__pycache__", "build"];

/// Conventional migration locations deeper than the scan reaches, probed
/// from every folder at depth 0 to 2 (R2).
pub const CONVENTIONAL_PATHS: &[&[&str]] = &[
    &["src", "main", "resources", "db", "migration"],
    &["src", "main", "resources", "db", "changelog"],
    &["prisma", "migrations"],
];

/// Deepest scanned folder the [`CONVENTIONAL_PATHS`] are probed from.
const PROBE_MAX_DEPTH: usize = 2;

/// Every compiled-in adapter. Adding a format is one `.with(...)` line here.
pub fn default_registry() -> Registry {
    Registry::new()
        .with(PlainSqlAdapter)
        .with(DbmateAdapter)
        .with(GolangMigrateAdapter)
        .with(GooseAdapter)
        .with(PrismaAdapter)
        .with(DrizzleAdapter)
        .with(FlywayAdapter)
        .with(AtlasAdapter)
        .with(DieselAdapter)
}

/// A set of adapters.
#[derive(Default)]
pub struct Registry {
    adapters: Vec<Box<dyn MigrationAdapter>>,
}

/// One adapter's verdict on a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdapterMatch {
    pub adapter_id: &'static str,
    pub confidence: Confidence,
}

/// A folder below the opened one that some adapter detects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateFolder {
    /// Ready to use; keeps the opened folder's bound.
    pub folder: SourceFolder,
    /// Path relative to the opened folder (empty for the opened folder
    /// itself), for the pick list.
    pub relative: PathBuf,
    /// Detecting adapters, best first (ties by registration order).
    pub matches: Vec<AdapterMatch>,
}

impl CandidateFolder {
    pub fn best(&self) -> AdapterMatch {
        self.matches[0]
    }
}

/// A folder found by the scan whose layout SchemaHouse refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedFolder {
    /// The canonical folder.
    pub folder: PathBuf,
    /// Path relative to the opened folder (the full path when the folder is
    /// outside it, e.g. a Flyway location above the opened folder).
    pub relative: PathBuf,
    pub tool: Tool,
    /// The sentence to show; names files and keys, never values.
    pub reason: String,
}

/// What [`Registry::scan_candidates`] found below a folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanResult {
    /// Folders some adapter reads, sorted by relative path.
    pub candidates: Vec<CandidateFolder>,
    /// Folders in a refused layout, sorted by relative path.
    pub refused: Vec<RefusedFolder>,
}

/// The result of [`Registry::detect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detection {
    /// Exactly one adapter has the highest confidence for the opened folder.
    Detected {
        folder: SourceFolder,
        adapter_id: &'static str,
        confidence: Confidence,
    },
    /// Several adapters tie for the highest confidence; the caller asks.
    Ambiguous {
        folder: SourceFolder,
        candidates: Vec<AdapterMatch>,
    },
    /// The opened folder is in the layout of a tool SchemaHouse does not
    /// read (R3, R4, R6). Nothing is built, and it is never read as plain
    /// SQL.
    Unsupported {
        folder: PathBuf,
        tool: Tool,
        reason: String,
    },
    /// The opened folder is one migration of a per-folder project (or holds
    /// a tool config that keeps the migrations elsewhere); `project` is the
    /// folder to open instead.
    MemberOfProject { project: SourceFolder, tool: Tool },
    /// No confident match in the opened folder. `candidate_folders` (sorted
    /// by relative path) are the folders below it that look like migration
    /// folders; empty means "no migrations found". The opened folder itself
    /// is listed first when it has only a weak match. `refused` lists the
    /// folders below in a layout SchemaHouse refuses.
    NotFound {
        candidate_folders: Vec<CandidateFolder>,
        refused: Vec<RefusedFolder>,
    },
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.adapters().map(|a| a.id()))
            .finish()
    }
}

impl Registry {
    /// An empty registry.
    pub fn new() -> Self {
        Registry::default()
    }

    /// Adds an adapter (builder style).
    pub fn with(mut self, adapter: impl MigrationAdapter + 'static) -> Self {
        self.register(Box::new(adapter));
        self
    }

    /// Adds an adapter.
    pub fn register(&mut self, adapter: Box<dyn MigrationAdapter>) {
        self.adapters.push(adapter);
    }

    /// The adapters, in registration order.
    pub fn adapters(&self) -> impl Iterator<Item = &dyn MigrationAdapter> {
        self.adapters.iter().map(|a| a.as_ref())
    }

    /// The adapter with this id (as stored in `schemahouse.toml`).
    pub fn get(&self, id: &str) -> Option<&dyn MigrationAdapter> {
        self.adapters().find(|a| a.id() == id)
    }

    /// The UI name of the adapter with this id, or the id itself when no
    /// adapter has it.
    pub fn display_name_of<'a>(&self, id: &'a str) -> &'a str {
        self.get(id).map_or(id, |a| a.display_name())
    }

    /// Every adapter that detects `folder`, best first.
    pub fn matches(&self, folder: &SourceFolder) -> Vec<AdapterMatch> {
        self.matches_among(folder, |_| true)
    }

    /// [`Registry::matches`] for a folder [`recognize`] returned `None` for:
    /// adapters that detect only recognized folders are skipped.
    fn matches_unrecognized(&self, folder: &SourceFolder) -> Vec<AdapterMatch> {
        self.matches_among(folder, |a| !a.detects_only_recognized())
    }

    fn matches_among(
        &self,
        folder: &SourceFolder,
        include: impl Fn(&dyn MigrationAdapter) -> bool,
    ) -> Vec<AdapterMatch> {
        let mut matches: Vec<AdapterMatch> = self
            .adapters()
            .filter(|a| include(*a))
            .map(|a| AdapterMatch {
                adapter_id: a.id(),
                confidence: a.detect(folder),
            })
            .filter(|m| m.confidence.is_detected())
            .collect();
        matches.sort_by_key(|m| std::cmp::Reverse(m.confidence));
        matches
    }

    /// Opens `path` (KTD17 bounds) and detects its format.
    pub fn detect(&self, path: &Path) -> Result<Detection, AdapterError> {
        Ok(self.detect_folder(&SourceFolder::open(path)?))
    }

    /// Detects the format of an already opened folder.
    ///
    /// - A layout-table row decides first: supported (`High`), refused
    ///   ([`Detection::Unsupported`]) or a member folder
    ///   ([`Detection::MemberOfProject`]).
    /// - A `Medium` or `High` match decides (or ties) in the opened folder.
    /// - A `Low` match decides only when no folder below has a `Medium` or
    ///   better match and none is refused; otherwise the opened folder
    ///   becomes the first of the candidates.
    /// - With no match, the candidates are the folders below with a `Medium`
    ///   or better match, or, when there are none, those with a `Low` match.
    pub fn detect_folder(&self, folder: &SourceFolder) -> Detection {
        match recognize(folder) {
            Some(Recognition::Supported { adapter_id, .. }) => {
                return Detection::Detected {
                    folder: folder.clone(),
                    adapter_id,
                    confidence: Confidence::High,
                };
            }
            Some(Recognition::Refused(Refusal { tool, reason })) => {
                return Detection::Unsupported {
                    folder: folder.dir().to_path_buf(),
                    tool,
                    reason,
                };
            }
            Some(
                Recognition::Member { project, tool }
                | Recognition::Redirect {
                    location: project,
                    tool,
                },
            ) => return Detection::MemberOfProject { project, tool },
            None => {}
        }
        let here = self.matches_unrecognized(folder);
        let best = here.first().map(|m| m.confidence);
        if best >= Some(Confidence::Medium) {
            return decide(folder, here);
        }
        let ScanResult {
            candidates: below,
            refused,
        } = self.scan_candidates(folder);
        let strong: Vec<CandidateFolder> = below
            .iter()
            .filter(|c| c.best().confidence >= Confidence::Medium)
            .cloned()
            .collect();
        match best {
            Some(_) if strong.is_empty() && refused.is_empty() => decide(folder, here),
            Some(_) => {
                let mut candidate_folders = vec![CandidateFolder {
                    folder: folder.clone(),
                    relative: PathBuf::new(),
                    matches: here,
                }];
                candidate_folders.extend(strong);
                Detection::NotFound {
                    candidate_folders,
                    refused,
                }
            }
            None => Detection::NotFound {
                candidate_folders: if strong.is_empty() { below } else { strong },
                refused,
            },
        }
    }

    /// Folders up to [`MAX_SCAN_DEPTH`] levels below `root` (plus the
    /// [`CONVENTIONAL_PATHS`] below every folder at depth 0 to 2) that some
    /// adapter detects or the layout table refuses, sorted by relative path.
    /// Never descends into a recognized folder, never follows links, skips
    /// hidden folders and [`SKIPPED_DIRS`], and stops after
    /// [`MAX_SCAN_DIRS`] folders.
    pub fn scan_candidates(&self, root: &SourceFolder) -> ScanResult {
        let mut scan = Scan {
            registry: self,
            root,
            out: ScanResult::default(),
            seen: HashMap::new(),
            visited: 0,
        };
        scan.run();
        let mut out = scan.out;
        out.candidates.sort_by(|a, b| a.relative.cmp(&b.relative));
        out.refused.sort_by(|a, b| a.relative.cmp(&b.relative));
        out
    }
}

/// One candidate scan's state.
struct Scan<'a> {
    registry: &'a Registry,
    root: &'a SourceFolder,
    out: ScanResult,
    /// Canonical folders already classified, and whether to descend.
    seen: HashMap<PathBuf, bool>,
    visited: usize,
}

impl Scan<'_> {
    fn run(&mut self) {
        let mut level: Vec<PathBuf> = vec![self.root.dir().to_path_buf()];
        for depth in 0..MAX_SCAN_DEPTH {
            let mut next = Vec::new();
            for dir in &level {
                if depth <= PROBE_MAX_DEPTH {
                    for rel in CONVENTIONAL_PATHS {
                        if let Some(path) = real_subdir(dir, rel) {
                            if !self.tick() {
                                return;
                            }
                            self.visit(&path);
                        }
                    }
                }
                for child in child_dirs(dir) {
                    if !self.tick() {
                        return;
                    }
                    if self.visit(&child) {
                        next.push(child);
                    }
                }
            }
            level = next;
        }
    }

    /// Counts one visited folder; `false` once [`MAX_SCAN_DIRS`] is reached.
    fn tick(&mut self) -> bool {
        if self.visited >= MAX_SCAN_DIRS {
            tracing::warn!(limit = MAX_SCAN_DIRS, "candidate scan stopped at limit");
            return false;
        }
        self.visited += 1;
        true
    }

    /// Classifies one folder; returns whether the scan descends into it.
    fn visit(&mut self, path: &Path) -> bool {
        let Ok(sub) = SourceFolder::open_within(path, self.root) else {
            return true;
        };
        if let Some(&descend) = self.seen.get(sub.dir()) {
            return descend;
        }
        let descend = match recognize(&sub) {
            Some(Recognition::Supported { adapter_id, .. }) => {
                self.candidate(
                    sub.clone(),
                    vec![AdapterMatch {
                        adapter_id,
                        confidence: Confidence::High,
                    }],
                );
                false
            }
            Some(Recognition::Refused(Refusal { tool, reason })) => {
                self.out.refused.push(RefusedFolder {
                    folder: sub.dir().to_path_buf(),
                    relative: self.relative(&sub),
                    tool,
                    reason,
                });
                false
            }
            Some(Recognition::Redirect { location, .. }) => {
                self.seen.insert(sub.dir().to_path_buf(), false);
                self.visit(location.dir());
                false
            }
            Some(Recognition::Member { .. }) => false,
            None => {
                let matches = self.registry.matches_unrecognized(&sub);
                if !matches.is_empty() {
                    self.candidate(sub.clone(), matches);
                }
                true
            }
        };
        self.seen.insert(sub.dir().to_path_buf(), descend);
        descend
    }

    fn candidate(&mut self, folder: SourceFolder, matches: Vec<AdapterMatch>) {
        let relative = self.relative(&folder);
        self.out.candidates.push(CandidateFolder {
            folder,
            relative,
            matches,
        });
    }

    fn relative(&self, folder: &SourceFolder) -> PathBuf {
        folder
            .dir()
            .strip_prefix(self.root.dir())
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| folder.dir().to_path_buf())
    }
}

/// `dir/<rel...>` when every step is a real (non-link) folder.
fn real_subdir(dir: &Path, rel: &[&str]) -> Option<PathBuf> {
    let mut path = dir.to_path_buf();
    for part in rel {
        path.push(part);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return None;
        }
    }
    Some(path)
}

fn decide(folder: &SourceFolder, matches: Vec<AdapterMatch>) -> Detection {
    let Some(top) = matches.first().copied() else {
        return Detection::NotFound {
            candidate_folders: Vec::new(),
            refused: Vec::new(),
        };
    };
    let tied: Vec<AdapterMatch> = matches
        .into_iter()
        .filter(|m| m.confidence == top.confidence)
        .collect();
    if tied.len() == 1 {
        Detection::Detected {
            folder: folder.clone(),
            adapter_id: top.adapter_id,
            confidence: top.confidence,
        }
    } else {
        Detection::Ambiguous {
            folder: folder.clone(),
            candidates: tied,
        }
    }
}

/// Real (non-link) child folders worth scanning, sorted by name.
fn child_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = read
        .take(MAX_DIR_ENTRIES)
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()))
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_ref())
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}
