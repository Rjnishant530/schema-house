//! Geometry scenarios from plan U18 plus edge/error categories.

use std::time::Instant;

use sh_geometry::{
    ApproxMetrics, Cardinality, DiagramGeometry, EdgeGeometry, EdgeKind, ExtraEdge, GeometryStyle,
    Point, Rect, Side, Size, SpatialIndex, TableHit, TextMetrics, TextStyle, elide, fk_cardinality,
    table_size,
};
use sh_model::{
    Column, DiagramDoc, ForeignKey, Index, PrimaryKey, QualifiedName, SchemaLayout, SchemaModel,
    Table, TableLayout, UniqueConstraint,
};

// ---------- fixtures ----------

fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn col(name: &str, ty: &str, nullable: bool) -> Column {
    let mut c = Column::new(name, ty);
    c.nullable = nullable;
    c
}

fn fk(cols: &[&str], target: &str, ref_cols: &[&str]) -> ForeignKey {
    ForeignKey {
        name: None,
        columns: cols.iter().map(|s| s.to_string()).collect(),
        referenced_table: qn(target),
        referenced_columns: ref_cols.iter().map(|s| s.to_string()).collect(),
        on_delete: Default::default(),
        on_update: Default::default(),
    }
}

fn users() -> Table {
    let mut t = Table::new(qn("users"));
    t.columns = vec![
        col("id", "bigint", false),
        col("email", "text", false),
        col("name", "text", true),
    ];
    t.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    t
}

/// `orders.user_id -> users.id`; `user_id` nullability as given.
fn orders(user_id_nullable: bool) -> Table {
    let mut t = Table::new(qn("orders"));
    t.columns = vec![
        col("id", "bigint", false),
        col("total", "numeric(10,2)", false),
        col("user_id", "bigint", user_id_nullable),
    ];
    t.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    t.foreign_keys = vec![fk(&["user_id"], "users", &["id"])];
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

fn build(schema: &SchemaModel, doc: &DiagramDoc) -> DiagramGeometry {
    DiagramGeometry::build(schema, doc, &ApproxMetrics, &GeometryStyle::default())
}

fn only_edge(g: &DiagramGeometry) -> &EdgeGeometry {
    assert_eq!(g.edges.len(), 1, "expected exactly one edge");
    &g.edges[0]
}

fn assert_orthogonal(points: &[Point]) {
    assert!(points.len() >= 2);
    for w in points.windows(2) {
        let (a, b) = (w[0], w[1]);
        assert!(
            a.x == b.x || a.y == b.y,
            "segment {a:?}->{b:?} is not axis-aligned"
        );
    }
}

/// True if the open segment a-b passes through the open interior of `r`.
fn crosses_interior(r: &Rect, a: Point, b: Point) -> bool {
    let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
    let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
    if a.y == b.y {
        a.y > r.min.y && a.y < r.max.y && x1 > r.min.x && x0 < r.max.x
    } else {
        a.x > r.min.x && a.x < r.max.x && y1 > r.min.y && y0 < r.max.y
    }
}

// ---------- plan scenario: anchors on facing sides ----------

#[test]
fn fk_anchors_at_column_rows_on_facing_sides() {
    let schema = schema_of(vec![users(), orders(false)]);
    // users on the left, orders on the right.
    let g = build(&schema, &doc_with(&[("users", 0, 0), ("orders", 600, 40)]));
    let e = only_edge(&g);
    let u = g.table(&qn("users")).unwrap();
    let o = g.table(&qn("orders")).unwrap();

    assert_eq!(e.source, qn("orders"));
    assert_eq!(e.target, qn("users"));
    assert_eq!(e.source_column.as_deref(), Some("user_id"));
    assert_eq!(e.target_column.as_deref(), Some("id"));

    let src_row = o.row("user_id").unwrap();
    let tgt_row = u.row("id").unwrap();
    assert_eq!(e.source_anchor.side, Side::Left);
    assert_eq!(e.target_anchor.side, Side::Right);
    assert_eq!(
        e.source_anchor.point,
        Point::new(o.rect.min.x, src_row.rect.center().y)
    );
    assert_eq!(
        e.target_anchor.point,
        Point::new(u.rect.max.x, tgt_row.rect.center().y)
    );
    assert!(!e.source_anchor.on_border && !e.target_anchor.on_border);

    assert_eq!(*e.points.first().unwrap(), e.source_anchor.point);
    assert_eq!(*e.points.last().unwrap(), e.target_anchor.point);
    assert_orthogonal(&e.points);
    for w in e.points.windows(2) {
        assert!(!crosses_interior(&u.rect, w[0], w[1]));
        assert!(!crosses_interior(&o.rect, w[0], w[1]));
    }
    // The first and last segments leave the table horizontally, away from it,
    // by at least the stub length (room for the cardinality marker).
    let stub = GeometryStyle::default().edge_stub;
    let p = &e.points;
    assert_eq!(p[0].y, p[1].y);
    assert!(p[0].x - p[1].x >= stub);
    let n = p.len();
    assert_eq!(p[n - 1].y, p[n - 2].y);
    assert!(p[n - 2].x - p[n - 1].x >= stub);
}

#[test]
fn sides_flip_when_tables_swap() {
    let schema = schema_of(vec![users(), orders(false)]);
    let g = build(&schema, &doc_with(&[("users", 800, 0), ("orders", 0, 300)]));
    let e = only_edge(&g);
    assert_eq!(e.source_anchor.side, Side::Right);
    assert_eq!(e.target_anchor.side, Side::Left);
    let o = g.table(&qn("orders")).unwrap();
    let u = g.table(&qn("users")).unwrap();
    assert_eq!(e.source_anchor.point.x, o.rect.max.x);
    assert_eq!(e.target_anchor.point.x, u.rect.min.x);
    assert_orthogonal(&e.points);
}

#[test]
fn horizontally_overlapping_tables_route_around_one_side() {
    let schema = schema_of(vec![users(), orders(false)]);
    // Stacked vertically: x ranges overlap, so facing sides are impossible.
    let g = build(&schema, &doc_with(&[("users", 0, 0), ("orders", 30, 400)]));
    let e = only_edge(&g);
    assert_eq!(e.source_anchor.side, e.target_anchor.side);
    assert_orthogonal(&e.points);
    let u = g.table(&qn("users")).unwrap();
    let o = g.table(&qn("orders")).unwrap();
    for w in e.points.windows(2) {
        assert!(!crosses_interior(&u.rect, w[0], w[1]), "{:?}", e.points);
        assert!(!crosses_interior(&o.rect, w[0], w[1]), "{:?}", e.points);
    }
}

#[test]
fn same_row_height_route_is_a_single_segment_or_straight() {
    let schema = schema_of(vec![users(), orders(false)]);
    let o_row_offset = {
        let g = build(&schema, &doc_with(&[("users", 0, 0), ("orders", 600, 0)]));
        let o = g.table(&qn("orders")).unwrap();
        let u = g.table(&qn("users")).unwrap();
        o.row("user_id").unwrap().rect.center().y - u.row("id").unwrap().rect.center().y
    };
    // Shift orders up so both rows align exactly.
    let g = build(
        &schema,
        &doc_with(&[("users", 0, 0), ("orders", 600, -(o_row_offset as i32))]),
    );
    let e = only_edge(&g);
    assert_eq!(e.source_anchor.point.y, e.target_anchor.point.y);
    assert_eq!(e.points.len(), 2, "{:?}", e.points);
}

// ---------- plan scenario: self-reference ----------

#[test]
fn self_referencing_fk_loops_outside_table_body() {
    let mut emp = Table::new(qn("employees"));
    emp.columns = vec![
        col("id", "int", false),
        col("name", "text", false),
        col("manager_id", "int", true),
    ];
    emp.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    emp.foreign_keys = vec![fk(&["manager_id"], "employees", &["id"])];
    let schema = schema_of(vec![emp]);
    let g = build(&schema, &doc_with(&[("employees", 100, 100)]));
    let e = only_edge(&g);
    let t = g.table(&qn("employees")).unwrap();
    assert!(e.self_loop);
    assert_eq!(e.source_anchor.side, e.target_anchor.side);
    assert_orthogonal(&e.points);
    for w in e.points.windows(2) {
        assert!(!crosses_interior(&t.rect, w[0], w[1]), "{:?}", e.points);
    }
    // The loop sticks out of the table by at least the stub length.
    let max_out = e
        .points
        .iter()
        .map(|p| (p.x - t.rect.max.x).max(t.rect.min.x - p.x))
        .fold(f32::MIN, f32::max);
    assert!(max_out >= GeometryStyle::default().edge_stub);
    assert!(e.bounds.contains_rect(&Rect::from_points(&e.points)));
}

#[test]
fn collapsed_self_reference_still_forms_a_visible_loop() {
    let mut t = Table::new(qn("nodes"));
    t.columns = vec![col("id", "int", false), col("parent_id", "int", true)];
    t.foreign_keys = vec![fk(&["parent_id"], "nodes", &["id"])];
    let schema = schema_of(vec![t]);
    let mut doc = doc_with(&[("nodes", 0, 0)]);
    doc.tables.get_mut(&qn("nodes")).unwrap().collapsed = true;
    let g = build(&schema, &doc);
    let e = only_edge(&g);
    let r = g.table(&qn("nodes")).unwrap().rect;
    assert_ne!(e.source_anchor.point.y, e.target_anchor.point.y);
    for a in [e.source_anchor.point, e.target_anchor.point] {
        assert!(a.y > r.min.y && a.y < r.max.y);
    }
    for w in e.points.windows(2) {
        assert!(!crosses_interior(&r, w[0], w[1]));
    }
}

// ---------- plan scenario: cardinality ----------

#[test]
fn not_null_fk_is_many_to_exactly_one() {
    let o = orders(false);
    let c = fk_cardinality(&o, &o.foreign_keys[0]);
    assert_eq!(c.source, Cardinality::Many);
    assert_eq!(c.target, Cardinality::ExactlyOne);
}

#[test]
fn nullable_fk_gets_zero_or_one_marker() {
    let o = orders(true);
    let c = fk_cardinality(&o, &o.foreign_keys[0]);
    assert_eq!(c.target, Cardinality::ZeroOrOne);
    assert_eq!(c.source, Cardinality::Many);

    // Same through DiagramGeometry.
    let schema = schema_of(vec![users(), o]);
    let g = build(&schema, &doc_with(&[("users", 0, 0), ("orders", 600, 0)]));
    assert_eq!(only_edge(&g).target_marker, Cardinality::ZeroOrOne);
    assert_eq!(only_edge(&g).source_marker, Cardinality::Many);
}

#[test]
fn unique_fk_is_one_to_one() {
    let mut o = orders(false);
    o.unique_constraints = vec![UniqueConstraint {
        name: None,
        columns: vec!["user_id".into()],
    }];
    let c = fk_cardinality(&o, &o.foreign_keys[0]);
    assert!(c.source.is_one(), "{:?}", c.source);
    assert!(c.target.is_one());
    assert_eq!(c.source, Cardinality::ZeroOrOne);
    assert_eq!(c.target, Cardinality::ExactlyOne);
}

#[test]
fn fk_that_is_the_primary_key_is_one_to_one() {
    let mut p = Table::new(qn("profiles"));
    p.columns = vec![col("user_id", "bigint", false), col("bio", "text", true)];
    p.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["user_id".into()],
    });
    p.foreign_keys = vec![fk(&["user_id"], "users", &["id"])];
    let c = fk_cardinality(&p, &p.foreign_keys[0]);
    assert!(c.source.is_one());
    assert_eq!(c.target, Cardinality::ExactlyOne);
}

#[test]
fn unique_index_counts_but_partial_unique_index_does_not() {
    let mut o = orders(false);
    o.indexes = vec![Index {
        name: "ix".into(),
        columns: vec!["user_id".into()],
        unique: true,
        method: None,
        predicate: Some("deleted_at IS NULL".into()),
    }];
    assert_eq!(
        fk_cardinality(&o, &o.foreign_keys[0]).source,
        Cardinality::Many
    );
    o.indexes[0].predicate = None;
    assert!(fk_cardinality(&o, &o.foreign_keys[0]).source.is_one());
    o.indexes[0].unique = false;
    assert_eq!(
        fk_cardinality(&o, &o.foreign_keys[0]).source,
        Cardinality::Many
    );
}

#[test]
fn composite_fk_uniqueness_and_nullability() {
    let mut t = Table::new(qn("line_items"));
    t.columns = vec![
        col("order_id", "int", false),
        col("line_no", "int", false),
        col("tenant", "int", true),
    ];
    t.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["order_id".into(), "line_no".into()],
    });
    // FK over a superset of the PK: unique. One nullable column: zero-or-one.
    t.foreign_keys = vec![fk(
        &["order_id", "line_no", "tenant"],
        "x",
        &["a", "b", "c"],
    )];
    let c = fk_cardinality(&t, &t.foreign_keys[0]);
    assert!(c.source.is_one());
    assert_eq!(c.target, Cardinality::ZeroOrOne);

    // FK over only part of the PK: not unique.
    t.foreign_keys = vec![fk(&["order_id"], "orders", &["id"])];
    let c = fk_cardinality(&t, &t.foreign_keys[0]);
    assert_eq!(c.source, Cardinality::Many);
    assert_eq!(c.target, Cardinality::ExactlyOne);
}

#[test]
fn pk_columns_count_as_not_null_and_missing_columns_as_nullable() {
    let mut t = Table::new(qn("t"));
    // Model says nullable, but PK membership implies NOT NULL.
    t.columns = vec![col("a", "int", true), col("b", "int", true)];
    t.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["a".into(), "b".into()],
    });
    t.foreign_keys = vec![fk(&["a"], "x", &["id"])];
    assert_eq!(
        fk_cardinality(&t, &t.foreign_keys[0]).target,
        Cardinality::ExactlyOne
    );
    t.foreign_keys = vec![fk(&["ghost"], "x", &["id"])];
    assert_eq!(
        fk_cardinality(&t, &t.foreign_keys[0]).target,
        Cardinality::ZeroOrOne
    );
}

#[test]
fn cardinality_predicates() {
    use Cardinality::*;
    assert!(ExactlyOne.is_one() && ZeroOrOne.is_one());
    assert!(Many.is_many() && ZeroOrMany.is_many());
    assert!(ZeroOrOne.is_optional() && ZeroOrMany.is_optional());
    assert!(!ExactlyOne.is_optional() && !Many.is_optional());
}

// ---------- plan scenario: collapsed tables ----------

#[test]
fn collapsed_tables_anchor_edges_to_border() {
    let schema = schema_of(vec![users(), orders(false)]);
    let mut doc = doc_with(&[("users", 0, 0), ("orders", 600, 200)]);
    doc.tables.get_mut(&qn("users")).unwrap().collapsed = true;
    let g = build(&schema, &doc);
    let style = GeometryStyle::default();
    let u = g.table(&qn("users")).unwrap();
    assert!(u.collapsed);
    assert!(u.rows.is_empty());
    assert_eq!(u.rect.height(), style.header_height);
    assert_eq!(u.header_rect, u.rect);

    let e = only_edge(&g);
    assert!(e.target_anchor.on_border);
    assert_eq!(e.target_anchor.side, Side::Right);
    assert_eq!(
        e.target_anchor.point,
        Point::new(u.rect.max.x, u.rect.center().y)
    );
    // Expanded source keeps its column anchor.
    assert!(!e.source_anchor.on_border);
    assert_orthogonal(&e.points);
}

#[test]
fn collapsed_width_matches_expanded_width() {
    let m = ApproxMetrics;
    let s = GeometryStyle::default();
    let a = table_size(&users(), false, &m, &s);
    let b = table_size(&users(), true, &m, &s);
    assert_eq!(a.w, b.w);
    assert_eq!(b.h, s.header_height);
    assert_eq!(a.h, s.header_height + 3.0 * s.row_height);
}

// ---------- anchors: multi-column, implicit, missing ----------

#[test]
fn multi_column_fk_anchors_at_first_column() {
    let mut parent = Table::new(qn("parent"));
    parent.columns = vec![col("a", "int", false), col("b", "int", false)];
    let mut child = Table::new(qn("child"));
    child.columns = vec![
        col("id", "int", false),
        col("pb", "int", false),
        col("pa", "int", false),
    ];
    child.foreign_keys = vec![fk(&["pa", "pb"], "parent", &["a", "b"])];
    let schema = schema_of(vec![parent, child]);
    let g = build(&schema, &doc_with(&[("parent", 0, 0), ("child", 500, 0)]));
    let e = only_edge(&g);
    let c = g.table(&qn("child")).unwrap();
    assert_eq!(e.source_column.as_deref(), Some("pa"));
    assert_eq!(e.target_column.as_deref(), Some("a"));
    assert_eq!(
        e.source_anchor.point.y,
        c.row("pa").unwrap().rect.center().y
    );
    assert_eq!(e.source_row, Some(2));
}

#[test]
fn fk_without_referenced_columns_uses_target_primary_key() {
    let mut o = orders(false);
    o.foreign_keys[0].referenced_columns.clear();
    let schema = schema_of(vec![users(), o]);
    let g = build(&schema, &doc_with(&[("users", 0, 0), ("orders", 600, 0)]));
    let e = only_edge(&g);
    assert_eq!(e.target_column.as_deref(), Some("id"));
    assert!(!e.target_anchor.on_border);
}

#[test]
fn fk_with_unknown_columns_anchors_to_header_border() {
    let mut o = orders(false);
    o.foreign_keys[0].columns = vec!["nope".into()];
    o.foreign_keys[0].referenced_columns = vec!["missing".into()];
    let schema = schema_of(vec![users(), o]);
    let g = build(&schema, &doc_with(&[("users", 0, 0), ("orders", 600, 0)]));
    let e = only_edge(&g);
    let o = g.table(&qn("orders")).unwrap();
    assert!(e.source_anchor.on_border && e.target_anchor.on_border);
    assert_eq!(e.source_column, None);
    assert_eq!(e.source_anchor.point.y, o.header_rect.center().y);
}

// ---------- visibility / missing tables ----------

#[test]
fn hidden_tables_schemas_and_missing_targets_are_skipped() {
    let mut a = Table::new(QualifiedName::new("audit", "log"));
    a.columns = vec![col("user_id", "bigint", false)];
    a.foreign_keys = vec![fk(&["user_id"], "users", &["id"])];
    let mut dangling = Table::new(qn("dangling"));
    dangling.columns = vec![col("x", "int", false)];
    dangling.foreign_keys = vec![fk(&["x"], "does_not_exist", &["id"])];
    let schema = schema_of(vec![users(), orders(false), a, dangling, {
        let mut t = Table::new(qn("fresh"));
        t.columns = vec![col("id", "int", false)];
        t
    }]);

    let mut doc = doc_with(&[("users", 0, 0), ("orders", 600, 0), ("dangling", 0, 600)]);
    doc.tables
        .insert(QualifiedName::new("audit", "log"), TableLayout::at(1200, 0));
    // Layout entry for a table that no longer exists: ignored.
    doc.tables.insert(qn("ghost"), TableLayout::at(5, 5));
    doc.schemas
        .insert("audit".into(), SchemaLayout { hidden: true });

    let g = build(&schema, &doc);
    let names: Vec<_> = g.tables.iter().map(|t| t.name.clone()).collect();
    assert_eq!(names, vec![qn("dangling"), qn("orders"), qn("users")]);
    // `fresh` has no layout yet: reported for the placer, not drawn.
    assert_eq!(g.unplaced, vec![qn("fresh")]);
    // Only orders->users survives (audit hidden, dangling target missing).
    assert_eq!(g.edges.len(), 1);
    assert_eq!(g.edges[0].source, qn("orders"));

    // Hiding the target table drops the edge too.
    doc.tables.get_mut(&qn("users")).unwrap().hidden = true;
    let g = build(&schema, &doc);
    assert!(g.table(&qn("users")).is_none());
    assert!(g.edges.is_empty());
    assert!(g.unplaced.is_empty() || g.unplaced == vec![qn("fresh")]);
}

#[test]
fn empty_diagram_builds() {
    let g = build(&SchemaModel::new(), &DiagramDoc::new("dbmate", None));
    assert!(g.tables.is_empty() && g.edges.is_empty());
    assert_eq!(g.bounds(), None);
    assert!(
        g.visible_tables(Rect::from_min_size(Point::ZERO, Size::new(1e6, 1e6)))
            .is_empty()
    );
    assert!(g.hit_test(Point::ZERO).is_none());
}

// ---------- table geometry, metrics, elision ----------

#[test]
fn table_rows_stack_under_header() {
    let schema = schema_of(vec![users()]);
    let g = build(&schema, &doc_with(&[("users", 10, 20)]));
    let s = GeometryStyle::default();
    let u = g.table(&qn("users")).unwrap();
    assert_eq!(u.rect.min, Point::new(10.0, 20.0));
    assert_eq!(u.header_rect.height(), s.header_height);
    assert_eq!(u.rows.len(), 3);
    let mut y = u.header_rect.max.y;
    for (i, r) in u.rows.iter().enumerate() {
        assert_eq!(r.index, i);
        assert_eq!(r.rect.min.y, y);
        assert_eq!(r.rect.height(), s.row_height);
        assert_eq!(r.rect.min.x, u.rect.min.x);
        assert_eq!(r.rect.max.x, u.rect.max.x);
        assert!(u.rect.contains_rect(&r.name_rect));
        assert!(u.rect.contains_rect(&r.type_rect));
        assert!(r.name_rect.max.x <= r.type_rect.min.x);
        y = r.rect.max.y;
    }
    assert_eq!(y, u.rect.max.y);
    assert!(u.rows[0].is_pk && !u.rows[0].is_fk && !u.rows[0].nullable);
    assert!(u.rows[2].nullable);
    assert_eq!(u.title, "public.users");
}

#[test]
fn fk_rows_are_flagged() {
    let schema = schema_of(vec![users(), orders(true)]);
    let g = build(&schema, &doc_with(&[("users", 0, 0), ("orders", 600, 0)]));
    let o = g.table(&qn("orders")).unwrap();
    assert!(o.row("user_id").unwrap().is_fk);
    assert!(!o.row("total").unwrap().is_fk);
}

#[test]
fn width_is_clamped_to_style_bounds() {
    let m = ApproxMetrics;
    let s = GeometryStyle::default();
    let mut tiny = Table::new(QualifiedName::unqualified("t"));
    tiny.columns = vec![col("a", "int", true)];
    assert_eq!(table_size(&tiny, false, &m, &s).w, s.min_width);

    let mut wide = Table::new(QualifiedName::unqualified("x".repeat(500)));
    wide.columns = vec![col(&"c".repeat(500), &"t".repeat(300), true)];
    assert_eq!(table_size(&wide, false, &m, &s).w, s.max_width);

    let empty = Table::new(QualifiedName::unqualified("no_columns"));
    assert_eq!(table_size(&empty, false, &m, &s).h, s.header_height);
}

#[test]
fn width_grows_with_longer_names() {
    let m = ApproxMetrics;
    let s = GeometryStyle::default();
    let mut a = Table::new(QualifiedName::unqualified("t"));
    a.columns = vec![col("customer_identifier_column", "varchar(255)", true)];
    let mut b = a.clone();
    b.columns[0].name = "customer_identifier_column_with_more_text".into();
    assert!(table_size(&b, false, &m, &s).w > table_size(&a, false, &m, &s).w);
}

#[test]
fn approx_metrics_is_deterministic_and_monotonic() {
    let m = ApproxMetrics;
    assert_eq!(m.measure("", TextStyle::Column).w, 0.0);
    assert!(m.measure("", TextStyle::Column).h > 0.0);
    let a = m.measure("users", TextStyle::Column);
    assert_eq!(a, m.measure("users", TextStyle::Column));
    assert!(m.measure("users_x", TextStyle::Column).w > a.w);
    assert!(
        m.measure("users", TextStyle::Title).w > a.w,
        "title is bigger+bold"
    );
    assert!(m.measure("WWW", TextStyle::Column).w > m.measure("iii", TextStyle::Column).w);
    // Character count, not byte count.
    let e = m.measure("é", TextStyle::Column).w;
    assert!(e > 0.0 && e < m.measure("ab", TextStyle::Column).w);
    // Wide (CJK) glyphs are wider than latin ones.
    assert!(m.measure("表", TextStyle::Column).w > m.measure("a", TextStyle::Column).w);
    // Trait object and reference forms work.
    fn by_value<M: TextMetrics>(m: M) -> Size {
        m.measure("x", TextStyle::Small)
    }
    let dynm: &dyn TextMetrics = &m;
    assert_eq!(m.measure("x", TextStyle::Small), by_value(dynm));
}

#[test]
fn elide_shortens_to_fit() {
    let m = ApproxMetrics;
    assert_eq!(elide("short", 1000.0, TextStyle::Column, &m), "short");
    let long = "a_really_long_column_name_that_will_not_fit";
    let out = elide(long, 80.0, TextStyle::Column, &m);
    assert!(out.ends_with('…'), "{out}");
    assert!(m.measure(&out, TextStyle::Column).w <= 80.0);
    assert!(out.chars().count() < long.chars().count());
    // Never splits a multi-byte char; degenerate widths yield an ellipsis or empty.
    let out = elide("ééééééééééééééééé", 30.0, TextStyle::Column, &m);
    assert!(out.ends_with('…'));
    assert!(elide("abc", 0.0, TextStyle::Column, &m).is_empty());
}

// ---------- hit testing ----------

#[test]
fn hit_test_resolves_header_rows_and_topmost() {
    let schema = schema_of(vec![users(), orders(false)]);
    let g = build(&schema, &doc_with(&[("users", 0, 0), ("orders", 100, 10)]));
    let u_idx = g.table_index(&qn("users")).unwrap();
    let o_idx = g.table_index(&qn("orders")).unwrap();
    let u = &g.tables[u_idx];

    let h = g.hit_test(Point::new(5.0, 5.0)).unwrap();
    assert_eq!((h.table, h.part), (u_idx, TableHit::Header));
    let row1 = u.rows[1].rect.center();
    // (5, row1.y) is in users only.
    let h = g.hit_test(Point::new(5.0, row1.y)).unwrap();
    assert_eq!((h.table, h.part), (u_idx, TableHit::Column(1)));
    // Overlap: the table later in draw order (sorted by name) is on top.
    let p = Point::new(120.0, 20.0);
    assert!(u.rect.contains(p) && g.tables[o_idx].rect.contains(p));
    assert_eq!(g.hit_test(p).unwrap().table, u_idx.max(o_idx));
    assert!(g.hit_test(Point::new(-50.0, -50.0)).is_none());
}

// ---------- spatial index ----------

/// Deterministic pseudo-random generator (LCG) for fixtures.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }
    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + (self.next() % (hi - lo) as u32) as i32
    }
}

#[test]
fn spatial_query_over_1000_tables_matches_brute_force() {
    let mut rng = Lcg(7);
    let rects: Vec<Rect> = (0..1000)
        .map(|_| {
            let x = rng.range(-20_000, 20_000) as f32;
            let y = rng.range(-20_000, 20_000) as f32;
            let w = rng.range(160, 420) as f32;
            let h = rng.range(32, 600) as f32;
            Rect::from_min_size(Point::new(x, y), Size::new(w, h))
        })
        .collect();
    let index = SpatialIndex::from_rects(rects.iter().copied());
    assert_eq!(index.len(), 1000);
    let viewports = [
        Rect::from_min_size(Point::new(0.0, 0.0), Size::new(1920.0, 1080.0)),
        Rect::from_min_size(Point::new(-5000.0, -3000.0), Size::new(4000.0, 2500.0)),
        Rect::from_min_size(
            Point::new(-30_000.0, -30_000.0),
            Size::new(60_000.0, 60_000.0),
        ),
        Rect::from_min_size(Point::new(-2e6, -2e6), Size::new(4e6, 4e6)),
        Rect::from_min_size(Point::new(50_000.0, 50_000.0), Size::new(100.0, 100.0)),
        Rect::from_min_size(Point::new(123.0, -456.0), Size::new(1.0, 1.0)),
    ];
    for vp in viewports {
        let got = index.query(vp);
        let want: Vec<usize> = (0..rects.len())
            .filter(|&i| rects[i].intersects(&vp))
            .collect();
        assert_eq!(got, want, "viewport {vp:?}");
    }
    // Point hits agree with brute force too.
    for _ in 0..200 {
        let p = Point::new(
            rng.range(-20_000, 20_000) as f32,
            rng.range(-20_000, 20_000) as f32,
        );
        let want: Vec<usize> = (0..rects.len()).filter(|&i| rects[i].contains(p)).collect();
        assert_eq!(index.hits(p), want);
        assert_eq!(index.hit(p), want.last().copied());
    }
}

#[test]
fn spatial_index_insert_remove_update() {
    let mut idx = SpatialIndex::new(100.0);
    assert!(idx.is_empty());
    let r = Rect::from_min_size(Point::new(0.0, 0.0), Size::new(50.0, 50.0));
    idx.insert(3, r);
    assert_eq!(idx.query(r), vec![3]);
    idx.insert(3, r.translate(1000.0, 0.0)); // re-insert moves it
    assert!(idx.query(r).is_empty());
    assert_eq!(idx.len(), 1);
    assert_eq!(idx.remove(3), Some(r.translate(1000.0, 0.0)));
    assert_eq!(idx.remove(3), None);
    assert!(idx.is_empty());
    // Adjacent (touching) rects do not count as intersecting.
    idx.insert(0, r);
    assert!(idx.query(r.translate(50.0, 0.0)).is_empty());
    assert!(!idx.intersects_any(r.translate(50.0, 0.0)));
    assert!(idx.intersects_any(r.translate(49.0, 0.0)));
}

#[test]
fn free_slot_on_empty_canvas_is_the_requested_spot() {
    let idx = SpatialIndex::new(256.0);
    let r = idx.free_slot_near(Point::new(100.0, 200.0), Size::new(200.0, 120.0), 20.0);
    assert_eq!(r.center(), Point::new(100.0, 200.0));
    assert_eq!(r.size(), Size::new(200.0, 120.0));
}

#[test]
fn free_slot_avoids_crowded_region_and_is_nearest_and_deterministic() {
    // A 10x10 block of 200x100 tables with 20px gutters around (0,0).
    let mut rects = Vec::new();
    for gy in 0..10 {
        for gx in 0..10 {
            rects.push(Rect::from_min_size(
                Point::new(gx as f32 * 220.0, gy as f32 * 120.0),
                Size::new(200.0, 100.0),
            ));
        }
    }
    let idx = SpatialIndex::from_rects(rects.iter().copied());
    let want = Point::new(1100.0, 600.0); // middle of the block
    let size = Size::new(200.0, 100.0);
    let margin = 30.0; // larger than the gutters: nothing inside fits
    let slot = idx.free_slot_near(want, size, margin);
    assert_eq!(slot.size(), size);
    for r in &rects {
        assert!(
            !r.intersects(&slot.expand(margin)),
            "{slot:?} overlaps {r:?}"
        );
    }
    // Nearest: the block spans x 0..2180, y 0..1180; the closest free edge
    // is above or below (600 px away) rather than left/right (1100 px).
    let d = slot.center().distance(want);
    assert!(d < 800.0, "slot {slot:?} is {d} px away");
    assert_eq!(slot, idx.free_slot_near(want, size, margin));
}

#[test]
fn free_slot_with_gap_fills_the_gap() {
    // Two tables with a 300px gap between them; a 200px table fits in the gap.
    let a = Rect::from_min_size(Point::new(0.0, 0.0), Size::new(200.0, 200.0));
    let b = Rect::from_min_size(Point::new(500.0, 0.0), Size::new(200.0, 200.0));
    let idx = SpatialIndex::from_rects([a, b]);
    let slot = idx.free_slot_near(Point::new(350.0, 100.0), Size::new(200.0, 100.0), 10.0);
    assert!(!slot.expand(10.0).intersects(&a) && !slot.expand(10.0).intersects(&b));
    assert!(slot.center().distance(Point::new(350.0, 100.0)) < 1.0);
}

// ---------- incremental move ----------

#[test]
fn translate_table_matches_full_rebuild() {
    let schema = schema_of(vec![users(), orders(false)]);
    let mut g = build(&schema, &doc_with(&[("users", 0, 0), ("orders", 600, 0)]));
    let o = g.table_index(&qn("orders")).unwrap();
    g.translate_table(o, -900.0, 250.0);
    let fresh = build(
        &schema,
        &doc_with(&[("users", 0, 0), ("orders", -300, 250)]),
    );
    assert_eq!(g.tables, fresh.tables);
    assert_eq!(g.edges, fresh.edges);
    assert_eq!(
        g.visible_tables(Rect::from_min_size(
            Point::new(-290.0, 260.0),
            Size::new(50.0, 50.0)
        )),
        vec![o]
    );
    assert_eq!(g.bounds(), fresh.bounds());
}

// ---------- culling / edges index ----------

#[test]
fn visible_edges_and_edges_of_table() {
    let schema = schema_of(vec![users(), orders(false)]);
    let g = build(&schema, &doc_with(&[("users", 0, 0), ("orders", 2000, 0)]));
    let u = g.table_index(&qn("users")).unwrap();
    let o = g.table_index(&qn("orders")).unwrap();
    assert_eq!(g.edges_of(u), &[0]);
    assert_eq!(g.edges_of(o), &[0]);
    // A viewport strictly between the two tables still sees the edge.
    let between = Rect::from_min_size(Point::new(900.0, 0.0), Size::new(100.0, 100.0));
    assert!(g.visible_tables(between).is_empty());
    assert_eq!(g.visible_edges(between), vec![0]);
    let far = Rect::from_min_size(Point::new(0.0, 5000.0), Size::new(100.0, 100.0));
    assert!(g.visible_edges(far).is_empty());
    let e = &g.edges[0];
    assert!(e.distance_to(e.points[0]) < 0.001);
    assert!(e.distance_to(Point::new(1000.0, 5000.0)) > 1000.0);
}

// ---------- performance ----------

#[test]
fn build_and_cull_1000_tables_1500_fks_is_fast() {
    let mut rng = Lcg(42);
    let mut schema = SchemaModel::new();
    let mut doc = DiagramDoc::new("dbmate", None);
    let names: Vec<String> = (0..1000).map(|i| format!("table_{i:04}")).collect();
    for (i, n) in names.iter().enumerate() {
        let mut t = Table::new(qn(n));
        t.columns.push(col("id", "bigint", false));
        for c in 0..7 {
            t.columns
                .push(col(&format!("column_{c}_name"), "varchar(255)", c % 2 == 0));
        }
        t.primary_key = Some(PrimaryKey {
            name: None,
            columns: vec!["id".into()],
        });
        let x = (i % 40) as i32 * 450;
        let y = (i / 40) as i32 * 320;
        doc.tables.insert(qn(n), TableLayout::at(x, y));
        schema.insert_table(t);
    }
    for k in 0..1500 {
        let s = rng.range(0, 1000) as usize;
        let t = rng.range(0, 1000) as usize;
        let table = schema.table_mut(&qn(&names[s])).unwrap();
        let c = format!("fk_{k}");
        table.columns.push(col(&c, "bigint", k % 3 == 0));
        table.foreign_keys.push(fk(&[&c], &names[t], &["id"]));
    }
    let metrics = ApproxMetrics;
    let style = GeometryStyle::default();
    let viewport = Rect::from_min_size(Point::new(2000.0, 1500.0), Size::new(1920.0, 1080.0));

    let mut timings = Vec::new();
    for _ in 0..5 {
        let start = Instant::now();
        let g = DiagramGeometry::build(&schema, &doc, &metrics, &style);
        let vt = g.visible_tables(viewport);
        let ve = g.visible_edges(viewport);
        timings.push(start.elapsed());
        assert_eq!(g.tables.len(), 1000);
        assert_eq!(g.edges.len(), 1500);
        assert!(!vt.is_empty() && !ve.is_empty());
    }
    timings.sort();
    let median = timings[timings.len() / 2];
    eprintln!("build+cull 1000 tables / 1500 FKs: median {median:?} (all {timings:?})");
    assert!(
        median.as_millis() < 500,
        "geometry build+cull took {median:?}"
    );
}

// ---------- type labels (nullable mark, generated columns) ----------

#[test]
fn nullable_columns_measure_and_label_the_type_with_a_question_mark() {
    let m = ApproxMetrics;
    let s = GeometryStyle::default();
    let mut t = Table::new(qn("items"));
    t.columns = vec![
        col("price", "numeric(12, 2)", true),
        col("qty", "integer", false),
    ];
    let g = sh_geometry::TableGeometry::compute(&t, &TableLayout::at(0, 0), &m, &s);
    let price = g.row("price").unwrap();
    assert_eq!(price.data_type, "numeric(12, 2)");
    assert_eq!(price.type_label, "numeric(12, 2)?");
    let label_w = m.measure("numeric(12, 2)?", TextStyle::ColumnType).w.ceil();
    assert_eq!(price.type_rect.width(), label_w);
    let qty = g.row("qty").unwrap();
    assert_eq!(qty.type_label, "integer");
    assert_eq!(
        qty.type_rect.width(),
        m.measure("integer", TextStyle::ColumnType).w.ceil()
    );
    assert_eq!(
        sh_geometry::type_label("text", true),
        format!("text{}", sh_geometry::NULLABLE_MARK)
    );
    assert_eq!(sh_geometry::type_label("text", false), "text");
}

#[test]
fn the_nullable_mark_widens_the_table_when_the_type_is_the_widest_part() {
    let m = ApproxMetrics;
    let s = GeometryStyle::default();
    let mut a = Table::new(QualifiedName::unqualified("t"));
    a.columns = vec![col("c", &"t".repeat(40), false)];
    let mut b = a.clone();
    b.columns[0].nullable = true;
    assert!(table_size(&b, false, &m, &s).w > table_size(&a, false, &m, &s).w);
}

#[test]
fn eliding_a_nullable_type_keeps_the_question_mark() {
    let m = ApproxMetrics;
    let full = sh_geometry::elide_type("numeric(12, 2)", true, 1000.0, &m);
    assert_eq!(full, "numeric(12, 2)?");
    let cut = sh_geometry::elide_type("timestamp with time zone", true, 60.0, &m);
    assert!(cut.ends_with("…?"), "{cut}");
    assert!(m.measure(&cut, TextStyle::ColumnType).w <= 60.0 + 0.01);
    let plain = sh_geometry::elide_type("timestamp with time zone", false, 60.0, &m);
    assert!(plain.ends_with('…'), "{plain}");
    // Nothing but the mark fits: the mark alone; not even that: empty.
    let mark_w = m.measure("?", TextStyle::ColumnType).w;
    assert_eq!(sh_geometry::elide_type("bigint", true, mark_w, &m), "?");
    assert_eq!(sh_geometry::elide_type("bigint", true, 0.0, &m), "");
}

#[test]
fn generated_columns_are_flagged() {
    let m = ApproxMetrics;
    let mut t = Table::new(qn("items"));
    let mut total = col("line_total", "numeric(12, 2)", true);
    total.generated = Some("quantity * unit_price".into());
    t.columns = vec![col("qty", "integer", false), total];
    let g = sh_geometry::TableGeometry::compute(
        &t,
        &TableLayout::at(0, 0),
        &m,
        &GeometryStyle::default(),
    );
    assert!(!g.row("qty").unwrap().generated);
    assert!(g.row("line_total").unwrap().generated);
}

#[test]
fn the_widest_row_is_never_squeezed_by_rounding() {
    // Name and type widths are rounded up per row; the table width must
    // leave room for the rounded widths, or the widest row's type gets cut.
    let m = ApproxMetrics;
    let s = GeometryStyle::default();
    let mut t = Table::new(qn("order_items"));
    t.columns = vec![
        col("id", "bigint", false),
        col("price", "numeric(12, 2)", true),
        col("line_total", "numeric(12, 2)", false),
    ];
    let g = sh_geometry::TableGeometry::compute(&t, &TableLayout::at(0, 0), &m, &s);
    for r in &g.rows {
        let tw = m.measure(&r.type_label, TextStyle::ColumnType).w;
        let nw = m.measure(&r.name, TextStyle::Column).w;
        assert!(
            tw <= r.type_rect.width(),
            "{}: type {tw} > {}",
            r.name,
            r.type_rect.width()
        );
        assert!(
            nw <= r.name_rect.width(),
            "{}: name {nw} > {}",
            r.name,
            r.name_rect.width()
        );
    }
}

// ---------- viewpoint projection (focus-views plan U2, KTD3) ----------

#[test]
fn projected_subset_draws_edges_only_between_members() {
    // invoices -> orders -> users; users hidden on the whole diagram.
    let mut invoices = Table::new(qn("invoices"));
    invoices.columns = vec![col("id", "bigint", false), col("order_id", "bigint", false)];
    invoices.foreign_keys = vec![fk(&["order_id"], "orders", &["id"])];
    let schema = schema_of(vec![users(), orders(false), invoices]);
    let mut whole = doc_with(&[("users", 0, 0), ("orders", 400, 0), ("invoices", 800, 0)]);
    whole.tables.get_mut(&qn("users")).unwrap().hidden = true;

    let positions = [("orders", 10, 10), ("users", 500, 10)]
        .iter()
        .map(|&(n, x, y)| (qn(n), sh_model::ViewpointTable::at(x, y)))
        .collect();
    let p = sh_model::viewpoint::project(&schema, &whole, &positions);
    let g = build(&p.schema, &p.doc);

    // Both members drawn (users is not hidden here), invoices is neither
    // drawn nor listed as unplaced, and only orders -> users is an edge.
    let names: Vec<_> = g.tables.iter().map(|t| t.name.clone()).collect();
    assert_eq!(names, [qn("orders"), qn("users")]);
    assert!(g.unplaced.is_empty());
    let e = only_edge(&g);
    assert_eq!(e.source, qn("orders"));
    assert_eq!(e.target, qn("users"));
    // The whole diagram still hides users.
    assert!(whole.is_hidden(&qn("users")));
}

// ---------- extra (ghost) edges (migration-review plan U11) ----------

/// `orders` without its foreign key; the removed key is passed as an extra edge.
fn orders_without_fk() -> (SchemaModel, ExtraEdge) {
    let mut o = orders(false);
    let removed = o.foreign_keys.remove(0);
    let schema = schema_of(vec![users(), o]);
    (
        schema,
        ExtraEdge {
            source: qn("orders"),
            fk: removed,
        },
    )
}

fn build_extra(schema: &SchemaModel, doc: &DiagramDoc, extra: &[ExtraEdge]) -> DiagramGeometry {
    DiagramGeometry::build_with_extra_edges(
        schema,
        doc,
        &ApproxMetrics,
        &GeometryStyle::default(),
        extra,
    )
}

#[test]
fn extra_edge_joins_tables_without_flagging_the_column_as_fk() {
    let (schema, extra) = orders_without_fk();
    let doc = doc_with(&[("users", 0, 0), ("orders", 600, 40)]);
    let g = build_extra(&schema, &doc, std::slice::from_ref(&extra));

    let e = only_edge(&g);
    assert_eq!(e.kind, EdgeKind::Extra);
    assert_eq!(e.source, qn("orders"));
    assert_eq!(e.target, qn("users"));
    assert_eq!(e.fk_index, 0, "position in the extra list");
    assert_eq!(e.source_column.as_deref(), Some("user_id"));
    assert_eq!(e.target_column.as_deref(), Some("id"));
    assert_orthogonal(&e.points);
    let o = g.table(&qn("orders")).unwrap();
    assert!(!o.row("user_id").unwrap().is_fk);
    assert_eq!(
        e.source_anchor.point.y,
        o.row("user_id").unwrap().rect.center().y
    );
    let oi = g.table_index(&qn("orders")).unwrap();
    let ui = g.table_index(&qn("users")).unwrap();
    assert_eq!(g.edges_of(oi), &[0]);
    assert_eq!(g.edges_of(ui), &[0]);
}

#[test]
fn extra_edge_is_routed_like_the_schema_edge() {
    let doc = doc_with(&[("users", 0, 0), ("orders", 600, 40)]);
    let with_fk = build(&schema_of(vec![users(), orders(false)]), &doc);
    let (schema, extra) = orders_without_fk();
    let ghost = build_extra(&schema, &doc, &[extra]);
    let (a, b) = (only_edge(&with_fk), only_edge(&ghost));
    assert_eq!(a.kind, EdgeKind::Schema);
    assert_eq!(a.points, b.points);
    assert_eq!(a.source_anchor, b.source_anchor);
    assert_eq!(a.target_anchor, b.target_anchor);
    assert_eq!(
        (a.source_marker, a.target_marker),
        (b.source_marker, b.target_marker)
    );
}

#[test]
fn extra_edges_leave_table_rects_unchanged() {
    let (schema, extra) = orders_without_fk();
    let doc = doc_with(&[("users", 0, 0), ("orders", 600, 40)]);
    let plain = build(&schema, &doc);
    let ghost = build_extra(&schema, &doc, &[extra]);
    assert!(plain.edges.is_empty());
    let rects = |g: &DiagramGeometry| g.tables.iter().map(|t| t.rect).collect::<Vec<_>>();
    assert_eq!(rects(&plain), rects(&ghost));
    let rows = |g: &DiagramGeometry| {
        g.tables
            .iter()
            .flat_map(|t| t.rows.iter().map(|r| (r.rect, r.is_fk)))
            .collect::<Vec<_>>()
    };
    assert_eq!(rows(&plain), rows(&ghost));
}

#[test]
fn extra_edge_to_a_hidden_or_absent_table_is_not_drawn() {
    let (schema, extra) = orders_without_fk();
    let mut doc = doc_with(&[("users", 0, 0), ("orders", 600, 40)]);
    doc.tables.get_mut(&qn("users")).unwrap().hidden = true;
    assert!(
        build_extra(&schema, &doc, std::slice::from_ref(&extra))
            .edges
            .is_empty()
    );

    // Hidden source.
    let mut doc = doc_with(&[("users", 0, 0), ("orders", 600, 40)]);
    doc.tables.get_mut(&qn("orders")).unwrap().hidden = true;
    assert!(
        build_extra(&schema, &doc, std::slice::from_ref(&extra))
            .edges
            .is_empty()
    );

    // Source or target missing from the schema or the layout.
    let doc = doc_with(&[("orders", 600, 40)]);
    assert!(
        build_extra(&schema, &doc, std::slice::from_ref(&extra))
            .edges
            .is_empty()
    );
    let doc = doc_with(&[("users", 0, 0), ("orders", 600, 40)]);
    let stray = ExtraEdge {
        source: qn("gone"),
        fk: extra.fk.clone(),
    };
    assert!(build_extra(&schema, &doc, &[stray]).edges.is_empty());
}

#[test]
fn extra_edges_follow_schema_edges_and_keep_their_list_index() {
    // orders keeps its FK; invoices -> orders was removed and comes as an extra edge,
    // after one extra whose target is absent.
    let mut invoices = Table::new(qn("invoices"));
    invoices.columns = vec![col("id", "bigint", false), col("order_id", "bigint", false)];
    let schema = schema_of(vec![users(), orders(false), invoices]);
    let doc = doc_with(&[("users", 0, 0), ("orders", 400, 0), ("invoices", 800, 0)]);
    let extras = [
        ExtraEdge {
            source: qn("invoices"),
            fk: fk(&["order_id"], "missing", &["id"]),
        },
        ExtraEdge {
            source: qn("invoices"),
            fk: fk(&["order_id"], "orders", &[]),
        },
    ];
    let g = build_extra(&schema, &doc, &extras);
    assert_eq!(g.edges.len(), 2);
    assert_eq!(g.edges[0].kind, EdgeKind::Schema);
    assert_eq!(g.edges[0].source, qn("orders"));
    let e = &g.edges[1];
    assert_eq!(e.kind, EdgeKind::Extra);
    assert_eq!(e.fk_index, 1);
    assert_eq!(
        (e.source.clone(), e.target.clone()),
        (qn("invoices"), qn("orders"))
    );
    // No referenced columns: anchors at the target's primary key.
    assert_eq!(e.target_column.as_deref(), Some("id"));
    let oi = g.table_index(&qn("orders")).unwrap();
    assert_eq!(g.edges_of(oi), &[0, 1]);
}

#[test]
fn extra_edge_reroutes_when_a_table_moves() {
    let (schema, extra) = orders_without_fk();
    let doc = doc_with(&[("users", 0, 0), ("orders", 600, 40)]);
    let mut g = build_extra(&schema, &doc, std::slice::from_ref(&extra));
    let oi = g.table_index(&qn("orders")).unwrap();
    g.translate_table(oi, 100.0, 60.0);
    let moved = doc_with(&[("users", 0, 0), ("orders", 700, 100)]);
    let fresh = build_extra(&schema, &moved, &[extra]);
    assert_eq!(g.edges, fresh.edges);
}

#[test]
fn no_extra_edges_matches_build() {
    let schema = schema_of(vec![users(), orders(false)]);
    let doc = doc_with(&[("users", 0, 0), ("orders", 600, 40)]);
    let a = build(&schema, &doc);
    let b = build_extra(&schema, &doc, &[]);
    assert_eq!(a.tables, b.tables);
    assert_eq!(a.edges, b.edges);
    assert!(a.edges.iter().all(|e| e.kind == EdgeKind::Schema));
}
