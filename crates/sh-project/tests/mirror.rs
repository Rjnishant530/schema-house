//! U5 `schemahouse.dbml`: the schema-only DBML mirror written wherever the
//! snapshot is written (KTD7 of the DBML plan).

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use sh_model::{
    DBML_MIRROR_FILE_NAME, DiagramDoc, Dialect, GridPlacer, Provenance, SchemaModel, Snapshot,
    SourceKind, WriteOutcome,
};
use sh_project::{
    ParseOnlyPolicy, ProjectFiles, SnapshotSave, TrustPrefs, WatchConfig, WatchEvent, watch_channel,
};

fn files() -> (tempfile::TempDir, ProjectFiles) {
    let tmp = tempfile::tempdir().unwrap();
    let f = ProjectFiles::new(tmp.path(), tmp.path());
    (tmp, f)
}

fn shop() -> SchemaModel {
    schema_of(vec![
        table("public", "users", &["id", "email"]),
        with_fk(
            table("public", "orders", &["id", "user_id"]),
            "user_id",
            qn("public", "users"),
        ),
    ])
}

fn snap(schema: SchemaModel, executed: bool) -> Snapshot {
    Snapshot {
        provenance: Provenance {
            executed,
            source: if executed {
                SourceKind::Database
            } else {
                SourceKind::SchemaDump
            },
            dialect: Dialect::PostgreSql,
            image_digest: None,
            introspector_version: "test".into(),
            context_fingerprint: None,
        },
        built_from: Vec::new(),
        schema,
    }
}

fn doc(x: i32) -> DiagramDoc {
    let mut d = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    d.tables.entry(qn("public", "users")).or_default().x = x;
    d
}

fn expected(s: &Snapshot) -> String {
    sh_dbml::emit(&s.schema, s.provenance.dialect, None, None)
}

#[test]
fn the_mirror_path_is_next_to_the_snapshot() {
    let (tmp, f) = files();
    assert_eq!(f.mirror_path(), tmp.path().join(DBML_MIRROR_FILE_NAME));
    assert_eq!(DBML_MIRROR_FILE_NAME, "schemahouse.dbml");
}

#[test]
fn first_build_writes_all_three_files_and_the_mirror_parses_back() {
    let p = TempProject::fixture("plain-sql/postgres");
    let mut prefs = TrustPrefs::new();
    let o = p.open_path(&p.root(), &prefs);
    prefs.trust_folder(o.project.key());
    let result = parse_only_build(&o.project, &o.status, &prefs);
    let saved = o
        .project
        .save_first_build(
            None,
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert_eq!(saved.report.snapshot, SnapshotSave::Written);
    assert_eq!(saved.report.mirror, Some(Ok(WriteOutcome::Written)));
    let f = o.project.files();
    assert!(f.diagram_path().is_file());
    assert!(f.snapshot_path().is_file());
    let mirror = std::fs::read_to_string(f.mirror_path()).unwrap();
    assert_eq!(mirror, expected(&saved.snapshot));
    let back = sh_dbml::parse(&mirror, saved.snapshot.provenance.dialect);
    assert_eq!(
        back.schema.tables, saved.snapshot.schema.tables,
        "warnings: {:?}",
        back.warnings
    );
    assert!(!saved.snapshot.schema.tables.is_empty());
}

#[test]
fn a_layout_only_save_leaves_the_mirror_unchanged() {
    let (_tmp, f) = files();
    let s = snap(shop(), true);
    let r = f
        .save_both(&doc(1), &s, ParseOnlyPolicy::KeepExecuted)
        .unwrap();
    assert_eq!(r.mirror, Some(Ok(WriteOutcome::Written)));
    let before = std::fs::read(f.mirror_path()).unwrap();
    assert_eq!(before, expected(&s).into_bytes());

    // Layout autosave never touches it; a rebuild with the same schema
    // leaves it as it is.
    f.save_diagram(&doc(2)).unwrap();
    let r = f
        .save_both(&doc(3), &s, ParseOnlyPolicy::KeepExecuted)
        .unwrap();
    assert_eq!(r.snapshot, SnapshotSave::Unchanged);
    assert_eq!(r.mirror, Some(Ok(WriteOutcome::Unchanged)));
    assert_eq!(std::fs::read(f.mirror_path()).unwrap(), before);
}

#[test]
fn a_deleted_mirror_is_recreated_by_an_unchanged_snapshot_save() {
    let (_tmp, f) = files();
    let s = snap(shop(), true);
    f.save_both(&doc(1), &s, ParseOnlyPolicy::KeepExecuted)
        .unwrap();
    std::fs::remove_file(f.mirror_path()).unwrap();
    let r = f
        .save_both(&doc(1), &s, ParseOnlyPolicy::KeepExecuted)
        .unwrap();
    assert_eq!(r.snapshot, SnapshotSave::Unchanged);
    assert_eq!(r.mirror, Some(Ok(WriteOutcome::Written)));
    assert_eq!(
        std::fs::read_to_string(f.mirror_path()).unwrap(),
        expected(&s)
    );
}

#[test]
fn a_kept_executed_save_writes_no_mirror() {
    let (_tmp, f) = files();
    let executed = snap(shop(), true);
    f.save_both(&doc(1), &executed, ParseOnlyPolicy::KeepExecuted)
        .unwrap();
    std::fs::remove_file(f.mirror_path()).unwrap();
    let parse_only = snap(schema_of(vec![table("public", "other", &["id"])]), false);
    let r = f
        .save_both(&doc(1), &parse_only, ParseOnlyPolicy::KeepExecuted)
        .unwrap();
    assert_eq!(r.snapshot, SnapshotSave::KeptExecuted);
    assert_eq!(r.mirror, None);
    assert!(!f.mirror_path().exists());
}

#[test]
fn a_conflicted_mirror_is_regenerated() {
    let (_tmp, f) = files();
    let s = snap(shop(), true);
    std::fs::write(
        f.mirror_path(),
        "<<<<<<< HEAD\nTable a { id int }\n=======\nTable b { id int }\n>>>>>>> other\n",
    )
    .unwrap();
    let r = f
        .save_both(&doc(1), &s, ParseOnlyPolicy::KeepExecuted)
        .unwrap();
    assert_eq!(r.mirror, Some(Ok(WriteOutcome::Written)));
    assert_eq!(
        std::fs::read_to_string(f.mirror_path()).unwrap(),
        expected(&s)
    );
}

#[test]
fn an_unwritable_mirror_is_reported_but_the_snapshot_still_saves() {
    let (_tmp, f) = files();
    // A folder where the mirror should be: it can't be replaced.
    std::fs::create_dir(f.mirror_path()).unwrap();
    let s = snap(shop(), true);
    let r = f
        .save_both(&doc(1), &s, ParseOnlyPolicy::KeepExecuted)
        .unwrap();
    assert_eq!(r.snapshot, SnapshotSave::Written);
    assert!(r.saved());
    assert!(r.diagram.is_some());
    match &r.mirror {
        Some(Err(message)) => assert!(message.contains("schemahouse.dbml"), "{message}"),
        other => panic!("expected a mirror error, got {other:?}"),
    }
    assert_eq!(f.load_snapshot().into_loaded(), Some(s));
    assert!(f.mirror_path().is_dir());
}

#[test]
fn ensure_mirror_creates_a_missing_mirror_and_skips_a_conflicted_snapshot() {
    let (_tmp, f) = files();
    let s = snap(shop(), true);
    // No snapshot on disk: nothing to mirror.
    assert_eq!(f.ensure_mirror().unwrap(), None);
    assert!(!f.mirror_path().exists());

    f.save_snapshot(&s, ParseOnlyPolicy::KeepExecuted).unwrap();
    std::fs::remove_file(f.mirror_path()).unwrap();
    assert_eq!(f.ensure_mirror().unwrap(), Some(WriteOutcome::Written));
    assert_eq!(
        std::fs::read_to_string(f.mirror_path()).unwrap(),
        expected(&s)
    );
    assert_eq!(f.ensure_mirror().unwrap(), Some(WriteOutcome::Unchanged));

    // A conflicted snapshot: nothing is written.
    std::fs::remove_file(f.mirror_path()).unwrap();
    let json = s.to_json_string();
    std::fs::write(
        f.snapshot_path(),
        format!("<<<<<<< HEAD\n{json}=======\n{json}>>>>>>> other\n"),
    )
    .unwrap();
    assert_eq!(f.ensure_mirror().unwrap(), None);
    assert!(!f.mirror_path().exists());
}

#[test]
fn the_watcher_ignores_the_mirror() {
    let p = TempProject::with_files(&[(
        "db/migrations/20240101000000_init.sql",
        &mig("CREATE TABLE a (id int);"),
    )]);
    let o = p.open(&TrustPrefs::new());
    let (_w, rx) = watch_channel(
        &o.project,
        Arc::new(registry()),
        WatchConfig {
            quiet: Duration::from_millis(300),
        },
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let s = snap(schema_of(vec![table("", "a", &["id"])]), true);
    let r = o
        .project
        .save_build(&doc(1), &s, ParseOnlyPolicy::KeepExecuted)
        .unwrap();
    assert_eq!(r.mirror, Some(Ok(WriteOutcome::Written)));
    // Another tool touching the mirror is not a project change either.
    std::fs::write(o.project.files().mirror_path(), "Table x { id int }\n").unwrap();

    let mut events: Vec<WatchEvent> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(e) => events.push(e),
            Err(_) => break,
        }
    }
    assert!(events.is_empty(), "{events:?}");
}
