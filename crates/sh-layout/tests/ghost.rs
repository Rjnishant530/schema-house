//! Ghost-table placement (migration-review plan U4, KTD11).

use std::collections::BTreeMap;

use sh_geometry::{ApproxMetrics, GeometryStyle, Point, Rect, Size, table_size};
use sh_layout::{GhostInput, LayoutConfig, place_ghosts};
use sh_model::{
    Area, Column, DiagramDoc, ForeignKey, Note, QualifiedName, SchemaModel, Table, TableLayout,
};

// ---------- fixtures ----------

fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn table(name: &str, columns: usize, refs: &[&str]) -> Table {
    let mut t = Table::new(qn(name));
    t.columns.push(Column::new("id", "bigint"));
    for i in 1..columns.max(1) {
        t.columns.push(Column::new(format!("col_{i}"), "text"));
    }
    t.foreign_keys = refs
        .iter()
        .map(|r| ForeignKey {
            name: None,
            columns: vec!["id".into()],
            referenced_table: qn(r),
            referenced_columns: vec!["id".into()],
            on_delete: Default::default(),
            on_update: Default::default(),
        })
        .collect();
    t
}

fn schema_of(tables: Vec<Table>) -> SchemaModel {
    let mut s = SchemaModel::new();
    for t in tables {
        s.insert_table(t);
    }
    s
}

fn doc_with(positions: &[(&str, i32, i32)]) -> DiagramDoc {
    let mut d = DiagramDoc::new("dbmate", None);
    for (name, x, y) in positions {
        d.tables.insert(qn(name), TableLayout::at(*x, *y));
    }
    d
}

fn names(list: &[&str]) -> Vec<QualifiedName> {
    list.iter().map(|n| qn(n)).collect()
}

struct Case {
    head: SchemaModel,
    head_doc: DiagramDoc,
    base: SchemaModel,
    base_doc: Option<DiagramDoc>,
    ghosts: Vec<QualifiedName>,
}

impl Case {
    fn input(&self) -> GhostInput<'_> {
        GhostInput {
            head_schema: &self.head,
            head_doc: &self.head_doc,
            base_schema: &self.base,
            base_doc: self.base_doc.as_ref(),
            ghosts: &self.ghosts,
        }
    }

    fn place(&self) -> BTreeMap<QualifiedName, (i32, i32)> {
        place_ghosts(
            &self.input(),
            &ApproxMetrics,
            &GeometryStyle::default(),
            &LayoutConfig::default(),
        )
        .positions
    }

    /// Rect of a ghost at `at`, sized from the base table and the base doc's `collapsed`.
    fn ghost_rect(&self, name: &QualifiedName, at: (i32, i32)) -> Rect {
        let collapsed = self
            .base_doc
            .as_ref()
            .and_then(|d| d.table(name))
            .is_some_and(|l| l.collapsed);
        let s = table_size(
            self.base.table(name).unwrap(),
            collapsed,
            &ApproxMetrics,
            &GeometryStyle::default(),
        );
        Rect::from_min_size(Point::new(at.0 as f32, at.1 as f32), s)
    }

    /// Head tables (hidden too), areas and notes.
    fn obstacles(&self) -> Vec<Rect> {
        let mut out = Vec::new();
        for (name, l) in &self.head_doc.tables {
            let Some(t) = self.head.table(name) else {
                continue;
            };
            let s = table_size(t, l.collapsed, &ApproxMetrics, &GeometryStyle::default());
            out.push(Rect::from_min_size(Point::new(l.x as f32, l.y as f32), s));
        }
        for a in self.head_doc.areas.values() {
            out.push(xywh(a.x, a.y, a.w, a.h));
        }
        for n in self.head_doc.notes.values() {
            out.push(xywh(n.x, n.y, n.w, n.h));
        }
        out
    }

    /// Places, checks the U4 verification (no overlap with head tables, areas, notes or
    /// other ghosts) and returns the positions.
    fn place_checked(&self) -> BTreeMap<QualifiedName, (i32, i32)> {
        let placed = self.place();
        let obstacles = self.obstacles();
        let rects: Vec<(QualifiedName, Rect)> = placed
            .iter()
            .map(|(n, &at)| (n.clone(), self.ghost_rect(n, at)))
            .collect();
        for (i, (n, r)) in rects.iter().enumerate() {
            for o in &obstacles {
                assert!(!r.intersects(o), "{n} at {r:?} overlaps {o:?}");
            }
            for (m, q) in &rects[i + 1..] {
                assert!(!r.intersects(q), "ghosts {n} and {m} overlap");
            }
        }
        placed
    }
}

fn xywh(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::from_min_size(
        Point::new(x as f32, y as f32),
        Size::new(w as f32, h as f32),
    )
}

fn center_distance(a: Rect, b: Rect) -> f32 {
    a.center().distance(b.center())
}

// ---------- scenarios ----------

#[test]
fn removed_table_keeps_its_free_base_position() {
    let case = Case {
        head: schema_of(vec![table("users", 3, &[])]),
        head_doc: doc_with(&[("users", 0, 0)]),
        base: schema_of(vec![table("users", 3, &[]), table("legacy", 2, &["users"])]),
        base_doc: Some(doc_with(&[("users", 0, 0), ("legacy", 600, 300)])),
        ghosts: names(&["legacy"]),
    };
    assert_eq!(
        case.place_checked(),
        BTreeMap::from([(qn("legacy"), (600, 300))])
    );
}

#[test]
fn taken_base_position_moves_near_the_former_neighbour() {
    // Base: users at the origin, legacy -> users at (600, 0). Head: orders took (600, 0),
    // and far away sits an unrelated table.
    let case = Case {
        head: schema_of(vec![
            table("users", 3, &[]),
            table("orders", 4, &[]),
            table("far", 2, &[]),
        ]),
        head_doc: doc_with(&[("users", 0, 0), ("orders", 600, 0), ("far", 5000, 5000)]),
        base: schema_of(vec![table("users", 3, &[]), table("legacy", 2, &["users"])]),
        base_doc: Some(doc_with(&[("users", 0, 0), ("legacy", 600, 0)])),
        ghosts: names(&["legacy"]),
    };
    let placed = case.place_checked();
    let at = placed[&qn("legacy")];
    assert_ne!(at, (600, 0));
    let ghost = case.ghost_rect(&qn("legacy"), at);
    let obstacles = case.obstacles();
    let users = obstacles[2]; // doc order: far, orders, users
    let far = obstacles[0];
    assert!(
        center_distance(ghost, users) < 800.0,
        "{ghost:?} not near users"
    );
    assert!(center_distance(ghost, users) < center_distance(ghost, far));
}

#[test]
fn rename_source_ghost_moves_off_the_renamed_table() {
    // Covers AE2: users -> accounts (accounts at users' old position), legacy_sessions
    // dropped, audit_log added. The users ghost exists whether or not the rename is
    // accepted, and its position does not depend on that choice.
    let case = Case {
        head: schema_of(vec![
            table("accounts", 3, &[]),
            table("audit_log", 3, &["accounts"]),
        ]),
        head_doc: doc_with(&[("accounts", 0, 0), ("audit_log", 600, 0)]),
        base: schema_of(vec![
            table("users", 3, &[]),
            table("legacy_sessions", 2, &["users"]),
        ]),
        base_doc: Some(doc_with(&[("users", 0, 0), ("legacy_sessions", 0, 400)])),
        ghosts: names(&["legacy_sessions", "users"]),
    };
    let placed = case.place_checked();
    assert_eq!(placed[&qn("legacy_sessions")], (0, 400));
    assert_ne!(placed[&qn("users")], (0, 0));
    assert_eq!(placed.len(), 2);
    // Same input, same answer: there is no acceptance input to vary.
    assert_eq!(case.place(), placed);
}

#[test]
fn without_a_base_doc_ghosts_are_placed_by_neighbours() {
    let case = Case {
        head: schema_of(vec![table("users", 3, &[]), table("far", 2, &[])]),
        head_doc: doc_with(&[("users", 0, 0), ("far", 4000, 4000)]),
        base: schema_of(vec![
            table("users", 3, &[]),
            table("sessions", 2, &["users"]),
            table("tokens", 2, &["sessions"]),
        ]),
        base_doc: None,
        ghosts: names(&["tokens", "sessions"]),
    };
    let placed = case.place_checked();
    assert_eq!(placed.len(), 2);
    let obstacles = case.obstacles();
    let (far, users) = (obstacles[0], obstacles[1]);
    let sessions = case.ghost_rect(&qn("sessions"), placed[&qn("sessions")]);
    let tokens = case.ghost_rect(&qn("tokens"), placed[&qn("tokens")]);
    assert!(center_distance(sessions, users) < center_distance(sessions, far));
    // tokens hangs off the sessions ghost, not off the far table.
    assert!(center_distance(tokens, sessions) < center_distance(tokens, far));
}

#[test]
fn first_ghost_by_name_keeps_a_contested_base_slot() {
    // Both base positions overlap each other (a stale base layout); "alpha" sorts first.
    let case = Case {
        head: schema_of(vec![table("users", 3, &[])]),
        head_doc: doc_with(&[("users", 0, 0)]),
        base: schema_of(vec![table("alpha", 2, &[]), table("beta", 2, &[])]),
        base_doc: Some(doc_with(&[("beta", 800, 0), ("alpha", 810, 10)])),
        ghosts: names(&["beta", "alpha"]),
    };
    let placed = case.place_checked();
    assert_eq!(placed[&qn("alpha")], (810, 10));
    assert_ne!(placed[&qn("beta")], (800, 0));
}

#[test]
fn shuffled_insertion_order_gives_identical_positions() {
    let tables = || {
        vec![
            table("users", 3, &[]),
            table("orders", 4, &["users"]),
            table("a", 2, &["users"]),
            table("b", 2, &["a"]),
            table("c", 5, &["orders"]),
            table("d", 1, &[]),
        ]
    };
    let head_names = ["users", "orders"];
    let head_of = |ts: Vec<Table>| {
        schema_of(
            ts.into_iter()
                .filter(|t| head_names.contains(&t.name.name.as_str()))
                .collect(),
        )
    };
    let forward = Case {
        head: head_of(tables()),
        head_doc: doc_with(&[("users", 0, 0), ("orders", 500, 0)]),
        base: schema_of(tables()),
        base_doc: Some(doc_with(&[("a", 0, 0), ("b", 1000, 0), ("users", 0, 300)])),
        ghosts: names(&["a", "b", "c", "d"]),
    };
    let mut reversed_tables = tables();
    reversed_tables.reverse();
    let mut base_doc = DiagramDoc::new("dbmate", None);
    for (n, x, y) in [("users", 0, 300), ("b", 1000, 0), ("a", 0, 0)] {
        base_doc.tables.insert(qn(n), TableLayout::at(x, y));
    }
    let reversed = Case {
        head: head_of(reversed_tables.clone()),
        head_doc: doc_with(&[("orders", 500, 0), ("users", 0, 0)]),
        base: schema_of(reversed_tables),
        base_doc: Some(base_doc),
        ghosts: names(&["d", "c", "b", "a", "c"]),
    };
    let a = forward.place_checked();
    assert_eq!(a.len(), 4);
    assert_eq!(a, reversed.place_checked());
}

#[test]
fn empty_head_canvas_still_places_every_ghost_without_overlap() {
    let base = schema_of(vec![
        table("a", 2, &[]),
        table("b", 3, &["a"]),
        table("c", 4, &["b"]),
        table("lonely", 1, &[]),
    ]);
    let case = Case {
        head: SchemaModel::new(),
        head_doc: DiagramDoc::new("dbmate", None),
        base: base.clone(),
        base_doc: None,
        ghosts: names(&["a", "b", "c", "lonely"]),
    };
    assert_eq!(case.place_checked().len(), 4);

    // With a base layout whose slots overlap, the free ones are kept and the rest moved.
    let case = Case {
        base_doc: Some(doc_with(&[("a", 0, 0), ("b", 10, 10), ("c", 1000, 0)])),
        ..case
    };
    let placed = case.place_checked();
    assert_eq!(placed.len(), 4);
    assert_eq!(placed[&qn("a")], (0, 0));
    assert_eq!(placed[&qn("c")], (1000, 0));
}

#[test]
fn areas_and_notes_are_obstacles() {
    let mut head_doc = doc_with(&[("users", 0, 0)]);
    head_doc.areas.insert(
        "billing".into(),
        Area {
            x: 600,
            y: 0,
            w: 400,
            h: 400,
            label: "Billing".into(),
            color: None,
        },
    );
    head_doc.notes.insert(
        "n1".into(),
        Note {
            x: 0,
            y: 600,
            w: 300,
            h: 200,
            ..Default::default()
        },
    );
    let case = Case {
        head: schema_of(vec![table("users", 3, &[])]),
        head_doc,
        base: schema_of(vec![table("inv", 2, &["users"]), table("memo", 2, &[])]),
        base_doc: Some(doc_with(&[("inv", 700, 100), ("memo", 50, 650)])),
        ghosts: names(&["inv", "memo"]),
    };
    let placed = case.place_checked();
    assert_ne!(placed[&qn("inv")], (700, 100));
    assert_ne!(placed[&qn("memo")], (50, 650));
}

#[test]
fn base_collapsed_flag_sizes_the_base_slot_check() {
    // `wide` has many columns; expanded it would reach the head table below it.
    let head = schema_of(vec![table("users", 3, &[])]);
    let head_doc = doc_with(&[("users", 0, 200)]);
    let base = schema_of(vec![table("wide", 20, &[])]);
    let mut base_doc = doc_with(&[("wide", 0, 0)]);
    let collapsed = Case {
        head: head.clone(),
        head_doc: head_doc.clone(),
        base: base.clone(),
        base_doc: Some({
            base_doc.tables.get_mut(&qn("wide")).unwrap().collapsed = true;
            base_doc.clone()
        }),
        ghosts: names(&["wide"]),
    };
    assert_eq!(collapsed.place_checked()[&qn("wide")], (0, 0));

    base_doc.tables.get_mut(&qn("wide")).unwrap().collapsed = false;
    let expanded = Case {
        base_doc: Some(base_doc),
        ..collapsed
    };
    assert_ne!(expanded.place_checked()[&qn("wide")], (0, 0));
}

#[test]
fn unknown_head_present_and_duplicate_names_are_skipped() {
    let mut head_doc = doc_with(&[("users", 0, 0)]);
    // A stale head layout entry under the ghost's name blocks nothing.
    head_doc
        .tables
        .insert(qn("legacy"), TableLayout::at(600, 0));
    let case = Case {
        head: schema_of(vec![table("users", 3, &[])]),
        head_doc,
        base: schema_of(vec![table("users", 3, &[]), table("legacy", 2, &[])]),
        base_doc: Some(doc_with(&[("users", 0, 0), ("legacy", 600, 0)])),
        ghosts: names(&["legacy", "legacy", "users", "not_in_base"]),
    };
    assert_eq!(
        case.place_checked(),
        BTreeMap::from([(qn("legacy"), (600, 0))])
    );
}

#[test]
fn no_ghosts_places_nothing_and_docs_are_untouched() {
    let case = Case {
        head: schema_of(vec![table("users", 3, &[])]),
        head_doc: doc_with(&[("users", 0, 0)]),
        base: schema_of(vec![table("users", 3, &[]), table("old", 2, &[])]),
        base_doc: Some(doc_with(&[("old", 0, 0)])),
        ghosts: Vec::new(),
    };
    let (head_doc, base_doc) = (case.head_doc.clone(), case.base_doc.clone());
    assert!(case.place().is_empty());
    let case = Case {
        ghosts: names(&["old"]),
        ..case
    };
    assert_eq!(case.place_checked().len(), 1);
    assert_eq!(case.head_doc, head_doc);
    assert_eq!(case.base_doc, base_doc);
}
