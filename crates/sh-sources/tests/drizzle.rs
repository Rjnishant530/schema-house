//! The Drizzle adapter (U7; R1, R7, R8, R9, R12, R13, R14): a drizzle-kit
//! 0.x folder applies its `meta/_journal.json` entries in journal order, a
//! Drizzle v1 folder applies its `<timestamp>_<name>/migration.sql`
//! subfolders in name order, the dialect comes from the journal or the
//! newest snapshot, and SingleStore or Gel refuse the folder by name. The
//! shared fixtures (generated with drizzle-kit 0.31.11 and 1.0.0-beta.22)
//! render to goldens (rewrite with `SH_UPDATE_GOLDEN=1`).

mod common;

use std::path::{Path, PathBuf};

use common::*;
use sh_model::Dialect;
use sh_sources::dialect::{DialectOutcome, infer_from_units};
use sh_sources::drizzle::{DRIZZLE_ID, DrizzleAdapter};
use sh_sources::{
    AdapterError, Confidence, Detection, HintOrigin, MigrationAdapter, MigrationUnit,
    PrismaAdapter, SidecarLocation, Tool, WatchMode, default_registry,
};

/// A drizzle-kit 0.x journal listing `tags` with `dialect`.
fn journal(dialect: &str, tags: &[&str]) -> String {
    let entries: Vec<String> = tags
        .iter()
        .enumerate()
        .map(|(i, tag)| {
            format!(
                "{{\"idx\":{i},\"version\":\"7\",\"when\":{},\"tag\":\"{tag}\",\"breakpoints\":true}}",
                1_700_000_000_000u64 + i as u64
            )
        })
        .collect();
    format!(
        "{{\"version\":\"7\",\"dialect\":\"{dialect}\",\"entries\":[{}]}}\n",
        entries.join(",")
    )
}

/// A Drizzle v1 `snapshot.json` with `dialect`.
fn snapshot(dialect: &str) -> String {
    format!(
        "{{\"version\":\"7\",\"dialect\":\"{dialect}\",\"id\":\"x\",\"prevIds\":[],\"ddl\":[]}}\n"
    )
}

/// A temp repo (with `.git`) whose `drizzle` folder holds `files` (paths
/// relative to it). Returns `(tempdir, repo, migrations folder)`.
fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "ref: refs/heads/main\n");
    let dir = repo.join("drizzle");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files {
        write(&dir, name, text);
    }
    (tmp, repo, dir)
}

fn units_in(dir: &Path, home: &Path) -> Result<Vec<MigrationUnit>, AdapterError> {
    DrizzleAdapter.units(&open(dir, home))
}

fn error_for(files: &[(&str, &str)]) -> AdapterError {
    let (tmp, _, dir) = project(files);
    units_in(&dir, tmp.path()).unwrap_err()
}

fn detected_as_drizzle(d: &Detection) -> bool {
    matches!(d, Detection::Detected { adapter_id, confidence: Confidence::High, .. }
        if *adapter_id == DRIZZLE_ID)
}

// ------------------------------------------------------------ journal layout

#[test]
fn journal_entries_apply_in_journal_order_and_unlisted_files_are_ignored() {
    let j = journal("postgresql", &["0000_init", "0001_users"]);
    let (tmp, repo, dir) = project(&[
        ("meta/_journal.json", &j),
        ("meta/0000_snapshot.json", "{}"),
        ("0000_init.sql", "CREATE TABLE a (id serial PRIMARY KEY);"),
        (
            "0001_users.sql",
            "CREATE TABLE users (id serial);--> statement-breakpoint\nCREATE INDEX u ON users (id);",
        ),
        ("0002_draft.sql", "DROP TABLE a;"),
    ]);
    let folder = open(&dir, tmp.path());
    let registry = default_registry();
    let d = registry.detect_folder(&folder);
    assert!(detected_as_drizzle(&d), "{d:?}");
    assert_eq!(registry.get(DRIZZLE_ID).unwrap().display_name(), "Drizzle");

    let units = DrizzleAdapter.units(&folder).unwrap();
    assert_eq!(ids(&units), ["0000_init", "0001_users"]);
    assert!(units.iter().all(|u| !u.up_sql.contains("DROP")));
    assert!(units.windows(2).all(|w| w[0].order_key < w[1].order_key));
    for u in &units {
        assert_eq!(u.source_path, folder.dir().join(format!("{}.sql", u.id)));
        assert!(u.transactional && !u.repeatable);
        assert_eq!(u.substitution, None);
    }
    // Breakpoints stay in the applied text as comments (KTD11).
    assert!(units[1].up_sql.contains("--> statement-breakpoint"));

    // PostgreSQL from the journal, without a prompt.
    let hints = DrizzleAdapter.dialect_hints(&folder);
    assert!(hints.problems.is_empty(), "{:?}", hints.problems);
    assert_eq!(hints.hints.len(), 1);
    assert_eq!(hints.hints[0].dialect, Dialect::PostgreSql);
    assert_eq!(
        hints.hints[0].origin,
        HintOrigin::DriverSetting {
            file: folder.dir().join("meta").join("_journal.json")
        }
    );
    assert!(matches!(
        infer_from_units(&hints.hints, &units).outcome,
        DialectOutcome::Decided {
            dialect: Dialect::PostgreSql,
            ..
        }
    ));

    // Scanned from the repo root, only the migrations folder is offered.
    let Detection::NotFound {
        candidate_folders,
        refused,
    } = registry.detect_folder(&open(&repo, tmp.path()))
    else {
        panic!("a repo root is scanned");
    };
    assert!(refused.is_empty(), "{refused:?}");
    let rel: Vec<&Path> = candidate_folders
        .iter()
        .map(|c| c.relative.as_path())
        .collect();
    assert_eq!(rel, [Path::new("drizzle")]);
    assert_eq!(candidate_folders[0].best().adapter_id, DRIZZLE_ID);
}

#[test]
fn journal_order_wins_over_file_names() {
    let j = journal("sqlite", &["0001_second", "0000_first"]);
    let (tmp, _, dir) = project(&[
        ("meta/_journal.json", &j),
        ("0000_first.sql", "CREATE TABLE a (id INTEGER);"),
        ("0001_second.sql", "CREATE TABLE b (id INTEGER);"),
    ]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(ids(&units), ["0001_second", "0000_first"]);
    assert!(units.windows(2).all(|w| w[0].order_key < w[1].order_key));
}

#[test]
fn a_journal_entry_without_its_file_fails_naming_the_tag() {
    let j = journal("postgresql", &["0000_init", "0001_missing"]);
    let err = error_for(&[
        ("meta/_journal.json", &j),
        ("0000_init.sql", "CREATE TABLE a (id int);"),
    ]);
    assert_eq!(error_tag(&err), "Malformed(_journal.json)");
    assert!(err.to_string().contains("0001_missing"), "{err}");
}

#[test]
fn a_tag_listed_twice_is_malformed() {
    let j = journal("postgresql", &["0000_init", "0000_init"]);
    let err = error_for(&[
        ("meta/_journal.json", &j),
        ("0000_init.sql", "CREATE TABLE a (id int);"),
    ]);
    assert_eq!(error_tag(&err), "Malformed(_journal.json)");
}

#[test]
fn a_tag_that_leaves_the_folder_is_not_read() {
    let j = journal("postgresql", &["../escape"]);
    let (tmp, repo, dir) = project(&[("meta/_journal.json", &j)]);
    write(&repo, "escape.sql", "CREATE TABLE evil (id int);");
    let err = units_in(&dir, tmp.path()).unwrap_err();
    assert_eq!(error_tag(&err), "Malformed(_journal.json)");
}

#[test]
fn a_malformed_journal_fails_naming_the_file_without_its_content() {
    let err = error_for(&[(
        "meta/_journal.json",
        "{\"dialect\":\"postgresql\",\"entries\":[{\"tag\": hunter2secret}]}",
    )]);
    assert_eq!(error_tag(&err), "Malformed(_journal.json)");
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains("hunter2secret"), "{shown}");

    // No `entries` at all: Drizzle fails on it too.
    let err = error_for(&[("meta/_journal.json", "{\"dialect\":\"postgresql\"}")]);
    assert_eq!(error_tag(&err), "Malformed(_journal.json)");

    // The hint reader reports the same problem instead of a hint.
    let (tmp, _, dir) = project(&[("meta/_journal.json", "not json at all")]);
    let hints = DrizzleAdapter.dialect_hints(&open(&dir, tmp.path()));
    assert!(hints.hints.is_empty());
    assert_eq!(
        hints.problems.iter().map(error_tag).collect::<Vec<_>>(),
        ["Malformed(_journal.json)"]
    );
}

#[test]
fn an_empty_journal_has_nothing_to_apply() {
    let err = error_for(&[("meta/_journal.json", &journal("postgresql", &[]))]);
    assert_eq!(error_tag(&err), "NoMigrations");
}

#[test]
fn an_old_pg_journal_is_postgresql() {
    let (tmp, _, dir) = project(&[
        ("meta/_journal.json", &journal("pg", &["0000_init"])),
        ("0000_init.sql", "CREATE TABLE a (id serial);"),
    ]);
    let hints = DrizzleAdapter.dialect_hints(&open(&dir, tmp.path()));
    assert_eq!(hints.hints.len(), 1);
    assert_eq!(hints.hints[0].dialect, Dialect::PostgreSql);
}

// ------------------------------------------------------------ v1 folder layout

#[test]
fn v1_folders_apply_in_timestamp_order() {
    let (tmp, _, dir) = project(&[
        (
            "20250102090000_users/migration.sql",
            "CREATE TABLE `users` (`id` integer);",
        ),
        ("20250102090000_users/snapshot.json", &snapshot("sqlite")),
        (
            "20250101120000_init/migration.sql",
            "CREATE TABLE `a` (`id` integer);",
        ),
        ("20250101120000_init/snapshot.json", &snapshot("sqlite")),
        ("20250103000000_notes/README.md", "no migration here\n"),
        ("README.md", "not a migration\n"),
    ]);
    let folder = open(&dir, tmp.path());
    let d = default_registry().detect_folder(&folder);
    assert!(detected_as_drizzle(&d), "{d:?}");
    assert_eq!(PrismaAdapter.detect(&folder), Confidence::NotDetected);

    let units = DrizzleAdapter.units(&folder).unwrap();
    assert_eq!(ids(&units), ["20250101120000_init", "20250102090000_users"]);
    for u in &units {
        assert_eq!(u.order_key, u.id);
        assert_eq!(
            u.source_path,
            folder.dir().join(&u.id).join("migration.sql")
        );
        assert!(u.transactional);
    }
    let hints = DrizzleAdapter.dialect_hints(&folder);
    assert!(hints.problems.is_empty(), "{:?}", hints.problems);
    assert_eq!(hints.hints.len(), 1);
    assert_eq!(hints.hints[0].dialect, Dialect::Sqlite);
    assert_eq!(
        hints.hints[0].origin,
        HintOrigin::DriverSetting {
            file: folder
                .dir()
                .join("20250102090000_users")
                .join("snapshot.json")
        }
    );

    // One of its subfolders points at the project, naming Drizzle.
    let d = default_registry().detect_folder(&open(&dir.join("20250101120000_init"), tmp.path()));
    let Detection::MemberOfProject { project, tool } = &d else {
        panic!("{d:?}");
    };
    assert_eq!(*tool, Tool::Drizzle);
    assert_eq!(project.dir(), std::fs::canonicalize(&dir).unwrap());
}

#[test]
fn the_newest_snapshot_decides_the_dialect() {
    let (tmp, _, dir) = project(&[
        (
            "20250101120000_init/migration.sql",
            "CREATE TABLE a (id int);",
        ),
        ("20250101120000_init/snapshot.json", &snapshot("mysql")),
        (
            "20250102120000_next/migration.sql",
            "CREATE TABLE b (id int);",
        ),
        ("20250102120000_next/snapshot.json", &snapshot("turso")),
    ]);
    let hints = DrizzleAdapter.dialect_hints(&open(&dir, tmp.path()));
    assert_eq!(hints.hints.len(), 1);
    assert_eq!(hints.hints[0].dialect, Dialect::Sqlite, "turso is SQLite");
}

#[test]
fn a_journal_beside_v1_folders_is_malformed() {
    let err = error_for(&[
        ("meta/_journal.json", &journal("postgresql", &["0000_init"])),
        ("0000_init.sql", "CREATE TABLE a (id int);"),
        (
            "20250101120000_next/migration.sql",
            "CREATE TABLE b (id int);",
        ),
        ("20250101120000_next/snapshot.json", &snapshot("postgresql")),
    ]);
    assert_eq!(error_tag(&err), "Malformed(_journal.json)");
    assert!(err.to_string().contains("drizzle-kit up"), "{err}");
}

#[test]
fn v1_folders_without_a_snapshot_fall_back_to_sql_markers() {
    let (tmp, _, dir) = project(&[
        (
            "20250101120000_init/migration.sql",
            "CREATE TABLE \"a\" (\"id\" serial PRIMARY KEY, \"meta\" jsonb);",
        ),
        ("20250101120000_init/snapshot.json", "{}"),
    ]);
    let folder = open(&dir, tmp.path());
    let units = DrizzleAdapter.units(&folder).unwrap();
    let hints = DrizzleAdapter.dialect_hints(&folder);
    assert!(hints.hints.is_empty() && hints.problems.is_empty());
    assert_eq!(
        infer_from_units(&hints.hints, &units).ranked[0].dialect,
        Dialect::PostgreSql
    );
}

#[test]
fn an_unreadable_snapshot_is_a_hint_problem_not_a_build_failure() {
    let (tmp, _, dir) = project(&[
        (
            "20250101120000_init/migration.sql",
            "CREATE TABLE a (id int);",
        ),
        ("20250101120000_init/snapshot.json", "{\"dialect\": oops"),
    ]);
    let folder = open(&dir, tmp.path());
    assert_eq!(
        ids(&DrizzleAdapter.units(&folder).unwrap()),
        ["20250101120000_init"]
    );
    let hints = DrizzleAdapter.dialect_hints(&folder);
    assert_eq!(
        hints.problems.iter().map(error_tag).collect::<Vec<_>>(),
        ["Malformed(snapshot.json)"]
    );
}

// ------------------------------------------------------------ dialects (R9)

#[test]
fn singlestore_and_gel_refuse_the_folder_by_name() {
    for (dialect, name) in [("singlestore", "SingleStore"), ("gel", "Gel")] {
        let err = error_for(&[
            ("meta/_journal.json", &journal(dialect, &["0000_init"])),
            ("0000_init.sql", "CREATE TABLE a (id int);"),
        ]);
        assert_eq!(error_tag(&err), "UnsupportedDialect(_journal.json)");
        assert!(err.to_string().contains(name), "{err}");

        let err = error_for(&[
            (
                "20250101120000_init/migration.sql",
                "CREATE TABLE a (id int);",
            ),
            ("20250101120000_init/snapshot.json", &snapshot(dialect)),
        ]);
        assert_eq!(error_tag(&err), "UnsupportedDialect(snapshot.json)");
        assert!(err.to_string().contains(name), "{err}");
    }
}

#[test]
fn an_unknown_dialect_refuses_the_folder_without_showing_the_value() {
    let files = [
        (
            "meta/_journal.json",
            journal("supersecretdb", &["0000_init"]),
        ),
        ("0000_init.sql", "CREATE TABLE a (id int);".to_string()),
    ];
    let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (*n, t.as_str())).collect();
    let err = error_for(&files);
    assert_eq!(error_tag(&err), "UnsupportedDialect(_journal.json)");
    assert!(!err.to_string().contains("supersecretdb"), "{err}");

    let (tmp, _, dir) = project(&files);
    let hints = DrizzleAdapter.dialect_hints(&open(&dir, tmp.path()));
    assert!(hints.hints.is_empty());
    assert_eq!(hints.problems.len(), 1);
    let shown = format!("{} {:?}", hints.problems[0], hints.problems[0]);
    assert!(!shown.contains("supersecretdb"), "{shown}");
}

#[test]
fn every_supported_dialect_is_a_definitive_hint() {
    for (name, dialect) in [
        ("postgresql", Dialect::PostgreSql),
        ("mysql", Dialect::MySql),
        ("sqlite", Dialect::Sqlite),
        ("turso", Dialect::Sqlite),
        ("mssql", Dialect::SqlServer),
        ("cockroach", Dialect::CockroachDb),
    ] {
        let j = journal(name, &["0000_init"]);
        let (tmp, _, dir) = project(&[
            ("meta/_journal.json", &j),
            ("0000_init.sql", "CREATE TABLE a (id int);"),
        ]);
        let folder = open(&dir, tmp.path());
        assert!(DrizzleAdapter.units(&folder).is_ok(), "{name}");
        let hints = DrizzleAdapter.dialect_hints(&folder);
        assert_eq!(hints.hints.len(), 1, "{name}");
        assert_eq!(hints.hints[0].dialect, dialect, "{name}");
        assert_eq!(hints.hints[0].weight, 100, "{name}");
    }
}

// ------------------------------------------------------------ links

#[test]
fn a_linked_migration_file_out_of_the_folder_is_refused() {
    let j = journal("postgresql", &["0000_init"]);
    let (tmp, repo, dir) = project(&[("meta/_journal.json", &j)]);
    let outside = repo.join("elsewhere");
    write(&outside, "0000_init.sql", "CREATE TABLE evil (id int);");
    if try_symlink_file(&outside.join("0000_init.sql"), &dir.join("0000_init.sql")).is_some() {
        let err = units_in(&dir, tmp.path()).unwrap_err();
        assert_eq!(error_tag(&err), "OutsideFolder(0000_init.sql)");
    }
}

// ------------------------------------------------------------ sidecar, watching

#[test]
fn schemahouse_files_at_the_root_leave_the_migration_list_unchanged() {
    for files in [
        vec![
            ("meta/_journal.json", journal("postgresql", &["0000_init"])),
            ("0000_init.sql", "CREATE TABLE a (id int);".to_string()),
        ],
        vec![
            (
                "20250101120000_init/migration.sql",
                "CREATE TABLE a (id int);".to_string(),
            ),
            ("20250101120000_init/snapshot.json", snapshot("postgresql")),
        ],
    ] {
        let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (*n, t.as_str())).collect();
        let (tmp, _, dir) = project(&files);
        let folder = open(&dir, tmp.path());
        assert_eq!(
            DrizzleAdapter.sidecar_location(&folder),
            SidecarLocation::Folder
        );
        let before = DrizzleAdapter.units(&folder).unwrap();
        let sidecar = folder.sidecar_dir(SidecarLocation::Folder).unwrap();
        assert_eq!(sidecar, folder.dir());
        for name in [
            "schemahouse.toml",
            "schemahouse.snapshot.json",
            "schemahouse.dbml",
        ] {
            write(&sidecar, name, "x\n");
        }
        assert_eq!(DrizzleAdapter.units(&folder).unwrap(), before);
        let d = default_registry().detect_folder(&folder);
        assert!(detected_as_drizzle(&d), "{d:?}");
    }
}

#[test]
fn watching_is_recursive_and_looks_at_sql_files_and_the_journal() {
    let a = DrizzleAdapter;
    assert_eq!(a.watch_mode(), WatchMode::Recursive);
    for p in [
        "0000_init.sql",
        "meta/_journal.json",
        "20250101120000_init/migration.sql",
    ] {
        assert!(a.is_migration_file(Path::new(p)), "{p}");
    }
    for p in [
        "schemahouse.toml",
        "schemahouse.snapshot.json",
        "schemahouse.dbml",
        "meta/0000_snapshot.json",
        "20250101120000_init/snapshot.json",
        "drizzle.config.ts",
    ] {
        assert!(!a.is_migration_file(Path::new(p)), "{p}");
    }
    let (tmp, _, dir) = project(&[("meta/_journal.json", &journal("postgresql", &[]))]);
    let folder = open(&dir, tmp.path());
    assert!(a.context_files(&folder).unwrap().is_empty());
    assert!(a.schema_dump(&folder).unwrap().is_none());
}

// ---------------------------------------------------------------- fixtures

fn render_with_hints(rel: &str) -> (String, Vec<MigrationUnit>) {
    let mut out = render_fixture(rel);
    let Detection::Detected { folder, .. } = default_registry().detect(&fixture(rel)).unwrap()
    else {
        unreachable!("render_fixture checked the detection")
    };
    let units = DrizzleAdapter.units(&folder).unwrap();
    let hints = DrizzleAdapter.dialect_hints(&folder);
    out.push_str("hints:\n");
    for h in &hints.hints {
        out.push_str(&format!(
            "  {} {} {}\n",
            h.dialect,
            h.weight,
            origin_tag(&h.origin)
        ));
    }
    out.push_str("problems:\n");
    for e in &hints.problems {
        out.push_str(&format!("  {}\n", error_tag(e)));
    }
    (out, units)
}

#[test]
fn golden_drizzle_journal_postgres_fixture() {
    let rel = "drizzle-journal-postgres/drizzle";
    let (out, units) = render_with_hints(rel);
    assert!(
        out.starts_with(&format!("fixture: {rel}\nadapter: drizzle (High)\n")),
        "{out}"
    );
    assert!(out.contains("dialect: postgresql"), "{out}");
    assert_eq!(
        ids(&units),
        ["0000_init", "0001_posts", "0002_tags_and_roles"]
    );
    assert_golden("drizzle/journal-postgres.txt", &out);
}

#[test]
fn golden_drizzle_v1_sqlite_fixture() {
    let rel = "drizzle-v1-sqlite/drizzle";
    let (out, units) = render_with_hints(rel);
    assert!(
        out.starts_with(&format!("fixture: {rel}\nadapter: drizzle (High)\n")),
        "{out}"
    );
    assert!(out.contains("dialect: sqlite"), "{out}");
    assert_eq!(ids(&units), ["20261209163928_init", "20261209163952_posts"]);
    assert_golden("drizzle/v1-sqlite.txt", &out);
}
