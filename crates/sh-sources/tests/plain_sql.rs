//! Plain-SQL adapter and registry detection (U4): golden fixtures, ordering,
//! unsupported files, candidate scans and the hostile inputs of KTD17.

mod common;

use std::path::{Path, PathBuf};

use common::*;
use sh_sources::paths::MAX_MIGRATION_FILE_BYTES;
use sh_sources::{
    AdapterError, Confidence, Detection, DialectHints, MigrationAdapter, MigrationUnit,
    PlainSqlAdapter, Registry, SchemaDump, SidecarLocation, SourceFolder, default_registry,
    unit_fingerprint,
};

const GOLDEN_FIXTURES: &[&str] = &[
    "plain-sql/postgres",
    "plain-sql/mysql",
    "plain-sql/sqlite",
    "plain-sql/ansi",
    "plain-sql/markers-in-comments",
    "plain-sql/conflicting",
    "plain-sql/natural-sort",
    "plain-sql/repo-root/db/migrations",
    "hostile/unsupported-go",
];

#[test]
fn golden_fixtures() {
    for rel in GOLDEN_FIXTURES {
        let name = format!(
            "{}.txt",
            rel.replace("/db/migrations", "").replace('/', "__")
        );
        let (dir, file) = name.split_once("__").unwrap();
        assert_golden(&format!("{dir}/{file}"), &render_fixture(rel));
    }
}

fn units_of(path: &Path) -> Result<Vec<MigrationUnit>, AdapterError> {
    PlainSqlAdapter.units(&SourceFolder::open(path).unwrap())
}

#[test]
fn files_are_ordered_naturally() {
    let units = units_of(&fixture("plain-sql/natural-sort")).unwrap();
    assert_eq!(ids(&units), ["1_a.sql", "2_b.sql", "10_c.sql"]);
    assert!(units.iter().all(|u| u.transactional));
    let mut keys: Vec<&str> = units.iter().map(|u| u.order_key.as_str()).collect();
    let before = keys.clone();
    keys.sort();
    assert_eq!(keys, before, "units are sorted by order_key byte order");
}

#[test]
fn up_sql_is_the_file_exactly_and_fingerprint_matches() {
    let path = fixture("plain-sql/postgres");
    let units = units_of(&path).unwrap();
    let on_disk = std::fs::read_to_string(path.join("010_touch_trigger.sql")).unwrap();
    let unit = &units[2];
    assert_eq!(unit.up_sql, on_disk);
    assert_eq!(unit.fingerprint, unit_fingerprint(&on_disk));
    assert_eq!(
        unit.source_path.file_name().unwrap(),
        "010_touch_trigger.sql"
    );
    let script = unit.apply_script();
    assert_eq!(
        (script.id.as_str(), script.sql.as_str()),
        ("010_touch_trigger.sql", on_disk.as_str())
    );
    assert!(script.transactional);
}

#[test]
fn go_migration_next_to_sql_is_unsupported_not_skipped() {
    let err = units_of(&fixture("hostile/unsupported-go")).unwrap_err();
    match &err {
        AdapterError::Unsupported { path, reason } => {
            assert_eq!(path.file_name().unwrap(), "002_backfill.go");
            assert!(reason.contains("code-based"), "{reason}");
        }
        other => panic!("expected Unsupported, got {other:?}"),
    }
    assert!(err.to_string().contains("002_backfill.go"));
}

#[test]
fn up_down_pair_is_golang_migrate_never_plain_sql() {
    let path = fixture("hostile/down-migration");
    let d = default_registry().detect(&path).unwrap();
    assert!(
        matches!(&d, Detection::Detected { adapter_id, .. } if *adapter_id == "golang-migrate"),
        "{d:?}"
    );
    let err = units_of(&path).unwrap_err();
    match &err {
        AdapterError::Unsupported { reason, .. } => {
            assert!(reason.contains("golang-migrate"), "{reason}")
        }
        other => panic!("expected Unsupported, got {other:?}"),
    }
}

#[test]
fn stray_down_script_is_unsupported() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(
        &dir,
        "001_init.sql",
        "CREATE TABLE a (id INT);
",
    );
    write(
        &dir,
        "002_init.down.sql",
        "DROP TABLE a;
",
    );
    let err = PlainSqlAdapter.units(&open(&dir, tmp.path())).unwrap_err();
    assert_eq!(error_tag(&err), "Unsupported(002_init.down.sql)");
    assert!(err.to_string().contains("down migration"), "{err}");
}

#[test]
fn empty_folder_reports_no_migrations() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let dir = tmp.path().join("empty");
    std::fs::create_dir(&dir).unwrap();
    write(&dir, "README.md", "nothing here\n");
    let folder = open(&dir, home);
    let err = PlainSqlAdapter.units(&folder).unwrap_err();
    assert!(matches!(err, AdapterError::NoMigrations { .. }), "{err:?}");
    assert!(err.to_string().contains("no migrations found"), "{err}");
    assert_eq!(
        default_registry().detect_folder(&folder),
        Detection::NotFound {
            candidate_folders: vec![],
            refused: vec![],
        }
    );
}

#[test]
fn subfolders_and_other_files_are_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "001_a.sql", "CREATE TABLE a (id INT);\n");
    write(&dir, "schemahouse.toml", "format_version = 1\n");
    write(&dir, "embed.go", "package m\n");
    write(&dir, "nested/002_b.sql", "CREATE TABLE b (id INT);\n");
    let units = PlainSqlAdapter.units(&open(&dir, tmp.path())).unwrap();
    assert_eq!(ids(&units), ["001_a.sql"]);
}

#[test]
fn repo_root_returns_db_migrations_as_single_candidate() {
    let detection = default_registry()
        .detect(&fixture("plain-sql/repo-root"))
        .unwrap();
    let Detection::NotFound {
        candidate_folders, ..
    } = detection
    else {
        panic!("expected candidates, got {detection:?}");
    };
    let rel: Vec<&Path> = candidate_folders
        .iter()
        .map(|c| c.relative.as_path())
        .collect();
    assert_eq!(rel, [Path::new("db").join("migrations")]);
    let c = &candidate_folders[0];
    assert_eq!(c.best().adapter_id, "plain-sql");
    assert_eq!(c.best().confidence, Confidence::Medium);
    // The candidate is ready to use and keeps the repo bound.
    let units = PlainSqlAdapter.units(&c.folder).unwrap();
    assert_eq!(ids(&units), ["001_widgets.sql", "002_gadgets.sql"]);
}

#[test]
fn candidate_scan_skips_hidden_vendor_and_deep_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let sql = "CREATE TABLE t (id INT);\n";
    write(&root, ".git/HEAD", "ref: refs/heads/main\n");
    write(&root, "db/migrations/001_a.sql", sql);
    write(&root, "services/api/sql/001_a.sql", sql); // depth 3: found
    write(&root, "a/b/c/d/001_a.sql", sql); // depth 4: too deep
    write(&root, "node_modules/pkg/migrations/001_a.sql", sql);
    write(&root, "target/migrations/001_a.sql", sql);
    write(&root, ".hidden/migrations/001_a.sql", sql);
    write(&root, "docs/notes.sql", sql); // unnumbered: Low, dropped (strong ones exist)
    let outside = tmp.path().join("outside");
    write(&outside, "001_x.sql", sql);
    let linked = try_dir_link(&outside, &root.join("linked")).is_some();

    let folder = open(&root, tmp.path());
    let Detection::NotFound {
        candidate_folders, ..
    } = default_registry().detect_folder(&folder)
    else {
        panic!("expected candidates");
    };
    let rel: Vec<PathBuf> = candidate_folders
        .iter()
        .map(|c| c.relative.clone())
        .collect();
    assert_eq!(
        rel,
        [
            Path::new("db").join("migrations"),
            Path::new("services").join("api").join("sql"),
        ],
        "linked folder followed: {linked}"
    );
}

#[test]
fn weak_matches_are_candidates_only_without_strong_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    write(&root, "sql/schema.sql", "CREATE TABLE t (id INT);\n");
    let Detection::NotFound {
        candidate_folders, ..
    } = default_registry().detect_folder(&open(&root, tmp.path()))
    else {
        panic!("expected candidates");
    };
    assert_eq!(candidate_folders.len(), 1);
    assert_eq!(candidate_folders[0].best().confidence, Confidence::Low);
}

#[test]
fn weak_root_with_strong_subfolder_lists_both() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    write(&root, "init.sql", "CREATE TABLE t (id INT);\n");
    write(
        &root,
        "db/migrations/001_a.sql",
        "CREATE TABLE a (id INT);\n",
    );
    let Detection::NotFound {
        candidate_folders, ..
    } = default_registry().detect_folder(&open(&root, tmp.path()))
    else {
        panic!("expected candidates");
    };
    let rel: Vec<PathBuf> = candidate_folders
        .iter()
        .map(|c| c.relative.clone())
        .collect();
    assert_eq!(rel, [PathBuf::new(), Path::new("db").join("migrations")]);

    // Without the strong subfolder, the weak root match decides.
    std::fs::remove_dir_all(root.join("db")).unwrap();
    let d = default_registry().detect_folder(&open(&root, tmp.path()));
    assert!(
        matches!(
            d,
            Detection::Detected {
                adapter_id: "plain-sql",
                confidence: Confidence::Low,
                ..
            }
        ),
        "{d:?}"
    );
}

/// A stand-in for a later adapter (dbmate): registering it is one line, and
/// the registry treats it like any other adapter.
struct FakeAdapter {
    id: &'static str,
    confidence: Confidence,
}

impl MigrationAdapter for FakeAdapter {
    fn id(&self) -> &'static str {
        self.id
    }
    fn display_name(&self) -> &'static str {
        "Fake"
    }
    fn detect(&self, _folder: &SourceFolder) -> Confidence {
        self.confidence
    }
    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        Err(AdapterError::NoMigrations {
            folder: folder.dir().to_path_buf(),
        })
    }
    fn dialect_hints(&self, _folder: &SourceFolder) -> DialectHints {
        DialectHints::default()
    }
    fn sidecar_location(&self, _folder: &SourceFolder) -> SidecarLocation {
        SidecarLocation::Parent
    }
    fn is_migration_file(&self, _path: &Path) -> bool {
        false
    }
    fn schema_dump(&self, _folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError> {
        Ok(None)
    }
}

#[test]
fn highest_confidence_wins_and_ties_are_returned() {
    let path = fixture("plain-sql/natural-sort");
    let high = default_registry().with(FakeAdapter {
        id: "fake",
        confidence: Confidence::High,
    });
    let d = high.detect(&path).unwrap();
    assert!(
        matches!(
            d,
            Detection::Detected {
                adapter_id: "fake",
                confidence: Confidence::High,
                ..
            }
        ),
        "{d:?}"
    );

    let tie = default_registry().with(FakeAdapter {
        id: "fake",
        confidence: Confidence::Medium,
    });
    let Detection::Ambiguous { candidates, .. } = tie.detect(&path).unwrap() else {
        panic!("expected a tie");
    };
    let ids: Vec<&str> = candidates.iter().map(|m| m.adapter_id).collect();
    assert_eq!(ids, ["plain-sql", "fake"]);
    assert!(tie.get("fake").is_some());
    assert_eq!(
        format!("{tie:?}"),
        r#"["plain-sql", "dbmate", "golang-migrate", "goose", "prisma", "drizzle", "flyway", "atlas", "diesel", "fake"]"#
    );
    assert!(Registry::new().get("plain-sql").is_none());
}

#[test]
fn crlf_and_bom_unit_fingerprints_like_lf_copy_but_sql_is_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let lf_dir = tmp.path().join("lf");
    let crlf_dir = tmp.path().join("crlf");
    let lf = "CREATE TABLE a (\n    id INT\n);\n";
    let crlf = "\u{feff}CREATE TABLE a (\r\n    id INT\r\n);\r\n";
    write(&lf_dir, "001_a.sql", lf);
    write(&crlf_dir, "001_a.sql", crlf);
    let a = PlainSqlAdapter.units(&open(&lf_dir, tmp.path())).unwrap();
    let b = PlainSqlAdapter.units(&open(&crlf_dir, tmp.path())).unwrap();
    assert_eq!(a[0].fingerprint, b[0].fingerprint);
    assert_eq!(b[0].up_sql, crlf, "applied SQL keeps its BOM and CRLF");
}

#[test]
fn oversized_migration_is_rejected_with_a_clear_error() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "001_a.sql", "CREATE TABLE a (id INT);\n");
    let big = std::fs::File::create(dir.join("002_huge.sql")).unwrap();
    big.set_len(MAX_MIGRATION_FILE_BYTES + 1).unwrap();
    drop(big);
    let err = PlainSqlAdapter.units(&open(&dir, tmp.path())).unwrap_err();
    match &err {
        AdapterError::FileTooLarge {
            path,
            limit,
            actual,
        } => {
            assert_eq!(path.file_name().unwrap(), "002_huge.sql");
            assert_eq!(*limit, MAX_MIGRATION_FILE_BYTES);
            assert_eq!(*actual, MAX_MIGRATION_FILE_BYTES + 1);
        }
        other => panic!("expected FileTooLarge, got {other:?}"),
    }
    let msg = err.to_string();
    assert!(
        msg.contains("002_huge.sql") && msg.contains("too large"),
        "{msg}"
    );
}

#[test]
fn non_utf8_migration_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "001_a.sql", b"CREATE TABLE caf\xe9 (id INT);\n");
    let err = PlainSqlAdapter.units(&open(&dir, tmp.path())).unwrap_err();
    assert_eq!(error_tag(&err), "NotUtf8(001_a.sql)");
}

const SECRET: &str = "TOP-SECRET-OUTSIDE-CONTENT";

fn assert_secret_absent(err: &AdapterError) {
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(
        !shown.contains("outside_target"),
        "target path leaked: {shown}"
    );
}

#[test]
fn symlinked_migration_outside_the_folder_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "001_a.sql", "CREATE TABLE a (id INT);\n");
    let target = write(
        tmp.path(),
        "elsewhere/outside_target.sql",
        format!("CREATE TABLE {SECRET} (id INT);\n"),
    );
    if try_symlink_file(&target, &dir.join("002_link.sql")).is_none() {
        return;
    }
    let folder = open(&dir, tmp.path());
    let err = PlainSqlAdapter.units(&folder).unwrap_err();
    assert_eq!(error_tag(&err), "OutsideFolder(002_link.sql)");
    assert_secret_absent(&err);
    // Detection still works (it never reads content).
    assert_eq!(PlainSqlAdapter.detect(&folder), Confidence::Medium);
}

#[test]
fn symlink_to_a_file_inside_the_folder_is_allowed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    let real = write(&dir, "001_a.sql", "CREATE TABLE a (id INT);\n");
    if try_symlink_file(&real, &dir.join("002_alias.sql")).is_none() {
        return;
    }
    let units = PlainSqlAdapter.units(&open(&dir, tmp.path())).unwrap();
    assert_eq!(ids(&units), ["001_a.sql", "002_alias.sql"]);
    assert_eq!(
        units[1].source_path.file_name().unwrap(),
        "002_alias.sql",
        "reported by the link's own path"
    );
}

#[test]
fn junction_or_dir_link_leaving_the_folder_is_refused() {
    // Runs without symlink privilege on Windows (a junction needs none).
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "001_a.sql", "CREATE TABLE a (id INT);\n");
    let outside = tmp.path().join("outside_target");
    write(
        &outside,
        "x.sql",
        format!("CREATE TABLE {SECRET} (id INT);\n"),
    );
    if try_dir_link(&outside, &dir.join("002_dir.sql")).is_none() {
        return;
    }
    let err = PlainSqlAdapter.units(&open(&dir, tmp.path())).unwrap_err();
    assert_eq!(error_tag(&err), "OutsideFolder(002_dir.sql)");
    assert_secret_absent(&err);
}
