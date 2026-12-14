//! U11 watcher: debounced, filtered, grouped events; self-writes dropped.
//! Timing-tolerant: a short quiet window (300 ms) and generous deadlines,
//! polling the channel rather than sleeping fixed amounts.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use common::*;
use sh_model::{DiagramDoc, TableLayout};
use sh_project::{Project, ProjectWatcher, TrustPrefs, WatchConfig, WatchEvent, watch_channel};

const QUIET: Duration = Duration::from_millis(300);
/// How long to wait for the first event.
const FIRST: Duration = Duration::from_secs(20);
/// After the first event (or to show there is none), how long to keep
/// listening.
const TAIL: Duration = Duration::from_millis(2500);

fn start(p: &TempProject) -> (Project, ProjectWatcher, Receiver<WatchEvent>) {
    let o = p.open(&TrustPrefs::new());
    let (w, rx) = watch_channel(
        &o.project,
        Arc::new(registry()),
        WatchConfig { quiet: QUIET },
    )
    .unwrap();
    // Let the platform watcher settle before touching files.
    std::thread::sleep(Duration::from_millis(300));
    (o.project, w, rx)
}

/// Every event until `TAIL` after the first one (or none within `wait`).
fn collect(rx: &Receiver<WatchEvent>, wait: Duration) -> Vec<WatchEvent> {
    let mut out = Vec::new();
    let mut deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return out;
        }
        match rx.recv_timeout(left) {
            Ok(e) => {
                if out.is_empty() {
                    deadline = Instant::now() + TAIL;
                }
                out.push(e);
            }
            Err(_) => return out,
        }
    }
}

fn project() -> TempProject {
    TempProject::with_files(&[(
        "db/migrations/20240101000000_init.sql",
        &mig("CREATE TABLE a (id int);"),
    )])
}

fn migration_paths(events: &[WatchEvent]) -> Vec<Vec<PathBuf>> {
    events
        .iter()
        .filter_map(|e| match e {
            WatchEvent::MigrationsChanged { paths } => Some(paths.clone()),
            _ => None,
        })
        .collect()
}

fn names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn adding_one_migration_reports_it() {
    let p = project();
    let (_project, _w, rx) = start(&p);
    p.add_migration("20240201000000_more.sql", "CREATE TABLE b (id int);");
    let events = collect(&rx, FIRST);
    let groups = migration_paths(&events);
    assert_eq!(groups.len(), 1, "{events:?}");
    assert_eq!(names(&groups[0]), ["20240201000000_more.sql"]);
}

#[test]
fn a_burst_of_three_files_yields_one_event() {
    let p = project();
    let (_project, _w, rx) = start(&p);
    for i in 1..=3 {
        p.add_migration(&format!("2024020{i}000000_m{i}.sql"), "SELECT 1;");
        std::thread::sleep(Duration::from_millis(20));
    }
    let events = collect(&rx, FIRST);
    let groups = migration_paths(&events);
    assert_eq!(groups.len(), 1, "{events:?}");
    assert_eq!(
        names(&groups[0]),
        [
            "20240201000000_m1.sql",
            "20240202000000_m2.sql",
            "20240203000000_m3.sql"
        ]
    );
}

#[test]
fn own_save_does_not_come_back_but_an_external_rewrite_does() {
    let p = project();
    let (project, _w, rx) = start(&p);
    let mut doc = DiagramDoc::new("dbmate", Some(pg()));
    doc.tables.insert(qn("", "a"), TableLayout::at(1, 2));
    project.save_diagram(&doc).unwrap();
    doc.tables.insert(qn("", "a"), TableLayout::at(3, 4));
    project.save_diagram(&doc).unwrap();
    let events = collect(&rx, Duration::from_secs(3));
    assert!(
        !events.contains(&WatchEvent::DiagramFileChanged),
        "own save came back: {events:?}"
    );

    // Another tool writes different content (CRLF, like a Windows editor).
    doc.tables.insert(qn("", "a"), TableLayout::at(50, 60));
    std::fs::write(
        p.migrations().join("schemahouse.toml"),
        doc.to_toml_string().replace('\n', "\r\n"),
    )
    .unwrap();
    let events = collect(&rx, FIRST);
    assert!(
        events.contains(&WatchEvent::DiagramFileChanged),
        "{events:?}"
    );
    assert!(migration_paths(&events).is_empty(), "{events:?}");
    let reloaded = project.files().load_diagram().into_loaded().unwrap();
    assert_eq!(reloaded, doc);
}

#[test]
fn an_external_snapshot_change_is_reported() {
    let p = project();
    let (_project, _w, rx) = start(&p);
    std::fs::write(p.migrations().join("schemahouse.snapshot.json"), "{}\n").unwrap();
    let events = collect(&rx, FIRST);
    assert!(
        events.contains(&WatchEvent::SnapshotFileChanged),
        "{events:?}"
    );
}

#[test]
fn editor_swap_files_and_non_migration_files_trigger_nothing() {
    let p = project();
    let (_project, _w, rx) = start(&p);
    let dir = p.migrations();
    for junk in [
        ".20240101000000_init.sql.swp",
        "20240101000000_init.sql~",
        "#20240101000000_init.sql#",
        "4913",
        "notes.txt",
        "README.md",
        "20240301000000_x.sql.tmp",
        "20240301000000_x.sql___jb_tmp___",
        "init.sql",
        "schemahouse.toml.conflict-1",
    ] {
        std::fs::write(dir.join(junk), "x").unwrap();
    }
    std::fs::create_dir(dir.join("20240401000000_dir.sql")).unwrap();
    let events = collect(&rx, Duration::from_secs(3));
    assert!(events.is_empty(), "{events:?}");

    // The watcher is alive: a real migration is still reported, alone.
    p.add_migration("20240501000000_real.sql", "SELECT 1;");
    let events = collect(&rx, FIRST);
    let groups = migration_paths(&events);
    assert_eq!(groups.len(), 1, "{events:?}");
    assert_eq!(names(&groups[0]), ["20240501000000_real.sql"]);
}

#[test]
fn removing_and_editing_migrations_are_reported() {
    let p = project();
    let (_project, _w, rx) = start(&p);
    let file = p.migrations().join("20240101000000_init.sql");
    std::fs::write(&file, mig("CREATE TABLE a (id bigint);")).unwrap();
    let events = collect(&rx, FIRST);
    assert_eq!(migration_paths(&events).len(), 1, "{events:?}");

    std::fs::remove_file(&file).unwrap();
    let events = collect(&rx, FIRST);
    let groups = migration_paths(&events);
    assert_eq!(groups.len(), 1, "{events:?}");
    assert_eq!(names(&groups[0]), ["20240101000000_init.sql"]);
}

#[test]
fn dropping_the_watcher_stops_it() {
    let p = project();
    let (_project, w, rx) = start(&p);
    drop(w);
    p.add_migration("20240201000000_more.sql", "SELECT 1;");
    // The sender side is gone: the channel disconnects with no events.
    assert!(collect(&rx, Duration::from_secs(1)).is_empty());
}

// ------------------------------------------------------------ U2 watch depth and context files

/// A one-folder-per-migration format (`<name>/migration.sql`, like Prisma)
/// with one context file, `<repo>/tool.toml`.
struct PerFolder;

impl sh_sources::MigrationAdapter for PerFolder {
    fn id(&self) -> &'static str {
        "per-folder"
    }
    fn display_name(&self) -> &'static str {
        "Per-folder test format"
    }
    fn detect(&self, _folder: &sh_sources::SourceFolder) -> sh_sources::Confidence {
        sh_sources::Confidence::High
    }
    fn units(
        &self,
        _folder: &sh_sources::SourceFolder,
    ) -> Result<Vec<sh_sources::MigrationUnit>, sh_sources::AdapterError> {
        Ok(Vec::new())
    }
    fn dialect_hints(&self, _folder: &sh_sources::SourceFolder) -> sh_sources::DialectHints {
        sh_sources::DialectHints::default()
    }
    fn sidecar_location(&self, _folder: &sh_sources::SourceFolder) -> sh_sources::SidecarLocation {
        sh_sources::SidecarLocation::Folder
    }
    fn is_migration_file(&self, path: &std::path::Path) -> bool {
        path.file_name().is_some_and(|n| n == "migration.sql")
    }
    fn schema_dump(
        &self,
        _folder: &sh_sources::SourceFolder,
    ) -> Result<Option<sh_sources::SchemaDump>, sh_sources::AdapterError> {
        Ok(None)
    }
    fn context_files(
        &self,
        folder: &sh_sources::SourceFolder,
    ) -> Result<Vec<PathBuf>, sh_sources::AdapterError> {
        Ok(vec![folder.bound().join("tool.toml")])
    }
    fn watch_mode(&self) -> sh_sources::WatchMode {
        sh_sources::WatchMode::Recursive
    }
}

fn start_per_folder(p: &TempProject) -> (ProjectWatcher, Receiver<WatchEvent>) {
    let registry = sh_sources::Registry::new().with(PerFolder);
    let folder =
        sh_sources::SourceFolder::open_with_home(&p.migrations(), Some(p.tmp.path())).unwrap();
    let project = Project::new(folder, "per-folder", &registry).unwrap();
    let (w, rx) =
        watch_channel(&project, Arc::new(registry), WatchConfig { quiet: QUIET }).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    (w, rx)
}

fn per_folder_project() -> TempProject {
    TempProject::with_files(&[
        (
            "db/migrations/20240101000000_init/migration.sql",
            "CREATE TABLE a (id int);\n",
        ),
        ("tool.toml", "[placeholders]\nschema = \"app\"\n"),
        ("README.md", "hello\n"),
    ])
}

#[test]
fn a_migration_in_a_new_subfolder_is_reported_once_for_recursive_adapters() {
    let p = per_folder_project();
    let (_w, rx) = start_per_folder(&p);
    let sub = p.migrations().join("20250102030405_orders");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("migration.sql"), "CREATE TABLE b (id int);\n").unwrap();
    // Other files in a subfolder are not migrations.
    std::fs::write(sub.join("notes.txt"), "x\n").unwrap();
    let events = collect(&rx, FIRST);
    let migs = migration_paths(&events);
    assert_eq!(migs.len(), 1, "{events:?}");
    assert_eq!(names(&migs[0]), ["migration.sql"]);
    assert!(
        migs[0][0].ends_with("20250102030405_orders/migration.sql"),
        "{:?}",
        migs[0]
    );
}

#[test]
fn editing_a_context_file_is_reported_and_unrelated_files_beside_it_are_not() {
    let p = per_folder_project();
    let (_w, rx) = start_per_folder(&p);
    std::fs::write(p.root().join("README.md"), "changed\n").unwrap();
    std::fs::write(p.root().join("other.toml"), "x = 1\n").unwrap();
    assert_eq!(
        collect(&rx, TAIL * 2),
        [],
        "unrelated files trigger nothing"
    );

    std::fs::write(
        p.root().join("tool.toml"),
        "[placeholders]\nschema = \"other\"\n",
    )
    .unwrap();
    let events = collect(&rx, FIRST);
    let migs = migration_paths(&events);
    assert_eq!(migs.len(), 1, "{events:?}");
    assert_eq!(names(&migs[0]), ["tool.toml"]);
}

#[test]
fn plain_sql_and_dbmate_still_ignore_subfolders() {
    let p = project();
    let (_project, _w, rx) = start(&p);
    let sub = p.migrations().join("nested");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        sub.join("20240301000000_x.sql"),
        mig("CREATE TABLE x (id int);"),
    )
    .unwrap();
    assert_eq!(
        migration_paths(&collect(&rx, TAIL * 2)),
        Vec::<Vec<PathBuf>>::new()
    );
}

// ------------------------------------------------------------ U6 Prisma

#[test]
fn a_new_prisma_migration_folder_is_reported_once() {
    let p = TempProject::with_files(&[
        (
            "db/migrations/migration_lock.toml",
            "provider = \"postgresql\"\n",
        ),
        (
            "db/migrations/20240101000000_init/migration.sql",
            "CREATE TABLE a (id int);\n",
        ),
    ]);
    let (project, _w, rx) = start(&p);
    assert_eq!(project.adapter_id(), "prisma");
    // What `prisma migrate dev` writes: a new folder, then its migration.
    let sub = p.migrations().join("20250102030405_orders");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("migration.sql"), "CREATE TABLE b (id int);\n").unwrap();
    let events = collect(&rx, FIRST);
    let migs = migration_paths(&events);
    assert_eq!(migs.len(), 1, "{events:?}");
    assert_eq!(names(&migs[0]), ["migration.sql"]);
    assert!(
        migs[0][0].ends_with("20250102030405_orders/migration.sql"),
        "{:?}",
        migs[0]
    );
}

// ------------------------------------------------------------ U7 Drizzle

#[test]
fn a_new_drizzle_v1_migration_folder_is_reported_once() {
    let p = TempProject::with_files(&[
        (
            "db/migrations/20250101120000_init/migration.sql",
            "CREATE TABLE a (id int);\n",
        ),
        (
            "db/migrations/20250101120000_init/snapshot.json",
            "{\"dialect\":\"postgresql\"}\n",
        ),
    ]);
    let (project, _w, rx) = start(&p);
    assert_eq!(project.adapter_id(), "drizzle");
    // What `drizzle-kit generate` writes: a new folder with its migration
    // and snapshot. Only the migration is a migration file.
    let sub = p.migrations().join("20250102030405_orders");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("migration.sql"), "CREATE TABLE b (id int);\n").unwrap();
    std::fs::write(sub.join("snapshot.json"), "{\"dialect\":\"postgresql\"}\n").unwrap();
    let events = collect(&rx, FIRST);
    let migs = migration_paths(&events);
    assert_eq!(migs.len(), 1, "{events:?}");
    assert_eq!(names(&migs[0]), ["migration.sql"]);
    assert!(
        migs[0][0].ends_with("20250102030405_orders/migration.sql"),
        "{:?}",
        migs[0]
    );
}

#[test]
fn a_drizzle_journal_edit_is_reported() {
    let p = TempProject::with_files(&[
        (
            "db/migrations/meta/_journal.json",
            "{\"dialect\":\"postgresql\",\"entries\":[{\"tag\":\"0000_init\"}]}\n",
        ),
        ("db/migrations/0000_init.sql", "CREATE TABLE a (id int);\n"),
    ]);
    let (project, _w, rx) = start(&p);
    assert_eq!(project.adapter_id(), "drizzle");
    std::fs::write(
        p.migrations().join("meta").join("_journal.json"),
        "{\"dialect\":\"postgresql\",\"entries\":[]}\n",
    )
    .unwrap();
    let events = collect(&rx, FIRST);
    let migs = migration_paths(&events);
    assert_eq!(migs.len(), 1, "{events:?}");
    assert_eq!(names(&migs[0]), ["_journal.json"]);
}

// ------------------------------------------------------------ U8 Flyway

#[test]
fn a_flyway_script_in_a_new_subfolder_and_a_new_script_setting_are_reported() {
    let p = TempProject::with_files(&[
        ("db/migrations/V1__init.sql", "CREATE TABLE a (id int);\n"),
        ("db/migrations/R__views.sql", "CREATE VIEW v AS SELECT 1;\n"),
    ]);
    let (project, _w, rx) = start(&p);
    assert_eq!(project.adapter_id(), "flyway");
    let sub = p.migrations().join("orders");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("V2__orders.sql"), "CREATE TABLE b (id int);\n").unwrap();
    let events = collect(&rx, FIRST);
    let migs = migration_paths(&events);
    assert_eq!(migs.len(), 1, "{events:?}");
    assert_eq!(names(&migs[0]), ["V2__orders.sql"]);

    // A `.sql.conf` added after the watch started changes how V1 runs.
    std::fs::write(
        p.migrations().join("V1__init.sql.conf"),
        "executeInTransaction=false\n",
    )
    .unwrap();
    let events = collect(&rx, FIRST);
    let migs = migration_paths(&events);
    assert_eq!(migs.len(), 1, "{events:?}");
    assert_eq!(names(&migs[0]), ["V1__init.sql.conf"]);
}
