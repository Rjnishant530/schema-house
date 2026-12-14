//! Migration review U9 (R12-R16, AE2, KTD13): the review canvas. A bare
//! `Canvas` draws an `sh_review::Review`'s scene with its marks, ghosts,
//! ghost lines and legend; marks are read through accesskit labels, never
//! colours.

mod canvas_support;

use canvas_support::*;
use eframe::egui;
use egui_kittest::kittest::Queryable;
use schemahouse::canvas::{
    REVIEW_LEGEND, review_column_label, review_edge_label, review_removed_columns_label,
    review_table_label,
};
use sh_geometry::{ApproxMetrics, DiagramGeometry, EdgeKind, GeometryStyle};
use sh_model::{
    Column, DiagramDoc, Dialect, ForeignKey, Provenance, QualifiedName, SchemaModel, Snapshot,
    SourceKind, Table, TableLayout,
};
use sh_review::{
    BaseLabel, BaseMode, EdgeState, HeadLabel, ImageScope, Marker, Review, ReviewHeader,
    ReviewInput, review_svg,
};

fn tbl(name: &str, columns: &[&str], refs: &[(&str, &str)]) -> Table {
    let mut t = Table::new(qn(name));
    t.columns.push(Column::new("id", "bigint"));
    for c in columns {
        t.columns.push(Column::new(*c, "text"));
    }
    for (c, target) in refs {
        if t.column(c).is_none() {
            t.columns.push(Column::new(*c, "bigint"));
        }
        t.foreign_keys.push(ForeignKey {
            name: None,
            columns: vec![(*c).into()],
            referenced_table: qn(target),
            referenced_columns: vec!["id".into()],
            on_delete: Default::default(),
            on_update: Default::default(),
        });
    }
    t
}

fn schema_of(tables: Vec<Table>) -> SchemaModel {
    let mut s = SchemaModel::new();
    for t in tables {
        s.insert_table(t);
    }
    s
}

fn layout(at: &[(&str, i32, i32)]) -> DiagramDoc {
    let mut d = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    for (name, x, y) in at {
        d.tables.insert(qn(name), TableLayout::at(*x, *y));
    }
    d
}

fn snapshot(schema: SchemaModel) -> Snapshot {
    Snapshot {
        provenance: Provenance {
            executed: true,
            source: SourceKind::Database,
            dialect: Dialect::PostgreSql,
            image_digest: None,
            introspector_version: "pg-1".into(),
            context_fingerprint: None,
        },
        built_from: Vec::new(),
        schema,
    }
}

fn header() -> ReviewHeader {
    ReviewHeader {
        base: BaseLabel {
            label: "main".into(),
            commit: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".into(),
            mode: BaseMode::MergeBase,
            is_head: false,
        },
        head: HeadLabel {
            branch: Some("feature/audit".into()),
            commit: None,
        },
    }
}

struct Case {
    base: SchemaModel,
    base_doc: DiagramDoc,
    head: SchemaModel,
    head_doc: DiagramDoc,
    renames: Vec<(QualifiedName, QualifiedName)>,
}

impl Case {
    fn review(&self) -> Review {
        Review::new(ReviewInput {
            base: &snapshot(self.base.clone()),
            base_doc: Some(&self.base_doc),
            head: &snapshot(self.head.clone()),
            head_doc: &self.head_doc,
            explicit_renames: &self.renames,
            header: header(),
            notices: Vec::new(),
        })
    }

    /// A harness drawing the head (no review).
    fn head_fixture(&self) -> Fixture {
        Fixture::new(self.head.clone(), self.head_doc.clone())
    }

    /// A harness drawing the review scene.
    fn review_fixture(&self) -> Fixture {
        let mut f = self.head_fixture();
        f.set_review(Some(self.review()));
        f
    }
}

/// AE2 plus an unchanged `products`: `audit_log` added with a key to
/// `accounts`, `legacy_sessions` removed, `users` renamed to `accounts`
/// with `ALTER TABLE ... RENAME` (explicit).
fn ae2() -> Case {
    Case {
        base: schema_of(vec![
            tbl("users", &["email"], &[]),
            tbl("legacy_sessions", &[], &[("user_id", "users")]),
            tbl("products", &["title"], &[]),
        ]),
        base_doc: layout(&[
            ("users", 0, 0),
            ("legacy_sessions", 600, 0),
            ("products", 0, 800),
        ]),
        head: schema_of(vec![
            tbl("accounts", &["email"], &[]),
            tbl("audit_log", &[], &[("account_id", "accounts")]),
            tbl("products", &["title"], &[]),
        ]),
        head_doc: layout(&[
            ("accounts", 0, 0),
            ("audit_log", 0, 400),
            ("products", 0, 800),
        ]),
        renames: vec![(qn("users"), qn("accounts"))],
    }
}

fn geometry(h: &egui_kittest::Harness<'_, Fixture>) -> DiagramGeometry {
    h.state().canvas.geometry().expect("geometry").clone()
}

/// Covers AE2: the added, removed (ghost at its base position) and
/// renamed tables carry their glyph and word.
#[test]
fn ae2_tables_are_marked_with_glyph_and_word() {
    let case = ae2();
    let h = harness(case.review_fixture());
    let review = h.state().review.as_ref().unwrap();
    for name in ["audit_log", "legacy_sessions", "accounts"] {
        let mark = review.mark(&qn(name)).unwrap();
        h.get_by_label(&review_table_label(&qn(name), mark));
    }
    assert_eq!(
        review_table_label(&qn("audit_log"), review.mark(&qn("audit_log")).unwrap()),
        "public.audit_log: + added"
    );
    assert_eq!(
        review_table_label(
            &qn("legacy_sessions"),
            review.mark(&qn("legacy_sessions")).unwrap()
        ),
        "public.legacy_sessions: - removed"
    );
    assert_eq!(
        review_table_label(&qn("accounts"), review.mark(&qn("accounts")).unwrap()),
        "public.accounts: → renamed from public.users"
    );
    // The ghost sits at its base position, outlined as removed.
    let g = geometry(&h);
    let ghost = g.table(&qn("legacy_sessions")).expect("ghost drawn");
    assert_eq!((ghost.rect.min.x, ghost.rect.min.y), (600.0, 0.0));
    let look = h
        .state()
        .canvas
        .review_look(&qn("legacy_sessions"))
        .unwrap();
    assert_eq!(look.marker, Marker::Removed);
    assert!(look.ghost);
    // The accepted rename's ghost is not drawn.
    assert!(g.table(&qn("users")).is_none());
    // The added relationship line is marked too.
    let audit = g
        .edges
        .iter()
        .find(|e| e.source == qn("audit_log"))
        .unwrap();
    assert_eq!(review.edge_state(audit), EdgeState::Added);
    h.get_by_label(&review_edge_label(audit, EdgeState::Added));
}

/// R13: unchanged tables are dimmed and carry no badge; every marked
/// state has a text glyph.
#[test]
fn unchanged_tables_are_dimmed_and_marked_ones_have_glyphs() {
    let case = ae2();
    let h = harness(case.review_fixture());
    let canvas = &h.state().canvas;
    let products = canvas.review_look(&qn("products")).unwrap();
    assert_eq!(products.marker, Marker::Unchanged);
    assert!(products.dim && !products.ghost);
    for name in ["audit_log", "legacy_sessions", "accounts"] {
        let look = canvas.review_look(&qn(name)).unwrap();
        assert!(!look.dim, "{name} is not dimmed");
        let glyph = look.marker.glyph();
        assert!(
            look.caption.starts_with(glyph),
            "{name}: {:?} starts with {glyph}",
            look.caption
        );
    }
    assert!(
        h.query_all_by_label_contains("public.products:")
            .next()
            .is_none(),
        "no badge on an unchanged table"
    );
}

/// KTD13: the canvas legend lists exactly the states drawn, in the image
/// legend's words.
#[test]
fn the_legend_lists_the_states_present_in_the_image_words() {
    let case = ae2();
    let h = harness(case.review_fixture());
    h.get_by_label(REVIEW_LEGEND);
    let review = h.state().review.as_ref().unwrap();
    let present = [
        Marker::Added,
        Marker::Removed,
        Marker::Renamed,
        Marker::Unchanged,
        Marker::GhostEdge,
    ];
    // The image's text, tags dropped (a glyph is its own fallback-font run).
    let svg = review_svg(review, ImageScope::Whole, &Default::default());
    let mut image_text = String::new();
    let mut in_tag = false;
    for c in svg.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            '\n' => {}
            c if !in_tag => image_text.push(c),
            _ => {}
        }
    }
    for m in Marker::ALL {
        let label = m.label();
        let row = h.query_by_label(&label);
        assert_eq!(row.is_some(), present.contains(&m), "legend row {m:?}");
        if row.is_some() {
            assert!(
                image_text.contains(&label),
                "the image legend says {label:?}"
            );
        }
    }
    assert_eq!(Marker::Changed.label(), "~ changed");
}

/// R15: two removed columns are counted in the header; the table keeps
/// its normal size.
#[test]
fn removed_columns_are_counted_in_the_header_without_resizing() {
    let case = Case {
        base: schema_of(vec![tbl("orders", &["total", "note", "memo"], &[])]),
        base_doc: layout(&[("orders", 0, 0)]),
        head: schema_of(vec![tbl("orders", &["total", "discount"], &[])]),
        head_doc: layout(&[("orders", 0, 0)]),
        renames: Vec::new(),
    };
    let review = case.review();
    assert_eq!(review.mark(&qn("orders")).unwrap().removed_columns, 2);
    let h = harness(case.review_fixture());
    let label = review_removed_columns_label(&qn("orders"), 2);
    assert_eq!(label, "public.orders: 2 columns removed");
    // Scene widgets report diagram coordinates.
    let pill = h.get_by_label(&label).rect();
    let g = geometry(&h);
    let t = g.table(&qn("orders")).unwrap();
    let header = egui::Rect::from_min_max(
        egui::pos2(t.header_rect.min.x, t.header_rect.min.y),
        egui::pos2(t.header_rect.max.x, t.header_rect.max.y),
    );
    assert!(
        header.expand(0.5).contains_rect(pill),
        "{pill:?} inside the header {header:?}"
    );
    // The added column is marked in place.
    h.get_by_label(&review_column_label(
        "discount",
        sh_review::ItemState::Added,
    ));
    let normal = DiagramGeometry::build(
        &case.head,
        &case.head_doc,
        &ApproxMetrics,
        &GeometryStyle::default(),
    );
    assert_eq!(t.rect, normal.table(&qn("orders")).unwrap().rect);
}

/// R12: entering and then leaving the review restores the head geometry:
/// no ghost, no ghost line, no marks.
#[test]
fn leaving_the_review_restores_the_head_geometry() {
    let case = ae2();
    let mut h = harness(case.head_fixture());
    let head = geometry(&h);
    let review = case.review();
    h.state_mut().set_review(Some(review));
    h.run_steps(3);
    assert!(geometry(&h).table(&qn("legacy_sessions")).is_some());
    h.state_mut().set_review(None);
    h.run_steps(3);
    let after = geometry(&h);
    assert_eq!(after.tables.len(), head.tables.len());
    for (a, b) in after.tables.iter().zip(&head.tables) {
        assert_eq!((&a.name, a.rect), (&b.name, b.rect));
    }
    assert_eq!(after.edges.len(), head.edges.len());
    assert!(h.state().canvas.review_look(&qn("audit_log")).is_none());
    assert!(h.query_by_label(REVIEW_LEGEND).is_none());
    assert!(h.query_all_by_label_contains(": + added").next().is_none());
}

/// R16, KTD11: a key from head `orders` to removed `customers` is drawn
/// as a ghost line to the ghost; `orders`' FK badge is its normal one.
#[test]
fn a_ghost_line_reaches_a_ghost_and_keeps_the_fk_badge() {
    let case = Case {
        base: schema_of(vec![
            tbl("customers", &["name"], &[]),
            tbl("orders", &["total"], &[("customer_id", "customers")]),
        ]),
        base_doc: layout(&[("customers", 600, 0), ("orders", 0, 0)]),
        head: schema_of(vec![{
            let mut t = tbl("orders", &["total"], &[]);
            t.columns.push(Column::new("customer_id", "bigint"));
            t
        }]),
        head_doc: layout(&[("orders", 0, 0)]),
        renames: Vec::new(),
    };
    let h = harness(case.review_fixture());
    let review = h.state().review.as_ref().unwrap();
    let g = geometry(&h);
    let ghost_line = g
        .edges
        .iter()
        .find(|e| e.source == qn("orders") && e.target == qn("customers"))
        .expect("a ghost line to the customers ghost");
    assert_eq!(ghost_line.kind, EdgeKind::Extra);
    assert_eq!(review.edge_state(ghost_line), EdgeState::Removed);
    let label = review_edge_label(ghost_line, EdgeState::Removed);
    assert_eq!(
        label,
        "public.orders → public.customers: × removed relationship"
    );
    h.get_by_label(&label);
    let normal = DiagramGeometry::build(
        &case.head,
        &case.head_doc,
        &ApproxMetrics,
        &GeometryStyle::default(),
    );
    let row = |g: &DiagramGeometry| {
        let r = g.table(&qn("orders")).unwrap().row("customer_id").unwrap();
        (r.is_fk, r.is_pk)
    };
    assert_eq!(row(&g), row(&normal));
}
