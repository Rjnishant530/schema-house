//! The floating canvas toolbar (R10, KTD11): select, pan, zoom out, zoom
//! level (click = 100 %), zoom in, fit, arrange, undo, redo, add note, and
//! the schema-check toggles "Show only tables with findings" and "Show
//! finding markers" (schema-lint R9, R11), anchored bottom-centre of the
//! canvas. It slides left of the minimap
//! (bottom-right) when they would overlap, and above it when the canvas is
//! too narrow for both side by side. Icons are painted shapes.

use eframe::egui::{
    self, Frame, Margin, Order, Rect, Sense, Stroke, Ui, Vec2, WidgetInfo, accesskit::Role, pos2,
    vec2,
};

use super::actions::UiAction;
use super::command_registry::CommandId;
use super::fonts;
use super::state::{AppState, CanvasTool};
use super::status_bar::zoom_percent;
use super::theme::{self, Tokens};
use super::toolbar::{FrameButton, Icon, registry_button, tokens, vertical_separator};

/// Side of the square icon buttons.
pub const BUTTON: f32 = 32.0;
/// Button side when the canvas is too narrow for [`BUTTON`] (an inspector
/// and the sidebar open at the minimum window size).
pub const COMPACT_BUTTON: f32 = 28.0;
/// Button side when the canvas is too narrow for [`COMPACT_BUTTON`] (the
/// narrowest canvas the Ask AI panel leaves).
pub const TIGHT_BUTTON: f32 = 22.0;
/// Width of the zoom-level button.
pub const ZOOM_LABEL_WIDTH: f32 = 52.0;
/// Gap between items.
pub const GAP: f32 = 2.0;
/// Inner padding of the toolbar frame.
pub const PADDING: f32 = 4.0;
/// Distance from the canvas edge (and from the minimap).
pub const MARGIN: f32 = 16.0;
/// Tooltip of the zoom-level button.
pub const RESET_ZOOM_HINT: &str = "Zoom to 100%";

/// Width of one separator (see [`vertical_separator`]).
const SEPARATOR: f32 = 9.0;
const ICON_BUTTONS: f32 = 11.0;
const SEPARATORS: f32 = 5.0;
/// Items in a row: icon buttons, the zoom label and the separators.
const ITEMS: f32 = ICON_BUTTONS + 1.0 + SEPARATORS;

/// The toolbar's outer size (frame stroke included) with `button`-sized
/// buttons.
pub fn size(button: f32) -> Vec2 {
    let content =
        ICON_BUTTONS * button + ZOOM_LABEL_WIDTH + SEPARATORS * SEPARATOR + (ITEMS - 1.0) * GAP;
    vec2(content + 2.0 * PADDING + 2.0, button + 2.0 * PADDING + 2.0)
}

/// The largest button size that fits `canvas`.
pub fn button_size(canvas: Rect) -> f32 {
    [BUTTON, COMPACT_BUTTON]
        .into_iter()
        .find(|&b| size(b).x + MARGIN <= canvas.width())
        .unwrap_or(TIGHT_BUTTON)
}

/// Where the toolbar goes in `canvas`: bottom-centre, moved left of the
/// `minimap` when they would overlap, or above it when there is no room.
pub fn placement(canvas: Rect, minimap: Option<Rect>) -> Rect {
    let size = size(button_size(canvas));
    let bottom = canvas.bottom() - MARGIN;
    let mut r = Rect::from_min_size(
        pos2(canvas.center().x - size.x / 2.0, bottom - size.y),
        size,
    );
    if let Some(m) = minimap
        && r.intersects(m.expand(MARGIN / 2.0))
    {
        let left = m.left() - MARGIN / 2.0 - size.x;
        if left >= canvas.left() + MARGIN / 2.0 {
            r = r.translate(vec2(left - r.left(), 0.0));
        } else {
            r = Rect::from_min_size(pos2(r.left(), m.top() - MARGIN / 2.0 - size.y), size);
        }
    }
    let min_left = canvas.left() + MARGIN / 2.0;
    if r.left() < min_left {
        r = r.translate(vec2(min_left - r.left(), 0.0));
    }
    r
}

/// Draws the toolbar over `canvas`; returns its actions and its rect.
pub fn show(
    ctx: &egui::Context,
    canvas: Rect,
    minimap: Option<Rect>,
    state: &AppState,
    zoom: f32,
) -> (Vec<UiAction>, Rect) {
    let mut out = Vec::new();
    let at = placement(canvas, minimap);
    let button = button_size(canvas);
    let resp = egui::Area::new(egui::Id::unique("sh-canvas-toolbar"))
        .fixed_pos(at.min)
        .order(Order::Middle)
        .constrain(false)
        .show(ctx, |ui| {
            let t = tokens(ui, state);
            Frame::new()
                .fill(t.cards)
                .stroke(Stroke::new(1.0, t.lines))
                .corner_radius(theme::POPUP_RADIUS)
                .shadow(t.float_shadow)
                .inner_margin(Margin::same(PADDING as i8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = vec2(GAP, 0.0);
                        items(ui, state, t, zoom, button, &mut out);
                    });
                });
        });
    (out, resp.response.rect)
}

fn items(
    ui: &mut Ui,
    state: &AppState,
    t: &Tokens,
    zoom: f32,
    button: f32,
    out: &mut Vec<UiAction>,
) {
    let icon = |ui: &mut Ui, id: CommandId, icon: Icon, pressed: bool, out: &mut Vec<UiAction>| {
        out.extend(registry_button(ui, state, t, id, |l| {
            FrameButton::icon(l, icon, button).pressed(pressed)
        }));
    };
    let pan = state.canvas_tool == CanvasTool::Pan;
    icon(ui, CommandId::SelectTool, Icon::Pointer, !pan, out);
    icon(ui, CommandId::PanTool, Icon::Hand, pan, out);
    vertical_separator(ui, t, button);
    icon(ui, CommandId::ZoomOut, Icon::Minus, false, out);
    zoom_button(ui, state, t, zoom, button, out);
    icon(ui, CommandId::ZoomIn, Icon::Plus, false, out);
    vertical_separator(ui, t, button);
    icon(ui, CommandId::FitView, Icon::Fit, false, out);
    icon(ui, CommandId::ArrangeAll, Icon::Arrange, false, out);
    vertical_separator(ui, t, button);
    icon(ui, CommandId::Undo, Icon::Undo, false, out);
    icon(ui, CommandId::Redo, Icon::Redo, false, out);
    vertical_separator(ui, t, button);
    icon(ui, CommandId::AddNote, Icon::Note, false, out);
    vertical_separator(ui, t, button);
    icon(
        ui,
        CommandId::ToggleFindingsFilter,
        Icon::Filter,
        state.findings_filter,
        out,
    );
    icon(
        ui,
        CommandId::ToggleFindingMarkers,
        Icon::Marker,
        state.prefs.finding_markers,
        out,
    );
}

/// The zoom level ("100%"); a click zooms to 100 %. Its accessible label
/// is the percentage.
fn zoom_button(
    ui: &mut Ui,
    state: &AppState,
    t: &Tokens,
    zoom: f32,
    button: f32,
    out: &mut Vec<UiAction>,
) {
    let label = zoom_percent(zoom);
    let (rect, resp) = ui.allocate_exact_size(vec2(ZOOM_LABEL_WIDTH, button), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if resp.hovered() || resp.has_focus() {
            p.rect_filled(rect, theme::WIDGET_RADIUS, t.text.gamma_multiply(0.08));
        }
        p.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            &label,
            fonts::regular(12.0),
            t.text,
        );
    }
    if resp.on_hover_text(RESET_ZOOM_HINT).clicked()
        && let Some(a) = super::command_registry::command(CommandId::ResetZoom).action(state)
    {
        out.push(a);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::minimap::minimap_rect;

    fn canvas(w: f32) -> Rect {
        Rect::from_min_size(pos2(260.0, 52.0), vec2(w, 560.0))
    }

    #[test]
    fn centred_when_there_is_room() {
        let c = canvas(1400.0);
        let r = placement(c, Some(minimap_rect(c)));
        assert!((r.center().x - c.center().x).abs() < 0.5);
        assert!((r.bottom() - (c.bottom() - MARGIN)).abs() < 0.5);
        assert!(!r.intersects(minimap_rect(c)));
    }

    #[test]
    fn slides_left_of_the_minimap() {
        let c = canvas(764.0);
        let m = minimap_rect(c);
        let r = placement(c, Some(m));
        assert!(!r.intersects(m), "{r:?} {m:?}");
        assert!(c.contains_rect(r));
        assert_eq!(r.bottom(), c.bottom() - MARGIN);
    }

    #[test]
    fn goes_above_the_minimap_on_a_narrow_canvas() {
        let c = canvas(410.0);
        let m = minimap_rect(c);
        let r = placement(c, Some(m));
        assert!(!r.intersects(m), "{r:?} {m:?}");
        assert!(c.contains_rect(r), "{r:?} {c:?}");
        assert!(r.bottom() <= m.top());
        assert!(button_size(c) < BUTTON);
    }

    #[test]
    fn fits_the_narrowest_canvas_the_ask_ai_panel_leaves() {
        let c = canvas(crate::app::ai_panel::view::MIN_CANVAS_WIDTH);
        assert_eq!(button_size(c), TIGHT_BUTTON);
        let r = placement(c, Some(minimap_rect(c)));
        assert!(c.contains_rect(r), "{r:?} {c:?}");
    }

    #[test]
    fn without_a_minimap_it_stays_centred() {
        let c = canvas(764.0);
        let r = placement(c, None);
        assert!((r.center().x - c.center().x).abs() < 0.5);
    }
}
