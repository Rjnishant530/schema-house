//! Viewpoint projection, ids and names (focus-views plan U2, KTD3, KTD5).

mod common;

use std::collections::BTreeMap;

use common::{members, model, qn, table};
use sh_model::viewpoint::{self, MAX_NAME_CHARS, NameProblem};
use sh_model::{
    Area, DiagramDoc, Note, SchemaLayout, SuppressionKey, TableLayout, UnrepresentedObject,
    Viewpoint,
};

fn schema() -> sh_model::SchemaModel {
    let mut m = model(vec![
        table("invoices", &["id"]),
        table("orders", &["id"]),
        table("users", &["id"]),
    ]);
    m.unrepresented = vec![
        UnrepresentedObject {
            kind: "trigger".into(),
            schema: "public".into(),
            name: "on_invoice".into(),
            table: Some(qn("public", "invoices")),
            detail: None,
        },
        UnrepresentedObject {
            kind: "trigger".into(),
            schema: "public".into(),
            name: "on_user".into(),
            table: Some(qn("public", "users")),
            detail: None,
        },
    ];
    m
}

/// A whole-diagram document where `invoices` is coloured, collapsed,
/// annotated, suppressed, hidden and in an area, `orders` sits in the
/// hidden schema, and there are areas and notes.
fn whole_doc() -> DiagramDoc {
    let mut doc = DiagramDoc::new("dbmate", None);
    let mut invoices = TableLayout::at(5000, 5000);
    invoices.color = Some("#0f0".into());
    invoices.collapsed = true;
    invoices.note = Some("Billed monthly".into());
    invoices.hidden = true;
    invoices.area = Some("billing".into());
    invoices.suppress.insert(
        SuppressionKey::table("no-primary-key"),
        sh_model::Suppression::default(),
    );
    doc.tables.insert(qn("public", "invoices"), invoices);
    doc.tables
        .insert(qn("public", "users"), TableLayout::at(-100, -100));
    doc.schemas
        .insert("public".into(), SchemaLayout { hidden: true });
    doc.areas.insert("billing".into(), Area::default());
    doc.notes.insert("n1".into(), Note::default());
    doc.viewpoints.insert("v".into(), Viewpoint::default());
    doc
}

#[test]
fn projection_keeps_shared_annotations_and_never_hides() {
    let positions = members(&[
        ("public", "invoices", 10, 20),
        ("public", "orders", 30, 40),
        ("public", "gone", 50, 60),
    ]);
    let p = viewpoint::project(&schema(), &whole_doc(), &positions);

    // Sub-schema: members only; a member missing from the schema is skipped.
    let names: Vec<_> = p.schema.tables.keys().cloned().collect();
    assert_eq!(names, [qn("public", "invoices"), qn("public", "orders")]);
    assert_eq!(p.schema.unrepresented.len(), 1);
    assert_eq!(p.schema.unrepresented[0].name, "on_invoice");

    // Positions from the viewpoint, colour, collapse, note and suppressions
    // from the shared entry; never hidden, no area.
    let inv = &p.doc.tables[&qn("public", "invoices")];
    assert_eq!((inv.x, inv.y), (10, 20));
    assert_eq!(inv.color.as_deref(), Some("#0f0"));
    assert!(inv.collapsed);
    assert_eq!(inv.note.as_deref(), Some("Billed monthly"));
    assert_eq!(inv.suppress.len(), 1);
    assert!(!inv.hidden);
    assert_eq!(inv.area, None);
    // A member without a whole-diagram entry gets defaults.
    assert_eq!(
        p.doc.tables[&qn("public", "orders")],
        TableLayout::at(30, 40)
    );
    assert_eq!(p.doc.tables.len(), 2);
    assert!(!p.doc.is_hidden(&qn("public", "invoices")));
    assert!(!p.doc.is_hidden(&qn("public", "orders")));

    // No schema settings, areas, notes or viewpoints; source kept.
    assert!(p.doc.schemas.is_empty());
    assert!(p.doc.areas.is_empty());
    assert!(p.doc.notes.is_empty());
    assert!(p.doc.viewpoints.is_empty());
    assert_eq!(p.doc.source, whole_doc().source);
}

#[test]
fn projecting_nothing_gives_an_empty_canvas() {
    let p = viewpoint::project(&schema(), &whole_doc(), &BTreeMap::new());
    assert!(p.schema.tables.is_empty());
    assert!(p.doc.tables.is_empty());
}

fn named(names: &[(&str, &str)]) -> BTreeMap<String, Viewpoint> {
    names
        .iter()
        .map(|&(id, name)| {
            (
                id.to_string(),
                Viewpoint {
                    name: name.into(),
                    tables: BTreeMap::new(),
                },
            )
        })
        .collect()
}

#[test]
fn ids_are_a_slug_and_a_suffix() {
    let none = BTreeMap::new();
    assert_eq!(
        viewpoint::new_id("Billing", &none, || 0x3f9a),
        "billing-3f9a"
    );
    assert_eq!(
        viewpoint::new_id("  Orders & Payments (EU) ", &none, || 0x1_0001),
        "orders-payments-eu-0001"
    );
    assert_eq!(viewpoint::new_id("!!! ---", &none, || 7), "viewpoint-0007");
    assert_eq!(viewpoint::new_id("Счета", &none, || 7), "viewpoint-0007");
    let long = viewpoint::new_id(&"a".repeat(500), &none, || 1);
    assert!(long.len() < 60, "{long}");
}

#[test]
fn an_existing_id_is_never_reused() {
    let existing = named(&[("billing-0001", "Billing")]);
    let mut seq = [1u32, 1, 2].into_iter();
    assert_eq!(
        viewpoint::new_id("Billing", &existing, || seq.next().unwrap()),
        "billing-0002"
    );
    // A source that keeps repeating a taken suffix still ends.
    let existing = named(&[("billing-0001", "B"), ("billing-0001-2", "C")]);
    assert_eq!(
        viewpoint::new_id("Billing", &existing, || 1),
        "billing-0001-3"
    );
}

#[test]
fn names_are_trimmed_bounded_and_unique_ignoring_case() {
    let existing = named(&[("b", "Billing"), ("a", "Auth")]);
    assert_eq!(
        viewpoint::check_name("  Orders ", &existing, None),
        Ok("Orders".into())
    );
    assert_eq!(
        viewpoint::check_name("   ", &existing, None),
        Err(NameProblem::Empty)
    );
    assert_eq!(
        viewpoint::check_name(&"é".repeat(MAX_NAME_CHARS), &existing, None),
        Ok("é".repeat(MAX_NAME_CHARS))
    );
    assert_eq!(
        viewpoint::check_name(&"é".repeat(MAX_NAME_CHARS + 1), &existing, None),
        Err(NameProblem::TooLong)
    );
    assert_eq!(
        viewpoint::check_name("BILLING ", &existing, None),
        Err(NameProblem::Taken)
    );
    // Renaming a viewpoint to another spelling of its own name is fine,
    // to another viewpoint's name is not.
    assert_eq!(
        viewpoint::check_name("BILLING", &existing, Some("b")),
        Ok("BILLING".into())
    );
    assert_eq!(
        viewpoint::check_name("auth", &existing, Some("b")),
        Err(NameProblem::Taken)
    );
}

#[test]
fn suggestions_count_up_past_taken_names() {
    let existing = named(&[("b", "Billing"), ("b2", "billing 2")]);
    assert_eq!(viewpoint::suggest_name("Orders", &existing), "Orders");
    assert_eq!(viewpoint::suggest_name("Billing", &existing), "Billing 3");
}
