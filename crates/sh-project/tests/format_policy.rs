//! The format-version policy in the storage layer (KTD1, schema-lint U1): a
//! `schemahouse.toml` with keys this build does not know loads read-only and
//! is never written; a snapshot with unknown fields is shown read-only and
//! only a fresh build replaces it.

mod common;

use std::path::Path;

use common::*;
use sh_model::{DiagramDoc, Dialect, GridPlacer, Snapshot};
use sh_project::{
    DiagramResolution, FileLoad, ParseOnlyPolicy, ProjectError, ProjectFiles, ProjectState,
    ScratchSession, TrustPrefs, prepare_update,
};

const UNKNOWN_BLOCK: &str = "\n[layers.\"x\"]\ntables = [\"users\"]\n";

/// A built dbmate-postgres project: trusted prefs and the saved document.
fn built(p: &TempProject) -> (TrustPrefs, DiagramDoc) {
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    prefs.trust_folder(o.project.key());
    let mut status = o.status;
    status.reclassify(&o.project, &prefs);
    let result = fake_build(&o.project, &status, &prefs, shop());
    let saved = o
        .project
        .save_first_build(
            None,
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    (prefs, saved.doc)
}

fn shop() -> sh_model::SchemaModel {
    schema_of(vec![
        table("public", "users", &["id"]),
        table("public", "orders", &["id"]),
    ])
}

/// Appends an unknown block to the file and returns its bytes.
fn add_unknown_keys(path: &Path) -> Vec<u8> {
    let mut text = std::fs::read_to_string(path).unwrap();
    text.push_str(UNKNOWN_BLOCK);
    std::fs::write(path, &text).unwrap();
    std::fs::read(path).unwrap()
}

/// Adds an unknown `provenance` field to the snapshot; returns its bytes.
fn add_unknown_snapshot_field(path: &Path) -> Vec<u8> {
    let text = std::fs::read_to_string(path).unwrap().replacen(
        "\"provenance\": {",
        "\"provenance\": {\n    \"signed_by\": \"abc\",",
        1,
    );
    std::fs::write(path, &text).unwrap();
    std::fs::read(path).unwrap()
}

fn assert_unusable<T: std::fmt::Debug>(r: Result<T, ProjectError>, what: &str) {
    match r {
        Err(ProjectError::FileUnusable { message, .. }) => {
            assert!(message.contains("layers"), "{what}: {message}");
        }
        other => panic!("{what}: expected FileUnusable, got {other:?}"),
    }
}

#[test]
fn a_diagram_with_unknown_keys_loads_read_only_with_a_notice() {
    let tmp = tempfile::tempdir().unwrap();
    let f = ProjectFiles::new(tmp.path(), tmp.path());
    let mut doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    doc.tables.entry(qn("public", "users")).or_default().x = 42;
    std::fs::write(
        f.diagram_path(),
        format!("{}{UNKNOWN_BLOCK}", doc.to_toml_string()),
    )
    .unwrap();

    match f.load_diagram() {
        FileLoad::LoadedReadOnly { value, message } => {
            assert_eq!(value, doc);
            assert!(message.starts_with("schemahouse.toml: "), "{message}");
            assert!(message.contains("layers"), "{message}");
            assert!(message.contains("newer SchemaHouse"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(f.load_diagram().into_loaded(), None, "not editable");
}

#[test]
fn every_writer_refuses_a_diagram_with_unknown_keys() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, _) = built(&p);
    let path = p.migrations().join("schemahouse.toml");
    let before = add_unknown_keys(&path);

    let o = p.open(&prefs);
    let shown = o.status.doc.clone().expect("the known layout is shown");
    let snapshot = o.status.snapshot.clone().unwrap();
    let mut moved = shown.clone();
    moved.tables.get_mut(&qn("public", "users")).unwrap().x = 999;

    assert_unusable(o.project.save_diagram(&moved), "save_diagram");
    assert_unusable(
        o.project.save_diagram_if_unchanged(&moved, Some(&shown)),
        "save_diagram_if_unchanged",
    );
    assert_unusable(
        o.project
            .save_build(&moved, &snapshot, ParseOnlyPolicy::KeepExecuted),
        "save_build",
    );
    assert_unusable(
        o.project.set_dialect(Some(&shown), Dialect::MySql),
        "set_dialect",
    );
    let result = fake_build(&o.project, &o.status, &prefs, shop());
    assert_unusable(
        o.project.save_first_build(
            Some(&shown),
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        ),
        "save_first_build",
    );
    let preview = prepare_update(&snapshot, &result, &o.status.units);
    assert_unusable(
        o.project.save_update(
            &shown,
            &preview,
            &preview.suggested,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        ),
        "save_update",
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn inspect_shows_a_read_only_diagram_without_a_file_error() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, doc) = built(&p);
    let path = p.migrations().join("schemahouse.toml");
    let before = add_unknown_keys(&path);

    let o = p.open(&prefs);
    assert_eq!(o.status.doc, Some(doc), "the saved layout is shown");
    assert!(o.status.file_errors.is_empty());
    assert_eq!(o.status.state, ProjectState::InSync);
    let ro = o
        .status
        .read_only_file(o.project.files().diagram_path())
        .expect("reported read-only");
    assert!(ro.message.contains("layers"), "{}", ro.message);
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // Fixing the file clears the read-only state.
    let fixed = String::from_utf8(before)
        .unwrap()
        .replace(UNKNOWN_BLOCK, "");
    std::fs::write(&path, fixed).unwrap();
    let o = p.open(&prefs);
    assert!(o.status.read_only.is_empty());
    assert!(
        o.status
            .read_only_file(o.project.files().diagram_path())
            .is_none()
    );
}

#[test]
fn a_newer_format_version_is_still_a_file_error() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, _) = built(&p);
    let path = p.migrations().join("schemahouse.toml");
    let text = std::fs::read_to_string(&path).unwrap().replacen(
        "format_version = 1",
        "format_version = 2",
        1,
    );
    std::fs::write(&path, &text).unwrap();
    let o = p.open(&prefs);
    assert_eq!(o.status.doc, None);
    assert!(matches!(o.status.state, ProjectState::FileError(_)));
    assert!(o.status.read_only.is_empty());
}

#[test]
fn a_snapshot_with_unknown_fields_is_shown_and_only_a_fresh_build_replaces_it() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, doc) = built(&p);
    let spath = p.migrations().join("schemahouse.snapshot.json");
    let mirror = p.migrations().join("schemahouse.dbml");
    std::fs::remove_file(&mirror).unwrap();
    let before = add_unknown_snapshot_field(&spath);

    let o = p.open(&prefs);
    let shown = o.status.snapshot.clone().expect("the schema is shown");
    assert!(shown.schema.table(&qn("public", "users")).is_some());
    assert_eq!(o.status.state, ProjectState::InSync);
    let ro = o
        .status
        .read_only_file(o.project.files().snapshot_path())
        .expect("reported read-only");
    assert!(
        ro.message.contains("provenance.signed_by"),
        "{}",
        ro.message
    );

    // No mirror is written from it, and the snapshot stays as it is.
    assert_eq!(o.project.files().ensure_mirror().unwrap(), None);
    assert!(!mirror.exists());
    assert_eq!(std::fs::read(&spath).unwrap(), before);

    // A rebuild writes a fresh snapshot without the unknown field.
    let result = fake_build(&o.project, &o.status, &prefs, shop());
    let report = o
        .project
        .save_build(&doc, &result.to_snapshot(), ParseOnlyPolicy::KeepExecuted)
        .unwrap();
    assert!(report.saved());
    let text = std::fs::read_to_string(&spath).unwrap();
    assert!(!text.contains("signed_by"), "{text}");
    Snapshot::from_json_str(&text).expect("a clean snapshot");
    assert!(mirror.exists(), "the fresh build writes the mirror");
}

#[test]
fn a_scratch_document_with_unknown_keys_is_refused_as_newer() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("shop.schemahouse.toml");
    let mut doc = DiagramDoc::new("pasted", Some(Dialect::PostgreSql));
    doc.source.ddl = Some("CREATE TABLE t (id int);".into());
    let text = format!("{}{UNKNOWN_BLOCK}", doc.to_toml_string());
    std::fs::write(&path, &text).unwrap();

    let err = ScratchSession::load(&path).unwrap_err();
    assert!(
        matches!(
            &err,
            ProjectError::File {
                source: sh_model::Error::UnknownKeys { .. },
                ..
            }
        ),
        "{err:?}"
    );
    let msg = err.to_string();
    assert!(msg.contains("newer SchemaHouse"), "{msg}");
    assert!(msg.contains("layers"), "{msg}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn a_conflict_side_with_unknown_keys_is_labelled_newer_and_cannot_be_resolved() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, base) = built(&p);
    let path = p.migrations().join("schemahouse.toml");
    let ours = base.to_toml_string();
    let theirs = format!("{ours}{UNKNOWN_BLOCK}");
    let text = format!("<<<<<<< HEAD\n{ours}=======\n{theirs}>>>>>>> feature/x\n");
    std::fs::write(&path, &text).unwrap();

    let o = p.open(&prefs);
    let c = o.status.conflicts.diagram.clone().expect("a conflict");
    assert!(c.written_by_newer());
    let why = c.theirs.as_ref().unwrap_err();
    assert!(why.contains("written by a newer SchemaHouse"), "{why}");
    assert!(c.ours.is_ok(), "our side still parses");
    assert!(c.mine().is_none() && c.theirs().is_none());
    assert!(c.merge_per_table().is_none());
    for resolution in [
        DiagramResolution::UseMine,
        DiagramResolution::UseTheirs,
        DiagramResolution::Merged(base.clone()),
    ] {
        assert!(matches!(
            o.project.resolve_diagram_conflict(&c, resolution),
            Err(ProjectError::FileUnusable { .. })
        ));
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}
