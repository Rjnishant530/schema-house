//! Welcome screen (U10, R23): a two-column card on the canvas ground. Left:
//! the house mark, name and tagline, "Open a project folder" (with its
//! registry shortcut), "Paste SQL", the Docker status chip with Retry and
//! Install Docker, and Settings. Right: the recent projects with their
//! dialect, format and file count once the off-thread probe answered
//! ([`AppState::probe_recent_projects`]). The columns stack when the window
//! is narrow.
//!
//! The view never touches the filesystem: it reads `AppState` only and
//! returns [`UiAction`]s.

use std::path::Path;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Layout, Margin, Pos2, Rect, Response,
    RichText, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder, WidgetInfo, accesskit::Role, pos2,
    vec2,
};
use sh_engine::EngineStatus;
use sh_model::Dialect;

use super::actions::UiAction;
use super::command_registry::{self, CommandId};
use super::fonts;
use super::shortcuts;
use super::state::{AppState, DockerBadge, RecentInfo, plural};
use super::theme::{self, Tokens};
use super::toolbar::{Icon, paint_dot, paint_focus_ring, paint_house_mark, paint_icon_with_width};

/// Where to get Docker.
pub const DOCKER_INSTALL_URL: &str = "https://docs.docker.com/get-started/get-docker/";

/// The tagline under the name.
pub const TAGLINE: &str = "ER diagrams from your migrations, saved in your repo.";
/// The note under the Docker chip.
pub const NO_DOCKER_NOTE: &str = "SQLite projects and pasted SQL work without Docker.";

/// The card is never wider than this.
const CARD_MAX_WIDTH: f32 = 1040.0;
/// Left column width in the two-column layout.
const LEFT_WIDTH: f32 = 384.0;
/// The right column needs at least this much; below it the columns stack.
const RIGHT_MIN_WIDTH: f32 = 520.0;
/// Space between the window edge and the card.
const GUTTER: f32 = 24.0;
const PAD_Y: f32 = 48.0;
const CARD_RADIUS: u8 = 14;
/// Dot grid spacing of the ground (like the canvas).
const DOT_SPACING: f32 = 16.0;
const DOT_SIZE: f32 = 1.6;
const ROW_HEIGHT: f32 = 58.0;
/// Width of the "<Dialect> · <format> · N files" column in wide rows.
const KIND_WIDTH: f32 = 190.0;
const BUTTON_HEIGHT: f32 = 44.0;

pub fn show(ui: &mut Ui, state: &AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    // The probe runs off the UI thread, once per appearance of this screen.
    if state.recent_probe.needs_start() && !state.prefs.recent_projects.is_empty() {
        out.push(UiAction::ProbeRecentProjects);
    }
    let t = super::toolbar::tokens(ui, state);
    egui::CentralPanel::default()
        .frame(Frame::new().fill(t.canvas))
        .show(ui, |ui| {
            paint_dots(ui.painter(), ui.max_rect(), t.dot);
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| card(ui, state, t, &mut out));
        });
    out
}

/// The dot grid as one mesh (one shape however large the window).
fn paint_dots(painter: &egui::Painter, rect: Rect, color: Color32) {
    let mut mesh = egui::Mesh::default();
    let x0 = (rect.left() / DOT_SPACING).floor() * DOT_SPACING + DOT_SPACING / 2.0;
    let y0 = (rect.top() / DOT_SPACING).floor() * DOT_SPACING + DOT_SPACING / 2.0;
    let mut y = y0;
    while y < rect.bottom() {
        let mut x = x0;
        while x < rect.right() {
            mesh.add_colored_rect(
                Rect::from_center_size(pos2(x, y), egui::Vec2::splat(DOT_SIZE)),
                color,
            );
            x += DOT_SPACING;
        }
        y += DOT_SPACING;
    }
    painter.add(Shape::mesh(mesh));
}

/// The card: background shapes are reserved first and filled in once both
/// columns were laid out and their heights are known.
fn card(ui: &mut Ui, state: &AppState, t: &Tokens, out: &mut Vec<UiAction>) {
    let avail = ui.available_rect_before_wrap();
    let width = (avail.width() - 2.0 * GUTTER).clamp(280.0, CARD_MAX_WIDTH);
    let stacked = width < LEFT_WIDTH + RIGHT_MIN_WIDTH;
    let pad_x = if width < 520.0 { 24.0 } else { 44.0 };

    // Centre vertically with last frame's height.
    let height_id = egui::Id::unique("sh-welcome-card-height");
    let last_height: f32 = ui.ctx().data(|d| d.get_temp(height_id)).unwrap_or(560.0);
    let viewport = ui.clip_rect().height();
    let top = avail.top() + ((viewport - last_height) / 2.0).max(GUTTER);
    let origin = pos2(avail.center().x - width / 2.0, top);

    let painter = ui.painter().clone();
    let card_bg = painter.add(Shape::Noop);
    let left_bg = painter.add(Shape::Noop);
    let border = painter.add(Shape::Noop);

    let left_w = if stacked { width } else { LEFT_WIDTH };
    let left_h = column(ui, origin, left_w, pad_x, |ui| {
        left_column(ui, state, t, out)
    });
    let (right_origin, right_w) = if stacked {
        (origin + vec2(0.0, left_h), width)
    } else {
        (origin + vec2(left_w, 0.0), width - left_w)
    };
    let right_h = column(ui, right_origin, right_w, pad_x, |ui| {
        recent_column(ui, state, t, out)
    });
    let height = if stacked {
        left_h + right_h
    } else {
        left_h.max(right_h)
    };
    let rect = Rect::from_min_size(origin, vec2(width, height));

    painter.set(
        card_bg,
        Shape::Vec(vec![
            t.float_shadow.as_shape(rect, CARD_RADIUS).into(),
            Shape::rect_filled(rect, CARD_RADIUS, t.cards),
        ]),
    );
    let r = CARD_RADIUS;
    let (left_rect, left_radius) = if stacked {
        (
            Rect::from_min_size(origin, vec2(width, left_h)),
            CornerRadius {
                nw: r,
                ne: r,
                sw: 0,
                se: 0,
            },
        )
    } else {
        (
            Rect::from_min_size(origin, vec2(left_w, height)),
            CornerRadius {
                nw: r,
                ne: 0,
                sw: r,
                se: 0,
            },
        )
    };
    painter.set(
        left_bg,
        Shape::rect_filled(left_rect, left_radius, t.panels),
    );
    painter.set(
        border,
        Shape::rect_stroke(rect, r, Stroke::new(1.0, t.lines), StrokeKind::Outside),
    );

    if (height - last_height).abs() > 0.5 {
        ui.ctx().data_mut(|d| d.insert_temp(height_id, height));
        ui.ctx().request_repaint();
    }
    ui.advance_cursor_after_rect(Rect::from_min_max(
        avail.min,
        pos2(avail.right(), rect.bottom() + GUTTER),
    ));
}

/// Lays out one column at `origin` and returns its height with padding.
fn column(
    ui: &mut Ui,
    origin: Pos2,
    width: f32,
    pad_x: f32,
    contents: impl FnOnce(&mut Ui),
) -> f32 {
    let inner = Rect::from_min_size(
        origin + vec2(pad_x, PAD_Y),
        vec2((width - 2.0 * pad_x).max(80.0), f32::INFINITY),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_width(inner.width());
    contents(&mut child);
    child.min_rect().height() + 2.0 * PAD_Y
}

fn left_column(ui: &mut Ui, state: &AppState, t: &Tokens, out: &mut Vec<UiAction>) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let (mark, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
    // Stroke scaled with the size.
    paint_house_mark(ui.painter(), mark, t.accent, 1.5 * mark.width() / 20.0);
    ui.add_space(14.0);
    ui.label(
        RichText::new(super::APP_TITLE)
            .font(fonts::semibold(34.0))
            .color(t.text),
    );
    ui.add_space(14.0);
    ui.add(
        egui::Label::new(
            RichText::new(TAGLINE)
                .font(fonts::regular(16.0))
                .color(t.muted),
        )
        .wrap(),
    );
    ui.add_space(28.0);

    let open = command_registry::command(CommandId::Open);
    let shortcut = open.shortcut().map(|sc| shortcuts::label(ui.ctx(), &sc));
    if big_button(
        ui,
        Icon::Folder,
        "Open a project folder",
        shortcut.as_deref(),
        true,
        t,
    )
    .clicked()
        && let Some(a) = open.action(state)
    {
        out.push(a);
    }
    ui.add_space(8.0);
    if big_button(ui, Icon::Clipboard, "Paste SQL", None, false, t).clicked() {
        out.push(UiAction::ShowPasteSql);
    }
    ui.add_space(8.0);
    let dbml = command_registry::command(CommandId::OpenDbml);
    if big_button(ui, Icon::File, dbml.label, None, false, t).clicked()
        && let Some(a) = dbml.action(state)
    {
        out.push(a);
    }
    if let Some(b) = &state.busy {
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(b).color(t.muted));
        });
    }
    ui.add_space(28.0);

    ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
    ui.horizontal_wrapped(|ui| {
        docker_chip(ui, &state.docker, t);
        if state.docker.is_unavailable() {
            if ui.button("Retry").clicked() {
                out.push(UiAction::RetryDocker);
            }
            ui.hyperlink_to(
                RichText::new("Install Docker").color(t.accent),
                DOCKER_INSTALL_URL,
            );
        }
        let settings = command_registry::command(CommandId::Settings);
        let link = egui::Button::new(
            RichText::new(settings.label)
                .font(fonts::medium(13.0))
                .color(t.accent),
        )
        .frame(false);
        if ui.add(link).clicked()
            && let Some(a) = settings.action(state)
        {
            out.push(a);
        }
    });
    ui.add_space(2.0);
    ui.add(egui::Label::new(RichText::new(NO_DOCKER_NOTE).color(t.muted)).wrap());
}

/// "Docker is running" with a status dot; the detail is the tooltip.
fn docker_chip(ui: &mut Ui, docker: &DockerBadge, t: &Tokens) {
    let dot = match docker {
        DockerBadge::Checking => t.muted,
        DockerBadge::Known(EngineStatus::Ready { .. }) => t.good,
        DockerBadge::Known(EngineStatus::Error { .. }) => t.error,
        DockerBadge::Known(_) => t.warning,
    };
    let chip = Frame::new()
        .fill(t.cards)
        .stroke(Stroke::new(1.0, t.lines))
        .corner_radius(6)
        .inner_margin(Margin::symmetric(10, 5))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(7.0, 7.0), Sense::hover());
                paint_dot(ui.painter(), r.center(), dot);
                ui.label(RichText::new(docker.label()).color(t.muted));
            });
        })
        .response;
    if let Some(d) = docker.detail() {
        chip.on_hover_text(d);
    }
}

fn recent_column(ui: &mut Ui, state: &AppState, t: &Tokens, out: &mut Vec<UiAction>) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let recent = &state.prefs.recent_projects;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Recent projects")
                .font(fonts::semibold(16.0))
                .color(t.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let count = plural(recent.len(), "project", "projects");
            ui.label(RichText::new(count).color(t.muted));
        });
    });
    ui.add_space(14.0);
    if recent.is_empty() {
        ui.label(RichText::new("Projects you open appear here.").color(t.muted));
        return;
    }
    for path in recent {
        recent_row(ui, path, state.recent_probe.info(path), t, out);
        ui.add_space(2.0);
    }
}

/// One recent project: monogram, name, path, "<Dialect> · <format> · N
/// files" when the probe found them, and a remove button. Clicking the row
/// opens the project.
fn recent_row(
    ui: &mut Ui,
    path: &Path,
    info: Option<&RecentInfo>,
    t: &Tokens,
    out: &mut Vec<UiAction>,
) {
    let shown = path.display().to_string();
    let name = info.map(|i| i.name.clone()).unwrap_or_else(|| {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| shown.clone())
    });
    let (rect, row) =
        ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
    row.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), format!("Open {name}")));
    let row = row.on_hover_text(&shown);
    if ui.is_rect_visible(rect) {
        let fill = if row.hovered() || row.has_focus() {
            t.soft
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, 8, fill);
        if row.has_focus() {
            ui.painter()
                .rect_stroke(rect, 8, Stroke::new(1.5, t.accent), StrokeKind::Inside);
        }
    }

    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(rect.shrink2(vec2(12.0, 0.0)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.style_mut().interaction.selectable_labels = false;
    child.spacing_mut().item_spacing.x = 14.0;
    let (abbr, color) = monogram(info.and_then(|i| i.dialect), &name, t);
    let (m, _) = child.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
    let p = child.painter();
    p.rect_filled(m, 8, theme::over(t.cards, color.gamma_multiply(0.14)));
    p.text(
        m.center(),
        Align2::CENTER_CENTER,
        abbr,
        fonts::semibold(12.0),
        color,
    );

    let kind = info.map(RecentInfo::summary);
    let wide = rect.width() >= 560.0;
    // What follows the text: the kind column (wide rows) and the remove
    // button, each after a 14 px gap.
    let after = 14.0 + 28.0 + if wide { KIND_WIDTH + 14.0 } else { 0.0 };
    let text_w = (child.available_width() - after).max(40.0);
    let lines = if kind.is_some() && !wide { 3.0 } else { 2.0 };
    child.allocate_ui_with_layout(
        vec2(text_w, ROW_HEIGHT),
        Layout::top_down(Align::Min),
        |ui| {
            ui.set_width(text_w);
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.add_space(((ROW_HEIGHT - lines * 18.0) / 2.0).max(0.0));
            ui.add(
                egui::Label::new(
                    RichText::new(&name)
                        .font(fonts::semibold(14.0))
                        .color(t.text),
                )
                .truncate(),
            );
            ui.add(egui::Label::new(RichText::new(&shown).color(t.muted)).truncate());
            if let (Some(k), false) = (&kind, wide) {
                ui.add(egui::Label::new(RichText::new(k).color(t.muted)).truncate());
            }
        },
    );
    if wide {
        child.allocate_ui_with_layout(
            vec2(KIND_WIDTH, ROW_HEIGHT),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(KIND_WIDTH);
                if let Some(k) = &kind {
                    ui.add(egui::Label::new(RichText::new(k).color(t.muted)).truncate());
                }
            },
        );
    }
    let removed = remove_button(&mut child, &name, t).clicked();
    if removed {
        out.push(UiAction::RemoveRecent(path.to_path_buf()));
    } else if row.clicked() {
        out.push(UiAction::OpenPath(path.to_path_buf()));
    }
}

/// Two letters and a colour per dialect; the name's first letters in the
/// muted colour while the dialect is unknown.
fn monogram(dialect: Option<Dialect>, name: &str, t: &Tokens) -> (String, Color32) {
    let fixed = |abbr: &str, rgb: u32| {
        (
            abbr.to_string(),
            Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8),
        )
    };
    match dialect {
        Some(Dialect::PostgreSql) => fixed("PG", 0x3B6FE0),
        Some(Dialect::MySql) => fixed("MY", 0xD9822B),
        Some(Dialect::MariaDb) => fixed("MA", 0xB5651D),
        Some(Dialect::Sqlite) => fixed("SQ", 0x11998E),
        Some(Dialect::CockroachDb) => fixed("CR", 0x6A4FD8),
        Some(Dialect::ClickHouse) => fixed("CH", 0x7A5AD8),
        Some(Dialect::SqlServer) => fixed("MS", 0xC2417A),
        Some(Dialect::Oracle) => fixed("OR", 0xC74634),
        None => {
            let abbr: String = name
                .chars()
                .filter(|c| c.is_alphanumeric())
                .take(2)
                .flat_map(char::to_uppercase)
                .collect();
            (abbr, t.muted)
        }
    }
}

fn remove_button(ui: &mut Ui, name: &str, t: &Tokens) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
    let label = format!("Remove {name} from recent projects");
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), &label));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if resp.hovered() || resp.has_focus() {
            p.rect_filled(rect, 6, t.text.gamma_multiply(0.08));
        }
        let ink = if resp.hovered() { t.text } else { t.muted };
        let stroke = Stroke::new(1.6, ink);
        let c = rect.center();
        let d = 4.0;
        p.line_segment([c + vec2(-d, -d), c + vec2(d, d)], stroke);
        p.line_segment([c + vec2(d, -d), c + vec2(-d, d)], stroke);
    }
    resp.on_hover_text("Remove from recent projects")
}

/// A full-width 44 px button with an icon, a label and an optional
/// shortcut on the right. The accessible label is the label alone.
fn big_button(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    shortcut: Option<&str>,
    primary: bool,
    t: &Tokens,
) -> Response {
    let (rect, resp) =
        ui.allocate_exact_size(vec2(ui.available_width(), BUTTON_HEIGHT), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hot = resp.hovered() || resp.has_focus();
        let (fill, ink, stroke) = if primary {
            let fill = if hot {
                theme::over(t.accent, Color32::from_black_alpha(28))
            } else {
                t.accent
            };
            (fill, t.accent_ink, Stroke::NONE)
        } else {
            let fill = if hot {
                theme::over(t.cards, t.soft)
            } else {
                t.cards
            };
            (fill, t.text, Stroke::new(1.0, t.lines))
        };
        p.rect(rect, 8, fill, stroke, StrokeKind::Inside);
        if resp.has_focus() {
            paint_focus_ring(p, rect, 10, t);
        }
        let icon_rect = Rect::from_center_size(
            pos2(rect.left() + 16.0 + 8.5, rect.center().y),
            vec2(17.0, 17.0),
        );
        paint_icon_with_width(p, icon, icon_rect, ink, 1.5);
        let font = if primary {
            fonts::semibold(14.0)
        } else {
            fonts::medium(14.0)
        };
        p.text(
            pos2(icon_rect.right() + 10.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            font,
            ink,
        );
        if let Some(sc) = shortcut {
            p.text(
                pos2(rect.right() - 16.0, rect.center().y),
                Align2::RIGHT_CENTER,
                sc,
                fonts::medium(12.0),
                ink.gamma_multiply(0.85),
            );
        }
    }
    if let Some(sc) = shortcut {
        resp.on_hover_text(sc)
    } else {
        resp
    }
}
