//! Shared frame widgets (U6, R7, R9-R11): the registry-driven buttons, the
//! painted icons (no font glyphs), the house mark and the hairline used by
//! the top bar ([`super::top_bar`]), the message bar
//! ([`super::message_bar`]), the status bar ([`super::status_bar`]), the
//! floating canvas toolbar ([`super::canvas_toolbar`]), the welcome screen,
//! Settings and the side panels. [`show`] draws the top bar, the message
//! bar and the schema history bar.

use eframe::egui::{
    self, Color32, FontId, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, WidgetInfo,
    accesskit::Role, pos2, vec2,
};

use super::actions::UiAction;
use super::command_registry::{self, CommandId};
use super::fonts;
use super::shortcuts;
use super::state::AppState;
use super::theme::{self, Tokens};

/// Draws the top bar, the message bar and, under it, the schema history
/// bar (history A11) and the schema review bar (only with a workspace
/// open).
pub fn show(ui: &mut Ui, state: &AppState) -> Vec<UiAction> {
    let mut out = super::top_bar::show(ui, state);
    out.extend(super::message_bar::show(ui, state));
    out.extend(super::history::bar(ui, state));
    out.extend(super::review::bar(ui, state));
    out
}

/// The token set of the colour theme and mode on screen.
pub fn tokens(ui: &Ui, state: &AppState) -> &'static Tokens {
    theme::tokens(state.prefs.color_theme, ui.visuals().dark_mode)
}

/// A plain egui button for a registry command: its title, enabled state,
/// disabled reason and shortcut come from the registry, so menus and the
/// palette never disagree. Used in menus.
pub fn command_button(ui: &mut Ui, state: &AppState, id: CommandId, out: &mut Vec<UiAction>) {
    let cmd = command_registry::command(id);
    let reason = cmd.disabled_reason(state);
    let mut button = egui::Button::new(cmd.title(state));
    if let Some(sc) = cmd.shortcut() {
        button = button.shortcut_text(shortcuts::label(ui.ctx(), &sc));
    }
    let mut resp = ui.add_enabled(reason.is_none(), button);
    if let Some(r) = &reason {
        resp = resp.on_disabled_hover_text(r.as_str());
    }
    if resp.clicked() {
        out.extend(cmd.action(state));
        ui.close();
    }
}

/// How a painted frame button looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// No fill until hovered (toolbar icons, secondary actions).
    Ghost,
    /// Card fill with a hairline border.
    Outline,
    /// Accent fill (the one primary action per bar).
    Primary,
}

/// A painted button of the window frame.
pub struct FrameButton<'a> {
    /// Accessible label (and the text, unless `text` is set).
    pub label: &'a str,
    /// Visible text; `None` with an icon = icon-only.
    pub text: Option<&'a str>,
    pub icon: Option<Icon>,
    pub look: Look,
    /// Shown as pressed (current tool, open panel).
    pub pressed: bool,
    pub height: f32,
    /// Minimum width (icon-only buttons are square at `height`).
    pub min_width: f32,
    pub font: FontId,
}

impl<'a> FrameButton<'a> {
    /// A square icon-only button.
    pub fn icon(label: &'a str, icon: Icon, size: f32) -> Self {
        FrameButton {
            label,
            text: None,
            icon: Some(icon),
            look: Look::Ghost,
            pressed: false,
            height: size,
            min_width: size,
            font: fonts::medium(fonts::BUTTON_SIZE),
        }
    }

    /// A text button (with an optional leading icon).
    pub fn text(label: &'a str, icon: Option<Icon>, look: Look) -> Self {
        FrameButton {
            label,
            text: Some(label),
            icon,
            look,
            pressed: false,
            height: 30.0,
            min_width: 0.0,
            font: if look == Look::Primary {
                fonts::semibold(fonts::BUTTON_SIZE)
            } else {
                fonts::medium(fonts::BUTTON_SIZE)
            },
        }
    }

    pub fn pressed(mut self, pressed: bool) -> Self {
        self.pressed = pressed;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    /// Draws the button. Disabled when `ui` is disabled (wrap it in
    /// `add_enabled_ui`), so `on_disabled_hover_text` works.
    pub fn show(self, ui: &mut Ui, t: &Tokens) -> Response {
        let enabled = ui.is_enabled();
        let galley = self.text.map(|s| {
            ui.painter()
                .layout_no_wrap(s.to_string(), self.font.clone(), t.text)
        });
        let pad = if galley.is_some() { 12.0 } else { 0.0 };
        let icon_w = if self.icon.is_some() { 16.0 } else { 0.0 };
        let gap = if self.icon.is_some() && galley.is_some() {
            6.0
        } else {
            0.0
        };
        let text_w = galley.as_ref().map_or(0.0, |g| g.size().x);
        let width = (pad * 2.0 + icon_w + gap + text_w).max(self.min_width);
        let (rect, resp) = ui.allocate_exact_size(vec2(width, self.height), Sense::click());
        let label = self.label.to_string();
        let pressed = self.pressed;
        resp.widget_info(|| {
            let mut info = WidgetInfo::labeled(Role::Button, enabled, &label);
            if pressed {
                info.selected = Some(true);
            }
            info
        });
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            let hot = enabled && (resp.hovered() || resp.has_focus());
            let (fill, ink, stroke) = match self.look {
                Look::Primary => {
                    let fill = if !enabled {
                        t.accent.gamma_multiply(0.45)
                    } else if hot {
                        theme::over(t.accent, Color32::from_black_alpha(28))
                    } else {
                        t.accent
                    };
                    (fill, t.accent_ink, Stroke::NONE)
                }
                Look::Outline => {
                    let fill = if self.pressed {
                        theme::over(t.cards, t.soft)
                    } else if hot {
                        t.cards.lerp_to_gamma(t.text, 0.05)
                    } else {
                        t.cards
                    };
                    let border = if self.pressed { t.accent } else { t.lines };
                    let ink = if self.pressed { t.accent } else { t.text };
                    (fill, ink, Stroke::new(1.0, border))
                }
                Look::Ghost => {
                    let fill = if self.pressed {
                        theme::over(t.cards, t.soft)
                    } else if hot {
                        t.text.gamma_multiply(0.08)
                    } else {
                        Color32::TRANSPARENT
                    };
                    let ink = if self.pressed {
                        t.accent
                    } else if hot {
                        t.text
                    } else {
                        t.muted
                    };
                    (fill, ink, Stroke::NONE)
                }
            };
            let ink = if enabled {
                ink
            } else {
                ink.gamma_multiply(0.45)
            };
            p.rect(rect, theme::WIDGET_RADIUS, fill, stroke, StrokeKind::Inside);
            if resp.has_focus() {
                paint_focus_ring(p, rect, theme::WIDGET_RADIUS + 2, t);
            }
            let content_w = icon_w + gap + text_w;
            let mut x = rect.center().x - content_w / 2.0;
            if let Some(icon) = self.icon {
                let r = Rect::from_min_size(pos2(x, rect.center().y - 8.0), vec2(16.0, 16.0));
                paint_icon(p, icon, r, ink);
                x += icon_w + gap;
            }
            if let Some(g) = galley {
                let pos = pos2(x, rect.center().y - g.size().y / 2.0);
                p.galley_with_override_text_color(pos, g, ink);
            }
        }
        resp
    }
}

/// A [`FrameButton`] for a registry command: label from the registry
/// title, disabled with the registry's reason as hover text, the shortcut
/// as hover text. Returns the command's action when clicked.
pub fn registry_button(
    ui: &mut Ui,
    state: &AppState,
    t: &Tokens,
    id: CommandId,
    make: impl FnOnce(&str) -> FrameButton<'_>,
) -> Option<UiAction> {
    let cmd = command_registry::command(id);
    let reason = cmd.disabled_reason(state);
    let title = cmd.title(state);
    let resp = ui
        .add_enabled_ui(reason.is_none(), |ui| make(&title).show(ui, t))
        .inner;
    let hover = match cmd.shortcut() {
        Some(sc) => format!("{} ({})", cmd.detail, shortcuts::label(ui.ctx(), &sc)),
        None => cmd.detail.to_string(),
    };
    let resp = match &reason {
        Some(r) => resp.on_disabled_hover_text(r.as_str()),
        None => resp.on_hover_text(hover),
    };
    if resp.clicked() {
        cmd.action(state)
    } else {
        None
    }
}

/// The painted icons of the frame (16-unit designs from `Main.dc.html`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    House,
    Search,
    Chat,
    Download,
    More,
    Close,
    Pointer,
    Hand,
    Minus,
    Plus,
    Fit,
    Arrange,
    Undo,
    Redo,
    Note,
    /// Icon rail (U7): the Tables tab.
    Table,
    /// Icon rail: the Relationships tab.
    Relationship,
    /// Icon rail: the Migrations tab; also a migration file link.
    File,
    /// Icon rail: Settings.
    Gear,
    /// Welcome screen: "Open a project folder".
    Folder,
    /// Welcome screen: "Paste SQL".
    Clipboard,
    /// The git chip's branch mark: three commits and a merge curve.
    Branch,
    /// Icon rail: the Checks tab (a checklist).
    Checks,
    /// Icon rail: the Viewpoints tab (a viewfinder around a table).
    Viewpoints,
    /// Canvas toolbar: "Show only tables with findings" (a funnel).
    Filter,
    /// Canvas toolbar: "Show finding markers" (a badge with a mark).
    Marker,
    /// Migrations tab: "Open at this step" (a clock face).
    History,
}

/// Paints `icon` into the square `r` with `color`.
pub fn paint_icon(p: &egui::Painter, icon: Icon, r: Rect, color: Color32) {
    let s = r.width() / 16.0;
    paint_icon_with_width(p, icon, r, color, 1.6 * s.max(0.8));
}

/// [`paint_icon`] with an explicit stroke width.
pub fn paint_icon_with_width(p: &egui::Painter, icon: Icon, r: Rect, color: Color32, width: f32) {
    let s = r.width() / 16.0;
    let at = |x: f32, y: f32| r.min + vec2(x, y) * s;
    let stroke = Stroke::new(width, color);
    let line =
        |pts: &[(f32, f32)]| Shape::line(pts.iter().map(|&(x, y)| at(x, y)).collect(), stroke);
    let closed = |pts: &[(f32, f32)]| {
        Shape::closed_line(pts.iter().map(|&(x, y)| at(x, y)).collect(), stroke)
    };
    match icon {
        Icon::House => paint_house_mark(p, r, color, width),
        Icon::Search => {
            p.circle_stroke(at(7.0, 7.0), 4.5 * s, stroke);
            p.add(line(&[(10.5, 10.5), (13.5, 13.5)]));
        }
        Icon::Chat => {
            p.add(closed(&[
                (2.5, 3.5),
                (13.5, 3.5),
                (13.5, 10.5),
                (7.5, 10.5),
                (4.5, 13.0),
                (4.5, 10.5),
                (2.5, 10.5),
            ]));
        }
        Icon::Download => {
            p.add(line(&[(8.0, 2.5), (8.0, 10.5)]));
            p.add(line(&[(4.5, 7.0), (8.0, 10.5), (11.5, 7.0)]));
            p.add(line(&[(3.0, 13.0), (13.0, 13.0)]));
        }
        Icon::More => {
            for x in [4.0, 8.0, 12.0] {
                p.circle_filled(at(x, 8.0), 1.3 * s, color);
            }
        }
        Icon::Close => {
            p.add(line(&[(4.0, 4.0), (12.0, 12.0)]));
            p.add(line(&[(12.0, 4.0), (4.0, 12.0)]));
        }
        Icon::Pointer => {
            p.add(closed(&[
                (4.0, 2.5),
                (12.0, 8.0),
                (8.2, 8.7),
                (10.5, 13.0),
                (8.9, 13.8),
                (6.7, 9.5),
                (4.0, 12.0),
            ]));
        }
        Icon::Hand => {
            p.add(line(&[(5.5, 9.0), (5.5, 4.2)]));
            p.add(line(&[(7.5, 7.5), (7.5, 3.2)]));
            p.add(line(&[(9.5, 7.5), (9.5, 4.2)]));
            p.add(line(&[
                (11.5, 7.5),
                (11.5, 5.2),
                (11.5, 9.0),
                (10.9, 11.6),
                (9.0, 13.3),
                (7.0, 13.5),
                (5.2, 12.6),
                (2.8, 9.3),
                (3.6, 8.2),
                (5.5, 9.0),
            ]));
        }
        Icon::Minus => {
            p.add(line(&[(3.5, 8.0), (12.5, 8.0)]));
        }
        Icon::Plus => {
            p.add(line(&[(3.5, 8.0), (12.5, 8.0)]));
            p.add(line(&[(8.0, 3.5), (8.0, 12.5)]));
        }
        Icon::Fit => {
            p.add(line(&[(2.5, 6.0), (2.5, 2.5), (6.0, 2.5)]));
            p.add(line(&[(10.0, 2.5), (13.5, 2.5), (13.5, 6.0)]));
            p.add(line(&[(13.5, 10.0), (13.5, 13.5), (10.0, 13.5)]));
            p.add(line(&[(6.0, 13.5), (2.5, 13.5), (2.5, 10.0)]));
        }
        Icon::Arrange => {
            for (x, y) in [(2.0, 2.5), (9.0, 2.5), (5.5, 9.5)] {
                p.rect_stroke(
                    Rect::from_min_max(at(x, y), at(x + 5.0, y + 4.0)),
                    s,
                    stroke,
                    StrokeKind::Middle,
                );
            }
        }
        Icon::Undo | Icon::Redo => {
            let flip = |x: f32| if icon == Icon::Redo { 16.0 - x } else { x };
            p.add(line(&[
                (flip(5.5), 4.0),
                (flip(2.5), 7.0),
                (flip(5.5), 10.0),
            ]));
            // "h7 a3.5 3.5 0 0 1 0 7 H8": along the top, round the right
            // half circle, back to the left.
            let mut pts = vec![(flip(2.5), 7.0), (flip(9.5), 7.0)];
            for i in 1..=8 {
                let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / 8.0;
                pts.push((flip(9.5 + 3.5 * a.cos()), 10.5 + 3.5 * a.sin()));
            }
            pts.push((flip(8.0), 14.0));
            p.add(line(&pts));
        }
        Icon::Note => {
            p.add(closed(&[
                (3.0, 2.5),
                (13.0, 2.5),
                (13.0, 10.0),
                (9.5, 13.5),
                (3.0, 13.5),
            ]));
            p.add(line(&[(9.5, 13.5), (9.5, 10.0), (13.0, 10.0)]));
        }
        Icon::Table => {
            p.rect_stroke(
                Rect::from_min_max(at(2.5, 3.0), at(13.5, 13.0)),
                1.5 * s,
                stroke,
                StrokeKind::Middle,
            );
            p.add(line(&[(2.5, 6.5), (13.5, 6.5)]));
            p.add(line(&[(6.5, 6.5), (6.5, 13.0)]));
        }
        Icon::Relationship => {
            for (x, y) in [(1.5, 2.5), (9.5, 9.5)] {
                p.rect_stroke(
                    Rect::from_min_max(at(x, y), at(x + 5.0, y + 4.0)),
                    s,
                    stroke,
                    StrokeKind::Middle,
                );
            }
            p.add(line(&[(6.5, 4.5), (9.0, 4.5), (9.0, 11.5), (9.5, 11.5)]));
        }
        Icon::File => {
            p.add(closed(&[
                (4.0, 2.5),
                (9.5, 2.5),
                (12.0, 5.0),
                (12.0, 13.5),
                (4.0, 13.5),
            ]));
            p.add(line(&[(6.0, 8.0), (10.0, 8.0)]));
            p.add(line(&[(6.0, 10.5), (10.0, 10.5)]));
        }
        Icon::Gear => {
            p.circle_stroke(at(8.0, 8.0), 2.2 * s, stroke);
            for (a, b) in [
                ((8.0, 1.8), (8.0, 3.6)),
                ((8.0, 12.4), (8.0, 14.2)),
                ((1.8, 8.0), (3.6, 8.0)),
                ((12.4, 8.0), (14.2, 8.0)),
                ((3.6, 3.6), (4.9, 4.9)),
                ((11.1, 11.1), (12.4, 12.4)),
                ((3.6, 12.4), (4.9, 11.1)),
                ((11.1, 4.9), (12.4, 3.6)),
            ] {
                p.add(line(&[a, b]));
            }
        }
        Icon::Folder => {
            p.add(closed(&[
                (1.5, 3.5),
                (6.5, 3.5),
                (8.0, 5.5),
                (14.5, 5.5),
                (14.5, 12.5),
                (1.5, 12.5),
            ]));
        }
        Icon::Clipboard => {
            p.rect_stroke(
                Rect::from_min_max(at(3.5, 2.5), at(12.5, 14.0)),
                1.5 * s,
                stroke,
                StrokeKind::Middle,
            );
            p.rect_filled(Rect::from_min_max(at(6.0, 1.8), at(10.0, 4.5)), 1.0, color);
            p.line_segment([at(6.0, 8.0), at(10.0, 8.0)], stroke);
            p.line_segment([at(6.0, 10.5), at(10.0, 10.5)], stroke);
        }
        Icon::Checks => {
            for y in [4.0, 8.5, 13.0] {
                p.add(line(&[(2.0, y - 0.5), (3.5, y + 1.0), (6.0, y - 1.5)]));
                p.line_segment([at(8.5, y), at(14.0, y)], stroke);
            }
        }
        Icon::Viewpoints => {
            for pts in [
                [(2.0, 5.0), (2.0, 2.0), (5.0, 2.0)],
                [(11.0, 2.0), (14.0, 2.0), (14.0, 5.0)],
                [(14.0, 11.0), (14.0, 14.0), (11.0, 14.0)],
                [(5.0, 14.0), (2.0, 14.0), (2.0, 11.0)],
            ] {
                p.add(line(&pts));
            }
            p.rect_stroke(
                Rect::from_min_max(at(5.5, 5.5), at(10.5, 10.5)),
                s,
                stroke,
                StrokeKind::Middle,
            );
        }
        Icon::Filter => {
            p.add(closed(&[
                (2.5, 3.0),
                (13.5, 3.0),
                (9.5, 8.0),
                (9.5, 13.0),
                (6.5, 11.5),
                (6.5, 8.0),
            ]));
        }
        Icon::History => {
            p.circle_stroke(at(8.0, 8.0), 5.5 * s, stroke);
            p.add(line(&[(8.0, 4.8), (8.0, 8.0), (10.6, 9.6)]));
        }
        Icon::Marker => {
            p.circle_stroke(at(8.0, 8.0), 5.5 * s, stroke);
            p.line_segment([at(8.0, 5.0), at(8.0, 8.5)], stroke);
            p.circle_filled(at(8.0, 11.0), 0.9 * s.max(0.8), color);
        }
        Icon::Branch => {
            for (x, y) in [(4.0, 4.0), (4.0, 12.0), (12.0, 6.0)] {
                p.circle_stroke(at(x, y), 1.6 * s, stroke);
            }
            p.line_segment([at(4.0, 5.6), at(4.0, 10.4)], stroke);
            // "M12 7.6 c0 2 -2 2.4 -6.4 3.6": a cubic from (12, 7.6) to (5.6, 11.2).
            let (p0, p1, p2, p3) = ((12.0, 7.6), (12.0, 9.6), (10.0, 10.0), (5.6, 11.2));
            let pts = (0..=12)
                .map(|i| {
                    let u = i as f32 / 12.0;
                    let v = 1.0 - u;
                    let x = v * v * v * p0.0
                        + 3.0 * v * v * u * p1.0
                        + 3.0 * v * u * u * p2.0
                        + u * u * u * p3.0;
                    let y = v * v * v * p0.1
                        + 3.0 * v * v * u * p1.1
                        + 3.0 * v * u * u * p2.1
                        + u * u * u * p3.1;
                    at(x, y)
                })
                .collect();
            p.add(Shape::line(pts, stroke));
        }
    }
}

/// The SchemaHouse mark: a house outline with two floor lines (20-unit
/// design scaled into `r`), drawn with a `width` stroke.
pub fn paint_house_mark(p: &egui::Painter, r: Rect, color: Color32, width: f32) {
    let s = r.width() / 20.0;
    let at = |x: f32, y: f32| r.min + vec2(x, y) * s;
    let stroke = Stroke::new(width, color);
    p.add(Shape::closed_line(
        vec![
            at(3.0, 9.5),
            at(10.0, 3.0),
            at(17.0, 9.5),
            at(17.0, 17.0),
            at(3.0, 17.0),
        ],
        stroke,
    ));
    p.line_segment([at(6.5, 11.5), at(13.5, 11.5)], stroke);
    p.line_segment([at(6.5, 14.0), at(13.5, 14.0)], stroke);
}

/// A removable chip: `name` with a close icon, `label` as its accessible
/// label and hover text (exclusions, avoided tables).
pub fn chip(ui: &mut Ui, t: &Tokens, name: &str, label: &str) -> Response {
    let chip = FrameButton {
        text: Some(name),
        ..FrameButton::text(label, Some(Icon::Close), Look::Outline).height(24.0)
    };
    chip.show(ui, t).on_hover_text(label)
}

/// `resp` with `reason` as its disabled hover text, if any.
pub fn with_disabled_reason(resp: Response, reason: Option<&str>) -> Response {
    match reason {
        Some(r) => resp.on_disabled_hover_text(r),
        None => resp,
    }
}

/// A hairline across the available width (allocates a 1 px row).
pub fn hairline(ui: &mut Ui, t: &Tokens) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter()
        .hline(r.x_range(), r.center().y, Stroke::new(1.0, t.lines));
}

/// A coloured status dot (build chip, message bar, Docker chip).
pub fn paint_dot(p: &egui::Painter, center: egui::Pos2, color: Color32) {
    p.circle_filled(center, 3.5, color);
}

/// The keyboard-focus ring of a custom-painted button: 2 units outside
/// `rect`, in the accent colour.
pub fn paint_focus_ring(p: &egui::Painter, rect: Rect, corner_radius: u8, t: &Tokens) {
    p.rect_stroke(
        rect.expand(2.0),
        corner_radius,
        Stroke::new(2.0, t.accent),
        StrokeKind::Outside,
    );
}

/// The thin vertical separator of the floating toolbar.
pub fn vertical_separator(ui: &mut Ui, t: &Tokens, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, height), Sense::hover());
    ui.painter().line_segment(
        [
            pos2(rect.center().x, rect.center().y - 9.0),
            pos2(rect.center().x, rect.center().y + 9.0),
        ],
        Stroke::new(1.0, t.lines),
    );
}
