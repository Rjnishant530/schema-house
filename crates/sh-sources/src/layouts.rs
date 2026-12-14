//! The layout table: known migration tools, recognized before any adapter
//! reads a folder (KTD1 to KTD3).
//!
//! Each [`Tool`] is one row, matched in a fixed order from the most to the
//! least specific evidence: tool config files beside or above the folder,
//! content markers, file-name patterns, and last code-migration names. The
//! first matching row decides the folder. A row is either
//! [`LayoutStatus::Supported`] (read by that adapter) or
//! [`LayoutStatus::Refused`] (reported with the tool named, never read as
//! plain SQL). Plain SQL and dbmate only run on folders no row matches (R5).
//!
//! Recognition reads through [`SourceFolder`] only, looks at no more than
//! [`MAX_PROBED_FILES`] files of [`PREFIX_BYTES`] each, and never fails: an
//! unreadable, oversized or escaping file is simply no evidence.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::atlas::ATLAS_ID;
use crate::diesel::{self, DIESEL_ID, DIESEL_TOML, DieselConfig, MigrationsDir};
use crate::drizzle::DRIZZLE_ID;
use crate::flyway::FLYWAY_ID;
use crate::golang_migrate::{self, Direction, GOLANG_MIGRATE_ID};
use crate::goose::GOOSE_ID;
use crate::paths::{EntryKind, FolderEntry, MAX_PROJECT_FILE_BYTES, SourceFolder};
use crate::prisma::PRISMA_ID;

/// Bytes of a file read when looking for a content marker.
pub const PREFIX_BYTES: u64 = 64 * 1024;

/// Most files (or migration subfolders) looked into per marker.
pub const MAX_PROBED_FILES: usize = 16;

/// A migration tool SchemaHouse recognizes. The declaration order is the
/// match order of the layout table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tool {
    Sqitch,
    Liquibase,
    Prisma8,
    Drizzle,
    Prisma,
    Diesel,
    Atlas,
    Refinery,
    Flyway,
    Goose,
    GolangMigrate,
    SqlDelight,
    Rails,
    Django,
    Alembic,
    Laravel,
    EfCore,
    Ecto,
    JavaScript,
}

/// Why a refused row is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefusalClass {
    /// SQL migrations SchemaHouse has no adapter for yet.
    NotSupportedYet,
    /// Migrations written in a programming language; SchemaHouse never runs
    /// project code.
    CodeBased,
    /// A version of a tool whose earlier versions are (or will be) read.
    VersionNotSupported,
}

/// What SchemaHouse does with a folder in a row's layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayoutStatus {
    /// Read by the adapter with this id.
    Supported(&'static str),
    Refused(RefusalClass),
}

impl Tool {
    /// Stable name for the UI.
    pub fn display_name(self) -> &'static str {
        match self {
            Tool::Sqitch => "Sqitch",
            Tool::Liquibase => "Liquibase",
            Tool::Prisma8 => "Prisma 8",
            Tool::Drizzle => "Drizzle",
            Tool::Prisma => "Prisma",
            Tool::Diesel => "Diesel",
            Tool::Atlas => "Atlas",
            Tool::Refinery => "refinery",
            Tool::Flyway => "Flyway",
            Tool::Goose => "goose",
            Tool::GolangMigrate => "golang-migrate",
            Tool::SqlDelight => "SQLDelight",
            Tool::Rails => "Rails",
            Tool::Django => "Django",
            Tool::Alembic => "Alembic",
            Tool::Laravel => "Laravel",
            Tool::EfCore => "Entity Framework Core",
            Tool::Ecto => "Ecto",
            Tool::JavaScript => "JavaScript/TypeScript",
        }
    }

    /// The row's status. Adapter units flip their row to `Supported`.
    pub fn status(self) -> LayoutStatus {
        use LayoutStatus::*;
        use RefusalClass::*;
        match self {
            Tool::GolangMigrate => Supported(GOLANG_MIGRATE_ID),
            Tool::Goose => Supported(GOOSE_ID),
            Tool::Prisma => Supported(PRISMA_ID),
            Tool::Drizzle => Supported(DRIZZLE_ID),
            Tool::Flyway => Supported(FLYWAY_ID),
            Tool::Atlas => Supported(ATLAS_ID),
            Tool::Diesel => Supported(DIESEL_ID),
            Tool::Prisma8 => Refused(VersionNotSupported),
            Tool::Rails
            | Tool::Django
            | Tool::Alembic
            | Tool::Laravel
            | Tool::EfCore
            | Tool::Ecto
            | Tool::JavaScript => Refused(CodeBased),
            _ => Refused(NotSupportedYet),
        }
    }

    /// Tools whose migrations are one subfolder each; opening one of those
    /// subfolders offers the project folder instead.
    pub fn is_per_folder(self) -> bool {
        matches!(
            self,
            Tool::Prisma8 | Tool::Drizzle | Tool::Prisma | Tool::Diesel
        )
    }

    /// The sentence shown when a folder in this layout is refused.
    pub fn refusal_reason(self, class: RefusalClass) -> String {
        let t = self.display_name();
        match class {
            RefusalClass::NotSupportedYet => {
                format!("This is a {t} project. SchemaHouse can't read {t} migrations yet.")
            }
            RefusalClass::CodeBased => format!(
                "This is a {t} project. {t} migrations are code, which SchemaHouse doesn't run."
            ),
            RefusalClass::VersionNotSupported => format!(
                "This is a {t} project. SchemaHouse doesn't read migrations from this version yet."
            ),
        }
    }
}

/// A refused folder's tool and the reason shown to the developer. The
/// reason names files and keys, never values read from them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub tool: Tool,
    pub reason: String,
}

/// What the layout table says about a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recognition {
    /// A supported row matched: read the folder with `adapter_id`.
    Supported {
        tool: Tool,
        adapter_id: &'static str,
    },
    /// A refused row matched, or a supported row's layout is one this
    /// version cannot read faithfully (R4, R6).
    Refused(Refusal),
    /// The folder is one migration of a per-folder project (Prisma, Drizzle,
    /// Diesel); `project` is the folder to open instead.
    Member { project: SourceFolder, tool: Tool },
    /// The folder holds the tool's config, which keeps the migrations in
    /// `location` (Flyway `locations`).
    Redirect { location: SourceFolder, tool: Tool },
}

impl Recognition {
    fn matched(tool: Tool) -> Self {
        match tool.status() {
            LayoutStatus::Supported(adapter_id) => Recognition::Supported { tool, adapter_id },
            LayoutStatus::Refused(class) => Recognition::Refused(Refusal {
                tool,
                reason: tool.refusal_reason(class),
            }),
        }
    }

    fn refused(tool: Tool, reason: String) -> Self {
        Recognition::Refused(Refusal { tool, reason })
    }
}

/// Runs the layout table on `folder`: its own layout first, then whether it
/// is one migration of a per-folder project. `None` means no known tool, so
/// plain SQL and dbmate decide as before (R5).
pub fn recognize(folder: &SourceFolder) -> Option<Recognition> {
    rows(folder).or_else(|| member(folder))
}

/// The direct children of a folder, split into files and real folders.
struct View<'a> {
    folder: &'a SourceFolder,
    files: Vec<FolderEntry>,
    dirs: Vec<FolderEntry>,
}

impl<'a> View<'a> {
    fn new(folder: &'a SourceFolder) -> Option<Self> {
        let entries = folder.entries().ok()?;
        let (dirs, files) = entries
            .into_iter()
            .filter(|e| {
                matches!(
                    e.kind,
                    EntryKind::File | EntryKind::Symlink | EntryKind::Dir
                )
            })
            .partition(|e| e.kind == EntryKind::Dir);
        Some(View {
            folder,
            files,
            dirs,
        })
    }

    fn has_file(&self, name: &str) -> bool {
        self.files.iter().any(|e| e.name == name)
    }

    fn has_dir(&self, name: &str) -> bool {
        self.dirs.iter().any(|e| e.name == name)
    }

    fn file_named(&self, pred: impl Fn(&str) -> bool) -> Option<&FolderEntry> {
        self.files.iter().find(|e| pred(&e.name))
    }

    /// The child folder `name`, opened with this folder's bound.
    fn child(&self, name: &str) -> Option<SourceFolder> {
        let entry = self.dirs.iter().find(|e| e.name == name)?;
        SourceFolder::open_within(&entry.path, self.folder).ok()
    }

    /// Whether some content marker appears in one of the first
    /// [`MAX_PROBED_FILES`] files `pick` selects.
    fn any_prefix(&self, pick: impl Fn(&str) -> bool, test: impl Fn(&str) -> bool) -> bool {
        self.files
            .iter()
            .filter(|e| pick(&e.name))
            .take(MAX_PROBED_FILES)
            .filter_map(|e| read_prefix(self.folder, &e.path))
            .any(|text| test(sh_model::strip_bom(&text)))
    }
}

/// What the migration-shaped subfolders (`<version>_<name>/`) hold.
#[derive(Default)]
struct Subfolders {
    any_migration_sql: bool,
    any_snapshot_json: bool,
    /// One subfolder holds both `migration.sql` and `snapshot.json`.
    drizzle_pair: bool,
    any_up_sql: bool,
    any_prisma8_file: bool,
    count: usize,
}

impl Subfolders {
    fn of(view: &View) -> Self {
        let mut out = Subfolders::default();
        for dir in view
            .dirs
            .iter()
            .filter(|d| is_member_name(&d.name))
            .take(MAX_PROBED_FILES)
        {
            out.count += 1;
            let Some(names) = SourceFolder::open_within(&dir.path, view.folder)
                .ok()
                .and_then(|sub| sub.entries().ok())
            else {
                continue;
            };
            let has = |n: &str| {
                names
                    .iter()
                    .any(|e| e.name == n && matches!(e.kind, EntryKind::File | EntryKind::Symlink))
            };
            let (sql, snapshot) = (has("migration.sql"), has("snapshot.json"));
            out.any_migration_sql |= sql;
            out.any_snapshot_json |= snapshot;
            out.drizzle_pair |= sql && snapshot;
            out.any_up_sql |= has("up.sql");
            out.any_prisma8_file |= has("migration.ts") || has("ops.json");
        }
        out
    }
}

/// The rows, in table order, on the folder itself.
fn rows(folder: &SourceFolder) -> Option<Recognition> {
    let view = View::new(folder)?;
    let sub = Subfolders::of(&view);
    let row = |tool: Tool, hit: bool| hit.then(|| Recognition::matched(tool));

    row(Tool::Sqitch, is_sqitch(&view))
        .or_else(|| row(Tool::Liquibase, is_liquibase(&view)))
        .or_else(|| row(Tool::Prisma8, sub.any_prisma8_file))
        .or_else(|| row(Tool::Drizzle, is_drizzle(&view, &sub)))
        .or_else(|| row(Tool::Prisma, is_prisma(&view, &sub)))
        .or_else(|| diesel(&view, &sub))
        .or_else(|| row(Tool::Atlas, view.has_file("atlas.sum")))
        .or_else(|| row(Tool::Refinery, is_refinery(&view)))
        .or_else(|| flyway(&view))
        .or_else(|| goose(&view))
        .or_else(|| row(Tool::GolangMigrate, is_golang_migrate(&view)))
        .or_else(|| row(Tool::SqlDelight, view.file_named(is_sqm).is_some()))
        .or_else(|| code_based(&view).map(Recognition::matched))
}

/// The opened folder is `<version>_<name>/` holding a per-folder tool's
/// migration file, and its parent (inside the bound) is that tool's project.
fn member(folder: &SourceFolder) -> Option<Recognition> {
    let name = folder.dir().file_name()?.to_str()?;
    if !is_member_name(name) {
        return None;
    }
    let view = View::new(folder)?;
    const INNER: [&str; 5] = [
        "migration.sql",
        "up.sql",
        "snapshot.json",
        "migration.ts",
        "ops.json",
    ];
    if !INNER.iter().any(|n| view.has_file(n)) {
        return None;
    }
    let parent = parent_within(folder)?;
    let tool = match rows(&parent)? {
        Recognition::Supported { tool, .. } | Recognition::Refused(Refusal { tool, .. }) => tool,
        Recognition::Member { .. } | Recognition::Redirect { .. } => return None,
    };
    tool.is_per_folder().then_some(Recognition::Member {
        project: parent,
        tool,
    })
}

/// The parent folder when it is still inside the bound.
fn parent_within(folder: &SourceFolder) -> Option<SourceFolder> {
    let parent = folder.dir().parent()?;
    if !parent.starts_with(folder.bound()) {
        return None;
    }
    SourceFolder::open_within(parent, folder).ok()
}

// ------------------------------------------------------------------ rows

fn is_sqitch(view: &View) -> bool {
    if view.has_file("sqitch.plan") || view.has_file("sqitch.conf") {
        return true;
    }
    let name = view.folder.dir().file_name().and_then(|n| n.to_str());
    matches!(name, Some("deploy" | "revert" | "verify"))
        && parent_within(view.folder)
            .and_then(|p| p.entries().ok())
            .is_some_and(|e| e.iter().any(|e| e.name == "sqitch.plan"))
}

fn is_liquibase(view: &View) -> bool {
    let changelog = view.file_named(|name| {
        let lower = name.to_ascii_lowercase();
        (lower.starts_with("db.changelog") || lower.starts_with("changelog"))
            && ["xml", "yaml", "yml", "json"]
                .iter()
                .any(|ext| has_extension(&lower, ext))
    });
    changelog.is_some()
        || view.any_prefix(
            |name| has_extension(name, "sql"),
            |text| {
                let first = text.lines().next().unwrap_or("").trim();
                first.strip_prefix("--").is_some_and(|rest| {
                    rest.trim_start()
                        .to_ascii_lowercase()
                        .starts_with("liquibase formatted")
                })
            },
        )
}

fn is_drizzle(view: &View, sub: &Subfolders) -> bool {
    sub.drizzle_pair
        || view
            .child("meta")
            .and_then(|meta| meta.entries().ok())
            .is_some_and(|e| e.iter().any(|e| e.name == "_journal.json"))
}

fn is_prisma(view: &View, sub: &Subfolders) -> bool {
    view.has_file("migration_lock.toml") || (sub.any_migration_sql && !sub.any_snapshot_json)
}

/// Diesel: `<version>_<name>/up.sql` subfolders, or the folder the
/// nearest `diesel.toml` names in `[migrations_directory] dir` (default
/// `migrations`). A `dir` outside the repository refuses both the folder
/// holding `diesel.toml` and a Diesel-shaped folder below it, naming the
/// key: SchemaHouse never reads the folder Diesel would use there.
fn diesel(view: &View, sub: &Subfolders) -> Option<Recognition> {
    let holds_config = view.has_file(DIESEL_TOML);
    // Only worth an upward search for a config or migration-shaped folders.
    if !holds_config && sub.count == 0 {
        return None;
    }
    let config = diesel::diesel_config(view.folder);
    if let Some(DieselConfig {
        dir: MigrationsDir::Outside,
        ..
    }) = &config
        && (holds_config || sub.any_up_sql)
    {
        return Some(Recognition::refused(Tool::Diesel, diesel::outside_reason()));
    }
    let named = sub.count > 0
        && matches!(&config, Some(DieselConfig { dir: MigrationsDir::At(dir), .. })
            if dir == view.folder.dir());
    (sub.any_up_sql || named).then(|| Recognition::matched(Tool::Diesel))
}

/// refinery uses Flyway-like names; it is refused only with positive
/// evidence (KTD3): a `refinery.toml`, or a `Cargo.toml` up to the bound
/// naming a `refinery` dependency.
fn is_refinery(view: &View) -> bool {
    if view.file_named(is_versioned_name).is_none() {
        return false;
    }
    let folder = view.folder;
    if !folder.find_upward(|n| n == "refinery.toml").is_empty() {
        return true;
    }
    folder
        .find_upward(|n| n == "Cargo.toml")
        .iter()
        .filter_map(|path| read_toml(folder, path))
        .any(|manifest| names_refinery(&manifest))
}

fn names_refinery(manifest: &toml::Table) -> bool {
    fn deps(t: &toml::Table) -> bool {
        ["dependencies", "dev-dependencies", "build-dependencies"]
            .iter()
            .filter_map(|k| t.get(*k).and_then(|v| v.as_table()))
            .any(|d| d.keys().any(|k| k.starts_with("refinery")))
    }
    let workspace = manifest
        .get("workspace")
        .and_then(|w| w.as_table())
        .is_some_and(deps);
    let targets = manifest
        .get("target")
        .and_then(|t| t.as_table())
        .is_some_and(|t| t.values().filter_map(|v| v.as_table()).any(deps));
    deps(manifest) || workspace || targets
}

/// Flyway: the folder is the single location a `flyway.toml` or
/// `flyway.conf` at or above it names; the config's own folder redirects to
/// that location; and, with no config above, `V`/`B`/`U`/`R__` names.
fn flyway(view: &View) -> Option<Recognition> {
    let folder = view.folder;
    let wanted = view.has_file("flyway.toml")
        || view.has_file("flyway.conf")
        || view.file_named(|n| has_extension(n, "sql")).is_some();
    if wanted && let Some((config_dir, target)) = flyway_config(folder) {
        let here = config_dir == folder.dir();
        return match target {
            FlywayTarget::One(location) if location.dir() == folder.dir() => {
                Some(Recognition::matched(Tool::Flyway))
            }
            FlywayTarget::One(location) if here => Some(Recognition::Redirect {
                location,
                tool: Tool::Flyway,
            }),
            FlywayTarget::Refused { reason, locations }
                if here || locations.iter().any(|l| l == folder.dir()) =>
            {
                Some(Recognition::refused(Tool::Flyway, reason))
            }
            // A sibling of the configured location: not Flyway through
            // this marker, and the file-name rule no longer applies.
            _ => None,
        };
    }
    view.file_named(is_flyway_name)
        .map(|_| Recognition::matched(Tool::Flyway))
}

/// The nearest Flyway CLI config at or above `folder`: `flyway.toml`, else
/// `flyway.conf`, in the nearest folder holding either.
pub(crate) fn flyway_config_file(folder: &SourceFolder) -> Option<PathBuf> {
    let configs = folder.find_upward(|n| n == "flyway.toml" || n == "flyway.conf");
    let nearest = configs.first()?.parent()?.to_path_buf();
    configs
        .into_iter()
        .filter(|p| p.parent() == Some(nearest.as_path()))
        .max_by_key(|p| p.file_name().is_some_and(|n| n == "flyway.toml"))
}

enum FlywayTarget {
    One(SourceFolder),
    Refused {
        reason: String,
        locations: Vec<PathBuf>,
    },
}

/// The nearest Flyway CLI config at or above `folder` (preferring
/// `flyway.toml` over `flyway.conf` in one folder) and where it keeps the
/// migrations. `None` when there is no readable config, or its single
/// location does not exist.
fn flyway_config(folder: &SourceFolder) -> Option<(PathBuf, FlywayTarget)> {
    let config = flyway_config_file(folder)?;
    let nearest = config.parent()?.to_path_buf();
    let file = config.file_name()?.to_string_lossy().into_owned();
    let text = folder
        .read_repo_file(&config, MAX_PROJECT_FILE_BYTES)
        .ok()?;
    let locations = if file == "flyway.toml" {
        let table: toml::Table = text.parse().ok()?;
        match table.get("flyway").and_then(|f| f.get("locations")) {
            None => None,
            Some(toml::Value::String(s)) => Some(split_locations(s)),
            Some(toml::Value::Array(items)) => Some(
                items
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .collect(),
            ),
            Some(_) => return None,
        }
    } else {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| k.trim() == "flyway.locations")
            .map(|(_, v)| split_locations(v))
    }
    .unwrap_or_else(|| vec!["filesystem:sql".to_string()]);

    let refuse = |why: &str, locations: Vec<PathBuf>| FlywayTarget::Refused {
        reason: format!(
            "This is a Flyway project. {file} sets `locations` to {why}, which SchemaHouse can't read yet."
        ),
        locations,
    };
    let resolved: Vec<Result<PathBuf, &str>> = locations
        .iter()
        .map(|l| flyway_location(folder, &nearest, l))
        .collect();
    let found: Vec<PathBuf> = resolved
        .iter()
        .filter_map(|r| r.as_ref().ok())
        .filter_map(|p| folder.resolve_in_repo(p).ok())
        .collect();
    let target = match resolved.as_slice() {
        [] => return None,
        [Ok(path)] => match folder.resolve_in_repo(path) {
            Ok(real) if real.is_dir() => {
                FlywayTarget::One(SourceFolder::open_within(&real, folder).ok()?)
            }
            Err(crate::AdapterError::OutsideFolder { .. }) => {
                refuse("a folder outside the repository", Vec::new())
            }
            _ => return None,
        },
        [Err(why)] => refuse(why, found),
        _ => refuse("more than one migrations folder", found),
    };
    Some((nearest, target))
}

fn split_locations(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// One `locations` entry as a path: `filesystem:` relative to the config,
/// `classpath:` (Flyway's default prefix) under `src/main/resources`.
fn flyway_location(
    folder: &SourceFolder,
    config_dir: &Path,
    location: &str,
) -> Result<PathBuf, &'static str> {
    if let Some(path) = location.strip_prefix("filesystem:") {
        return Ok(config_dir.join(path.trim()));
    }
    let classpath = location.strip_prefix("classpath:").unwrap_or(location);
    if classpath.contains(':') && !location.starts_with("classpath:") {
        return Err("a location type other than a folder");
    }
    let path = config_dir
        .join("src")
        .join("main")
        .join("resources")
        .join(classpath.trim().trim_start_matches('/'));
    if folder.resolve_in_repo(&path).is_ok_and(|p| p.is_dir()) {
        Ok(path)
    } else {
        Err("a classpath location with no matching resources folder")
    }
}

/// goose: `-- +goose Up` in a numbered `.sql` file. A Go migration next to
/// the SQL files makes the whole folder unreadable (R4).
fn goose(view: &View) -> Option<Recognition> {
    if !goose_marked(view) {
        return None;
    }
    if let Some(code) =
        view.file_named(|n| n.starts_with(|c: char| c.is_ascii_digit()) && has_extension(n, "go"))
    {
        return Some(Recognition::refused(
            Tool::Goose,
            format!(
                "This is a goose project with the Go migration {}. goose would run it too, \
                 and SchemaHouse doesn't run code, so it can't build this folder.",
                code.name
            ),
        ));
    }
    Some(Recognition::matched(Tool::Goose))
}

/// Whether one of the probed numbered `.sql` files holds `-- +goose Up`.
fn goose_marked(view: &View) -> bool {
    view.any_prefix(
        |name| name.starts_with(|c: char| c.is_ascii_digit()) && has_extension(name, "sql"),
        |text| {
            text.lines().any(|l| {
                l.trim()
                    .strip_prefix("-- +goose")
                    .is_some_and(|rest| rest.trim_start().to_ascii_lowercase().starts_with("up"))
            })
        },
    )
}

/// The goose row's marker on `folder` (the goose adapter's `detect`).
pub(crate) fn is_goose_folder(folder: &SourceFolder) -> bool {
    View::new(folder).is_some_and(|view| goose_marked(&view))
}

/// An up file in golang-migrate's naming (any extension, so a folder for a
/// non-SQL database is refused by the adapter, naming the file), or a
/// differently cased `.up.sql` name.
fn is_golang_migrate(view: &View) -> bool {
    view.file_named(|name| {
        golang_migrate::parse_name(name).is_some_and(|m| m.direction == Direction::Up)
            || (name.starts_with(|c: char| c.is_ascii_digit())
                && name.contains('_')
                && name.to_ascii_lowercase().ends_with(".up.sql"))
    })
    .is_some()
}

fn code_based(view: &View) -> Option<Tool> {
    let any = |pred: fn(&str) -> bool| view.file_named(pred).is_some();
    if any(|n| digits_then(n, &[14]) && has_extension(n, "rb")) {
        return Some(Tool::Rails);
    }
    if view.has_file("__init__.py") && any(|n| digits_then(n, &[4]) && has_extension(n, "py")) {
        return Some(Tool::Django);
    }
    if view.has_file("alembic.ini") || (view.has_file("env.py") && view.has_dir("versions")) {
        return Some(Tool::Alembic);
    }
    if any(|n| digits_then(n, &[4, 2, 2, 6]) && has_extension(n, "php")) {
        return Some(Tool::Laravel);
    }
    if any(|n| n.ends_with("ModelSnapshot.cs")) {
        return Some(Tool::EfCore);
    }
    if any(|n| n.starts_with(|c: char| c.is_ascii_digit()) && has_extension(n, "exs")) {
        return Some(Tool::Ecto);
    }
    if any(|n| {
        n.starts_with(|c: char| c.is_ascii_digit())
            && ["js", "mjs", "cjs", "ts", "mts", "cts"]
                .iter()
                .any(|ext| has_extension(n, ext))
    }) {
        return Some(Tool::JavaScript);
    }
    None
}

// --------------------------------------------------------------- helpers

/// `<version>_<name>`: a leading ASCII digit and an underscore.
fn is_member_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_digit()) && name.contains('_')
}

/// `V<digit>...__` or `U<digit>...__` `.sql` names (Flyway, refinery).
fn is_versioned_name(name: &str) -> bool {
    prefixed_version(name, &['V', 'U'])
}

/// Flyway's default script names: `V`, `B`, `U` with a version, or `R__`.
fn is_flyway_name(name: &str) -> bool {
    has_extension(name, "sql")
        && (name.starts_with("R__") || prefixed_version(name, &['V', 'B', 'U']))
}

fn prefixed_version(name: &str, prefixes: &[char]) -> bool {
    let mut chars = name.chars();
    let (Some(p), Some(d)) = (chars.next(), chars.next()) else {
        return false;
    };
    prefixes.contains(&p) && d.is_ascii_digit() && name.contains("__") && has_extension(name, "sql")
}

fn is_sqm(name: &str) -> bool {
    has_extension(name, "sqm")
}

/// Runs of exactly these many ASCII digits separated by `_`, then `_` and a
/// name (`20240101000000_x`, `2024_01_01_000000_x`).
fn digits_then(name: &str, runs: &[usize]) -> bool {
    let mut rest = name;
    for &len in runs {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits != len || rest.as_bytes().get(len) != Some(&b'_') {
            return false;
        }
        rest = &rest[len + 1..];
    }
    !rest.is_empty()
}

/// Whether `name` has a non-empty stem and the extension `ext` (ASCII
/// case-insensitive).
pub(crate) fn has_extension(name: &str, ext: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(stem, e)| !stem.is_empty() && e.eq_ignore_ascii_case(ext))
}

fn read_toml(folder: &SourceFolder, path: &Path) -> Option<toml::Table> {
    folder
        .read_repo_file(path, MAX_PROJECT_FILE_BYTES)
        .ok()?
        .parse()
        .ok()
}

/// The first [`PREFIX_BYTES`] of a file inside the folder (lossy UTF-8), or
/// `None` when it cannot be read or leaves the folder.
pub(crate) fn read_prefix(folder: &SourceFolder, path: &Path) -> Option<String> {
    let real = folder.resolve_inside(path).ok()?;
    let file = File::open(real).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    file.take(PREFIX_BYTES).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_patterns() {
        assert!(digits_then("20240101000000_create_users.rb", &[14]));
        assert!(!digits_then("2024010100000_x.rb", &[14]));
        assert!(digits_then(
            "2024_01_01_000000_create_users_table.php",
            &[4, 2, 2, 6]
        ));
        assert!(!digits_then("2024_01_01_000000_", &[4, 2, 2, 6]));
        assert!(is_flyway_name("V1__init.sql"));
        assert!(is_flyway_name("V1_1__init.sql"));
        assert!(is_flyway_name("B2__base.sql"));
        assert!(is_flyway_name("U1__init.sql"));
        assert!(is_flyway_name("R__views.sql"));
        assert!(!is_flyway_name("V__x.sql"));
        assert!(!is_flyway_name("Vendor__x.sql"));
        assert!(!is_flyway_name("V1_init.sql"));
        assert!(!is_flyway_name("V1__init.java"));
        assert!(is_member_name("20240101120000_init"));
        assert!(is_member_name("2024-01-01-000000_create_users"));
        assert!(!is_member_name("meta"));
        assert!(!is_member_name("2024"));
    }

    #[test]
    fn refinery_dependency_keys() {
        let m: toml::Table = "[dependencies]\nrefinery = \"0.8\"\n".parse().unwrap();
        assert!(names_refinery(&m));
        let m: toml::Table = "[workspace.dependencies]\nrefinery-core = \"0.8\"\n"
            .parse()
            .unwrap();
        assert!(names_refinery(&m));
        let m: toml::Table = "[target.'cfg(unix)'.dependencies]\nrefinery = \"0.8\"\n"
            .parse()
            .unwrap();
        assert!(names_refinery(&m));
        let m: toml::Table = "[dependencies]\nserde = \"1\"\n".parse().unwrap();
        assert!(!names_refinery(&m));
    }
}
