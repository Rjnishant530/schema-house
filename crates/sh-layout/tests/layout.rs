//! Layout scenarios from plan U14 plus edge/error categories.

use std::collections::BTreeMap;
use std::time::Instant;

use sh_geometry::{ApproxMetrics, GeometryStyle, Rect, Size, table_size};
use sh_layout::{
    AiGroup, AiGroupings, GroupingError, LayeredLayout, LayoutEngine, LayoutError, LayoutPlacer,
    LayoutResult, LayoutScope, apply_groupings, chain_layout, layout,
};
use sh_model::{
    AcceptedChanges, Area, Column, DiagramDoc, ForeignKey, Placer, QualifiedName, SchemaLayout,
    SchemaModel, Table, TableLayout, diff, reconcile,
};

// ---------- fixtures ----------

fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn fk_to(target: &QualifiedName) -> ForeignKey {
    ForeignKey {
        name: None,
        columns: vec!["ref_id".into()],
        referenced_table: target.clone(),
        referenced_columns: vec!["id".into()],
        on_delete: Default::default(),
        on_update: Default::default(),
    }
}

fn table(name: QualifiedName, columns: usize, refs: &[&QualifiedName]) -> Table {
    let mut t = Table::new(name);
    t.columns.push(Column::new("id", "bigint"));
    for i in 1..columns.max(1) {
        t.columns.push(Column::new(format!("col_{i}"), "text"));
    }
    t.foreign_keys = refs.iter().map(|r| fk_to(r)).collect();
    t
}

/// Small deterministic PRNG (xorshift64*) so fixtures are reproducible without a dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// `n` tables over two schemas: forest-like FKs plus extra cross links, a few cycles,
/// self-references and isolated tables. Returns tables (unsorted, in generation order).
fn synthetic_tables(n: usize, seed: u64) -> Vec<Table> {
    let mut rng = Rng::new(seed);
    let names: Vec<QualifiedName> = (0..n)
        .map(|i| {
            let schema = if i % 3 == 0 { "sales" } else { "public" };
            QualifiedName::new(schema, format!("t{i:04}_{}", "x".repeat(i % 7)))
        })
        .collect();
    let mut tables = Vec::with_capacity(n);
    for (i, name) in names.iter().enumerate() {
        let mut refs: Vec<&QualifiedName> = Vec::new();
        if i > 0 && rng.chance(75) {
            refs.push(&names[rng.below(i)]);
        }
        if rng.chance(45) {
            refs.push(&names[rng.below(n)]); // may point forward → cycles
        }
        if rng.chance(3) {
            refs.push(name); // self-reference
        }
        tables.push(table(name.clone(), 2 + rng.below(18), &refs));
    }
    tables
}

fn schema_of(tables: Vec<Table>) -> SchemaModel {
    let mut s = SchemaModel::new();
    for t in tables {
        s.insert_table(t);
    }
    s
}

fn synthetic(n: usize, seed: u64) -> SchemaModel {
    schema_of(synthetic_tables(n, seed))
}

fn empty_doc() -> DiagramDoc {
    DiagramDoc::new("dbmate", None)
}

fn metrics() -> ApproxMetrics {
    ApproxMetrics
}

fn style() -> GeometryStyle {
    GeometryStyle::default()
}

fn size_of(schema: &SchemaModel, doc: &DiagramDoc, name: &QualifiedName) -> Size {
    let collapsed = doc.table(name).is_some_and(|t| t.collapsed);
    table_size(schema.table(name).unwrap(), collapsed, &metrics(), &style())
}

fn rect_at(schema: &SchemaModel, doc: &DiagramDoc, name: &QualifiedName, p: (i32, i32)) -> Rect {
    Rect::from_min_size(
        sh_geometry::Point::new(p.0 as f32, p.1 as f32),
        size_of(schema, doc, name),
    )
}

/// Every pair of rects (by real size) is disjoint; touching edges are allowed.
fn assert_no_overlaps(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    pos: &BTreeMap<QualifiedName, (i32, i32)>,
) {
    let rects: Vec<(&QualifiedName, Rect)> = pos
        .iter()
        .map(|(n, p)| (n, rect_at(schema, doc, n, *p)))
        .collect();
    let mut index = sh_geometry::SpatialIndex::new(256.0);
    for (i, (_, r)) in rects.iter().enumerate() {
        index.insert(i, *r);
    }
    for (i, (name, r)) in rects.iter().enumerate() {
        for j in index.query(*r) {
            assert!(
                j == i,
                "{name} overlaps {} ({r:?} vs {:?})",
                rects[j].0,
                rects[j].1
            );
        }
    }
}

fn run(schema: &SchemaModel, doc: &DiagramDoc, scope: LayoutScope) -> LayoutResult {
    layout(schema, doc, &scope, &metrics(), &style()).expect("layout")
}

// ---------- full layout ----------

#[test]
fn same_input_gives_identical_coordinates() {
    let schema = synthetic(200, 7);
    let doc = empty_doc();
    let a = run(&schema, &doc, LayoutScope::All);
    let b = run(&schema, &doc, LayoutScope::All);
    assert_eq!(a, b);
    assert_eq!(a.positions.len(), 200);
}

#[test]
fn insertion_order_does_not_change_coordinates() {
    let base = synthetic(150, 11);
    let doc = empty_doc();
    let expected = run(&base, &doc, LayoutScope::All);

    let mut tables = synthetic_tables(150, 11);
    let mut rng = Rng::new(99);
    // Shuffle table insertion order and each table's FK order.
    for i in (1..tables.len()).rev() {
        tables.swap(i, rng.below(i + 1));
    }
    for t in &mut tables {
        t.foreign_keys.reverse();
    }
    let shuffled = schema_of(tables);
    let got = run(&shuffled, &doc, LayoutScope::All);
    assert_eq!(expected, got);
}

#[test]
fn full_layout_of_200_tables_has_no_overlaps() {
    let schema = synthetic(200, 3);
    let doc = empty_doc();
    let result = run(&schema, &doc, LayoutScope::All);
    assert_eq!(result.positions.len(), schema.tables.len());
    assert_no_overlaps(&schema, &doc, &result.positions);
}

#[test]
fn no_overlaps_across_seeds_sizes_and_collapsed_tables() {
    for seed in 1..=6u64 {
        let n = 20 + (seed as usize * 17) % 90;
        let schema = synthetic(n, seed);
        let mut doc = empty_doc();
        for (i, name) in schema.tables.keys().enumerate() {
            let mut l = TableLayout::at(i as i32 * 3, -(i as i32));
            l.collapsed = i % 4 == 0;
            doc.tables.insert(name.clone(), l);
        }
        let result = run(&schema, &doc, LayoutScope::All);
        assert_eq!(result.positions.len(), n, "seed {seed}");
        assert_no_overlaps(&schema, &doc, &result.positions);
    }
}

#[test]
fn cyclic_foreign_keys_lay_out_without_errors() {
    let a = qn("a");
    let b = qn("b");
    let c = qn("c");
    let d = qn("d");
    let schema = schema_of(vec![
        table(a.clone(), 3, &[&b]),
        table(b.clone(), 3, &[&a, &b]), // A→B→A plus a self-reference
        table(c.clone(), 2, &[&d]),
        table(d.clone(), 2, &[&c, &c]), // duplicate FKs
    ]);
    let doc = empty_doc();
    let result = run(&schema, &doc, LayoutScope::All);
    assert_eq!(result.positions.len(), 4);
    assert_no_overlaps(&schema, &doc, &result.positions);
    assert_eq!(result, run(&schema, &doc, LayoutScope::All));
}

#[test]
fn trivial_inputs() {
    let doc = empty_doc();
    assert!(
        run(&SchemaModel::new(), &doc, LayoutScope::All)
            .positions
            .is_empty()
    );

    let only = qn("only");
    let schema = schema_of(vec![table(only.clone(), 2, &[&only])]);
    let r = run(&schema, &doc, LayoutScope::All);
    assert_eq!(r.positions.get(&only), Some(&(0, 0)));
}

#[test]
fn hidden_tables_are_excluded() {
    let schema = synthetic(30, 5);
    let mut doc = empty_doc();
    let names: Vec<_> = schema.tables.keys().cloned().collect();
    let mut hidden = TableLayout::at(5, 5);
    hidden.hidden = true;
    doc.tables.insert(names[0].clone(), hidden);
    doc.schemas
        .insert("sales".into(), SchemaLayout { hidden: true });
    let r = run(&schema, &doc, LayoutScope::All);
    assert!(!r.positions.contains_key(&names[0]));
    assert!(r.positions.keys().all(|n| n.schema != "sales"));
    assert!(!r.positions.is_empty());
}

#[test]
fn full_layout_starts_at_current_top_left() {
    let schema = synthetic(20, 8);
    let mut doc = empty_doc();
    for (i, name) in schema.tables.keys().enumerate() {
        doc.tables.insert(
            name.clone(),
            TableLayout::at(500 + i as i32 * 10, 700 + i as i32),
        );
    }
    let r = run(&schema, &doc, LayoutScope::All);
    let min_x = r.positions.values().map(|p| p.0).min().unwrap();
    let min_y = r.positions.values().map(|p| p.1).min().unwrap();
    assert_eq!((min_x, min_y), (500, 700));
}

#[test]
fn layout_of_1000_tables_is_fast() {
    let schema = synthetic(1000, 42);
    let doc = empty_doc();
    let start = Instant::now();
    let result = run(&schema, &doc, LayoutScope::All);
    let elapsed = start.elapsed();
    println!("layout of 1000 tables: {elapsed:?}");
    assert_eq!(result.positions.len(), 1000);
    assert!(elapsed.as_secs_f64() < 10.0, "took {elapsed:?}");
    assert_no_overlaps(&schema, &doc, &result.positions);
}

#[test]
fn one_big_component_of_1000_tables_is_fast() {
    // Every table references an earlier one: a single connected component.
    let mut rng = Rng::new(1234);
    let names: Vec<_> = (0..1000).map(|i| qn(&format!("c{i:04}"))).collect();
    let tables = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let mut refs = Vec::new();
            if i > 0 {
                refs.push(&names[rng.below(i)]);
            }
            if i > 0 && rng.chance(50) {
                refs.push(&names[rng.below(i)]);
            }
            table(n.clone(), 3 + rng.below(10), &refs)
        })
        .collect();
    let schema = schema_of(tables);
    let doc = empty_doc();
    let start = Instant::now();
    let result = run(&schema, &doc, LayoutScope::All);
    let elapsed = start.elapsed();
    println!("layout of one 1000-table component: {elapsed:?}");
    assert!(elapsed.as_secs_f64() < 10.0, "took {elapsed:?}");
    assert_no_overlaps(&schema, &doc, &result.positions);
}

// ---------- scopes ----------

#[test]
fn schema_scope_moves_only_that_schema_and_keeps_its_place() {
    let schema = synthetic(40, 9);
    let mut doc = empty_doc();
    for (i, name) in schema.tables.keys().enumerate() {
        doc.tables.insert(
            name.clone(),
            TableLayout::at(i as i32 * 400, 1000 + i as i32 * 7),
        );
    }
    let r = run(&schema, &doc, LayoutScope::Schema("sales".into()));
    assert!(!r.positions.is_empty());
    assert!(r.positions.keys().all(|n| n.schema == "sales"));
    let sales: Vec<_> = schema
        .tables
        .keys()
        .filter(|n| n.schema == "sales")
        .collect();
    assert_eq!(r.positions.len(), sales.len());
    let old_min_x = sales.iter().map(|n| doc.table(n).unwrap().x).min().unwrap();
    let old_min_y = sales.iter().map(|n| doc.table(n).unwrap().y).min().unwrap();
    let new_min_x = r.positions.values().map(|p| p.0).min().unwrap();
    let new_min_y = r.positions.values().map(|p| p.1).min().unwrap();
    assert_eq!((new_min_x, new_min_y), (old_min_x, old_min_y));
    assert_no_overlaps(&schema, &doc, &r.positions);
}

#[test]
fn unknown_schema_or_area_is_an_error() {
    let schema = synthetic(5, 1);
    let doc = empty_doc();
    let engine = LayeredLayout::default();
    assert_eq!(
        engine.layout(
            &schema,
            &doc,
            &LayoutScope::Schema("nope".into()),
            &metrics(),
            &style()
        ),
        Err(LayoutError::UnknownSchema("nope".into()))
    );
    assert_eq!(
        engine.layout(
            &schema,
            &doc,
            &LayoutScope::Area("nope".into()),
            &metrics(),
            &style()
        ),
        Err(LayoutError::UnknownArea("nope".into()))
    );
}

fn area_fixture(area: Area, members: usize) -> (SchemaModel, DiagramDoc, Vec<QualifiedName>) {
    let schema = synthetic(30, 21);
    let mut doc = empty_doc();
    doc.areas.insert("core".into(), area);
    let mut member_names = Vec::new();
    for (i, name) in schema.tables.keys().enumerate() {
        let mut l = TableLayout::at(3000 + i as i32 * 50, 3000 + i as i32 * 60);
        if i < members {
            l.area = Some("core".into());
            member_names.push(name.clone());
        }
        doc.tables.insert(name.clone(), l);
    }
    (schema, doc, member_names)
}

fn assert_inside(schema: &SchemaModel, doc: &DiagramDoc, r: &LayoutResult, area: &Area) {
    let bounds = Rect::new(
        sh_geometry::Point::new(area.x as f32, area.y as f32),
        sh_geometry::Point::new((area.x + area.w) as f32, (area.y + area.h) as f32),
    );
    for (n, p) in &r.positions {
        let rect = rect_at(schema, doc, n, *p);
        assert!(
            bounds.contains_rect(&rect),
            "{n} at {rect:?} outside {bounds:?}"
        );
    }
}

#[test]
fn area_scope_keeps_members_inside_and_leaves_others_alone() {
    let area = Area {
        x: 100,
        y: 200,
        w: 2400,
        h: 2000,
        label: "Core".into(),
        color: None,
    };
    let (schema, doc, members) = area_fixture(area.clone(), 12);
    let r = run(&schema, &doc, LayoutScope::Area("core".into()));
    assert_eq!(r.positions.keys().cloned().collect::<Vec<_>>(), members);
    assert_inside(&schema, &doc, &r, &area);
    assert_no_overlaps(&schema, &doc, &r.positions);

    // Applying it leaves every non-member exactly where it was.
    let mut applied = doc.clone();
    r.apply_to(&mut applied);
    for (name, l) in &doc.tables {
        if !members.contains(name) {
            assert_eq!(applied.tables[name], *l);
        }
    }
}

#[test]
fn area_scope_packs_tightly_when_space_is_short() {
    // Big enough for a tight pack, too small for the layered layout's gaps.
    let area = Area {
        x: 0,
        y: 0,
        w: 900,
        h: 900,
        label: "Small".into(),
        color: None,
    };
    let (schema, doc, members) = area_fixture(area.clone(), 8);
    let r = run(&schema, &doc, LayoutScope::Area("core".into()));
    assert_eq!(r.positions.len(), members.len());
    assert_inside(&schema, &doc, &r, &area);
}

#[test]
fn area_scope_stays_inside_even_when_members_cannot_fit() {
    let area = Area {
        x: -50,
        y: 40,
        w: 500,
        h: 600,
        label: "Tiny".into(),
        color: None,
    };
    let (schema, doc, members) = area_fixture(area.clone(), 20);
    let r = run(&schema, &doc, LayoutScope::Area("core".into()));
    assert_eq!(r.positions.len(), members.len());
    assert_inside(&schema, &doc, &r, &area);
}

// ---------- placement ----------

fn placer() -> LayoutPlacer<ApproxMetrics> {
    LayoutPlacer::new(ApproxMetrics)
}

#[test]
fn placement_adds_table_next_to_its_neighbor_without_moving_others() {
    let users = qn("users");
    let orders = qn("orders");
    let products = qn("products");
    let legacy = qn("legacy_sessions");
    let old = schema_of(vec![
        table(users.clone(), 6, &[]),
        table(orders.clone(), 5, &[&users]),
        table(products.clone(), 4, &[]),
        table(legacy.clone(), 3, &[&users]),
    ]);
    let mut doc = empty_doc();
    doc.tables.insert(users.clone(), TableLayout::at(0, 0));
    doc.tables.insert(orders.clone(), TableLayout::at(400, 0));
    doc.tables
        .insert(products.clone(), TableLayout::at(2000, 1500));
    doc.tables.insert(legacy.clone(), TableLayout::at(0, 600));

    let audit = qn("audit_log");
    let new = schema_of(vec![
        table(users.clone(), 6, &[]),
        table(orders.clone(), 5, &[&users]),
        table(products.clone(), 4, &[]),
        table(audit.clone(), 4, &[&products]),
    ]);
    let changes = diff(&old, &new, &[]);
    let out = reconcile(&doc, &changes, &AcceptedChanges::none(), &new, &placer());

    assert!(!out.tables.contains_key(&legacy));
    for n in [&users, &orders, &products] {
        assert_eq!(out.tables[n], doc.tables[n], "{n} moved");
    }
    let placed = (out.tables[&audit].x, out.tables[&audit].y);
    let pos: BTreeMap<_, _> = out
        .tables
        .iter()
        .map(|(n, l)| (n.clone(), (l.x, l.y)))
        .collect();
    assert_no_overlaps(&new, &out, &pos);
    let a = rect_at(&new, &out, &audit, placed).center();
    let p = rect_at(&new, &out, &products, (2000, 1500)).center();
    assert!(
        a.distance(p) < 600.0,
        "audit_log placed far from products: {placed:?}"
    );
}

#[test]
fn placement_in_a_crowded_region_finds_nearest_free_slot() {
    let hub = qn("hub");
    let mut tables = vec![table(hub.clone(), 4, &[])];
    let mut doc = empty_doc();
    doc.tables.insert(hub.clone(), TableLayout::at(1000, 1000));
    // Surround the hub with a tight ring of tables.
    let mut k = 0;
    for dx in -1..=1 {
        for dy in -1..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let n = qn(&format!("ring{k}"));
            k += 1;
            tables.push(table(n.clone(), 4, &[]));
            doc.tables
                .insert(n, TableLayout::at(1000 + dx * 200, 1000 + dy * 140));
        }
    }
    let newcomer = qn("newcomer");
    tables.push(table(newcomer.clone(), 4, &[&hub]));
    let schema = schema_of(tables);

    let placed = placer().place(std::slice::from_ref(&newcomer), &doc, &schema);
    let p = placed[&newcomer];
    let mut all: BTreeMap<_, _> = doc
        .tables
        .iter()
        .map(|(n, l)| (n.clone(), (l.x, l.y)))
        .collect();
    all.insert(newcomer.clone(), p);
    assert_no_overlaps(&schema, &doc, &all);
    let c = rect_at(&schema, &doc, &newcomer, p).center();
    let h = rect_at(&schema, &doc, &hub, (1000, 1000)).center();
    // Just outside the 3×3 block (≈ 560 × 400), not far away.
    assert!(c.distance(h) < 700.0, "placed at {p:?}, too far");
    // Deterministic.
    assert_eq!(
        placed,
        placer().place(std::slice::from_ref(&newcomer), &doc, &schema)
    );
}

#[test]
fn new_tables_do_not_overlap_each_other_and_cluster_with_new_neighbors() {
    let base = qn("base");
    let mut tables = vec![table(base.clone(), 5, &[])];
    let mut doc = empty_doc();
    doc.tables.insert(base.clone(), TableLayout::at(0, 0));
    let mut new_names = Vec::new();
    for i in 0..12 {
        let n = qn(&format!("n{i:02}"));
        // n00 has no positioned neighbor; others reference base or the previous new table.
        let refs: Vec<QualifiedName> = match i {
            0 => vec![],
            i if i % 2 == 0 => vec![base.clone()],
            i => vec![qn(&format!("n{:02}", i - 1))],
        };
        let refs: Vec<&QualifiedName> = refs.iter().collect();
        tables.push(table(n.clone(), 3 + i % 4, &refs));
        new_names.push(n);
    }
    let schema = schema_of(tables);
    let placed = placer().place(&new_names, &doc, &schema);
    assert_eq!(placed.len(), new_names.len());
    let mut all = placed.clone();
    all.insert(base.clone(), (0, 0));
    assert_no_overlaps(&schema, &doc, &all);
}

#[test]
fn placement_on_an_empty_canvas_lays_out_everything() {
    let schema = synthetic(60, 4);
    let doc = empty_doc();
    let names: Vec<_> = schema.tables.keys().cloned().collect();
    let placed = placer().place(&names, &doc, &schema);
    assert_eq!(placed.len(), names.len());
    assert_no_overlaps(&schema, &doc, &placed);
}

#[test]
fn placement_avoids_areas_and_notes() {
    let a = qn("a");
    let b = qn("b");
    let schema = schema_of(vec![table(a.clone(), 3, &[]), table(b.clone(), 3, &[&a])]);
    let mut doc = empty_doc();
    doc.tables.insert(a.clone(), TableLayout::at(0, 0));
    // An area right next to `a` on every side except far away.
    doc.areas.insert(
        "x".into(),
        Area {
            x: -600,
            y: -600,
            w: 1600,
            h: 500,
            label: "X".into(),
            color: None,
        },
    );
    let placed = placer().place(std::slice::from_ref(&b), &doc, &schema);
    let r = rect_at(&schema, &doc, &b, placed[&b]);
    let area = Rect::new(
        sh_geometry::Point::new(-600.0, -600.0),
        sh_geometry::Point::new(1000.0, -100.0),
    );
    assert!(!r.intersects(&area));
}

// ---------- AI groupings ----------

fn group(name: &str, tables: &[&QualifiedName]) -> AiGroup {
    AiGroup {
        name: name.into(),
        tables: tables.iter().map(|t| (*t).clone()).collect(),
        order: None,
    }
}

#[test]
fn grouping_naming_unknown_table_is_rejected_and_doc_unchanged() {
    let schema = synthetic(10, 2);
    let doc = empty_doc();
    let before = doc.clone();
    let first = schema.tables.keys().next().unwrap().clone();
    let ghost = qn("does_not_exist");
    let g = AiGroupings {
        groups: vec![group("Core", &[&first, &ghost])],
    };
    let err = apply_groupings(&schema, &doc, &g, &metrics(), &style()).unwrap_err();
    assert!(matches!(err, GroupingError::UnknownTable { ref table, .. } if *table == ghost));
    assert_eq!(doc, before);
}

#[test]
fn grouping_validation_errors() {
    let schema = synthetic(10, 2);
    let doc = empty_doc();
    let names: Vec<_> = schema.tables.keys().cloned().collect();

    let dup = AiGroupings {
        groups: vec![
            group("A", &[&names[0]]),
            group("B", &[&names[1], &names[0]]),
        ],
    };
    assert!(matches!(
        apply_groupings(&schema, &doc, &dup, &metrics(), &style()),
        Err(GroupingError::DuplicateTable { .. })
    ));

    let long = AiGroupings {
        groups: vec![group(&"n".repeat(2000), &[&names[0]])],
    };
    assert!(matches!(
        apply_groupings(&schema, &doc, &long, &metrics(), &style()),
        Err(GroupingError::NameTooLong { .. })
    ));

    let many = AiGroupings {
        groups: (0..=sh_model::limits::MAX_AREAS)
            .map(|i| group(&format!("g{i}"), &[]))
            .collect(),
    };
    assert!(matches!(
        apply_groupings(&schema, &doc, &many, &metrics(), &style()),
        Err(GroupingError::TooManyGroups { .. })
    ));

    let same_name = AiGroupings {
        groups: vec![group("A", &[&names[0]]), group("A", &[&names[1]])],
    };
    assert!(matches!(
        apply_groupings(&schema, &doc, &same_name, &metrics(), &style()),
        Err(GroupingError::DuplicateName(_))
    ));

    let empty = AiGroupings {
        groups: vec![group("  ", &[&names[0]])],
    };
    assert!(matches!(
        apply_groupings(&schema, &doc, &empty, &metrics(), &style()),
        Err(GroupingError::EmptyName { .. })
    ));

    let mut hidden_doc = empty_doc();
    let mut l = TableLayout::at(0, 0);
    l.hidden = true;
    hidden_doc.tables.insert(names[2].clone(), l);
    let hidden = AiGroupings {
        groups: vec![group("A", &[&names[2]])],
    };
    assert!(matches!(
        apply_groupings(&schema, &hidden_doc, &hidden, &metrics(), &style()),
        Err(GroupingError::HiddenTable { .. })
    ));
}

#[test]
fn groupings_lay_out_each_group_inside_its_area() {
    let schema = synthetic(60, 13);
    let doc = empty_doc();
    let names: Vec<_> = schema.tables.keys().cloned().collect();
    let g1: Vec<_> = names[0..20].iter().collect();
    let g2: Vec<_> = names[20..35].iter().collect();
    let g3: Vec<_> = names[35..40].iter().collect();
    let mut groups = AiGroupings {
        groups: vec![
            group("Billing", &g1),
            group("Catalog", &g2),
            group("Audit", &g3),
        ],
    };
    groups.groups[2].order = Some(0); // Audit first
    let r = apply_groupings(&schema, &doc, &groups, &metrics(), &style()).unwrap();

    // Every visible table is positioned (ungrouped ones too), nothing overlaps.
    assert_eq!(r.positions.len(), names.len());
    assert_no_overlaps(&schema, &doc, &r.positions);

    assert_eq!(
        r.areas.iter().map(|a| a.label.as_str()).collect::<Vec<_>>(),
        ["Audit", "Billing", "Catalog"]
    );
    for (i, a) in r.areas.iter().enumerate() {
        let ar = Rect::new(
            sh_geometry::Point::new(a.x as f32, a.y as f32),
            sh_geometry::Point::new((a.x + a.w) as f32, (a.y + a.h) as f32),
        );
        for t in &a.tables {
            let tr = rect_at(&schema, &doc, t, r.positions[t]);
            assert!(ar.contains_rect(&tr), "{t} outside area {}", a.label);
        }
        for b in &r.areas[i + 1..] {
            let br = Rect::new(
                sh_geometry::Point::new(b.x as f32, b.y as f32),
                sh_geometry::Point::new((b.x + b.w) as f32, (b.y + b.h) as f32),
            );
            assert!(
                !ar.intersects(&br),
                "areas {} and {} overlap",
                a.label,
                b.label
            );
        }
    }
    // Ungrouped tables are outside all areas.
    for t in &names[40..] {
        let tr = rect_at(&schema, &doc, t, r.positions[t]);
        for a in &r.areas {
            let ar = Rect::new(
                sh_geometry::Point::new(a.x as f32, a.y as f32),
                sh_geometry::Point::new((a.x + a.w) as f32, (a.y + a.h) as f32),
            );
            assert!(!ar.intersects(&tr), "ungrouped {t} inside area {}", a.label);
        }
    }
    // Deterministic.
    assert_eq!(
        r,
        apply_groupings(&schema, &doc, &groups, &metrics(), &style()).unwrap()
    );
}

#[test]
fn hub_table_children_wrap_into_columns() {
    let hub = qn("tenants");
    let mut tables = vec![table(hub.clone(), 4, &[])];
    for i in 0..120 {
        tables.push(table(qn(&format!("child{i:03}")), 3 + i % 8, &[&hub]));
    }
    let schema = schema_of(tables);
    let doc = empty_doc();
    let r = run(&schema, &doc, LayoutScope::All);
    assert_no_overlaps(&schema, &doc, &r.positions);
    let rects: Vec<Rect> = r
        .positions
        .iter()
        .map(|(n, p)| rect_at(&schema, &doc, n, *p))
        .collect();
    let height = rects.iter().map(|r| r.max.y).fold(f32::MIN, f32::max)
        - rects.iter().map(|r| r.min.y).fold(f32::MAX, f32::min);
    let width = rects.iter().map(|r| r.max.x).fold(f32::MIN, f32::max)
        - rects.iter().map(|r| r.min.x).fold(f32::MAX, f32::min);
    // One unwrapped column would be ~120 × 220 = 26,000 units tall.
    assert!(height < 8000.0, "{width} × {height}");
    // The hub stays left of all its children.
    let hub_x = r.positions[&hub].0;
    assert!(r.positions.iter().all(|(n, p)| *n == hub || p.0 > hub_x));
}

// ---------- chain layout (focus-views KTD8) ----------

#[test]
fn chain_layout_places_a_path_left_to_right_centred_without_overlaps() {
    let (a, b, c) = (qn("invoices"), qn("orders"), qn("customers"));
    let schema = schema_of(vec![
        table(c.clone(), 2, &[]),
        table(b.clone(), 9, &[&c]),
        table(a.clone(), 4, &[&b]),
    ]);
    let doc = empty_doc();
    let path = [a.clone(), b.clone(), c.clone()];
    let config = sh_layout::LayoutConfig::default();
    let run = || chain_layout(&schema, &doc, &path, &metrics(), &style(), &config);
    let r = run();
    assert_eq!(r, run(), "deterministic");
    assert_eq!(r.positions.len(), 3);
    assert_eq!(r.positions[&a], (0, r.positions[&a].1));
    assert_no_overlaps(&schema, &doc, &r.positions);
    // Left to right in path order, `layer_gap` apart.
    for pair in path.windows(2) {
        let left = rect_at(&schema, &doc, &pair[0], r.positions[&pair[0]]);
        let right = r.positions[&pair[1]];
        assert_eq!(
            right.0,
            left.max.x.ceil() as i32 + config.layer_gap,
            "{} after {}",
            pair[1],
            pair[0]
        );
    }
    // Vertically centred on one line (within the half-unit rounding).
    let centres: Vec<f32> = path
        .iter()
        .map(|n| rect_at(&schema, &doc, n, r.positions[n]).center().y)
        .collect();
    for c in &centres {
        assert!((c - centres[1]).abs() <= 1.0, "{centres:?}");
    }
}

#[test]
fn chain_layout_of_one_table_and_of_a_repeated_name() {
    let a = qn("a");
    let schema = schema_of(vec![table(a.clone(), 1, &[])]);
    let doc = empty_doc();
    let config = sh_layout::LayoutConfig::default();
    let one = chain_layout(
        &schema,
        &doc,
        std::slice::from_ref(&a),
        &metrics(),
        &style(),
        &config,
    );
    assert_eq!(one.positions, [(a.clone(), (0, 0))].into());
    let twice = chain_layout(
        &schema,
        &doc,
        &[a.clone(), a.clone()],
        &metrics(),
        &style(),
        &config,
    );
    assert_eq!(twice, one, "a repeated table keeps its first place");
}
