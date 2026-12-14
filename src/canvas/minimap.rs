//! Minimap: a small overview in the canvas's bottom-right corner with the
//! current viewport; clicking or dragging in it pans the view.

use eframe::egui;
use egui::{CornerRadius, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2};
use sh_geometry::DiagramGeometry;
use sh_model::DiagramDoc;

use super::areas::{area_rect, note_rect};
use super::render::{Palette, TableColors, parse_color, to_egui};

/// Minimap size in screen points.
pub const MINIMAP_SIZE: Vec2 = Vec2::new(200.0, 140.0);
/// Distance from the canvas's bottom-right corner.
pub const MINIMAP_MARGIN: f32 = 12.0;

/// Maps diagram coordinates into the minimap rectangle (uniform scale,
/// centered).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinimapTransform {
    pub world: Rect,
    pub map: Rect,
    pub scale: f32,
    pub offset: Vec2,
}

impl MinimapTransform {
    pub fn new(world: Rect, map: Rect) -> Self {
        let inner = map.shrink(6.0);
        let ws = world.size().max(Vec2::splat(1.0));
        let scale = (inner.width() / ws.x).min(inner.height() / ws.y);
        let used = ws * scale;
        let offset =
            inner.min.to_vec2() + (inner.size() - used) / 2.0 - world.min.to_vec2() * scale;
        MinimapTransform {
            world,
            map,
            scale,
            offset,
        }
    }

    pub fn to_map(&self, p: Pos2) -> Pos2 {
        Pos2::new(p.x * self.scale, p.y * self.scale) + self.offset
    }

    pub fn rect_to_map(&self, r: Rect) -> Rect {
        Rect::from_min_max(self.to_map(r.min), self.to_map(r.max))
    }

    pub fn to_world(&self, p: Pos2) -> Pos2 {
        let v = (p - self.offset) / self.scale;
        Pos2::new(v.x, v.y)
    }
}

/// Where the minimap goes inside the canvas rect `outer`.
pub fn minimap_rect(outer: Rect) -> Rect {
    Rect::from_min_size(
        outer.right_bottom() - MINIMAP_SIZE - Vec2::splat(MINIMAP_MARGIN),
        MINIMAP_SIZE,
    )
}

/// What the minimap draws, with the revisions its cache is keyed on.
pub struct MinimapScene<'a> {
    pub geom: &'a DiagramGeometry,
    pub doc: &'a DiagramDoc,
    /// The diagram-space rect shown on the canvas.
    pub view: Rect,
    pub palette: &'a Palette,
    /// Header colours per table index (the stripe colour is drawn).
    pub table_colors: &'a [TableColors],
    /// The document generation (areas and notes).
    pub generation: u64,
    /// Changes whenever table geometry changes (rebuild or drag).
    pub geometry_revision: u64,
}

/// Shapes the minimap drew last frame, reused while the document, the
/// geometry, the minimap transform and the theme are unchanged (the
/// minimap paints every table, R14).
#[derive(Default)]
pub struct MinimapCache {
    extent: Option<Extent>,
    shapes: Option<ShapeKey>,
    content: Vec<Shape>,
}

/// The content extent for one (generation, geometry revision).
#[derive(Clone, Copy)]
struct Extent {
    revision: (u64, u64),
    tables: Option<Rect>,
    /// Areas and notes.
    annotations: Option<Rect>,
}

#[derive(PartialEq)]
struct ShapeKey {
    generation: u64,
    geometry_revision: u64,
    tf: MinimapTransform,
    /// [`Palette::key`]: theme id and dark mode.
    theme: (&'static str, bool),
}

impl MinimapCache {
    /// The theme key of the cached shapes (tests).
    #[cfg(test)]
    pub(super) fn shape_theme(&self) -> Option<(&'static str, bool)> {
        self.shapes.as_ref().map(|k| k.theme)
    }

    /// The diagram extent the minimap shows: content plus the current view,
    /// with the content extent cached per revision.
    fn world_rect(&mut self, scene: &MinimapScene<'_>) -> Rect {
        let rev = (scene.generation, scene.geometry_revision);
        let extent = match self.extent {
            Some(e) if e.revision == rev => e,
            _ => {
                let tables = scene.geom.bounds().map(to_egui);
                let annotations = scene
                    .doc
                    .areas
                    .values()
                    .map(area_rect)
                    .chain(scene.doc.notes.values().map(note_rect))
                    .reduce(|a, b| a.union(b));
                let e = Extent {
                    revision: rev,
                    tables,
                    annotations,
                };
                self.extent = Some(e);
                e
            }
        };
        let view = scene.view;
        let mut r = extent.tables.unwrap_or(view);
        if let Some(a) = extent.annotations {
            r = r.union(a);
        }
        if view.is_finite() && view.is_positive() {
            r = r.union(view);
        }
        r.expand(40.0)
    }

    /// Areas, notes and tables in minimap coordinates.
    fn content(&mut self, scene: &MinimapScene<'_>, tf: MinimapTransform) -> &[Shape] {
        let key = ShapeKey {
            generation: scene.generation,
            geometry_revision: scene.geometry_revision,
            tf,
            theme: scene.palette.key(),
        };
        if self.shapes.as_ref() != Some(&key) {
            let palette = scene.palette;
            self.content.clear();
            for a in scene.doc.areas.values() {
                let c = a
                    .color
                    .as_deref()
                    .and_then(parse_color)
                    .unwrap_or(palette.area_default);
                self.content.push(Shape::rect_filled(
                    tf.rect_to_map(area_rect(a)),
                    1.0,
                    c.gamma_multiply(0.25),
                ));
            }
            for n in scene.doc.notes.values() {
                self.content.push(Shape::rect_filled(
                    tf.rect_to_map(note_rect(n)),
                    0.0,
                    palette.note_border,
                ));
            }
            for (i, t) in scene.geom.tables.iter().enumerate() {
                let c = scene
                    .table_colors
                    .get(i)
                    .map_or(palette.minimap_table, |c| c.stripe);
                self.content
                    .push(Shape::rect_filled(tf.rect_to_map(to_egui(t.rect)), 0.0, c));
            }
            self.shapes = Some(key);
        }
        &self.content
    }
}

/// Draws the minimap over the canvas (own layer, above the scene) and
/// returns the diagram point to center the view on when the user clicked
/// or dragged inside it.
pub fn show(
    ctx: &egui::Context,
    outer: Rect,
    scene: &MinimapScene<'_>,
    cache: &mut MinimapCache,
) -> Option<Pos2> {
    let map = minimap_rect(outer);
    if !outer.contains_rect(map) {
        return None;
    }
    let palette = scene.palette;
    let view = scene.view;
    let world = cache.world_rect(scene);
    let tf = MinimapTransform::new(world, map);
    let mut target = None;
    egui::Area::new(egui::Id::unique("sh-canvas-minimap"))
        .fixed_pos(map.min)
        .order(egui::Order::Middle)
        .constrain(false)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(MINIMAP_SIZE, Sense::click_and_drag());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, CornerRadius::same(6), palette.minimap_fill);
            painter.rect_stroke(
                rect,
                CornerRadius::same(6),
                Stroke::new(1.0, palette.border),
                StrokeKind::Inside,
            );
            painter.extend(cache.content(scene, tf).iter().cloned());
            if view.is_finite() {
                let v = tf.rect_to_map(view).intersect(rect);
                painter.rect_filled(v, 2.0, palette.minimap_view.gamma_multiply(0.12));
                painter.rect_stroke(
                    v,
                    2.0,
                    Stroke::new(1.5, palette.minimap_view),
                    StrokeKind::Inside,
                );
            }
            if (resp.clicked() || resp.dragged())
                && let Some(p) = resp.interact_pointer_pos()
            {
                target = Some(tf.to_world(p));
            }
        });
    target
}
