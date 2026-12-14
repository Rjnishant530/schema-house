//! KTD7 merge-friendliness, proven with `git merge-file` (R15).

mod common;

use std::path::Path;
use std::process::Command;

use common::qn;
use sh_model::{
    DiagramDoc, Dialect, Suppression, SuppressionKey, TableLayout, Viewpoint, ViewpointTable,
};

/// A document with tables `t00`..`t09` in schema `public`.
fn base_doc() -> DiagramDoc {
    let mut doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    for i in 0..10 {
        doc.tables.insert(
            qn("public", &format!("t{i:02}")),
            TableLayout::at(i * 100, i * 50),
        );
    }
    doc
}

fn moved(doc: &DiagramDoc, table: &str, dx: i32, dy: i32) -> DiagramDoc {
    let mut doc = doc.clone();
    let t = doc.tables.get_mut(&qn("public", table)).unwrap();
    t.x += dx;
    t.y += dy;
    doc
}

fn with_table(doc: &DiagramDoc, table: &str, x: i32, y: i32) -> DiagramDoc {
    let mut doc = doc.clone();
    doc.tables
        .insert(qn("public", table), TableLayout::at(x, y));
    doc
}

/// Runs `git merge-file -p ours base theirs`; returns the merged text, or
/// panics with the conflicted output.
fn merge(base: &DiagramDoc, ours: &DiagramDoc, theirs: &DiagramDoc) -> DiagramDoc {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, doc: &DiagramDoc| {
        let p = dir.path().join(name);
        std::fs::write(&p, doc.to_toml_string()).unwrap();
        p
    };
    let b = write("base.toml", base);
    let o = write("ours.toml", ours);
    let t = write("theirs.toml", theirs);
    let out = git_merge_file(&o, &b, &t);
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "git merge-file reported conflicts:\n{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    DiagramDoc::from_toml_str(&text).expect("merged file parses")
}

fn git_merge_file(ours: &Path, base: &Path, theirs: &Path) -> std::process::Output {
    Command::new("git")
        .args(["merge-file", "-p"])
        .arg(ours)
        .arg(base)
        .arg(theirs)
        .output()
        .expect("git must be installed to run the KTD7 merge tests")
}

#[test]
fn edits_to_adjacent_tables_merge_cleanly() {
    let base = base_doc();
    // t03 and t04 are adjacent in sort order; edit both coordinates of each.
    let ours = moved(&base, "t03", 7, 7);
    let theirs = moved(&base, "t04", -9, 9);
    let merged = merge(&base, &ours, &theirs);
    assert_eq!(
        merged.tables[&qn("public", "t03")],
        ours.tables[&qn("public", "t03")]
    );
    assert_eq!(
        merged.tables[&qn("public", "t04")],
        theirs.tables[&qn("public", "t04")]
    );
}

#[test]
fn adjacent_edits_to_other_fields_merge_cleanly() {
    let base = base_doc();
    let mut ours = base.clone();
    let t = ours.tables.get_mut(&qn("public", "t05")).unwrap();
    t.collapsed = true;
    t.color = Some("#123".into());
    t.note = Some("multi\nline".into());
    let theirs = moved(&base, "t06", 1, 1);
    let merged = merge(&base, &ours, &theirs);
    assert_eq!(
        merged.tables[&qn("public", "t05")],
        ours.tables[&qn("public", "t05")]
    );
    assert_eq!(
        merged.tables[&qn("public", "t06")],
        theirs.tables[&qn("public", "t06")]
    );
}

#[test]
fn insert_at_start_merges_with_edit_to_another_table() {
    let base = base_doc();
    let ours = with_table(&base, "a_first", -500, -500);
    let theirs = moved(&base, "t05", 3, 4);
    let merged = merge(&base, &ours, &theirs);
    assert!(merged.tables.contains_key(&qn("public", "a_first")));
    assert_eq!(
        merged.tables[&qn("public", "t05")],
        theirs.tables[&qn("public", "t05")]
    );
    assert_eq!(merged.tables.len(), 11);
}

#[test]
fn insert_at_end_merges_with_edit_to_another_table() {
    let base = base_doc();
    let ours = with_table(&base, "z_last", 5000, 5000);
    let theirs = moved(&base, "t05", 3, 4);
    let merged = merge(&base, &ours, &theirs);
    assert!(merged.tables.contains_key(&qn("public", "z_last")));
    assert_eq!(
        merged.tables[&qn("public", "t05")],
        theirs.tables[&qn("public", "t05")]
    );
}

#[test]
fn insert_next_to_a_moved_table_merges_cleanly() {
    // Stronger than the plan: the edited table is the inserted block's
    // neighbor (first, last, and both sides of a middle insert).
    let base = base_doc();
    let cases = [
        (
            with_table(&base, "a_first", 1, 1),
            moved(&base, "t00", 5, 5),
        ),
        (with_table(&base, "z_last", 1, 1), moved(&base, "t09", 5, 5)),
        (with_table(&base, "t04a", 1, 1), moved(&base, "t04", 5, 5)),
        (with_table(&base, "t04a", 1, 1), moved(&base, "t05", 5, 5)),
    ];
    for (ours, theirs) in cases {
        let merged = merge(&base, &ours, &theirs);
        assert_eq!(merged.tables.len(), 11);
        for (k, v) in &theirs.tables {
            if base.tables.get(k) != Some(v) {
                assert_eq!(&merged.tables[k], v);
            }
        }
    }
}

#[test]
fn both_sides_inserting_different_tables_merge_cleanly() {
    let base = base_doc();
    let ours = with_table(&base, "t02a", 1, 1);
    let theirs = with_table(&base, "t07a", 2, 2);
    let merged = merge(&base, &ours, &theirs);
    assert_eq!(merged.tables.len(), 12);
}

#[test]
fn same_table_edited_on_both_sides_conflicts() {
    // Sanity check that the harness can see conflicts at all.
    let base = base_doc();
    let ours = moved(&base, "t03", 1, 0);
    let theirs = moved(&base, "t03", 2, 0);
    let dir = tempfile::tempdir().unwrap();
    let p = |n: &str, d: &DiagramDoc| {
        let p = dir.path().join(n);
        std::fs::write(&p, d.to_toml_string()).unwrap();
        p
    };
    let out = git_merge_file(&p("o", &ours), &p("b", &base), &p("t", &theirs));
    assert_ne!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(matches!(
        DiagramDoc::from_toml_str(&text),
        Err(sh_model::Error::ConflictMarkers { .. })
    ));
}

// ---- suppressions (schema-lint plan U2, KTD5) -----------------------------

fn suppressed(doc: &DiagramDoc, table: &str, key: SuppressionKey) -> DiagramDoc {
    let mut doc = doc.clone();
    doc.tables
        .get_mut(&qn("public", table))
        .unwrap()
        .suppress
        .insert(key, Suppression::default());
    doc
}

/// AE7: suppressions on different tables merge without conflict.
#[test]
fn suppressions_on_different_tables_merge_cleanly() {
    let base = base_doc();
    let ours = suppressed(&base, "t02", SuppressionKey::table("no-primary-key"));
    let theirs = suppressed(&base, "t07", SuppressionKey::table("isolated-table"));
    let merged = merge(&base, &ours, &theirs);
    assert_eq!(
        merged.tables[&qn("public", "t02")],
        ours.tables[&qn("public", "t02")]
    );
    assert_eq!(
        merged.tables[&qn("public", "t07")],
        theirs.tables[&qn("public", "t07")]
    );
}

#[test]
fn first_suppressions_on_adjacent_tables_merge_cleanly() {
    let base = base_doc();
    let ours = suppressed(&base, "t03", SuppressionKey::table("no-primary-key"));
    let theirs = suppressed(
        &base,
        "t04",
        SuppressionKey::columns("fk-without-index", ["a_id"]),
    );
    let merged = merge(&base, &ours, &theirs);
    assert_eq!(
        merged.tables[&qn("public", "t03")],
        ours.tables[&qn("public", "t03")]
    );
    assert_eq!(
        merged.tables[&qn("public", "t04")],
        theirs.tables[&qn("public", "t04")]
    );
}

#[test]
fn a_move_and_a_suppression_on_the_same_table_merge_cleanly() {
    let base = base_doc();
    for table in ["t00", "t05", "t09"] {
        let ours = moved(&base, table, 11, -7);
        let theirs = suppressed(
            &base,
            table,
            SuppressionKey::index("redundant-index", "idx"),
        );
        let merged = merge(&base, &ours, &theirs);
        let t = &merged.tables[&qn("public", table)];
        assert_eq!(
            (t.x, t.y),
            (
                ours.tables[&qn("public", table)].x,
                ours.tables[&qn("public", table)].y
            )
        );
        assert_eq!(t.suppress, theirs.tables[&qn("public", table)].suppress);
        // And the other way round.
        let merged = merge(&base, &theirs, &ours);
        assert_eq!(&merged.tables[&qn("public", table)], t);
    }
}

// ---- viewpoints (focus-views plan U2, KTD4, R18) ---------------------------

const BILLING: &str = "billing-3f9a";

/// [`base_doc`] plus viewpoint Billing holding `customers`, `invoices`,
/// `orders` and `payments`.
fn viewpoint_base() -> DiagramDoc {
    let mut doc = base_doc();
    let tables = ["customers", "invoices", "orders", "payments"]
        .iter()
        .enumerate()
        .map(|(i, t)| (qn("public", t), ViewpointTable::at(i as i32 * 300, 0)))
        .collect();
    doc.viewpoints.insert(
        BILLING.into(),
        Viewpoint {
            name: "Billing".into(),
            tables,
        },
    );
    doc
}

fn with_member(doc: &DiagramDoc, id: &str, table: &str, x: i32, y: i32) -> DiagramDoc {
    let mut doc = doc.clone();
    doc.viewpoints
        .get_mut(id)
        .unwrap()
        .tables
        .insert(qn("public", table), ViewpointTable::at(x, y));
    doc
}

fn with_viewpoint(doc: &DiagramDoc, id: &str, name: &str, tables: &[&str]) -> DiagramDoc {
    let mut doc = doc.clone();
    doc.viewpoints.insert(
        id.into(),
        Viewpoint {
            name: name.into(),
            tables: tables
                .iter()
                .map(|t| (qn("public", t), ViewpointTable::at(0, 0)))
                .collect(),
        },
    );
    doc
}

/// Whether `git merge-file` reports a conflict.
fn conflicts(base: &DiagramDoc, ours: &DiagramDoc, theirs: &DiagramDoc) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let p = |n: &str, d: &DiagramDoc| {
        let p = dir.path().join(n);
        std::fs::write(&p, d.to_toml_string()).unwrap();
        p
    };
    let out = git_merge_file(&p("o", ours), &p("b", base), &p("t", theirs));
    out.status.code() != Some(0)
}

/// AE6: Alice adds `refunds` to Billing; Bob moves `invoices` in Billing and
/// creates Auth.
#[test]
fn ae6_member_added_member_moved_and_viewpoint_created_merge_cleanly() {
    let base = viewpoint_base();
    let alice = with_member(&base, BILLING, "refunds", 900, 300);
    let mut bob = base.clone();
    bob.viewpoints
        .get_mut(BILLING)
        .unwrap()
        .tables
        .insert(qn("public", "invoices"), ViewpointTable::at(77, -33));
    let bob = with_viewpoint(&bob, "auth-0a1b", "Auth", &["t01", "t02"]);
    for (ours, theirs) in [(&alice, &bob), (&bob, &alice)] {
        let merged = merge(&base, ours, theirs);
        let billing = &merged.viewpoints[BILLING];
        assert_eq!(
            billing.tables[&qn("public", "refunds")],
            ViewpointTable::at(900, 300)
        );
        assert_eq!(
            billing.tables[&qn("public", "invoices")],
            ViewpointTable::at(77, -33)
        );
        assert_eq!(billing.tables.len(), 5);
        assert_eq!(merged.viewpoints["auth-0a1b"], bob.viewpoints["auth-0a1b"]);
    }
}

#[test]
fn members_added_in_different_gaps_of_one_viewpoint_merge_cleanly() {
    let base = viewpoint_base();
    let ours = with_member(&base, BILLING, "d_new", 1, 1);
    let theirs = with_member(&base, BILLING, "p_new", 2, 2);
    let merged = merge(&base, &ours, &theirs);
    let billing = &merged.viewpoints[BILLING];
    assert_eq!(billing.tables.len(), 6);
    assert!(billing.tables.contains_key(&qn("public", "d_new")));
    assert!(billing.tables.contains_key(&qn("public", "p_new")));
}

#[test]
fn a_rename_and_a_member_that_sorts_first_merge_cleanly() {
    let base = viewpoint_base();
    let mut ours = base.clone();
    ours.viewpoints.get_mut(BILLING).unwrap().name = "Billing and payments".into();
    let theirs = with_member(&base, BILLING, "a_first", 5, 5);
    for (o, t) in [(&ours, &theirs), (&theirs, &ours)] {
        let merged = merge(&base, o, t);
        let billing = &merged.viewpoints[BILLING];
        assert_eq!(billing.name, "Billing and payments");
        assert!(billing.tables.contains_key(&qn("public", "a_first")));
    }
}

/// Pinned so a later change cannot silently claim otherwise: these
/// same-gap inserts conflict in git, and the app's "Merge per table"
/// settles them (KTD4, U3).
#[test]
fn same_gap_inserts_conflict_in_git() {
    let base = viewpoint_base();
    let ours = with_member(&base, BILLING, "d1", 1, 1);
    let theirs = with_member(&base, BILLING, "d2", 2, 2);
    assert!(conflicts(&base, &ours, &theirs), "same neighbours");

    let base = base_doc();
    let ours = with_viewpoint(&base, "billing-aaaa", "Billing", &["t01"]);
    let theirs = with_viewpoint(&base, "billing-bbbb", "Billing", &["t02"]);
    assert!(conflicts(&base, &ours, &theirs), "first viewpoint on both");
}

#[test]
fn a_member_inserted_next_to_a_moved_member_merges_cleanly() {
    let base = viewpoint_base();
    let move_member = |table: &str| {
        let mut doc = base.clone();
        let m = doc
            .viewpoints
            .get_mut(BILLING)
            .unwrap()
            .tables
            .get_mut(&qn("public", table))
            .unwrap();
        m.x += 11;
        m.y -= 7;
        doc
    };
    // Each side of a middle insert, and the last member.
    for (moved, added) in [
        ("orders", "o_new"),
        ("payments", "o_new"),
        ("payments", "z_last"),
    ] {
        let ours = move_member(moved);
        let theirs = with_member(&base, BILLING, added, 1, 1);
        for (o, t) in [(&ours, &theirs), (&theirs, &ours)] {
            let merged = merge(&base, o, t);
            let billing = &merged.viewpoints[BILLING];
            assert_eq!(
                billing.tables[&qn("public", moved)],
                ours.viewpoints[BILLING].tables[&qn("public", moved)]
            );
            assert!(billing.tables.contains_key(&qn("public", added)));
        }
    }
}
