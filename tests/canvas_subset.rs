//! Focus-views U5: the canvas in subset mode (KTD11). Menus per mode, drops
//! that never touch areas outside the whole diagram, marked tables and the
//! "+N" off-canvas pills.

mod canvas_support;

use std::collections::{BTreeMap, BTreeSet};

use canvas_support::*;
use eframe::egui::{Modifiers, Pos2, Rect};
use egui_kittest::kittest::{NodeT, Queryable};
use schemahouse::canvas::{self, CanvasAction, CanvasMode, DocCommand, MIN_ZOOM, outside_label};
use sh_model::Area;

fn in_mode(mode: CanvasMode) -> Fixture {
    let mut f = Fixture::new(schema(), doc());
    f.mode = mode;
    f
}

/// Centre of a table's off-canvas pill in diagram coordinates.
fn pill_center(h: &egui_kittest::Harness<'_, Fixture>, name: &str, count: usize) -> Pos2 {
    let g = h.state().canvas.geometry().expect("geometry");
    let r = g.table(&qn(name)).expect("table drawn").header_rect;
    let header = Rect::from_min_max(Pos2::new(r.min.x, r.min.y), Pos2::new(r.max.x, r.max.y));
    canvas::render::outside_pill_rect(header, count).center()
}

fn disabled(h: &egui_kittest::Harness<'_, Fixture>, label: &str) -> bool {
    h.get_by_label(label).accesskit_node().is_disabled()
}

#[test]
fn whole_mode_table_menu_keeps_hide_and_area_and_has_no_subset_items() {
    let mut h = harness(in_mode(CanvasMode::Whole));
    let users = header_center(&h, "users");
    right_click(&mut h, users);
    h.get_by_label("Hide");
    h.get_by_label("Area");
    for label in [
        canvas::FOLLOW_RELATIONS,
        canvas::REMOVE_FROM_CANVAS,
        canvas::REMOVE_FROM_VIEWPOINT,
    ] {
        assert!(h.query_by_label(label).is_none(), "{label}");
    }
}

#[test]
fn whole_mode_table_menu_offers_focus_and_find_path() {
    for (label, expected) in [
        (canvas::FOCUS_ON, CanvasAction::FocusOn(qn("users"))),
        (
            canvas::FIND_PATH_FROM,
            CanvasAction::FindPathFrom(qn("users")),
        ),
    ] {
        let mut h = harness(in_mode(CanvasMode::Whole));
        let users = header_center(&h, "users");
        right_click(&mut h, users);
        h.get_by_label(label).click();
        h.run_steps(3);
        assert!(
            h.state().actions.contains(&expected),
            "{label}: {:?}",
            h.state().actions
        );
    }
}

#[test]
fn session_table_menu_has_subset_items_and_disables_committed_edits() {
    let mut h = harness(in_mode(CanvasMode::Session));
    let users = header_center(&h, "users");
    right_click(&mut h, users);
    for label in ["Hide", "Area", "New area around selection"] {
        assert!(h.query_by_label(label).is_none(), "{label}");
    }
    assert!(disabled(&h, "Color"));
    assert!(disabled(&h, "Collapse"));
    h.get_by_label(canvas::SESSION_REASON);
    for label in [
        canvas::FOCUS_ON,
        canvas::FIND_PATH_FROM,
        canvas::FOLLOW_RELATIONS,
        canvas::REMOVE_FROM_CANVAS,
    ] {
        h.get_by_label(label);
    }
    h.get_by_label(canvas::FOCUS_ON).click();
    h.run_steps(3);
    assert!(
        h.state()
            .actions
            .contains(&CanvasAction::FocusOn(qn("users")))
    );
    assert!(h.state().commands.is_empty());
}

#[test]
fn session_menu_items_emit_their_actions() {
    for (label, expected) in [
        (
            canvas::FIND_PATH_FROM,
            CanvasAction::FindPathFrom(qn("users")),
        ),
        (
            canvas::FOLLOW_RELATIONS,
            CanvasAction::FollowRelations(qn("users")),
        ),
        (
            canvas::REMOVE_FROM_CANVAS,
            CanvasAction::RemoveFromCanvas(vec![qn("users")]),
        ),
    ] {
        let mut h = harness(in_mode(CanvasMode::Session));
        let users = header_center(&h, "users");
        right_click(&mut h, users);
        h.get_by_label(label).click();
        h.run_steps(3);
        assert!(
            h.state().actions.contains(&expected),
            "{label}: {:?}",
            h.state().actions
        );
    }
}

#[test]
fn viewpoint_table_menu_enables_color_and_offers_remove_from_viewpoint() {
    let mut h = harness(in_mode(CanvasMode::Viewpoint));
    let (users, orders) = (header_center(&h, "users"), header_center(&h, "orders"));
    click(&mut h, users, Modifiers::NONE);
    click(&mut h, orders, Modifiers::SHIFT);
    right_click(&mut h, users);
    assert!(h.query_by_label("Hide").is_none());
    assert!(h.query_by_label(canvas::REMOVE_FROM_CANVAS).is_none());
    assert!(h.query_by_label(canvas::SESSION_REASON).is_none());
    assert!(!disabled(&h, "Color"));
    assert!(!disabled(&h, "Collapse"));
    h.get_by_label(canvas::REMOVE_FROM_VIEWPOINT).click();
    h.run_steps(3);
    assert!(
        h.state()
            .actions
            .contains(&CanvasAction::RemoveFromCanvas(vec![
                qn("orders"),
                qn("users")
            ])),
        "{:?}",
        h.state().actions
    );

    // Collapse passes through as the shared table edit (R16).
    right_click(&mut h, users);
    h.get_by_label("Collapse").click();
    h.run_steps(3);
    assert!(matches!(
        h.state().commands.last(),
        Some(DocCommand::SetCollapsed {
            collapsed: true,
            ..
        })
    ));
}

#[test]
fn read_only_viewpoint_disables_removal() {
    let mut f = in_mode(CanvasMode::Viewpoint);
    f.read_only = true;
    let mut h = harness(f);
    let users = header_center(&h, "users");
    right_click(&mut h, users);
    assert!(disabled(&h, canvas::REMOVE_FROM_VIEWPOINT));
    assert!(!disabled(&h, canvas::FOCUS_ON));
}

#[test]
fn subset_background_menu_disables_areas_notes_and_ai_arrange_with_reasons() {
    for (mode, reason) in [
        (CanvasMode::Session, canvas::SESSION_REASON),
        (CanvasMode::Viewpoint, canvas::VIEWPOINT_ANNOTATION_REASON),
    ] {
        let mut h = harness(in_mode(mode));
        right_click(&mut h, Pos2::new(250.0, 200.0));
        assert!(disabled(&h, "New area"), "{mode:?}");
        assert!(disabled(&h, "New note"), "{mode:?}");
        assert!(disabled(&h, "AI arrange…"), "{mode:?}");
        h.get_by_label(reason);
        h.get_by_label(canvas::AI_ARRANGE_REASON);
        h.get_by_label("Fit view");
    }
    let mut h = harness(in_mode(CanvasMode::Whole));
    right_click(&mut h, Pos2::new(250.0, 200.0));
    assert!(!disabled(&h, "New area"));
    assert!(!disabled(&h, "AI arrange…"));
    assert!(h.query_by_label(canvas::AI_ARRANGE_REASON).is_none());
}

#[test]
fn dragging_into_an_area_in_subset_mode_only_moves() {
    let mut f = in_mode(CanvasMode::Session);
    f.doc.areas.insert(
        "a".into(),
        Area {
            x: 300,
            y: 250,
            w: 600,
            h: 400,
            label: "A".into(),
            color: None,
        },
    );
    let mut h = harness(f);
    let users = header_center(&h, "users");
    let delta = screen(&h, Pos2::new(600.0, 450.0)) - screen(&h, users);
    drag(&mut h, users, delta, Modifiers::NONE);
    let st = h.state();
    assert_eq!(st.commands.len(), 1, "{:?}", st.commands);
    assert!(
        matches!(&st.commands[0], DocCommand::MoveTables { .. }),
        "{:?}",
        st.commands
    );
    assert_eq!(st.doc.tables[&qn("users")].area, None);
}

#[test]
fn off_canvas_pill_shows_the_count_and_click_follows_relations() {
    let mut f = in_mode(CanvasMode::Session);
    f.outside = Some(BTreeMap::from([(qn("orders"), 3), (qn("users"), 0)]));
    let mut h = harness(f);
    // No pill for a table whose relationships are all on the canvas.
    assert!(h.query_by_label(&outside_label(&qn("users"), 0)).is_none());
    h.get_by_label(&outside_label(&qn("orders"), 3));
    // A real pointer click at the pill (accesskit bounds are in diagram
    // coordinates, so the node's own click would miss it).
    let pill = pill_center(&h, "orders", 3);
    click(&mut h, pill, Modifiers::NONE);
    let st = h.state();
    assert!(
        st.actions
            .contains(&CanvasAction::FollowRelations(qn("orders"))),
        "{:?}",
        st.actions
    );
    // The pill takes the click: the table is not selected.
    assert!(
        !st.actions
            .contains(&CanvasAction::SelectTable(qn("orders")))
    );

    // Hidden at minimal detail.
    h.state_mut().canvas.zoom_to(MIN_ZOOM);
    h.run_steps(3);
    assert!(h.query_by_label(&outside_label(&qn("orders"), 3)).is_none());
}

#[test]
fn marked_tables_and_pills_need_no_extra_input_in_whole_mode() {
    // Whole mode with no extras: no pills, nothing marked, and a drop into an
    // area still changes membership (unchanged behaviour).
    let mut f = in_mode(CanvasMode::Whole);
    f.marked = Some(BTreeSet::new());
    f.doc.areas.insert(
        "a".into(),
        Area {
            x: 300,
            y: 250,
            w: 600,
            h: 400,
            label: "A".into(),
            color: None,
        },
    );
    let mut h = harness(f);
    let users = header_center(&h, "users");
    let delta = screen(&h, Pos2::new(600.0, 450.0)) - screen(&h, users);
    drag(&mut h, users, delta, Modifiers::NONE);
    assert_eq!(
        h.state().doc.tables[&qn("users")].area.as_deref(),
        Some("a")
    );
}

#[test]
fn avoid_in_path_is_offered_only_on_avoidable_tables() {
    let mut f = in_mode(CanvasMode::Session);
    f.avoidable = Some([qn("orders")].into());
    let mut h = harness(f);
    let users = header_center(&h, "users");
    right_click(&mut h, users);
    assert!(h.query_by_label(canvas::AVOID_IN_PATH).is_none());
    h.key_press(eframe::egui::Key::Escape);
    h.run_steps(2);
    let orders = header_center(&h, "orders");
    right_click(&mut h, orders);
    h.get_by_label(canvas::AVOID_IN_PATH).click();
    h.run_steps(3);
    assert!(
        h.state()
            .actions
            .contains(&CanvasAction::AvoidInPath(qn("orders")))
    );
}
