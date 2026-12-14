//! U11 conflicts: AE6 (conflicted schemahouse.toml → state, backup first,
//! mine / theirs / merge per table), per-table merge rules, the snapshot
//! "take either side" + drift scenario, external-change merges, and the
//! marker parser.

mod common;

use std::collections::BTreeMap;

use common::*;
use sh_model::{
    BuiltFrom, DiagramDoc, GridPlacer, Note, Snapshot, Suppression, SuppressionKey, TableLayout,
    Viewpoint, ViewpointTable,
};
use sh_project::{
    DiagramResolution, MergeKey, ParseOnlyPolicy, ProjectError, ProjectState, Side, TrustPrefs,
    backup_conflicted, merge_external, merge_three_way, split_conflict,
};

/// The fixture built and saved; returns the prefs (trusted) and the doc.
fn built(p: &TempProject) -> (TrustPrefs, DiagramDoc) {
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    prefs.trust_folder(o.project.key());
    let mut status = o.status;
    status.reclassify(&o.project, &prefs);
    let schema = schema_of(vec![
        table("public", "users", &["id"]),
        table("public", "orders", &["id"]),
    ]);
    let result = fake_build(&o.project, &status, &prefs, schema);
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

fn moved(doc: &DiagramDoc, table: &str, x: i32, y: i32) -> DiagramDoc {
    let mut d = doc.clone();
    d.tables
        .get_mut(&qn("public", table))
        .map(|t| {
            t.x = x;
            t.y = y;
        })
        .expect("table exists");
    d
}

/// A whole-file conflict in git's `diff3` style.
fn diff3(ours: &str, base: &str, theirs: &str) -> String {
    format!(
        "<<<<<<< HEAD\n{ours}||||||| merged common ancestors\n{base}=======\n{theirs}>>>>>>> feature/audit\n"
    )
}

/// A whole-file conflict in git's default style (no base).
fn merge_style(ours: &str, theirs: &str) -> String {
    format!("<<<<<<< HEAD\n{ours}=======\n{theirs}>>>>>>> 1a2b3c4 (Add tables)\n")
}

#[test]
fn ae6_conflicted_toml_is_backed_up_first_and_merge_per_table_combines_both_sides() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, base) = built(&p);
    let ours = moved(&base, "users", 1000, 0);
    let theirs = moved(&base, "orders", 0, 2000);
    let conflicted = diff3(
        &ours.to_toml_string(),
        &base.to_toml_string(),
        &theirs.to_toml_string(),
    );
    let path = p.migrations().join("schemahouse.toml");
    std::fs::write(&path, &conflicted).unwrap();

    let o = p.open(&prefs);
    assert_eq!(
        o.status.state,
        ProjectState::Conflicted {
            diagram: true,
            snapshot: false
        }
    );
    let c = o
        .status
        .conflicts
        .diagram
        .clone()
        .expect("diagram conflict");
    // The backup exists before any choice, as a new file with the exact bytes.
    assert!(
        c.backup.ends_with("schemahouse.toml.conflict-1"),
        "{:?}",
        c.backup
    );
    assert_eq!(std::fs::read_to_string(&c.backup).unwrap(), conflicted);
    assert_eq!(
        (c.labels.ours.as_str(), c.labels.theirs.as_str()),
        ("HEAD", "feature/audit")
    );
    assert_eq!(c.labels.base.as_deref(), Some("merged common ancestors"));
    assert_eq!(c.mine(), Some(&ours));
    assert_eq!(c.theirs(), Some(&theirs));

    // SchemaHouse refuses to overwrite the conflicted file.
    assert!(matches!(
        o.project.save_diagram(&base),
        Err(ProjectError::ConflictMarkers { .. })
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), conflicted);

    // Opening again reuses the identical backup.
    let again = p.open(&prefs);
    assert_eq!(again.status.conflicts.diagram.unwrap().backup, c.backup);
    assert!(!p.migrations().join("schemahouse.toml.conflict-2").exists());

    let merged = c.merge_per_table().unwrap();
    assert!(merged.is_clean(), "{:?}", merged.conflicts);
    assert_eq!(
        merged.merged.tables[&qn("public", "users")],
        TableLayout::at(1000, 0)
    );
    assert_eq!(
        merged.merged.tables[&qn("public", "orders")],
        TableLayout::at(0, 2000)
    );

    let doc = o
        .project
        .resolve_diagram_conflict(&c, DiagramResolution::Merged(merged.merged.clone()))
        .unwrap();
    assert_eq!(doc, merged.merged);
    let o = p.open(&prefs);
    assert_eq!(o.status.state, ProjectState::InSync);
    assert_eq!(o.status.doc, Some(merged.merged));
}

#[test]
fn read_only_inspection_reports_a_conflicted_toml_without_writing_a_backup() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, base) = built(&p);
    let conflicted = diff3(
        &moved(&base, "users", 1000, 0).to_toml_string(),
        &base.to_toml_string(),
        &moved(&base, "orders", 0, 2000).to_toml_string(),
    );
    let path = p.migrations().join("schemahouse.toml");
    std::fs::write(&path, &conflicted).unwrap();
    let before = p.files();

    let o = p.open_read_only(&prefs);
    assert_eq!(
        o.status.state,
        ProjectState::Conflicted {
            diagram: true,
            snapshot: false
        }
    );
    // Reported without sides (those need the backup), and no file appeared.
    assert!(o.status.conflicts.diagram.is_none());
    let u = &o.status.conflicts.unreadable;
    assert_eq!(u.len(), 1, "{u:?}");
    assert!(u[0].path.ends_with("db/migrations/schemahouse.toml"));
    assert_eq!(u[0].backup, None);
    assert_eq!(p.files(), before);

    // The app's open still backs the file up first (AE6).
    let st = o
        .project
        .inspect(&registry(), &prefs)
        .expect("interactive inspect");
    assert!(st.conflicts.diagram.is_some());
    assert!(p.migrations().join("schemahouse.toml.conflict-1").is_file());
}

#[test]
fn read_only_inspection_reports_a_conflicted_snapshot_without_writing_a_backup() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, _) = built(&p);
    let snap = p.snapshot_text();
    let path = p.migrations().join("schemahouse.snapshot.json");
    std::fs::write(&path, merge_style(&snap, &snap)).unwrap();
    let before = p.files();

    let o = p.open_read_only(&prefs);
    assert_eq!(
        o.status.state,
        ProjectState::Conflicted {
            diagram: false,
            snapshot: true
        }
    );
    assert!(o.status.conflicts.snapshot.is_none());
    assert!(
        o.status.conflicts.unreadable[0]
            .path
            .ends_with("schemahouse.snapshot.json")
    );
    assert_eq!(p.files(), before);
}

#[test]
fn ae6_use_mine_and_use_theirs() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, base) = built(&p);
    let ours = moved(&base, "users", 1, 1);
    let theirs = moved(&base, "users", 2, 2);
    let path = p.migrations().join("schemahouse.toml");
    let text = merge_style(&ours.to_toml_string(), &theirs.to_toml_string());

    std::fs::write(&path, &text).unwrap();
    let o = p.open(&prefs);
    let c = o.status.conflicts.diagram.clone().unwrap();
    assert_eq!(c.labels.theirs, "1a2b3c4 (Add tables)");
    o.project
        .resolve_diagram_conflict(&c, DiagramResolution::UseTheirs)
        .unwrap();
    assert_eq!(p.open(&prefs).status.doc, Some(theirs));

    std::fs::write(&path, &text).unwrap();
    let o = p.open(&prefs);
    let c = o.status.conflicts.diagram.clone().unwrap();
    o.project
        .resolve_diagram_conflict(&c, DiagramResolution::UseMine)
        .unwrap();
    assert_eq!(p.open(&prefs).status.doc, Some(ours));
}

#[test]
fn resolution_requires_the_backup() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, base) = built(&p);
    let text = merge_style(
        &moved(&base, "users", 1, 1).to_toml_string(),
        &moved(&base, "users", 2, 2).to_toml_string(),
    );
    std::fs::write(p.migrations().join("schemahouse.toml"), &text).unwrap();
    let o = p.open(&prefs);
    let c = o.status.conflicts.diagram.clone().unwrap();
    std::fs::remove_file(&c.backup).unwrap();
    assert!(matches!(
        o.project
            .resolve_diagram_conflict(&c, DiagramResolution::UseMine),
        Err(ProjectError::BackupMissing { .. })
    ));
}

#[test]
fn merge_per_table_asks_for_a_table_moved_on_both_sides_and_applies_one_sided_changes() {
    let base = {
        let mut d = DiagramDoc::new("dbmate", Some(pg()));
        d.tables
            .insert(qn("public", "users"), TableLayout::at(0, 0));
        d.tables
            .insert(qn("public", "orders"), TableLayout::at(400, 0));
        d.tables
            .insert(qn("public", "gone"), TableLayout::at(800, 0));
        d
    };
    let mut ours = moved(&base, "users", 10, 10);
    ours.notes.insert(
        "n1".into(),
        Note {
            x: 0,
            y: 500,
            w: 100,
            h: 50,
            text: "mine".into(),
            ..Note::default()
        },
    );
    let mut theirs = moved(&moved(&base, "users", 20, 20), "orders", 444, 0);
    theirs.tables.remove(&qn("public", "gone"));

    let m = merge_three_way(&ours, Some(&base), &theirs);
    assert_eq!(m.conflicts, vec![MergeKey::Table(qn("public", "users"))]);
    // One-sided changes applied without asking.
    assert_eq!(
        m.merged.tables[&qn("public", "orders")],
        TableLayout::at(444, 0)
    );
    assert!(!m.merged.tables.contains_key(&qn("public", "gone")));
    assert!(m.merged.notes.contains_key("n1"));

    // Nothing is guessed for the conflicted table.
    assert_eq!(
        m.resolve_with(&BTreeMap::new()),
        Err(vec![MergeKey::Table(qn("public", "users"))])
    );
    let theirs_pick = m
        .resolve_with(&BTreeMap::from([(
            MergeKey::Table(qn("public", "users")),
            Side::Theirs,
        )]))
        .unwrap();
    assert_eq!(
        theirs_pick.tables[&qn("public", "users")],
        TableLayout::at(20, 20)
    );
    assert_eq!(
        theirs_pick.tables[&qn("public", "orders")],
        TableLayout::at(444, 0)
    );
    let mine_pick = m
        .resolve_with(&BTreeMap::from([(
            MergeKey::Table(qn("public", "users")),
            Side::Mine,
        )]))
        .unwrap();
    assert_eq!(
        mine_pick.tables[&qn("public", "users")],
        TableLayout::at(10, 10)
    );
}

#[test]
fn merge_without_a_base_keeps_one_sided_tables_and_asks_for_differences() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, base) = built(&p);
    let mut ours = base.clone();
    ours.tables
        .insert(qn("public", "a_ours"), TableLayout::at(5, 5));
    let mut theirs = moved(&base, "orders", 9, 9);
    theirs
        .tables
        .insert(qn("public", "b_theirs"), TableLayout::at(7, 7));
    std::fs::write(
        p.migrations().join("schemahouse.toml"),
        merge_style(&ours.to_toml_string(), &theirs.to_toml_string()),
    )
    .unwrap();
    let o = p.open(&prefs);
    let c = o.status.conflicts.diagram.clone().unwrap();
    assert!(c.base.is_none());
    let m = c.merge_per_table().unwrap();
    assert!(m.merged.tables.contains_key(&qn("public", "a_ours")));
    assert!(m.merged.tables.contains_key(&qn("public", "b_theirs")));
    // Without a base, which side moved orders is unknown: ask.
    assert_eq!(m.conflicts, vec![MergeKey::Table(qn("public", "orders"))]);
}

#[test]
fn backup_takes_the_next_free_number_and_never_overwrites() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("schemahouse.toml");
    std::fs::write(&file, "x").unwrap();
    std::fs::write(tmp.path().join("schemahouse.toml.conflict-1"), "older").unwrap();
    let b = backup_conflicted(&file, b"<<<<<<< a\n").unwrap();
    assert_eq!(b, tmp.path().join("schemahouse.toml.conflict-2"));
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("schemahouse.toml.conflict-1")).unwrap(),
        "older"
    );
    assert_eq!(backup_conflicted(&file, b"<<<<<<< a\n").unwrap(), b);
    assert_eq!(
        backup_conflicted(&file, b"other").unwrap(),
        tmp.path().join("schemahouse.toml.conflict-3")
    );
}

/// Two branches each added a migration; the snapshot conflicts. `mine_ts`
/// and `theirs_ts` are the two migrations' versions.
fn snapshot_conflict_then_theirs(mine_ts: &str, theirs_ts: &str) -> sh_project::NewMigrations {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, _) = built(&p);
    let base_snap = Snapshot::from_json_str(&p.snapshot_text()).unwrap();
    // After `git merge` both migration files are present (no file conflict).
    p.add_migration(
        &format!("{mine_ts}_mine.sql"),
        "CREATE TABLE mine (id int);",
    );
    p.add_migration(
        &format!("{theirs_ts}_theirs.sql"),
        "CREATE TABLE theirs (id int);",
    );
    let units = p.open(&prefs).status.units;
    let with = |id: &str| {
        let u = units.iter().find(|u| u.id == id).unwrap();
        let mut s = base_snap.clone();
        s.built_from.push(BuiltFrom {
            unit_id: u.id.clone(),
            fingerprint: u.fingerprint.clone(),
        });
        s.schema.insert_table(table(
            "public",
            if id == mine_ts { "mine" } else { "theirs" },
            &["id"],
        ));
        s
    };
    let ours = with(mine_ts);
    let theirs = with(theirs_ts);
    std::fs::write(
        p.migrations().join("schemahouse.snapshot.json"),
        merge_style(&ours.to_json_string(), &theirs.to_json_string()),
    )
    .unwrap();

    let o = p.open(&prefs);
    assert_eq!(
        o.status.state,
        ProjectState::Conflicted {
            diagram: false,
            snapshot: true
        }
    );
    let c = o.status.conflicts.snapshot.clone().unwrap();
    assert!(c.backup.ends_with("schemahouse.snapshot.json.conflict-1"));
    assert_eq!(c.side(Side::Mine), Some(&ours));
    let taken = o
        .project
        .resolve_snapshot_conflict(&c, Side::Theirs)
        .unwrap();
    assert_eq!(taken, theirs);

    // No Docker needed for the resolution; drift now offers our migration.
    let o = p.open(&prefs);
    let ProjectState::NewMigrations(n) = o.status.state else {
        panic!("{:?}", o.status.state)
    };
    let ids: Vec<_> = n.added.iter().map(|u| u.id.clone()).collect();
    assert_eq!(ids, vec![mine_ts.to_string()]);
    n
}

#[test]
fn conflicted_snapshot_resolved_as_theirs_reports_our_later_migration_as_new() {
    let n = snapshot_conflict_then_theirs("20240302000000", "20240301000000");
    assert!(!n.is_out_of_order());
}

#[test]
fn conflicted_snapshot_resolved_as_theirs_reports_our_earlier_migration_as_new_out_of_order() {
    let n = snapshot_conflict_then_theirs("20240301000000", "20240302000000");
    assert!(n.is_out_of_order());
    assert_eq!(n.out_of_order.len(), 1);
}

#[test]
fn external_rewrite_reloads_and_a_pending_local_move_of_another_table_survives() {
    let p = TempProject::fixture("dbmate-postgres");
    let (prefs, base) = built(&p);
    let o = p.open(&prefs);
    // The app moved `users` locally; autosave hasn't run yet.
    let local = moved(&base, "users", 321, 123);
    // Meanwhile another tool (or `git pull`) rewrote the file.
    let external = moved(&base, "orders", -500, 40);
    std::fs::write(
        p.migrations().join("schemahouse.toml"),
        external.to_toml_string().replace('\n', "\r\n"),
    )
    .unwrap();
    let reloaded = o.project.files().load_diagram().into_loaded().unwrap();
    assert_eq!(reloaded, external);

    let m = merge_external(&local, &base, &reloaded);
    assert!(m.is_clean());
    assert_eq!(
        m.merged.tables[&qn("public", "users")],
        TableLayout::at(321, 123)
    );
    assert_eq!(
        m.merged.tables[&qn("public", "orders")],
        TableLayout::at(-500, 40)
    );
    o.project.save_diagram(&m.merged).unwrap();
    assert_eq!(p.open(&prefs).status.doc, Some(m.merged));

    // The same table changed on both sides goes to the resolver.
    let local = moved(&base, "orders", 1, 1);
    let m = merge_external(&local, &base, &reloaded);
    assert_eq!(m.conflicts, vec![MergeKey::Table(qn("public", "orders"))]);
}

#[test]
fn split_conflict_handles_regions_labels_crlf_and_errors() {
    let text = "a\n<<<<<<< HEAD\nb1\n=======\nb2\n>>>>>>> topic\nc\n<<<<<<< HEAD\nd1\n||||||| base\nd0\n=======\nd2\n>>>>>>> topic\n";
    let s = split_conflict(text).unwrap();
    assert_eq!(s.ours, "a\nb1\nc\nd1\n");
    assert_eq!(s.theirs, "a\nb2\nc\nd2\n");
    assert_eq!(s.base, None, "only one region had a base");
    assert_eq!(s.regions, 2);
    assert_eq!(
        (s.labels.ours.as_str(), s.labels.theirs.as_str()),
        ("HEAD", "topic")
    );

    let crlf = "x\r\n<<<<<<< HEAD\r\ny1\r\n||||||| b\r\ny0\r\n=======\r\ny2\r\n>>>>>>> t\r\n";
    let s = split_conflict(crlf).unwrap();
    assert_eq!(s.ours, "x\r\ny1\r\n");
    assert_eq!(s.base.as_deref(), Some("x\r\ny0\r\n"));
    assert_eq!(s.labels.base.as_deref(), Some("b"));

    let bare = "<<<<<<<\nq\n=======\nr\n>>>>>>>\n";
    let s = split_conflict(bare).unwrap();
    assert_eq!(
        (s.labels.ours.as_str(), s.labels.theirs.as_str()),
        ("mine", "theirs")
    );

    assert!(split_conflict("plain\n").is_err());
    assert!(split_conflict("<<<<<<< a\nx\n").is_err());
    assert!(split_conflict("<<<<<<< a\n<<<<<<< b\n").is_err());
    assert!(split_conflict(">>>>>>> a\n").is_err());
    // Longer marker-like lines are ordinary text.
    assert!(split_conflict("<<<<<<<< not a marker\n").is_err());
}

// ---- lint suppressions and rule switches (schema-lint plan U2) -------------

fn lint_base() -> DiagramDoc {
    let mut d = DiagramDoc::new("dbmate", Some(pg()));
    d.tables
        .insert(qn("public", "accounts"), TableLayout::at(0, 0));
    d.tables
        .insert(qn("public", "orders"), TableLayout::at(400, 0));
    d.tables
        .insert(qn("public", "users"), TableLayout::at(800, 0));
    d
}

fn npk() -> SuppressionKey {
    SuppressionKey::table("no-primary-key")
}

fn fk_key() -> SuppressionKey {
    SuppressionKey::columns("fk-without-index", ["user_id"])
}

fn suppressed(doc: &DiagramDoc, table: &str, key: SuppressionKey, reason: &str) -> DiagramDoc {
    let mut d = doc.clone();
    d.tables
        .get_mut(&qn("public", table))
        .expect("table exists")
        .suppress
        .insert(
            key,
            Suppression {
                reason: reason.into(),
            },
        );
    d
}

fn orders(doc: &DiagramDoc) -> &TableLayout {
    &doc.tables[&qn("public", "orders")]
}

#[test]
fn a_suppression_and_a_move_of_the_same_table_merge_cleanly() {
    let base = lint_base();
    let ours = suppressed(&base, "orders", npk(), "log");
    let theirs = moved(&base, "orders", 1, 2);
    for (mine, theirs) in [(&ours, &theirs), (&theirs, &ours)] {
        for b in [Some(&base), None] {
            let m = merge_three_way(mine, b, theirs);
            if b.is_none() {
                // Without a base, the moved layout differs: asked, but the
                // suppression is kept either way.
                assert_eq!(m.conflicts, vec![MergeKey::Table(qn("public", "orders"))]);
                for side in [Side::Mine, Side::Theirs] {
                    let doc = m
                        .resolve_with(&BTreeMap::from([(
                            MergeKey::Table(qn("public", "orders")),
                            side,
                        )]))
                        .unwrap();
                    assert!(orders(&doc).suppress.contains_key(&npk()));
                }
                continue;
            }
            assert!(m.is_clean(), "{:?}", m.conflicts);
            assert_eq!((orders(&m.merged).x, orders(&m.merged).y), (1, 2));
            assert_eq!(orders(&m.merged).suppress[&npk()].reason, "log");
        }
    }
}

#[test]
fn a_drop_against_a_suppression_is_a_table_conflict_never_an_orphan() {
    let base = lint_base();
    let mut dropped = base.clone();
    dropped.tables.remove(&qn("public", "orders"));
    let sup = suppressed(&base, "orders", npk(), "log");
    let key = MergeKey::Table(qn("public", "orders"));

    // Mine drops, theirs suppresses.
    let m = merge_three_way(&dropped, Some(&base), &sup);
    assert_eq!(m.conflicts, vec![key.clone()]);
    assert!(!m.merged.tables.contains_key(&qn("public", "orders")));
    let doc = m
        .resolve_with(&BTreeMap::from([(key.clone(), Side::Theirs)]))
        .unwrap();
    assert_eq!(orders(&doc), orders(&sup));
    let doc = m
        .resolve_with(&BTreeMap::from([(key.clone(), Side::Mine)]))
        .unwrap();
    assert!(!doc.tables.contains_key(&qn("public", "orders")));

    // Mine suppresses, theirs drops: provisionally mine, suppression kept.
    let m = merge_three_way(&sup, Some(&base), &dropped);
    assert_eq!(m.conflicts, vec![key.clone()]);
    assert_eq!(orders(&m.merged), orders(&sup));
    let doc = m
        .resolve_with(&BTreeMap::from([(key, Side::Theirs)]))
        .unwrap();
    assert!(!doc.tables.contains_key(&qn("public", "orders")));
}

#[test]
fn the_same_suppression_edited_on_both_sides_is_one_suppression_conflict() {
    let base = suppressed(&lint_base(), "orders", npk(), "old");
    let ours = suppressed(&base, "orders", npk(), "mine");
    let theirs = suppressed(&base, "orders", npk(), "theirs");
    let m = merge_three_way(&ours, Some(&base), &theirs);
    let key = MergeKey::Suppression(qn("public", "orders"), npk());
    assert_eq!(m.conflicts, vec![key.clone()]);
    let doc = m
        .resolve_with(&BTreeMap::from([(key, Side::Theirs)]))
        .unwrap();
    assert_eq!(orders(&doc).suppress[&npk()].reason, "theirs");
    // An unsuppress on one side applies.
    let mut removed = base.clone();
    removed
        .tables
        .get_mut(&qn("public", "orders"))
        .unwrap()
        .suppress
        .clear();
    let m = merge_three_way(&removed, Some(&base), &base);
    assert!(m.is_clean());
    assert!(orders(&m.merged).suppress.is_empty());
}

#[test]
fn mixed_choices_for_a_table_and_its_suppressions_keep_every_chosen_suppression() {
    let base = suppressed(&lint_base(), "orders", npk(), "old");
    let ours = suppressed(
        &suppressed(&moved(&base, "orders", 10, 10), "orders", npk(), "mine"),
        "orders",
        fk_key(),
        "ours only",
    );
    let theirs = suppressed(
        &suppressed(&moved(&base, "orders", 20, 20), "orders", npk(), "theirs"),
        "orders",
        SuppressionKey::index("redundant-index", "idx"),
        "theirs only",
    );
    let m = merge_three_way(&ours, Some(&base), &theirs);
    let table = MergeKey::Table(qn("public", "orders"));
    let sup = MergeKey::Suppression(qn("public", "orders"), npk());
    assert_eq!(m.conflicts, vec![table.clone(), sup.clone()]);
    let doc = m
        .resolve_with(&BTreeMap::from([(table, Side::Mine), (sup, Side::Theirs)]))
        .unwrap();
    let o = orders(&doc);
    assert_eq!((o.x, o.y), (10, 10));
    assert_eq!(o.suppress.len(), 3);
    assert_eq!(o.suppress[&npk()].reason, "theirs");
    assert_eq!(o.suppress[&fk_key()].reason, "ours only");
    assert_eq!(
        DiagramDoc::from_toml_str(&doc.to_toml_string()).unwrap(),
        doc
    );
}

#[test]
fn rule_switches_merge_per_rule() {
    let base = lint_base();
    let mut ours = base.clone();
    ours.lint.disabled_rules.insert("isolated-table".into());
    let mut theirs = base.clone();
    theirs.lint.disabled_rules.insert("no-primary-key".into());
    let m = merge_three_way(&ours, Some(&base), &theirs);
    assert!(m.is_clean());
    assert!(!m.merged.rule_enabled("isolated-table"));
    assert!(!m.merged.rule_enabled("no-primary-key"));

    // Re-enabling on one side applies; without a base it is kept off.
    let m = merge_three_way(&base, Some(&ours), &ours);
    assert!(m.is_clean());
    assert!(m.merged.rule_enabled("isolated-table"));
    let m = merge_three_way(&base, None, &ours);
    assert!(m.is_clean());
    assert!(!m.merged.rule_enabled("isolated-table"));
}

/// Runs `git merge-file -p` (with `--diff3` when `diff3`) and expects a
/// conflict; returns the conflicted text.
fn git_conflict(base: &DiagramDoc, ours: &DiagramDoc, theirs: &DiagramDoc, diff3: bool) -> String {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, doc: &DiagramDoc| {
        let p = dir.path().join(name);
        std::fs::write(&p, doc.to_toml_string()).unwrap();
        p
    };
    let (o, b, t) = (
        write("ours.toml", ours),
        write("base.toml", base),
        write("theirs.toml", theirs),
    );
    let mut cmd = std::process::Command::new("git");
    cmd.args(["merge-file", "-p"]);
    if diff3 {
        cmd.arg("--diff3");
    }
    let out = cmd
        .arg(&o)
        .arg(&b)
        .arg(&t)
        .output()
        .expect("git must be installed");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.code().is_some_and(|c| c > 0),
        "expected a same-gap conflict:\n{text}"
    );
    text
}

fn resolver_merge(text: &str) -> sh_project::MergeOutcome {
    let sides = split_conflict(text).unwrap();
    let parse = |t: &str| DiagramDoc::from_toml_str(t).unwrap();
    let base = sides.base.as_deref().map(parse);
    merge_three_way(&parse(&sides.ours), base.as_ref(), &parse(&sides.theirs))
}

#[test]
fn same_gap_git_conflicts_are_settled_by_merge_per_table() {
    let base = lint_base();
    let mut rule_a = base.clone();
    rule_a.lint.disabled_rules.insert("isolated-table".into());
    let mut rule_b = base.clone();
    rule_b.lint.disabled_rules.insert("no-primary-key".into());
    let archive = {
        let mut d = base.clone();
        d.tables
            .insert(qn("public", "orders_archive"), TableLayout::at(5, 5));
        d
    };
    let cases = [
        (
            "two suppressions on one table",
            suppressed(&base, "orders", npk(), "a"),
            suppressed(&base, "orders", fk_key(), "b"),
        ),
        ("two first rule switches", rule_a, rule_b),
        (
            "a suppression and a table sorting right after",
            suppressed(&base, "orders", npk(), "a"),
            archive,
        ),
    ];
    for (what, ours, theirs) in cases {
        let m = resolver_merge(&git_conflict(&base, &ours, &theirs, true));
        assert!(m.is_clean(), "{what}: {:?}", m.conflicts);
        let both = merge_three_way(&ours, Some(&base), &theirs);
        assert!(both.is_clean(), "{what}");
        assert_eq!(m.merged, both.merged, "{what}");
        for side in [&ours, &theirs] {
            for (t, layout) in &side.tables {
                for key in layout.suppress.keys() {
                    assert!(m.merged.tables[t].suppress.contains_key(key), "{what}");
                }
            }
            assert!(
                m.merged
                    .lint
                    .disabled_rules
                    .is_superset(&side.lint.disabled_rules)
            );
            assert!(side.tables.keys().all(|t| m.merged.tables.contains_key(t)));
        }
    }
}

#[test]
fn same_gap_git_conflicts_on_the_last_block_and_on_a_drop() {
    // `orders` is the last block in the file.
    let mut base = lint_base();
    base.tables.remove(&qn("public", "users"));
    let area = {
        let mut d = base.clone();
        d.tables.get_mut(&qn("public", "orders")).unwrap().area = Some("core".into());
        d
    };
    let sup = suppressed(&base, "orders", npk(), "log");
    let mut dropped = base.clone();
    dropped.tables.remove(&qn("public", "orders"));
    let table = MergeKey::Table(qn("public", "orders"));

    // With a base: the area and the suppression both apply.
    let m = resolver_merge(&git_conflict(&base, &area, &sup, true));
    assert!(m.is_clean(), "{:?}", m.conflicts);
    assert_eq!(orders(&m.merged).area.as_deref(), Some("core"));
    assert!(orders(&m.merged).suppress.contains_key(&npk()));
    // The drop is one table conflict.
    let m = resolver_merge(&git_conflict(&base, &dropped, &sup, true));
    assert_eq!(m.conflicts, vec![table.clone()]);

    // Without a base (git's default style).
    let m = resolver_merge(&git_conflict(&base, &area, &sup, false));
    assert_eq!(m.conflicts, vec![table.clone()]);
    for side in [Side::Mine, Side::Theirs] {
        let doc = m
            .resolve_with(&BTreeMap::from([(table.clone(), side)]))
            .unwrap();
        assert!(orders(&doc).suppress.contains_key(&npk()));
    }
    let m = resolver_merge(&git_conflict(&base, &dropped, &sup, false));
    assert!(m.is_clean(), "{:?}", m.conflicts);
    assert_eq!(orders(&m.merged), orders(&sup));
}

// ---- viewpoints (focus-views plan U3, KTD7) --------------------------------

const BILLING: &str = "billing-3f9a";

/// [`lint_base`] plus Billing holding all three tables.
fn vp_base() -> DiagramDoc {
    let mut d = lint_base();
    d.viewpoints.insert(
        BILLING.into(),
        Viewpoint {
            name: "Billing".into(),
            tables: ["accounts", "orders", "users"]
                .iter()
                .enumerate()
                .map(|(i, t)| (qn("public", t), ViewpointTable::at(i as i32 * 100, 0)))
                .collect(),
        },
    );
    d
}

fn vp_moved(doc: &DiagramDoc, id: &str, table: &str, x: i32, y: i32) -> DiagramDoc {
    let mut d = doc.clone();
    d.viewpoints
        .get_mut(id)
        .expect("viewpoint exists")
        .tables
        .insert(qn("public", table), ViewpointTable::at(x, y));
    d
}

fn member(doc: &DiagramDoc, id: &str, table: &str) -> Option<ViewpointTable> {
    doc.viewpoints[id].tables.get(&qn("public", table)).copied()
}

#[test]
fn different_members_changed_on_each_side_merge_cleanly() {
    let base = vp_base();
    let ours = vp_moved(&base, BILLING, "accounts", 1, 1);
    let theirs = vp_moved(&base, BILLING, "users", 2, 2);
    for (mine, theirs) in [(&ours, &theirs), (&theirs, &ours)] {
        let m = merge_three_way(mine, Some(&base), theirs);
        assert!(m.is_clean(), "{:?}", m.conflicts);
        assert_eq!(
            member(&m.merged, BILLING, "accounts"),
            Some(ViewpointTable::at(1, 1))
        );
        assert_eq!(
            member(&m.merged, BILLING, "users"),
            Some(ViewpointTable::at(2, 2))
        );
        // The whole diagram's tables are untouched.
        assert_eq!(m.merged.tables, base.tables);
    }
}

#[test]
fn the_same_member_moved_differently_is_one_member_conflict() {
    let base = vp_base();
    let ours = vp_moved(&base, BILLING, "orders", 1, 1);
    let theirs = vp_moved(&base, BILLING, "orders", 2, 2);
    let key = MergeKey::ViewpointTable(BILLING.into(), qn("public", "orders"));
    for b in [Some(&base), None] {
        let m = merge_three_way(&ours, b, &theirs);
        assert_eq!(m.conflicts, vec![key.clone()]);
        assert_eq!(
            member(&m.merged, BILLING, "orders"),
            Some(ViewpointTable::at(1, 1)),
            "provisionally mine"
        );
        for (side, pos) in [(Side::Theirs, (2, 2)), (Side::Mine, (1, 1))] {
            let doc = m
                .resolve_with(&BTreeMap::from([(key.clone(), side)]))
                .unwrap();
            assert_eq!(
                member(&doc, BILLING, "orders"),
                Some(ViewpointTable::at(pos.0, pos.1))
            );
            assert_eq!(doc.viewpoints[BILLING].tables.len(), 3);
        }
    }
}

#[test]
fn a_deleted_viewpoint_against_a_change_is_one_viewpoint_conflict() {
    let base = vp_base();
    let mut deleted = base.clone();
    deleted.viewpoints.remove(BILLING);
    let moved = vp_moved(&base, BILLING, "orders", 9, 9);
    let mut renamed = base.clone();
    renamed.viewpoints.get_mut(BILLING).unwrap().name = "Payments".into();
    let added = vp_moved(&base, BILLING, "invoices", 4, 4);
    let key = MergeKey::Viewpoint(BILLING.into());
    for changed in [&moved, &renamed, &added] {
        for (mine, theirs, deleting_side) in [
            (&deleted, changed, Side::Mine),
            (changed, &deleted, Side::Theirs),
        ] {
            let m = merge_three_way(mine, Some(&base), theirs);
            assert_eq!(m.conflicts, vec![key.clone()]);
            assert_eq!(
                m.merged.viewpoints.get(BILLING),
                mine.viewpoints.get(BILLING)
            );
            for side in [Side::Mine, Side::Theirs] {
                let doc = m
                    .resolve_with(&BTreeMap::from([(key.clone(), side)]))
                    .unwrap();
                if side == deleting_side {
                    assert!(!doc.viewpoints.contains_key(BILLING));
                } else {
                    // Restored whole, with every member.
                    assert_eq!(doc.viewpoints[BILLING], changed.viewpoints[BILLING]);
                }
            }
        }
    }
    // Deleting an unchanged viewpoint applies cleanly.
    let m = merge_three_way(&deleted, Some(&base), &base);
    assert!(m.is_clean(), "{:?}", m.conflicts);
    assert!(m.merged.viewpoints.is_empty());
    // Without a base an entry present on one side only is kept.
    let m = merge_three_way(&deleted, None, &moved);
    assert!(m.is_clean(), "{:?}", m.conflicts);
    assert_eq!(m.merged.viewpoints[BILLING], moved.viewpoints[BILLING]);
}

#[test]
fn a_rename_and_an_added_member_merge_cleanly() {
    let base = vp_base();
    let mut renamed = base.clone();
    renamed.viewpoints.get_mut(BILLING).unwrap().name = "Payments".into();
    let added = vp_moved(&base, BILLING, "invoices", 4, 4);
    for (mine, theirs) in [(&renamed, &added), (&added, &renamed)] {
        let m = merge_three_way(mine, Some(&base), theirs);
        assert!(m.is_clean(), "{:?}", m.conflicts);
        let billing = &m.merged.viewpoints[BILLING];
        assert_eq!(billing.name, "Payments");
        assert_eq!(billing.tables.len(), 4);
    }
}

#[test]
fn renamed_differently_on_both_sides_asks_for_the_name_only() {
    let base = vp_base();
    let mut ours = vp_moved(&base, BILLING, "accounts", 1, 1);
    ours.viewpoints.get_mut(BILLING).unwrap().name = "Mine".into();
    let mut theirs = vp_moved(&base, BILLING, "users", 2, 2);
    theirs.viewpoints.get_mut(BILLING).unwrap().name = "Theirs".into();
    let key = MergeKey::Viewpoint(BILLING.into());
    let m = merge_three_way(&ours, Some(&base), &theirs);
    assert_eq!(m.conflicts, vec![key.clone()]);
    let doc = m
        .resolve_with(&BTreeMap::from([(key, Side::Theirs)]))
        .unwrap();
    let billing = &doc.viewpoints[BILLING];
    assert_eq!(billing.name, "Theirs");
    // Both one-sided member moves survive the name choice.
    assert_eq!(
        billing.tables[&qn("public", "accounts")],
        ViewpointTable::at(1, 1)
    );
    assert_eq!(
        billing.tables[&qn("public", "users")],
        ViewpointTable::at(2, 2)
    );
}

#[test]
fn same_gap_viewpoint_inserts_are_settled_by_merge_per_table() {
    let base = vp_base();
    let new_billing = |id: &str, table: &str| {
        let mut d = lint_base();
        d.viewpoints.insert(
            id.into(),
            Viewpoint {
                name: "Billing".into(),
                tables: [(qn("public", table), ViewpointTable::at(0, 0))].into(),
            },
        );
        d
    };
    let cases = [
        (
            "each side's first viewpoint, both named Billing",
            lint_base(),
            new_billing("billing-aaaa", "orders"),
            new_billing("billing-bbbb", "users"),
        ),
        (
            "two members between the same neighbours",
            base.clone(),
            vp_moved(&base, BILLING, "b_one", 1, 1),
            vp_moved(&base, BILLING, "b_two", 2, 2),
        ),
    ];
    for (what, base, ours, theirs) in cases {
        for diff3 in [true, false] {
            let m = resolver_merge(&git_conflict(&base, &ours, &theirs, diff3));
            assert!(m.is_clean(), "{what}: {:?}", m.conflicts);
            for side in [&ours, &theirs] {
                for (id, v) in &side.viewpoints {
                    let merged = &m.merged.viewpoints[id];
                    assert_eq!(merged.name, v.name, "{what}");
                    for (t, pos) in &v.tables {
                        assert_eq!(merged.tables.get(t), Some(pos), "{what}");
                    }
                }
            }
        }
    }
}

#[test]
fn viewpoint_keys_have_readable_labels() {
    let base = vp_base();
    let mut ours = vp_moved(&base, BILLING, "orders", 1, 1);
    ours.viewpoints.get_mut(BILLING).unwrap().name = "Mine".into();
    let mut theirs = vp_moved(&base, BILLING, "orders", 2, 2);
    theirs.viewpoints.get_mut(BILLING).unwrap().name = "Theirs".into();
    let m = merge_three_way(&ours, Some(&base), &theirs);
    let header = MergeKey::Viewpoint(BILLING.into());
    let orders = MergeKey::ViewpointTable(BILLING.into(), qn("public", "orders"));
    assert_eq!(m.conflicts, vec![header.clone(), orders.clone()]);
    assert_eq!(header.to_string(), "viewpoint billing-3f9a");
    assert_eq!(
        orders.to_string(),
        "table public.orders in viewpoint billing-3f9a"
    );
    assert_eq!(m.label(&header), "viewpoint \"Mine\"");
    assert_eq!(
        m.label(&orders),
        "table public.orders in viewpoint \"Mine\""
    );
    // Other keys keep their Display text; a viewpoint gone from both sides
    // falls back to its id.
    let table = MergeKey::Table(qn("public", "orders"));
    assert_eq!(m.label(&table), table.to_string());
    let gone = MergeKey::Viewpoint("gone-0001".into());
    assert_eq!(m.label(&gone), gone.to_string());
}
