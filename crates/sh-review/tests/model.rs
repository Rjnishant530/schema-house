//! The review model (migration-review plan U5).

use std::collections::{BTreeMap, BTreeSet};

use sh_geometry::{ApproxMetrics, DiagramGeometry, EdgeKind, GeometryStyle};
use sh_model::{
    AcceptedChanges, CheckConstraint, EnumType, Index, PrimaryKey, QualifiedName, RenameSource,
    SchemaLayout, UniqueConstraint, diff,
};
use sh_review::{BadgeKind, EdgeRef, EdgeState, ItemState, Notice, Review, TableState};

mod common;

use common::*;
fn geometry(review: &Review) -> DiagramGeometry {
    let scene = review.scene();
    DiagramGeometry::build_with_extra_edges(
        &scene.schema,
        &scene.doc,
        &ApproxMetrics,
        &GeometryStyle::default(),
        &scene.extra_edges,
    )
}

fn edge_states(review: &Review) -> Vec<(String, String, EdgeKind, EdgeState)> {
    let g = geometry(review);
    g.edges
        .iter()
        .map(|e| {
            (
                e.source.name.clone(),
                e.target.name.clone(),
                e.kind,
                review.edge_state(e),
            )
        })
        .collect()
}

fn hidden(review: &Review, name: &str) -> bool {
    review.scene().doc.is_hidden(&qn(name))
}

// ---------- AE2 ----------

/// Covers AE2.
#[test]
fn ae2_added_removed_and_explicit_rename() {
    let mut r = ae2().review();

    assert_eq!(*r.table_state(&qn("audit_log")), TableState::Added);
    assert_eq!(*r.table_state(&qn("legacy_sessions")), TableState::Removed);
    assert_eq!(
        *r.table_state(&qn("accounts")),
        TableState::Renamed {
            from: qn("users"),
            source: RenameSource::Explicit
        }
    );
    assert!(r.is_ghost(&qn("legacy_sessions")));
    assert_eq!(r.ghost_positions()[&qn("legacy_sessions")], (600, 0));
    let l = r.scene().doc.table(&qn("legacy_sessions")).unwrap();
    assert_eq!((l.x, l.y, l.hidden), (600, 0, false));
    // The accepted rename's ghost is hidden.
    assert!(hidden(&r, "users"));
    // The ghost's base foreign key follows the accepted rename.
    let ghost = r.scene().schema.table(&qn("legacy_sessions")).unwrap();
    assert_eq!(ghost.foreign_keys[0].referenced_table, qn("accounts"));

    let edges = edge_states(&r);
    assert!(edges.contains(&(
        "audit_log".into(),
        "accounts".into(),
        EdgeKind::Schema,
        EdgeState::Added
    )));
    assert!(edges.contains(&(
        "legacy_sessions".into(),
        "accounts".into(),
        EdgeKind::Schema,
        EdgeState::Removed
    )));
    let audit = r.mark(&qn("audit_log")).unwrap();
    assert_eq!(audit.foreign_keys.len(), 1);
    assert_eq!(audit.foreign_keys[0].change, ItemState::Added);
    assert_eq!(
        audit.foreign_keys[0].edge,
        Some(EdgeRef::Schema { fk_index: 0 })
    );

    let c = r.counts().clone();
    assert_eq!(
        (c.tables_added, c.tables_removed, c.tables_renamed),
        (1, 1, 1)
    );
    let positions = r.ghost_positions().clone();

    assert!(r.set_rename(&qn("users"), &qn("accounts"), false));
    assert_eq!(*r.table_state(&qn("users")), TableState::Removed);
    assert_eq!(*r.table_state(&qn("accounts")), TableState::Added);
    assert!(!hidden(&r, "users"));
    let c = r.counts();
    assert_eq!(
        (c.tables_added, c.tables_removed, c.tables_renamed),
        (2, 2, 0)
    );
    assert_eq!(*r.ghost_positions(), positions, "no position changes");
    let ghost = r.scene().schema.table(&qn("legacy_sessions")).unwrap();
    assert_eq!(ghost.foreign_keys[0].referenced_table, qn("users"));
    let edges = edge_states(&r);
    assert!(edges.contains(&(
        "legacy_sessions".into(),
        "users".into(),
        EdgeKind::Schema,
        EdgeState::Removed
    )));
    assert!(
        !edges
            .iter()
            .any(|(s, t, _, _)| s == "legacy_sessions" && t == "accounts")
    );
    let scene_pos = |n: &str| {
        let l = r.scene().doc.table(&qn(n)).unwrap();
        (l.x, l.y)
    };
    assert_eq!(scene_pos("users"), positions[&qn("users")]);

    // Ticking it again restores the first state.
    assert!(r.set_rename(&qn("users"), &qn("accounts"), true));
    assert!(hidden(&r, "users"));
    assert_eq!(r.counts().tables_renamed, 1);
}

#[test]
fn set_rename_ignores_pairs_that_are_not_candidates() {
    let mut r = ae2().review();
    assert!(!r.set_rename(&qn("legacy_sessions"), &qn("audit_log"), true));
    assert_eq!(*r.table_state(&qn("audit_log")), TableState::Added);
}

// ---------- columns ----------

#[test]
fn columns_are_marked_in_place_and_removed_ones_counted() {
    let mut base_t = table("t", &["keep", "gone1", "gone2"], &[]);
    base_t.columns[1].data_type = "integer".into();
    let mut head_t = table("t", &["keep", "fresh"], &[]);
    head_t.columns[1].data_type = "bigint".into();
    let r = Case::new(schema_of(vec![base_t]), schema_of(vec![head_t])).review();
    let m = r.mark(&qn("t")).unwrap();
    assert_eq!(m.state, TableState::Changed);
    assert_eq!(
        m.columns,
        BTreeMap::from([
            ("fresh".to_string(), ItemState::Added),
            ("keep".to_string(), ItemState::Altered),
        ])
    );
    assert_eq!(m.removed_columns, 2);
}

// ---------- removed foreign keys ----------

#[test]
fn removed_fk_between_removed_tables_is_a_ghost_edge_between_ghosts() {
    let base = schema_of(vec![
        table("orders", &[], &[("customer_id", "customers")]),
        table("customers", &[], &[]),
        table("other", &[], &[]),
    ]);
    let head = schema_of(vec![table("other", &[], &[])]);
    let r = Case::new(base, head).review();
    assert!(r.is_ghost(&qn("orders")) && r.is_ghost(&qn("customers")));
    assert!(r.scene().extra_edges.is_empty());
    assert_eq!(
        edge_states(&r),
        vec![(
            "orders".into(),
            "customers".into(),
            EdgeKind::Schema,
            EdgeState::Removed
        )]
    );
}

#[test]
fn removed_fk_from_head_table_to_removed_table_is_an_extra_edge() {
    let base = schema_of(vec![
        table("orders", &["customer_id"], &[("customer_id", "customers")]),
        table("customers", &[], &[]),
    ]);
    let head = schema_of(vec![table("orders", &["customer_id"], &[])]);
    let r = Case::new(base, head).review();
    let scene = r.scene();
    assert_eq!(scene.extra_edges.len(), 1);
    assert_eq!(scene.extra_edges[0].source, qn("orders"));
    assert_eq!(scene.extra_edges[0].fk.referenced_table, qn("customers"));
    // The head table keeps its own definition: no foreign key, no FK badge.
    assert!(
        scene
            .schema
            .table(&qn("orders"))
            .unwrap()
            .foreign_keys
            .is_empty(),
        "the head table is not given the removed key"
    );
    let g = geometry(&r);
    let orders = g.table(&qn("orders")).unwrap();
    assert!(!orders.row("customer_id").unwrap().is_fk);
    assert_eq!(
        edge_states(&r),
        vec![(
            "orders".into(),
            "customers".into(),
            EdgeKind::Extra,
            EdgeState::Removed
        )]
    );
    let m = r.mark(&qn("orders")).unwrap();
    assert_eq!(m.foreign_keys.len(), 1);
    assert_eq!(m.foreign_keys[0].change, ItemState::Removed);
    assert_eq!(m.foreign_keys[0].edge, Some(EdgeRef::Extra { index: 0 }));
}

#[test]
fn removed_fk_whose_target_is_outside_the_scene_is_listed_only() {
    // The base key points at a table neither side has.
    let base = schema_of(vec![table("orders", &[], &[("x_id", "nowhere")])]);
    let head = schema_of(vec![table("orders", &["x_id"], &[])]);
    let mut head = head;
    head.tables.get_mut(&qn("orders")).unwrap().columns[1].data_type = "bigint".into();
    let r = Case::new(base, head).review();
    assert!(r.scene().extra_edges.is_empty());
    let m = r.mark(&qn("orders")).unwrap();
    assert_eq!(m.foreign_keys[0].change, ItemState::Removed);
    assert_eq!(m.foreign_keys[0].edge, None);
    let entry = r
        .entries()
        .iter()
        .find(|e| e.table == qn("orders"))
        .unwrap();
    assert!(
        entry.lines.iter().any(|l| l.contains("remove foreign key")),
        "{:?}",
        entry.lines
    );
}

/// A removed key from a head table follows accepted renames of its target.
#[test]
fn extra_edge_targets_follow_accepted_renames() {
    let base = schema_of(vec![
        table("orders", &["customer_id"], &[("customer_id", "customers")]),
        table("customers", &["a", "b", "c", "d", "e"], &[]),
    ]);
    let head = schema_of(vec![
        table("orders", &["customer_id"], &[]),
        table("clients", &["a", "b", "c", "d", "e"], &[]),
    ]);
    let mut r = Case::new(base, head).review();
    assert_eq!(r.changes().rename_candidates.len(), 1, "heuristic rename");
    assert_eq!(r.scene().extra_edges[0].fk.referenced_table, qn("clients"));
    r.set_rename(&qn("customers"), &qn("clients"), false);
    assert_eq!(
        r.scene().extra_edges[0].fk.referenced_table,
        qn("customers")
    );
}

// ---------- constraints and indexes ----------

#[test]
fn constraint_and_index_changes_are_badged_and_listed() {
    let mut base_t = table("t", &["a", "b"], &[]);
    base_t.primary_key = Some(PrimaryKey {
        name: Some("t_pkey".into()),
        columns: vec!["id".into()],
    });
    base_t.check_constraints.push(CheckConstraint {
        name: Some("t_a_check".into()),
        expression: "a <> ''".into(),
    });
    base_t.indexes.push(Index {
        name: "t_b_idx".into(),
        columns: vec!["b".into()],
        unique: false,
        method: None,
        predicate: None,
    });
    let mut head_t = base_t.clone();
    head_t.primary_key = None;
    head_t.unique_constraints.push(UniqueConstraint {
        name: Some("t_a_key".into()),
        columns: vec!["a".into()],
    });
    head_t.check_constraints[0].expression = "length(a) > 0".into();
    head_t.indexes.clear();
    let r = Case::new(
        schema_of(vec![base_t.clone()]),
        schema_of(vec![head_t.clone()]),
    )
    .review();
    let m = r.mark(&qn("t")).unwrap();
    let badges: BTreeSet<(BadgeKind, ItemState)> =
        m.badges.iter().map(|b| (b.kind, b.change)).collect();
    assert_eq!(
        badges,
        BTreeSet::from([
            (BadgeKind::PrimaryKey, ItemState::Removed),
            (BadgeKind::Unique, ItemState::Added),
            (BadgeKind::Check, ItemState::Altered),
            (BadgeKind::Index, ItemState::Removed),
        ])
    );
    let entry = &r.entries()[0];
    assert_eq!(entry.table, qn("t"));
    assert_eq!(
        entry.lines,
        sh_model::diff_table(&base_t, &head_t).summary_lines()
    );
    assert_eq!(entry.lines.len(), 4);
}

// ---------- empty and not compared ----------

#[test]
fn identical_schemas_are_empty() {
    let s = schema_of(vec![
        table("a", &["x"], &[]),
        table("b", &[], &[("a_id", "a")]),
    ]);
    let r = Case::new(s.clone(), s).review();
    assert!(r.is_empty());
    assert!(r.entries().is_empty());
    assert!(r.marks().is_empty());
    assert_eq!(*r.counts(), Default::default());
    assert!(r.notices().is_empty());
    assert!(r.ghost_positions().is_empty());
}

/// Covers KTD14: uncompared objects are named even when the tables match.
#[test]
fn differing_enums_add_the_not_compared_notice() {
    let tables = vec![table("a", &[], &[])];
    let mut base = schema_of(tables.clone());
    base.insert_enum(EnumType {
        name: qn("mood"),
        values: vec!["sad".into()],
    });
    let mut head = schema_of(tables);
    head.insert_enum(EnumType {
        name: qn("mood"),
        values: vec!["sad".into(), "happy".into()],
    });
    head.insert_enum(EnumType {
        name: qn("tone"),
        values: vec!["dry".into()],
    });
    let r = Case::new(base, head).review();
    assert!(r.is_empty(), "tables are identical");
    assert_eq!(
        r.notices(),
        &[Notice::NotCompared {
            base: 1,
            head: 2,
            differ: true
        }]
    );
}

#[test]
fn too_many_pairs_set_the_heuristic_skipped_notice() {
    let base = schema_of(
        (0..600)
            .map(|i| table(&format!("old_{i:03}"), &[], &[]))
            .collect(),
    );
    let head = schema_of(
        (0..500)
            .map(|i| table(&format!("new_{i:03}"), &[], &[]))
            .collect(),
    );
    let mut c = Case::new(base, head);
    c.base_doc = None;
    let r = c.review();
    assert!(r.changes().rename_candidates.is_empty());
    assert!(r.notices().contains(&Notice::HeuristicSkipped));
}

#[test]
fn notices_keep_the_fixed_order_and_provenance_is_compared() {
    let s = schema_of(vec![table("a", &[], &[])]);
    let mut c = Case::new(s.clone(), s);
    c.head.provenance = provenance(false);
    c.notices = vec![
        Notice::MultipleMergeBases,
        Notice::Drift { unbuilt: 1 },
        Notice::Stale {
            missing: 2,
            differing: 0,
            settings_differ: false,
        },
    ];
    let r = c.review();
    assert_eq!(
        r.notices(),
        &[
            Notice::Stale {
                missing: 2,
                differing: 0,
                settings_differ: false
            },
            Notice::Drift { unbuilt: 1 },
            Notice::ProvenanceDiffers {
                executed: Some((true, false)),
                dialect: None,
                introspector_version: None,
            },
            Notice::MultipleMergeBases,
        ]
    );
}

/// `set_notices` gives the notices `Review::new` gives for the same caller
/// notices, computed ones kept, and changes nothing else.
#[test]
fn set_notices_matches_a_new_review_with_those_notices() {
    let s = schema_of(vec![table("a", &[], &[])]);
    let mut c = Case::new(s.clone(), s);
    c.head.provenance = provenance(false);
    let mut r = c.review();
    let before = r.scene().clone();
    c.notices = vec![
        Notice::MultipleMergeBases,
        Notice::Drift { unbuilt: 1 },
        Notice::FreshnessNotChecked {
            reason: "timed out".into(),
        },
    ];
    r.set_notices(c.notices.clone());
    assert_eq!(r.notices(), c.review().notices());
    assert!(
        r.notices()
            .iter()
            .any(|n| matches!(n, Notice::ProvenanceDiffers { .. }))
    );
    assert_eq!(r.scene(), &before);
    r.set_notices(Vec::new());
    assert_eq!(r.notices().len(), 1, "only the computed provenance notice");
}

/// `apply_choices` is `set_rename(.., false)` for each declined pair, then
/// "changed only" on, recomputed once.
#[test]
fn apply_choices_matches_one_call_per_choice() {
    let base = schema_of(vec![
        table("orders", &["customer_id"], &[("customer_id", "customers")]),
        table("customers", &["a", "b", "c", "d", "e"], &[]),
        table("far", &[], &[]),
    ]);
    let head = schema_of(vec![
        table("orders", &["customer_id"], &[]),
        table("clients", &["a", "b", "c", "d", "e"], &[]),
        table("far", &[], &[]),
    ]);
    let c = Case::new(base, head);
    let declined: BTreeSet<_> = [
        (qn("customers"), qn("clients")),
        (qn("legacy"), qn("nothing")),
    ]
    .into_iter()
    .collect();
    for changed_only in [false, true] {
        let mut one = c.review();
        for (from, to) in &declined {
            one.set_rename(from, to, false);
        }
        if changed_only {
            one.set_changed_only(true);
        }
        let mut all = c.review();
        all.apply_choices(&declined, changed_only);
        assert_eq!(all.scene(), one.scene());
        assert_eq!(all.marks(), one.marks());
        assert_eq!(all.entries(), one.entries());
        assert_eq!(all.counts(), one.counts());
        assert_eq!(all.changed_only(), changed_only);
        assert_eq!(
            all.changed_only_subset(),
            one.changed_only_subset(),
            "changed_only = {changed_only}"
        );
    }
}

// ---------- changed only ----------

/// `x` (changed) → `n1` → `far`; ghost `g` → `gn` (unchanged head table).
fn neighbourhood_case() -> Case {
    let base = schema_of(vec![
        table("x", &[], &[("n1_id", "n1")]),
        table("n1", &[], &[("far_id", "far")]),
        table("far", &[], &[]),
        table("g", &[], &[("gn_id", "gn")]),
        table("gn", &[], &[]),
    ]);
    let head = schema_of(vec![
        table("x", &["new_col"], &[("n1_id", "n1")]),
        table("n1", &[], &[("far_id", "far")]),
        table("far", &[], &[]),
        table("gn", &[], &[]),
    ]);
    Case::new(base, head)
}

#[test]
fn changed_only_subset_is_changed_tables_plus_one_hop() {
    let mut r = neighbourhood_case().review();
    let subset = r.changed_only_subset();
    assert_eq!(
        subset,
        ["g", "gn", "n1", "x"].iter().map(|n| qn(n)).collect()
    );
    assert!(!hidden(&r, "far"));
    r.set_changed_only(true);
    assert!(r.changed_only());
    assert!(hidden(&r, "far"));
    for n in ["g", "gn", "n1", "x"] {
        assert!(!hidden(&r, n), "{n}");
    }
    r.set_changed_only(false);
    assert!(!hidden(&r, "far"));
}

#[test]
fn changed_tables_and_ghosts_show_even_when_hidden_in_the_head_doc() {
    let audit_old = QualifiedName::new("audit", "old");
    let audit_keep = QualifiedName::new("audit", "keep");
    let base = schema_of(vec![
        table("c", &[], &[]),
        table("u", &[], &[]),
        table_in(audit_old.clone(), &[], &[]),
        table_in(audit_keep.clone(), &[], &[]),
    ]);
    let head = schema_of(vec![
        table("c", &["added"], &[]),
        table("u", &[], &[]),
        table_in(audit_keep.clone(), &[], &[]),
    ]);
    let mut case = Case::new(base, head);
    case.head_doc.tables.get_mut(&qn("c")).unwrap().hidden = true;
    case.head_doc.tables.get_mut(&qn("u")).unwrap().hidden = true;
    case.head_doc
        .schemas
        .insert("audit".into(), SchemaLayout { hidden: true });
    let mut r = case.review();

    let doc = &r.scene().doc;
    assert!(!doc.is_hidden(&qn("c")), "changed table shows");
    assert!(!doc.is_hidden(&audit_old), "ghost in a hidden schema shows");
    assert!(doc.is_hidden(&audit_keep), "unchanged table in that schema");
    assert!(doc.is_hidden(&qn("u")), "unchanged table the user hid");
    let subset = r.changed_only_subset();
    assert!(subset.contains(&qn("c")) && subset.contains(&audit_old));

    r.set_changed_only(true);
    r.set_changed_only(false);
    let doc = &r.scene().doc;
    assert!(doc.is_hidden(&qn("u")));
    assert!(doc.is_hidden(&audit_keep));
    assert!(!doc.is_hidden(&qn("c")));
}

// ---------- change list ----------

#[test]
fn change_list_follows_the_shared_summary_wording() {
    let mut case = ae2();
    // Also a changed table and a heuristic rename.
    let mut base = case.base.schema.clone();
    base.insert_table(table("plain", &["a"], &[]));
    base.insert_table(table("people", &["a", "b", "c", "d"], &[]));
    let mut head = case.head.schema.clone();
    head.insert_table(table("plain", &["a", "b"], &[]));
    head.insert_table(table("persons", &["a", "b", "c", "d", "e"], &[]));
    case.base.schema = base;
    case.head.schema = head;
    let r = case.review();

    let changes = diff(&case.base.schema, &case.head.schema, &case.renames);
    let accepted = AcceptedChanges::suggested(&changes);
    let summary = changes.summary(&accepted);
    let flat: Vec<String> = r.entries().iter().flat_map(|e| e.lines.clone()).collect();
    assert_eq!(flat, summary.lines);
    assert_eq!(*r.counts(), summary.counts);

    let order: Vec<(String, &TableState)> = r
        .entries()
        .iter()
        .map(|e| (e.table.name.clone(), &e.state))
        .collect();
    assert_eq!(
        order.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        [
            "persons",
            "accounts",
            "audit_log",
            "legacy_sessions",
            "plain"
        ]
    );
    for e in r.entries() {
        match &e.state {
            TableState::Renamed { from, .. } => {
                let c = changes
                    .rename_candidates
                    .iter()
                    .find(|c| &c.from == from)
                    .unwrap();
                let mut want = vec![e.lines[0].clone()];
                want.extend(c.changes.summary_lines());
                assert_eq!(e.lines, want);
                assert!(e.lines[0].starts_with(&sh_model::table_rename_line(from, &e.table)));
            }
            TableState::Changed => {
                let c = changes
                    .changed_tables
                    .iter()
                    .find(|c| c.table == e.table)
                    .unwrap();
                assert_eq!(e.lines, c.summary_lines());
            }
            TableState::Added => assert_eq!(e.lines, vec![format!("Add table {}", e.table)]),
            TableState::Removed => {
                assert_eq!(e.lines, vec![format!("Remove table {}", e.table)])
            }
            TableState::Unchanged => panic!("unchanged entry"),
        }
    }
}

#[test]
fn ghosts_without_a_base_doc_are_still_placed() {
    let mut c = ae2();
    c.base_doc = None;
    let r = c.review();
    assert!(r.ghost_positions().contains_key(&qn("legacy_sessions")));
    assert!(r.ghost_positions().contains_key(&qn("users")));
    let g = geometry(&r);
    assert!(g.table(&qn("legacy_sessions")).is_some());
}

/// KTD17: `hidden_by_filter` names only the tables "changed only" hides.
#[test]
fn hidden_by_filter_names_what_the_filter_hides() {
    let mut case = ae2();
    for s in [&mut case.base.schema, &mut case.head.schema] {
        s.insert_table(table("products", &["title"], &[]));
    }
    case.head_doc
        .tables
        .insert(qn("products"), sh_model::TableLayout::at(900, 900));
    let mut r = case.review();
    assert!(!r.hidden_by_filter(&qn("products")), "filter off");
    r.set_changed_only(true);
    assert!(r.hidden_by_filter(&qn("products")));
    assert!(hidden(&r, "products"));
    for kept in ["accounts", "audit_log", "legacy_sessions"] {
        assert!(!r.hidden_by_filter(&qn(kept)), "{kept}");
    }
    // The accepted rename's ghost is hidden, but not by the filter.
    assert!(!r.hidden_by_filter(&qn("users")));
}

/// The change list heading and the count lines read like the Markdown.
#[test]
fn entry_headings_and_count_lines() {
    let r = ae2().review();
    let headings: Vec<String> = r
        .entries()
        .iter()
        .map(|e| sh_review::plain_text(&e.heading()))
        .collect();
    assert_eq!(
        headings,
        [
            "→ public.accounts (renamed from public.users, explicit)",
            "+ public.audit_log (added)",
            "- public.legacy_sessions (removed)",
        ]
    );
    assert_eq!(
        r.count_lines()[0],
        "Tables: 1 added, 1 removed, 1 renamed, 0 changed"
    );
}
