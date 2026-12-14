//! U13 history and interaction scenarios: undo/redo of canvas edits, AI
//! arrangement as one step, the reconcile fence, area creation around the
//! selection persisting to `schemahouse.toml`, arrangement previews, and
//! pointer interactions driven headlessly with egui_kittest.

mod canvas_support;

use std::collections::{BTreeMap, BTreeSet};

use canvas_support::*;
use eframe::egui::{Modifiers, Pos2, Vec2};
use egui_kittest::kittest::Queryable;
use schemahouse::canvas::interact::{self, DraggedTable};
use schemahouse::canvas::{ArrangedArea, CanvasAction, CanvasTag, DocCommand, History, areas};
use sh_geometry::{ApproxMetrics, DiagramGeometry, GeometryStyle};
use sh_model::{
    Area, DiagramDoc, Suppression, SuppressionKey, TableLayout, Viewpoint, ViewpointTable,
};

fn geometry(doc: &DiagramDoc) -> DiagramGeometry {
    DiagramGeometry::build(&schema(), doc, &ApproxMetrics, &GeometryStyle::default())
}

// ---- pure history scenarios -------------------------------------------------

#[test]
fn drag_then_color_undo_twice_restores_exactly_and_redo_reapplies() {
    let mut d = doc();
    let original = d.clone();
    let original_toml = d.to_toml_string();
    let mut h = History::default();
    let g = geometry(&d);
    let dragged = [DraggedTable {
        index: g.table_index(&qn("users")).unwrap(),
        name: qn("users"),
        origin: Pos2::ZERO,
    }];
    let drop = interact::drop_command(&d, &g, &dragged, Vec2::new(37.0, 12.0)).unwrap();
    h.apply(drop, &mut d);
    h.apply(
        DocCommand::SetColor {
            tables: vec![qn("users")],
            color: Some("#2a9d8f".into()),
        },
        &mut d,
    );
    let edited = d.clone();
    assert_eq!(d.tables[&qn("users")].x, 37);
    assert!(h.undo(&mut d));
    assert!(h.undo(&mut d));
    assert_eq!(d, original);
    assert_eq!(d.to_toml_string(), original_toml);
    assert!(h.redo(&mut d));
    assert!(h.redo(&mut d));
    assert_eq!(d, edited);
}

#[test]
fn ai_arrangement_with_areas_undoes_in_one_step() {
    let mut d = doc();
    let original = d.clone();
    let mut h = History::default();
    let positions: BTreeMap<_, _> = [
        (qn("users"), (10, 10)),
        (qn("orders"), (300, 10)),
        (qn("products"), (10, 400)),
    ]
    .into();
    h.apply(
        DocCommand::ApplyArrangement {
            positions,
            areas: vec![ArrangedArea {
                id: "area-1".into(),
                area: Area {
                    x: 0,
                    y: 0,
                    w: 700,
                    h: 300,
                    label: "Sales".into(),
                    color: Some("#4c78a8".into()),
                },
                members: vec![qn("users"), qn("orders")],
            }],
        },
        &mut d,
    );
    assert_eq!(h.undo_len(), 1);
    assert_eq!(d.tables[&qn("orders")].area.as_deref(), Some("area-1"));
    assert!(h.undo(&mut d));
    assert_eq!(d, original);
    assert!(!h.can_undo());
}

#[test]
fn reconcile_fence_blocks_undo_past_it() {
    let mut d = doc();
    let mut h = History::default();
    h.apply(
        DocCommand::MoveTables {
            moves: vec![(qn("users"), 5, 5)],
        },
        &mut d,
    );
    // Reconcile replaces the doc and fences the history.
    d.tables.remove(&qn("products"));
    h.fence();
    let after_reconcile = d.clone();
    assert!(!h.undo(&mut d));
    assert_eq!(d, after_reconcile);
    h.apply(
        DocCommand::SetCollapsed {
            tables: vec![qn("users")],
            collapsed: true,
        },
        &mut d,
    );
    assert!(h.undo(&mut d));
    assert!(!h.undo(&mut d), "cannot undo past the reconcile fence");
    assert_eq!(d, after_reconcile);
}

// ---- lint suppressions and rule switches (schema-lint U5, KTD11) ------------

fn suppress(table: &str, key: &SuppressionKey, reason: &str) -> DocCommand {
    DocCommand::SetSuppression {
        table: qn(table),
        key: key.clone(),
        value: Some(Suppression {
            reason: reason.into(),
        }),
    }
}

#[test]
fn suppress_then_undo_restores_the_layout_and_redo_resuppresses() {
    let mut d = doc();
    let original = d.clone();
    let mut h = History::default();
    let key = SuppressionKey::table("no-primary-key");
    h.apply(suppress("orders", &key, "log table"), &mut d);
    assert_eq!(d.tables[&qn("orders")].suppress[&key].reason, "log table");
    let suppressed = d.clone();
    assert_eq!(h.undo_label(), Some("suppress"));

    assert!(h.undo(&mut d));
    assert_eq!(d, original);
    assert!(h.redo(&mut d));
    assert_eq!(d, suppressed);

    // Unsuppressing is its own step.
    h.apply(
        DocCommand::SetSuppression {
            table: qn("orders"),
            key: key.clone(),
            value: None,
        },
        &mut d,
    );
    assert_eq!(h.undo_label(), Some("unsuppress"));
    assert!(d.tables[&qn("orders")].suppress.is_empty());
    assert!(h.undo(&mut d));
    assert_eq!(d, suppressed);
}

#[test]
fn suppressing_a_table_without_a_layout_entry_changes_nothing() {
    let mut d = doc();
    let original = d.clone();
    DocCommand::SetSuppression {
        table: qn("missing"),
        key: SuppressionKey::table("no-primary-key"),
        value: Some(Suppression::default()),
    }
    .apply(&mut d);
    assert_eq!(d, original);
}

#[test]
fn rule_switch_undoes_and_redoes() {
    let mut d = doc();
    let original = d.clone();
    let mut h = History::default();
    h.apply(
        DocCommand::SetRuleEnabled {
            rule: "isolated-table".into(),
            enabled: false,
        },
        &mut d,
    );
    assert!(!d.rule_enabled("isolated-table"));
    let off = d.clone();
    assert!(h.undo(&mut d));
    assert_eq!(d, original);
    assert!(h.redo(&mut d));
    assert_eq!(d, off);
}

#[test]
fn undoing_a_move_keeps_suppressions_added_since() {
    let mut d = doc();
    let mut h = History::default();
    h.apply(
        DocCommand::MoveTables {
            moves: vec![(qn("orders"), 999, 111)],
        },
        &mut d,
    );
    // A clean external merge adds a teammate's suppression (no fence).
    let key = SuppressionKey::columns("fk-without-index", ["user_id"]);
    d.tables.get_mut(&qn("orders")).unwrap().suppress.insert(
        key.clone(),
        Suppression {
            reason: "teammate".into(),
        },
    );
    assert!(h.undo(&mut d));
    let orders = &d.tables[&qn("orders")];
    assert_eq!((orders.x, orders.y), (400, 0), "the move is undone");
    assert_eq!(orders.suppress[&key].reason, "teammate", "the merge stays");
    // Redo moves it back and still keeps the suppression.
    assert!(h.redo(&mut d));
    let orders = &d.tables[&qn("orders")];
    assert_eq!((orders.x, orders.y), (999, 111));
    assert_eq!(orders.suppress[&key].reason, "teammate");
}

#[test]
fn a_suppression_in_a_batch_undoes_with_the_rest() {
    let mut d = doc();
    let original = d.clone();
    let mut h = History::default();
    h.apply(
        DocCommand::Batch(vec![
            suppress("orders", &SuppressionKey::table("no-primary-key"), ""),
            DocCommand::SetRuleEnabled {
                rule: "isolated-table".into(),
                enabled: false,
            },
            suppress("orders", &SuppressionKey::table("no-primary-key"), "again"),
        ]),
        &mut d,
    );
    assert!(h.undo(&mut d));
    assert_eq!(d, original);
}

#[test]
fn drop_into_area_is_one_step_with_membership() {
    let mut d = doc();
    d.areas.insert(
        "area-1".into(),
        Area {
            x: 800,
            y: 0,
            w: 600,
            h: 400,
            label: "Billing".into(),
            color: None,
        },
    );
    let original = d.clone();
    let g = geometry(&d);
    let dragged = [DraggedTable {
        index: g.table_index(&qn("users")).unwrap(),
        name: qn("users"),
        origin: Pos2::ZERO,
    }];
    let cmd = interact::drop_command(&d, &g, &dragged, Vec2::new(900.0, 60.0)).unwrap();
    assert!(matches!(cmd, DocCommand::Batch(_)));
    let mut h = History::default();
    h.apply(cmd, &mut d);
    assert_eq!(d.tables[&qn("users")].area.as_deref(), Some("area-1"));
    assert_eq!(h.undo_len(), 1);

    // Dragging it back out frees it.
    let g = geometry(&d);
    let dragged = [DraggedTable {
        index: g.table_index(&qn("users")).unwrap(),
        name: qn("users"),
        origin: Pos2::new(900.0, 60.0),
    }];
    let out = interact::drop_command(&d, &g, &dragged, Vec2::new(-900.0, -60.0)).unwrap();
    h.apply(out, &mut d);
    assert_eq!(d.tables[&qn("users")].area, None);
    h.undo(&mut d);
    h.undo(&mut d);
    assert_eq!(d, original);
}

#[test]
fn snapping_rounds_to_the_grid() {
    assert_eq!(interact::snap(31.0, Some(20.0)), 40.0);
    assert_eq!(interact::snap(31.0, None), 31.0);
    let off = interact::snapped_offset(Pos2::new(3.0, 0.0), Vec2::new(25.0, 9.0), Some(20.0));
    assert_eq!(off, Vec2::new(17.0, 0.0));
}

#[test]
fn new_area_wraps_two_selected_tables_and_rename_recolor_persist() {
    let d0 = doc();
    let g = geometry(&d0);
    let sel: BTreeSet<_> = [qn("users"), qn("orders")].into();
    let cmd = areas::new_area_command(&d0, &g, &sel, Pos2::ZERO);
    let DocCommand::CreateArea { id, area, members } = cmd.clone() else {
        panic!("expected CreateArea");
    };
    assert_eq!(members, vec![qn("orders"), qn("users")]);
    let ar = areas::area_rect(&area);
    for q in &sel {
        let t = g.table(q).unwrap().rect;
        assert!(
            ar.contains(Pos2::new(t.min.x, t.min.y)) && ar.contains(Pos2::new(t.max.x, t.max.y))
        );
    }
    assert!(!ar.contains(Pos2::new(
        g.table(&qn("products")).unwrap().rect.max.x,
        400.0
    )));

    let mut d = d0.clone();
    let mut h = History::default();
    h.apply(cmd, &mut d);
    h.apply(
        DocCommand::UpdateArea {
            id: id.clone(),
            area: Area {
                label: "Billing".into(),
                ..d.areas[&id].clone()
            },
        },
        &mut d,
    );
    h.apply(
        DocCommand::UpdateArea {
            id: id.clone(),
            area: Area {
                color: Some("#e15759".into()),
                ..d.areas[&id].clone()
            },
        },
        &mut d,
    );
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(sh_model::DIAGRAM_FILE_NAME);
    sh_model::save_diagram(&path, &d).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("label = \"Billing\""), "{text}");
    assert!(text.contains("color = \"#e15759\""), "{text}");
    let loaded = sh_model::load_diagram(&path).unwrap();
    assert_eq!(loaded, d);
    assert_eq!(
        loaded.tables[&qn("users")].area.as_deref(),
        Some(id.as_str())
    );
}

#[test]
fn area_move_carries_members_and_resize_updates_membership() {
    let mut d = doc();
    d.areas.insert(
        "a".into(),
        Area {
            x: -20,
            y: -60,
            w: 300,
            h: 260,
            label: "A".into(),
            color: None,
        },
    );
    d.tables.get_mut(&qn("users")).unwrap().area = Some("a".into());
    let g = geometry(&d);
    let members = [DraggedTable {
        index: g.table_index(&qn("users")).unwrap(),
        name: qn("users"),
        origin: Pos2::ZERO,
    }];
    let cmd =
        interact::area_move_command("a", &d.areas["a"], &members, Vec2::new(10.0, 20.0)).unwrap();
    let mut moved = d.clone();
    cmd.apply(&mut moved);
    assert_eq!(moved.areas["a"].x, -10);
    assert_eq!(moved.tables[&qn("users")].x, 10);

    // Grow the area down over `products` (at 0,300): it joins.
    let new_rect = areas::resized(
        areas::area_rect(&d.areas["a"]),
        Vec2::new(0.0, 500.0),
        areas::MIN_AREA_SIZE,
    );
    let cmd = interact::area_resize_command(&d, &g, "a", &d.areas["a"].clone(), new_rect).unwrap();
    let mut grown = d.clone();
    cmd.apply(&mut grown);
    assert_eq!(grown.tables[&qn("products")].area.as_deref(), Some("a"));
    assert_eq!(grown.areas["a"].h, 760);
}

// ---- viewpoint edits and canvas tags (focus-views U4, KTD10) ----------------

fn billing() -> Viewpoint {
    Viewpoint {
        name: "Billing".into(),
        tables: [
            (qn("users"), ViewpointTable::at(0, 0)),
            (qn("orders"), ViewpointTable::at(300, 0)),
        ]
        .into(),
    }
}

#[test]
fn viewpoint_steps_undo_and_redo_on_the_workspace_history() {
    let mut d = doc();
    let original = d.clone();
    let mut h = History::default();
    let on_billing = || CanvasTag::Viewpoint("billing-0001".into());
    h.apply(
        DocCommand::CreateViewpoint {
            id: "billing-0001".into(),
            viewpoint: billing(),
        },
        &mut d,
    );
    h.apply_on(
        DocCommand::SetViewpointTables {
            id: "billing-0001".into(),
            add: vec![(qn("products"), 0, 300)],
            remove: vec![qn("users")],
        },
        &mut d,
        on_billing(),
    );
    h.apply_on(
        DocCommand::MoveViewpointTables {
            id: "billing-0001".into(),
            moves: vec![(qn("orders"), 77, 88)],
        },
        &mut d,
        on_billing(),
    );
    let edited = d.clone();
    // The whole diagram's entries never move.
    assert_eq!(d.tables, original.tables);
    assert_eq!(h.undo_canvas(), Some(&on_billing()));
    assert_eq!(h.undo_label(), Some("move"));
    assert!(h.undo(&mut d));
    assert_eq!(h.redo_canvas(), Some(&on_billing()));
    assert!(h.undo(&mut d));
    assert_eq!(d.viewpoints["billing-0001"], billing());
    // The create was made on the whole diagram.
    assert_eq!(h.undo_canvas(), Some(&CanvasTag::Whole));
    assert!(h.undo(&mut d));
    assert_eq!(d, original);
    assert_eq!(h.undo_canvas(), None);
    assert_eq!(h.redo_canvas(), Some(&CanvasTag::Whole));
    for _ in 0..3 {
        assert!(h.redo(&mut d));
    }
    assert_eq!(d, edited);
    assert_eq!(h.undo_canvas(), Some(&on_billing()));
    assert_eq!(h.redo_canvas(), None);
}

#[test]
fn untagged_steps_report_the_whole_diagram() {
    let mut d = doc();
    let mut h = History::default();
    h.apply(
        DocCommand::MoveTables {
            moves: vec![(qn("users"), 5, 5)],
        },
        &mut d,
    );
    assert_eq!(h.undo_canvas(), Some(&CanvasTag::Whole));
    h.undo(&mut d);
    assert_eq!(h.redo_canvas(), Some(&CanvasTag::Whole));
    h.fence();
    assert_eq!(h.undo_canvas(), None);
    assert_eq!(h.redo_canvas(), None);
}

#[test]
fn deleting_a_viewpoint_undoes_with_members_and_positions() {
    let mut d = doc();
    d.viewpoints.insert("billing-0001".into(), billing());
    let before = d.clone();
    let before_toml = d.to_toml_string();
    let mut h = History::default();
    h.apply(
        DocCommand::DeleteViewpoint {
            id: "billing-0001".into(),
        },
        &mut d,
    );
    assert!(d.viewpoints.is_empty());
    h.undo(&mut d);
    assert_eq!(d, before);
    assert_eq!(d.to_toml_string(), before_toml);
}

// ---- headless interaction (egui_kittest) -------------------------------------

#[test]
fn dragging_a_table_emits_one_move_and_undo_restores() {
    let mut h = harness(Fixture::new(schema(), doc()));
    let original = h.state().doc.clone();
    let from = header_center(&h, "users");
    let zoom = h.state().canvas.to_screen(Pos2::new(1.0, 0.0)).x
        - h.state().canvas.to_screen(Pos2::ZERO).x;
    drag(&mut h, from, Vec2::new(80.0, 40.0), Modifiers::NONE);
    let st = h.state();
    assert_eq!(st.commands.len(), 1, "{:?}", st.commands);
    let l = &st.doc.tables[&qn("users")];
    assert!(
        ((l.x as f32) - 80.0 / zoom).abs() <= 2.0,
        "x {} zoom {zoom}",
        l.x
    );
    assert!(((l.y as f32) - 40.0 / zoom).abs() <= 2.0, "y {}", l.y);
    let st = h.state_mut();
    assert!(st.history.undo(&mut st.doc));
    assert_eq!(st.doc, original);
}

#[test]
fn click_selects_and_opens_detail_shift_click_adds_and_multi_drag_is_one_step() {
    let mut h = harness(Fixture::new(schema(), doc()));
    let users = header_center(&h, "users");
    let orders = header_center(&h, "orders");
    click(&mut h, users, Modifiers::NONE);
    assert!(
        h.state()
            .actions
            .contains(&CanvasAction::SelectTable(qn("users")))
    );
    assert!(
        h.state()
            .actions
            .contains(&CanvasAction::OpenDetail(qn("users")))
    );
    click(&mut h, orders, Modifiers::SHIFT);
    let sel: BTreeSet<_> = [qn("users"), qn("orders")].into();
    assert_eq!(h.state().canvas.selection(), &sel);

    drag(&mut h, orders, Vec2::new(0.0, 60.0), Modifiers::NONE);
    let st = h.state();
    assert_eq!(st.commands.len(), 1);
    let DocCommand::MoveTables { moves } = &st.commands[0] else {
        panic!("expected MoveTables, got {:?}", st.commands[0]);
    };
    assert_eq!(moves.len(), 2);
    assert_eq!(st.history.undo_len(), 1);
    assert!(st.doc.tables[&qn("users")].y > 0);
}

#[test]
fn shift_drag_on_empty_canvas_box_selects() {
    let mut h = harness(Fixture::new(schema(), doc()));
    // Start above-left of users (empty canvas), drag over users and orders.
    let start = Pos2::new(-30.0, -30.0);
    let end = screen(&h, Pos2::new(450.0, 60.0));
    let delta = end - screen(&h, start);
    drag(&mut h, start, delta, Modifiers::SHIFT);
    let sel: BTreeSet<_> = [qn("users"), qn("orders")].into();
    assert_eq!(h.state().canvas.selection(), &sel);
    assert!(h.state().commands.is_empty());
}

#[test]
fn right_click_new_area_wraps_selection_then_rename_from_menu() {
    let mut h = harness(Fixture::new(schema(), doc()));
    let (users, orders) = (header_center(&h, "users"), header_center(&h, "orders"));
    click(&mut h, users, Modifiers::NONE);
    click(&mut h, orders, Modifiers::SHIFT);
    right_click(&mut h, Pos2::new(250.0, 200.0));
    h.get_by_label("New area around selection").click();
    h.run_steps(3);
    let st = h.state();
    let Some(DocCommand::CreateArea { id, members, .. }) = st.commands.last() else {
        panic!("expected CreateArea, got {:?}", st.commands);
    };
    assert_eq!(members, &vec![qn("orders"), qn("users")]);
    let id = id.clone();
    assert_eq!(
        st.doc.tables[&qn("users")].area.as_deref(),
        Some(id.as_str())
    );
    assert_eq!(st.canvas.selected_area(), Some(id.as_str()));

    // Rename through the area's label bar context menu.
    let a = st.doc.areas[&id].clone();
    right_click(&mut h, Pos2::new(a.x as f32 + 40.0, a.y as f32 + 10.0));
    h.get_by_label("Rename…").click();
    h.run_steps(3);
    let field = h.get_by_role(eframe::egui::accesskit::Role::TextInput);
    field.focus();
    h.run_steps(1);
    h.key_press_modifiers(Modifiers::COMMAND, eframe::egui::Key::A);
    h.run_steps(1);
    h.get_by_role(eframe::egui::accesskit::Role::TextInput)
        .type_text("Billing");
    h.run_steps(1);
    h.key_press(eframe::egui::Key::Enter);
    h.run_steps(4);
    let st = h.state();
    assert_eq!(st.doc.areas[&id].label, "Billing", "{:?}", st.commands);
    assert!(st.doc.to_toml_string().contains("label = \"Billing\""));
}

#[test]
fn preview_ghosts_emit_nothing_and_discard_leaves_tables() {
    let mut f = Fixture::new(schema(), doc());
    f.preview = Some(
        [(qn("users"), (900, 900)), (qn("orders"), (1300, 900))]
            .into_iter()
            .collect(),
    );
    let before = f.doc.clone();
    let mut h = harness(f);
    h.run_steps(3);
    // Discard: the app drops the preview.
    h.state_mut().preview = None;
    h.run_steps(3);
    let st = h.state();
    assert!(st.commands.is_empty());
    assert_eq!(st.doc, before);
    assert_eq!(st.doc.tables[&qn("users")], TableLayout::at(0, 0));
}

#[test]
fn read_only_emits_no_commands() {
    let mut f = Fixture::new(schema(), doc());
    f.read_only = true;
    let mut h = harness(f);
    let from = header_center(&h, "users");
    drag(&mut h, from, Vec2::new(80.0, 40.0), Modifiers::NONE);
    assert!(h.state().commands.is_empty());
    assert_eq!(h.state().doc, doc());
}

#[test]
fn minimap_click_pans_the_view() {
    let mut f = Fixture::new(schema(), doc());
    f.minimap = true;
    let mut h = harness(f);
    let before = h.state().canvas.view_rect();
    // Top-left corner of the minimap (canvas is 1000x700).
    let map = schemahouse::canvas::minimap::minimap_rect(eframe::egui::Rect::from_min_size(
        Pos2::ZERO,
        eframe::egui::vec2(1000.0, 700.0),
    ));
    let p = map.left_top() + Vec2::new(10.0, 10.0);
    h.hover_at(p);
    h.step();
    h.drag_at(p);
    h.step();
    h.drop_at(p);
    h.run_steps(3);
    let after = h.state().canvas.view_rect();
    assert!(
        (after.center() - before.center()).length() > 1.0,
        "{before:?} -> {after:?}"
    );
    assert!((after.size() - before.size()).length() < 1.0);
}
