//! U4 DBML documents: `<stem>.schemahouse.toml` next to a `.dbml` file that
//! stays the source. The `.dbml` bytes are checked unchanged after every
//! test.

mod common;

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use common::*;
use sh_model::{Dialect, GridPlacer, QualifiedName, TableLayout};
use sh_project::{
    DBML_ADAPTER_ID, FileWatchEvent, ProjectError, SCRATCH_ADAPTER_ID, ScratchSession, WatchConfig,
    add_group_area, area_id_for_group, watch_file_channel,
};

/// A temp folder holding a copy of `fixtures/dbml/<name>`; checks on drop
/// that SchemaHouse never changed the `.dbml`.
struct Dbml {
    tmp: tempfile::TempDir,
    path: PathBuf,
    bytes: Vec<u8>,
}

impl Dbml {
    fn fixture(name: &str) -> Self {
        let text = std::fs::read(repo_root().join("fixtures/dbml").join(name)).unwrap();
        Self::with_bytes(name, text)
    }

    fn with_bytes(name: &str, bytes: Vec<u8>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(name);
        std::fs::write(&path, &bytes).unwrap();
        Dbml { tmp, path, bytes }
    }

    fn dir(&self) -> &Path {
        self.tmp.path()
    }

    /// Replaces the file (as an external editor would) and remembers the
    /// new bytes as the expected ones.
    fn rewrite(&mut self, text: &str) {
        std::fs::write(&self.path, text).unwrap();
        self.bytes = text.as_bytes().to_vec();
    }

    fn import(&self, s: &ScratchSession) -> sh_dbml::DbmlImport {
        let text = s.read_dbml().unwrap();
        sh_dbml::parse(&text, s.dialect().unwrap())
    }
}

impl Drop for Dbml {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        if let Ok(now) = std::fs::read(&self.path) {
            assert_eq!(now, self.bytes, "the .dbml file was modified");
        }
    }
}

fn q(name: &str) -> QualifiedName {
    qn("", name)
}

#[test]
fn creating_writes_a_toml_next_to_the_dbml() {
    let d = Dbml::fixture("basic.dbml");
    let s = ScratchSession::create_dbml(&d.path, Dialect::PostgreSql).unwrap();
    assert_eq!(s.path, d.dir().join("basic.schemahouse.toml"));
    assert!(s.is_dbml());
    assert_eq!(s.doc.source.adapter, DBML_ADAPTER_ID);
    assert_eq!(s.doc.source.dbml.as_deref(), Some("basic.dbml"));
    assert_eq!(s.doc.source.ddl, None);
    assert_eq!(s.dialect(), Some(Dialect::PostgreSql));
    assert_eq!(s.dbml_path(), Some(d.dir().join("basic.dbml")));
    assert!(s.build_input().is_none(), "DBML documents never build");
    let text = std::fs::read_to_string(&s.path).unwrap();
    assert!(text.contains("adapter = \"dbml\""), "{text}");
    assert!(text.contains("dbml = \"basic.dbml\""), "{text}");

    // Loading dispatches on the adapter.
    let back = ScratchSession::load(&s.path).unwrap();
    assert_eq!(back, s);
    assert!(back.is_dbml());
    assert_eq!(back.read_dbml().unwrap().as_bytes(), d.bytes.as_slice());
}

#[test]
fn creating_again_opens_the_existing_document_and_conflicts_are_refused() {
    let d = Dbml::fixture("basic.dbml");
    let mut s = ScratchSession::create_dbml(&d.path, Dialect::PostgreSql).unwrap();
    let import = d.import(&s);
    s.apply_dbml(&import, &GridPlacer::default());
    s.save().unwrap();
    let again = ScratchSession::create_dbml(&d.path, Dialect::MySql).unwrap();
    assert_eq!(again, s, "the existing document is loaded, not replaced");

    // A pasted-SQL document with the same stem is not ours to replace.
    let other = Dbml::fixture("groups.dbml");
    let pasted = ScratchSession::create(
        other.dir(),
        "groups",
        "CREATE TABLE t (id int);",
        Dialect::Sqlite,
    )
    .unwrap();
    let before = std::fs::read(&pasted.path).unwrap();
    let e = ScratchSession::create_dbml(&other.path, Dialect::MySql).unwrap_err();
    assert!(matches!(e, ProjectError::DbmlDocumentTaken { .. }), "{e:?}");
    assert!(e.to_string().contains("groups.schemahouse.toml"), "{e}");
    assert_eq!(std::fs::read(&pasted.path).unwrap(), before);

    // Not a .dbml file name.
    let txt = d.dir().join("schema.txt");
    std::fs::write(&txt, "Table t { id int }").unwrap();
    assert!(matches!(
        ScratchSession::create_dbml(&txt, Dialect::MySql),
        Err(ProjectError::InvalidName(_))
    ));
}

#[test]
fn pasted_sql_documents_still_load_as_pasted_sql() {
    let tmp = tempfile::tempdir().unwrap();
    let s = ScratchSession::create(tmp.path(), "x", "CREATE TABLE t (id int);", Dialect::Sqlite)
        .unwrap();
    let back = ScratchSession::load(&s.path).unwrap();
    assert!(!back.is_dbml());
    assert_eq!(back.doc.source.adapter, SCRATCH_ADAPTER_ID);
    assert!(back.dbml_path().is_none());
    assert!(matches!(
        back.read_dbml(),
        Err(ProjectError::NotScratch { .. })
    ));
}

#[test]
fn first_apply_seeds_colors_and_reports_all_new_groups() {
    let d = Dbml::fixture("groups.dbml");
    let mut s = ScratchSession::create_dbml(&d.path, Dialect::MySql).unwrap();
    let import = d.import(&s);
    let applied = s.apply_dbml(&import, &GridPlacer::default());
    assert_eq!(s.doc.tables.len(), 4);
    assert_eq!(
        applied.new_tables,
        [q("accounts"), q("contacts"), q("deals"), q("notes_log")]
            .into_iter()
            .collect()
    );
    assert_eq!(s.doc.tables[&q("accounts")].color.as_deref(), Some("#abc"));
    assert_eq!(
        s.doc.tables[&q("contacts")].color.as_deref(),
        Some("#00ff00")
    );
    assert_eq!(s.doc.tables[&q("deals")].color, None);
    let names: Vec<&str> = applied.new_groups.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(names, ["sales", "Support Desk"]);
    assert_eq!(applied.dialect, Some(Dialect::MySql));

    // The app turns each reported group into an area.
    let id = add_group_area(&mut s.doc, &applied.new_groups[0], 10, 20, 300, 200).unwrap();
    assert_eq!(id, "sales");
    let area = &s.doc.areas["sales"];
    assert_eq!((area.x, area.y, area.w, area.h), (10, 20, 300, 200));
    assert_eq!(area.label, "sales");
    assert_eq!(area.color.as_deref(), Some("#ff0000"));
    assert_eq!(s.doc.tables[&q("accounts")].area.as_deref(), Some("sales"));
    assert_eq!(s.doc.tables[&q("deals")].area.as_deref(), Some("sales"));
    let id = add_group_area(&mut s.doc, &applied.new_groups[1], 400, 20, 300, 200).unwrap();
    assert_eq!(id, "support-desk");
    assert_eq!(s.doc.areas[&id].label, "Support Desk");
    assert_eq!(s.doc.areas[&id].color, None);
    sh_model::limits::check_diagram(&s.doc).unwrap();
    s.save().unwrap();
}

#[test]
fn area_ids_are_slugged_and_deduplicated_and_bad_labels_are_cut() {
    let mut doc = sh_model::DiagramDoc::new(DBML_ADAPTER_ID, Some(Dialect::MySql));
    assert_eq!(area_id_for_group(&doc, "Sales Team!"), "sales-team");
    assert_eq!(area_id_for_group(&doc, "***"), "group");
    doc.areas.insert("sales".into(), sh_model::Area::default());
    doc.areas
        .insert("sales-2".into(), sh_model::Area::default());
    assert_eq!(area_id_for_group(&doc, "Sales"), "sales-3");

    let long = "é".repeat(2000);
    let hint = sh_dbml::GroupHint {
        name: long.clone(),
        color: Some("not a colour".into()),
        note: None,
        tables: vec![q("missing")],
    };
    let id = add_group_area(&mut doc, &hint, 0, 0, 10, 10).unwrap();
    let area = &doc.areas[&id];
    assert!(area.label.len() <= sh_model::limits::MAX_IDENT_BYTES);
    assert!(long.starts_with(&area.label));
    assert_eq!(area.color, None);
    assert!(!doc.tables.contains_key(&q("missing")), "no entry invented");
    sh_model::limits::check_diagram(&doc).unwrap();
}

#[test]
fn reapplying_keeps_user_positions_colors_and_deleted_areas() {
    let mut d = Dbml::fixture("groups.dbml");
    let mut s = ScratchSession::create_dbml(&d.path, Dialect::MySql).unwrap();
    let import = d.import(&s);
    let applied = s.apply_dbml(&import, &GridPlacer::default());
    for g in &applied.new_groups {
        add_group_area(&mut s.doc, g, 0, 0, 100, 100).unwrap();
    }
    // The user moves and recolours a table and deletes an area.
    let accounts = s.doc.tables.get_mut(&q("accounts")).unwrap();
    accounts.x = 777;
    accounts.y = 888;
    accounts.color = Some("#123456".into());
    s.doc.areas.remove("sales");
    for t in s.doc.tables.values_mut() {
        if t.area.as_deref() == Some("sales") {
            t.area = None;
        }
    }
    let before = s.doc.clone();

    // The .dbml changes colour (and nothing else structural).
    d.rewrite(
        &std::fs::read_to_string(&d.path)
            .unwrap()
            .replace("#ABC", "#FED"),
    );
    let import = d.import(&s);
    let applied = s.apply_dbml(&import, &GridPlacer::default());
    assert!(applied.new_tables.is_empty());
    assert!(applied.new_groups.is_empty(), "{:?}", applied.new_groups);
    assert_eq!(s.doc, before);
    assert_eq!(
        s.doc.tables[&q("accounts")],
        TableLayout {
            x: 777,
            y: 888,
            color: Some("#123456".into()),
            ..before.tables[&q("accounts")].clone()
        }
    );
}

#[test]
fn database_type_changes_update_the_dialect() {
    let mut d = Dbml::with_bytes(
        "shop.dbml",
        b"Project p { database_type: 'PostgreSQL' }\nTable t { id int }\n".to_vec(),
    );
    let mut s = ScratchSession::create_dbml(&d.path, Dialect::PostgreSql).unwrap();
    let import = d.import(&s);
    let applied = s.apply_dbml(&import, &GridPlacer::default());
    assert_eq!(applied.dialect, Some(Dialect::PostgreSql));
    assert!(s.doc.tables.contains_key(&qn("public", "t")));

    d.rewrite("Project p { database_type: 'MySQL' }\nTable t { id int }\n");
    let text = s.read_dbml().unwrap();
    let import = sh_dbml::parse(&text, Dialect::MySql);
    let applied = s.apply_dbml(&import, &GridPlacer::default());
    assert_eq!(applied.dialect, Some(Dialect::MySql));
    assert_eq!(s.dialect(), Some(Dialect::MySql));

    // An unsupported database_type leaves the stored dialect alone.
    d.rewrite("Project p { database_type: 'Snowflake' }\nTable t { id int }\n");
    let import = d.import(&s);
    let applied = s.apply_dbml(&import, &GridPlacer::default());
    assert_eq!(applied.dialect, None);
    assert_eq!(s.dialect(), Some(Dialect::MySql));
}

#[test]
fn added_tables_are_placed_and_dropped_ones_leave() {
    let mut d = Dbml::with_bytes(
        "a.dbml",
        b"Table keep { id int }\nTable gone { id int }\n".to_vec(),
    );
    let mut s = ScratchSession::create_dbml(&d.path, Dialect::Sqlite).unwrap();
    let import = d.import(&s);
    s.apply_dbml(&import, &GridPlacer::default());
    s.doc.tables.get_mut(&q("keep")).unwrap().x = 5000;
    d.rewrite("Table keep { id int }\nTable fresh [headercolor: #010203] { id int }\n");
    let import = d.import(&s);
    let applied = s.apply_dbml(&import, &GridPlacer::default());
    assert_eq!(applied.new_tables, [q("fresh")].into_iter().collect());
    assert_eq!(s.doc.tables[&q("keep")].x, 5000);
    assert!(!s.doc.tables.contains_key(&q("gone")));
    assert_eq!(s.doc.tables[&q("fresh")].color.as_deref(), Some("#010203"));
}

#[test]
fn a_missing_dbml_is_a_typed_error() {
    let d = Dbml::fixture("basic.dbml");
    let s = ScratchSession::create_dbml(&d.path, Dialect::PostgreSql).unwrap();
    let moved = d.dir().join("elsewhere.txt");
    std::fs::rename(&d.path, &moved).unwrap();
    let e = s.read_dbml().unwrap_err();
    assert!(matches!(e, ProjectError::DbmlMissing { .. }), "{e:?}");
    assert!(e.to_string().contains("basic.dbml"), "{e}");
    std::fs::rename(&moved, &d.path).unwrap();
}

#[test]
fn an_oversized_dbml_is_a_typed_error() {
    let mut big = b"Table t { id int }\n".to_vec();
    big.resize(sh_dbml::MAX_DBML_BYTES + 1, b' ');
    let d = Dbml::with_bytes("big.dbml", big);
    let s = ScratchSession::create_dbml(&d.path, Dialect::Sqlite).unwrap();
    let e = s.read_dbml().unwrap_err();
    assert!(matches!(e, ProjectError::DbmlTooLarge { .. }), "{e:?}");
    assert!(e.to_string().contains("big.dbml"), "{e}");
}

#[test]
fn a_non_utf8_dbml_is_unreadable() {
    let d = Dbml::with_bytes("bin.dbml", vec![0xff, 0xfe, 0x00, 0x80]);
    let s = ScratchSession::create_dbml(&d.path, Dialect::Sqlite).unwrap();
    let e = s.read_dbml().unwrap_err();
    assert!(matches!(e, ProjectError::DbmlUnreadable { .. }), "{e:?}");
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[test]
fn a_dbml_symlinked_from_outside_the_folder_is_refused() {
    let outside = Dbml::fixture("basic.dbml");
    let tmp = tempfile::tempdir().unwrap();
    let link = tmp.path().join("linked.dbml");
    if let Err(e) = symlink(&outside.path, &link) {
        eprintln!("skipping: cannot create symlinks here ({e})");
        return;
    }
    let s = ScratchSession::create_dbml(&link, Dialect::PostgreSql).unwrap();
    let e = s.read_dbml().unwrap_err();
    assert!(matches!(e, ProjectError::DbmlOutsideFolder { .. }), "{e:?}");
    assert!(e.to_string().contains("linked.dbml"), "{e}");

    // A link to a file in the same folder is fine.
    let inside = tmp.path().join("real.dbml");
    std::fs::write(&inside, "Table t { id int }\n").unwrap();
    let link2 = tmp.path().join("alias.dbml");
    symlink(&inside, &link2).unwrap();
    let s = ScratchSession::create_dbml(&link2, Dialect::Sqlite).unwrap();
    assert_eq!(s.read_dbml().unwrap(), "Table t { id int }\n");
}

#[test]
fn an_invalid_dbml_document_toml_does_not_load() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("x.schemahouse.toml");
    let mut doc = sh_model::DiagramDoc::new("dbmate", Some(Dialect::Sqlite));
    doc.source.dbml = Some("x.dbml".into());
    std::fs::write(&path, doc.to_toml_string()).unwrap();
    assert!(matches!(
        ScratchSession::load(&path),
        Err(ProjectError::NotScratch { .. })
    ));
}

// ---- single-file watcher (KTD6) ----

const QUIET: Duration = Duration::from_millis(300);
const FIRST: Duration = Duration::from_secs(20);
const TAIL: Duration = Duration::from_millis(2500);

fn collect(rx: &Receiver<FileWatchEvent>, wait: Duration) -> Vec<FileWatchEvent> {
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

#[test]
fn the_watcher_reports_the_dbml_and_ignores_other_files() {
    let mut d = Dbml::fixture("groups.dbml");
    let s = ScratchSession::create_dbml(&d.path, Dialect::MySql).unwrap();
    let (_w, rx) =
        watch_file_channel(&s.dbml_path().unwrap(), WatchConfig { quiet: QUIET }).unwrap();
    std::thread::sleep(Duration::from_millis(300));

    // Other files in the folder, including our own TOML and swap files.
    s.save().unwrap();
    std::fs::write(d.dir().join("other.dbml"), "Table x { id int }").unwrap();
    std::fs::write(d.dir().join(".groups.dbml.swp"), "x").unwrap();
    std::fs::write(d.dir().join("groups.dbml~"), "x").unwrap();
    let events = collect(&rx, Duration::from_secs(3));
    assert!(events.is_empty(), "{events:?}");

    d.rewrite("Table only { id int }\n");
    let events = collect(&rx, FIRST);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, FileWatchEvent::Changed { .. })),
        "{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, FileWatchEvent::Changed { .. }))
            .count(),
        1,
        "one debounced event: {events:?}"
    );
}
