//! Shared helpers for the canvas integration tests: a small schema, a
//! headless egui_kittest harness around a bare `Canvas` that applies the
//! commands it emits through a `History` (like the app does), and pointer
//! helpers in diagram coordinates.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

use eframe::egui::{self, Modifiers, Pos2, Vec2};
use egui_kittest::Harness;
use schemahouse::app::theme::ColorTheme;
use schemahouse::canvas::{
    Canvas, CanvasAction, CanvasInput, CanvasMode, DocCommand, History, Palette,
};
use sh_geometry::ApproxMetrics;
use sh_model::{
    Column, DiagramDoc, ForeignKey, PrimaryKey, QualifiedName, SchemaModel, Table, TableLayout,
};

pub fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

pub fn table(name: &str, cols: &[(&str, &str, bool)]) -> Table {
    let mut t = Table::new(qn(name));
    for (c, ty, nullable) in cols {
        let mut col = Column::new(*c, *ty);
        col.nullable = *nullable;
        t.columns.push(col);
    }
    t.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    t
}

/// `users`, `orders` (FK orders.user_id → users.id) and `products`.
pub fn schema() -> SchemaModel {
    let mut s = SchemaModel::new();
    s.insert_table(table(
        "users",
        &[("id", "bigint", false), ("email", "text", false)],
    ));
    let mut orders = table(
        "orders",
        &[
            ("id", "bigint", false),
            ("user_id", "bigint", false),
            ("total", "numeric", true),
        ],
    );
    orders.foreign_keys.push(ForeignKey {
        name: Some("orders_user_fk".into()),
        columns: vec!["user_id".into()],
        referenced_table: qn("users"),
        referenced_columns: vec!["id".into()],
        on_delete: Default::default(),
        on_update: Default::default(),
    });
    s.insert_table(orders);
    s.insert_table(table("products", &[("id", "bigint", false)]));
    s
}

pub fn doc() -> DiagramDoc {
    let mut d = DiagramDoc::new("dbmate", None);
    d.tables.insert(qn("users"), TableLayout::at(0, 0));
    d.tables.insert(qn("orders"), TableLayout::at(400, 0));
    d.tables.insert(qn("products"), TableLayout::at(0, 300));
    d
}

/// The state a test harness drives.
pub struct Fixture {
    pub canvas: Canvas,
    pub schema: SchemaModel,
    pub doc: DiagramDoc,
    pub history: History,
    pub generation: u64,
    pub preview: Option<BTreeMap<QualifiedName, (i32, i32)>>,
    pub read_only: bool,
    pub minimap: bool,
    /// Colour theme and mode (default Blueprint light).
    pub palette: Palette,
    /// Whole diagram, session or viewpoint canvas (default whole).
    pub mode: CanvasMode,
    /// Tables drawn with the accent outline (focus table, path ends).
    pub marked: Option<BTreeSet<QualifiedName>>,
    /// Off-canvas relationship counts per table ("+N" pills).
    pub outside: Option<BTreeMap<QualifiedName, usize>>,
    /// Tables offering "Avoid in path".
    pub avoidable: Option<BTreeSet<QualifiedName>>,
    /// A schema review: its scene is drawn instead of `schema` and `doc`.
    pub review: Option<sh_review::Review>,
    /// Every command the canvas emitted (each applied as one undo step).
    pub commands: Vec<DocCommand>,
    pub actions: Vec<CanvasAction>,
    /// URLs the canvas asked egui to open.
    pub opened: Vec<String>,
}

impl Fixture {
    pub fn new(schema: SchemaModel, doc: DiagramDoc) -> Self {
        Fixture {
            canvas: Canvas::default(),
            schema,
            doc,
            history: History::default(),
            generation: 1,
            preview: None,
            read_only: false,
            minimap: false,
            palette: Palette::for_theme(ColorTheme::Blueprint, false),
            mode: CanvasMode::Whole,
            marked: None,
            outside: None,
            avoidable: None,
            review: None,
            commands: Vec::new(),
            actions: Vec::new(),
            opened: Vec::new(),
        }
    }

    /// Starts (`Some`) or ends a review, with a new generation like the
    /// app's view generation.
    pub fn set_review(&mut self, review: Option<sh_review::Review>) {
        self.review = review;
        self.generation += 1;
    }

    pub fn frame(&mut self, ui: &mut egui::Ui) {
        let (schema, doc) = match &self.review {
            Some(r) => (&r.scene().schema, &r.scene().doc),
            None => (&self.schema, &self.doc),
        };
        let out = self.canvas.ui(
            ui,
            CanvasInput {
                schema,
                doc,
                generation: self.generation,
                metrics: &ApproxMetrics,
                palette: self.palette,
                highlight: None,
                preview: self.preview.as_ref(),
                not_executed: false,
                read_only: self.read_only,
                scroll_zooms: false,
                minimap: self.minimap,
                markers: None,
                mode: self.mode,
                marked: self.marked.as_ref(),
                outside: self.outside.as_ref(),
                avoidable: self.avoidable.as_ref(),
                changes: None,
                review: self.review.as_ref(),
            },
        );
        for c in out.commands {
            self.history.apply(c.clone(), &mut self.doc);
            self.generation += 1;
            self.commands.push(c);
        }
        self.actions.extend(out.actions);
        let opened = ui.ctx().output(|o| {
            o.commands
                .iter()
                .filter_map(|c| match c {
                    egui::OutputCommand::OpenUrl(u) => Some(u.url.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
        self.opened.extend(opened);
    }
}

pub fn harness(f: Fixture) -> Harness<'static, Fixture> {
    let mut h = Harness::builder()
        .with_size(egui::vec2(1000.0, 700.0))
        .with_context_setup(schemahouse::app::fonts::install)
        .build_ui_state(|ui, f: &mut Fixture| f.frame(ui), f);
    h.run_steps(3);
    h
}

/// Screen position of diagram point `p`.
pub fn screen(h: &Harness<'_, Fixture>, p: Pos2) -> Pos2 {
    h.state().canvas.to_screen(p)
}

/// Center of a table's header in diagram coordinates.
pub fn header_center(h: &Harness<'_, Fixture>, name: &str) -> Pos2 {
    let g = h.state().canvas.geometry().expect("geometry");
    let r = g.table(&qn(name)).expect("table drawn").header_rect;
    Pos2::new((r.min.x + r.max.x) / 2.0, (r.min.y + r.max.y) / 2.0)
}

fn button(h: &Harness<'_, Fixture>, pos: Pos2, button: egui::PointerButton, mods: Modifiers) {
    h.event(egui::Event::PointerButton {
        pos,
        button,
        pressed: true,
        modifiers: mods,
    });
}

/// Clicks at diagram point `p` (optionally with modifiers held).
pub fn click(h: &mut Harness<'_, Fixture>, p: Pos2, mods: Modifiers) {
    let s = screen(h, p);
    h.event(egui::Event::ModifiersChanged(mods));
    h.hover_at(s);
    h.step();
    button(h, s, egui::PointerButton::Primary, mods);
    h.step();
    h.event(egui::Event::PointerButton {
        pos: s,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: mods,
    });
    h.step();
    h.event(egui::Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(2);
}

/// Right-clicks at diagram point `p`.
pub fn right_click(h: &mut Harness<'_, Fixture>, p: Pos2) {
    let s = screen(h, p);
    h.hover_at(s);
    h.step();
    button(h, s, egui::PointerButton::Secondary, Modifiers::NONE);
    h.step();
    h.event(egui::Event::PointerButton {
        pos: s,
        button: egui::PointerButton::Secondary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(3);
}

/// Drags from diagram point `from` by `delta` screen points, in steps.
pub fn drag(h: &mut Harness<'_, Fixture>, from: Pos2, delta: Vec2, mods: Modifiers) {
    let s = screen(h, from);
    h.event(egui::Event::ModifiersChanged(mods));
    h.hover_at(s);
    h.step();
    button(h, s, egui::PointerButton::Primary, mods);
    h.step();
    let steps = 8;
    for i in 1..=steps {
        h.hover_at(s + delta * (i as f32 / steps as f32));
        h.step();
    }
    h.event(egui::Event::PointerButton {
        pos: s + delta,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: mods,
    });
    h.step();
    h.event(egui::Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(3);
}
