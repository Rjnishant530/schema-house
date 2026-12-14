//! Settings window (local preferences only, nothing goes into the repo) and
//! the SQL Server EULA prompt.
//!
//! Layout follows the design canvas (`Settings.dc.html`): a header with
//! Done, a section list on the left and the chosen section on the right.
//! Appearance shows one card per colour theme, each with a live preview
//! painted from that theme's tokens, and a System/Light/Dark switch.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText, Role,
    Sense, Stroke, StrokeKind, Theme, UiBuilder, WidgetInfo, pos2, vec2,
};

use super::{modal, weak};
use crate::app::actions::UiAction;
use crate::app::prefs::{Prefs, RendererPref, ScrollBehavior, ThemePref, display_path};
use crate::app::state::AppState;
use crate::app::theme::{self, ColorTheme, Tokens};

/// Microsoft's license terms for the SQL Server container images.
pub const MSSQL_EULA_URL: &str = "https://go.microsoft.com/fwlink/?linkid=857698";

pub(super) fn eula(ctx: &egui::Context) -> (Option<UiAction>, bool) {
    modal(ctx, "eula", "SQL Server license", 460.0, |ui| {
        ui.label(
            "Building SQL Server schemas runs Microsoft's SQL Server container image, which \
             requires accepting Microsoft's license terms.",
        );
        ui.hyperlink_to("Read the SQL Server license terms", MSSQL_EULA_URL);
        ui.add_space(10.0);
        let mut out = None;
        ui.horizontal(|ui| {
            if ui.button("Accept").clicked() {
                out = Some(UiAction::AcceptEula);
            }
            if ui.button("Cancel").clicked() {
                out = Some(UiAction::CloseDialog);
            }
        });
        out
    })
}

/// A page of the Settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Section {
    #[default]
    Appearance,
    Canvas,
    Docker,
    TrustedFolders,
    Ai,
}

impl Section {
    pub const ALL: [Section; 5] = [
        Section::Appearance,
        Section::Canvas,
        Section::Docker,
        Section::TrustedFolders,
        Section::Ai,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Canvas => "Canvas",
            Section::Docker => "Docker",
            Section::TrustedFolders => "Trusted folders",
            Section::Ai => "AI",
        }
    }
}

fn section_id() -> egui::Id {
    egui::Id::unique("sh-settings-section")
}

/// The page Settings shows (kept in egui memory between frames).
pub fn current_section(ctx: &egui::Context) -> Section {
    ctx.data(|d| d.get_temp(section_id()).unwrap_or_default())
}

pub fn set_section(ctx: &egui::Context, section: Section) {
    ctx.data_mut(|d| d.insert_temp(section_id(), section));
}

const HEADER_H: f32 = 48.0;
const NAV_W: f32 = 212.0;

/// Header stripe colour of the preview's first table (the design's teal).
const PREVIEW_TEAL: Color32 = Color32::from_rgb(0x11, 0x99, 0x8E);
/// Header stripe colour of the preview's second table (cobalt).
const PREVIEW_COBALT: Color32 = Color32::from_rgb(0x3B, 0x6F, 0xE0);

/// The Settings window; edits `state.prefs` directly.
pub fn show(ctx: &egui::Context, state: &mut AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    if !state.settings_open {
        return out;
    }
    let mut changed = false;
    let mut done = false;
    let focus_eula = std::mem::take(&mut state.settings_focus_eula);
    if focus_eula {
        set_section(ctx, Section::Docker);
    }
    let section = current_section(ctx);
    let tokens = theme::tokens(state.prefs.color_theme, ctx.theme() == Theme::Dark);
    let screen = ctx.content_rect().size();
    let size = vec2(
        (screen.x - 48.0).clamp(560.0, 960.0),
        (screen.y - 48.0).clamp(420.0, 660.0),
    );
    let providers = state.ai_providers.as_deref();
    let prefs = &mut state.prefs;
    egui::Window::new("Settings")
        .id(egui::Id::unique("sh-settings"))
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .fixed_size(size)
        .frame(egui::Frame::window(&ctx.global_style()).inner_margin(0))
        .show(ctx, |ui| {
            let full = Rect::from_min_size(ui.cursor().min, size);
            ui.allocate_rect(full, Sense::hover());
            let header = Rect::from_min_size(full.min, vec2(size.x, HEADER_H));
            let nav = Rect::from_min_max(
                pos2(full.min.x, header.max.y),
                pos2(full.min.x + NAV_W, full.max.y),
            );
            let content = Rect::from_min_max(pos2(nav.max.x, header.max.y), full.max);

            {
                let painter = ui.painter();
                painter.rect_filled(
                    nav,
                    CornerRadius {
                        sw: theme::POPUP_RADIUS,
                        ..CornerRadius::ZERO
                    },
                    tokens.panels,
                );
                painter.hline(full.x_range(), header.max.y, Stroke::new(1.0, tokens.lines));
                painter.vline(nav.max.x, nav.y_range(), Stroke::new(1.0, tokens.lines));
            }

            ui.scope_builder(
                UiBuilder::new()
                    .max_rect(header.shrink2(vec2(14.0, 0.0)))
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| done = header_ui(ui, tokens),
            );
            ui.scope_builder(
                UiBuilder::new()
                    .max_rect(nav.shrink2(vec2(10.0, 16.0)))
                    .layout(Layout::top_down_justified(Align::Min)),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for s in Section::ALL {
                        if nav_item(ui, s.label(), s == section, tokens).clicked() {
                            set_section(ui.ctx(), s);
                        }
                    }
                },
            );
            ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("sh-settings-page", section))
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(Margin {
                                left: 32,
                                right: 32,
                                top: 26,
                                bottom: 32,
                            })
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 8.0;
                                changed |= match section {
                                    Section::Appearance => appearance(ui, prefs, tokens, &mut out),
                                    Section::Canvas => canvas(ui, prefs, tokens),
                                    Section::Docker => docker(ui, prefs, tokens, focus_eula),
                                    Section::TrustedFolders => trusted_folders(ui, prefs, tokens),
                                    Section::Ai => crate::app::ai_panel::settings_section(
                                        ui, prefs, providers, &mut out,
                                    ),
                                };
                            });
                    });
            });
        });
    if changed {
        state.prefs_dirty = true;
    }
    if done {
        state.settings_open = false;
    }
    out
}

/// Title, explanation and Done. Returns whether Done was clicked.
fn header_ui(ui: &mut egui::Ui, t: &Tokens) -> bool {
    let (icon, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
    crate::app::toolbar::paint_house_mark(ui.painter(), icon, t.accent, 1.7);
    ui.add_space(10.0);
    ui.label(RichText::new("Settings").size(14.0).strong().color(t.text));
    ui.add_space(10.0);
    ui.label(
        RichText::new(
            "Changes apply right away and are saved on this computer, not in the project.",
        )
        .color(t.muted),
    );
    let mut done = false;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let button = egui::Button::new(RichText::new("Done").strong().color(t.accent_ink))
            .fill(t.accent)
            .stroke(Stroke::NONE)
            .corner_radius(theme::WIDGET_RADIUS)
            .min_size(vec2(64.0, 30.0));
        done = ui.add(button).clicked();
    });
    done
}

fn nav_item(ui: &mut egui::Ui, label: &str, current: bool, t: &Tokens) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), current, label));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let bg = if current {
            t.soft
        } else if resp.hovered() {
            t.text.gamma_multiply(0.06)
        } else {
            Color32::TRANSPARENT
        };
        p.rect_filled(rect, theme::WIDGET_RADIUS, bg);
        p.text(
            rect.left_center() + vec2(10.0, 0.0),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(13.5),
            if current { t.accent } else { t.text },
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn page_title(ui: &mut egui::Ui, t: &Tokens, title: &str, explanation: &str) {
    ui.label(RichText::new(title).size(22.0).strong().color(t.text));
    ui.label(RichText::new(explanation).size(14.0).color(t.muted));
    ui.add_space(18.0);
}

fn heading(ui: &mut egui::Ui, t: &Tokens, text: &str) {
    ui.label(RichText::new(text).size(15.0).strong().color(t.text));
}

fn appearance(ui: &mut egui::Ui, prefs: &mut Prefs, t: &Tokens, out: &mut Vec<UiAction>) -> bool {
    let mut changed = false;
    page_title(
        ui,
        t,
        "Appearance",
        "Pick a colour theme and whether it should be light or dark. Table colours stay the \
         same in every theme.",
    );

    heading(ui, t, "Colour theme");
    let gap = 16.0;
    let card_w = ((ui.available_width() - 2.0 * gap) / 3.0).max(150.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for theme in ColorTheme::ALL {
            let selected = prefs.color_theme == theme;
            if theme_card(ui, theme, selected, t, card_w).clicked() && !selected {
                out.push(UiAction::SetColorTheme(theme));
            }
        }
    });

    ui.add_space(20.0);
    heading(ui, t, "Light or dark");
    egui::Frame::new()
        .fill(t.panels)
        .stroke(Stroke::new(1.0, t.lines))
        .corner_radius(9)
        .inner_margin(3)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for mode in [ThemePref::System, ThemePref::Light, ThemePref::Dark] {
                    let on = prefs.theme == mode;
                    if segment(ui, mode.label(), on, t).clicked() && !on {
                        out.push(UiAction::SetTheme(mode));
                    }
                }
            });
        });
    ui.label(
        RichText::new("System follows your operating system and switches when it does.")
            .color(t.muted),
    );

    ui.add_space(16.0);
    ui.separator();
    ui.add_space(8.0);
    heading(ui, t, "Renderer");
    for r in [RendererPref::Wgpu, RendererPref::Glow] {
        changed |= ui.radio_value(&mut prefs.renderer, r, r.label()).changed();
    }
    ui.label(weak(ui, "The renderer change applies at the next launch."));
    changed
}

fn segment(ui: &mut egui::Ui, label: &str, on: bool, t: &Tokens) -> egui::Response {
    let font = FontId::proportional(13.0);
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_owned(), font, if on { t.text } else { t.muted });
    let size = vec2(galley.size().x + 32.0, 32.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), on, label));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if on {
            let lift = egui::Shadow {
                offset: [0, 1],
                blur: 2,
                spread: 0,
                color: Color32::from_black_alpha(30),
            };
            p.add(lift.as_shape(rect, theme::WIDGET_RADIUS));
            p.rect_filled(rect, theme::WIDGET_RADIUS, t.cards);
        } else if resp.hovered() {
            p.rect_filled(rect, theme::WIDGET_RADIUS, t.text.gamma_multiply(0.06));
        }
        p.galley(rect.center() - galley.size() / 2.0, galley, t.text);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// One theme card: a live preview painted with `theme`'s tokens (in the
/// current light/dark mode) above its name, description and swatches.
fn theme_card(
    ui: &mut egui::Ui,
    theme: ColorTheme,
    selected: bool,
    cur: &Tokens,
    width: f32,
) -> egui::Response {
    let pt = theme::tokens(theme, cur.dark);
    let scale = (width / 300.0).min(1.0);
    let preview_h = (150.0 * scale).round();
    let pad = 16.0;
    let desc = ui.painter().layout(
        theme.description().to_owned(),
        FontId::proportional(13.0),
        cur.muted,
        width - 2.0 * pad,
    );
    let name = ui.painter().layout_no_wrap(
        theme.label().to_owned(),
        FontId::proportional(15.0),
        cur.text,
    );
    let height = preview_h + 14.0 + 18.0 + 6.0 + desc.size().y + 10.0 + 20.0 + 16.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    resp.widget_info(|| {
        WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), selected, theme.label())
    });
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let p = ui.painter();
    let radius = theme::POPUP_RADIUS;
    p.rect_filled(rect, radius, cur.cards);
    let preview = Rect::from_min_size(rect.min, vec2(width, preview_h));
    paint_preview(
        &p.with_clip_rect(preview.intersect(p.clip_rect())),
        preview,
        pt,
        scale,
    );

    let mut y = preview.max.y + 14.0;
    let x = rect.min.x + pad;
    let dot_c = pos2(x + 8.0, y + 9.0);
    let ring = if selected { cur.accent } else { cur.edge };
    p.circle_stroke(dot_c, 7.25, Stroke::new(1.5, ring));
    if selected {
        p.circle_filled(dot_c, 4.0, cur.accent);
    }
    p.galley(
        pos2(x + 24.0, y + 9.0 - name.size().y / 2.0),
        name,
        cur.text,
    );
    y += 18.0 + 6.0;
    let desc_h = desc.size().y;
    p.galley(pos2(x, y), desc, cur.muted);
    y += desc_h + 10.0;
    let swatches = [pt.accent, pt.related, pt.pk, pt.canvas, pt.panels];
    for (i, c) in swatches.into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(x + i as f32 * 26.0, y), vec2(20.0, 20.0));
        p.rect_filled(r, 5, c);
        p.rect_stroke(
            r,
            5,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(127, 127, 127, 77)),
            StrokeKind::Inside,
        );
    }

    let border = if selected {
        Stroke::new(2.0, cur.accent)
    } else if resp.hovered() {
        Stroke::new(1.0, cur.edge)
    } else {
        Stroke::new(1.0, cur.lines)
    };
    p.rect_stroke(rect, radius, border, StrokeKind::Inside);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A miniature diagram in theme `t`: dot grid, a selected table linked to
/// a second table, and an accent button. Coordinates follow the design's
/// 300-point-wide preview, scaled by `s`.
fn paint_preview(p: &egui::Painter, area: Rect, t: &Tokens, s: f32) {
    p.rect_filled(
        area,
        CornerRadius {
            nw: theme::POPUP_RADIUS,
            ne: theme::POPUP_RADIUS,
            ..CornerRadius::ZERO
        },
        t.canvas,
    );
    let step = 12.0;
    let mut yy = area.min.y + step / 2.0;
    while yy < area.max.y {
        let mut xx = area.min.x + step / 2.0;
        while xx < area.max.x {
            p.circle_filled(pos2(xx, yy), 1.0, t.dot);
            xx += step;
        }
        yy += step;
    }

    let at = |x: f32, y: f32| area.min + vec2(x, y) * s;
    let header_h = 24.0 * s;
    let row_h = 17.0 * s;
    let title_font = FontId::proportional(11.0 * s);
    let row_font = FontId::proportional(10.5 * s);
    let type_font = FontId::monospace(9.5 * s);
    let pad = 8.0 * s;

    let table = |min: egui::Pos2, w: f32, rows: usize, stripe: Color32, tint: bool| {
        let r = Rect::from_min_size(min, vec2(w * s, header_h + row_h * rows as f32));
        let top = CornerRadius {
            nw: 5,
            ne: 5,
            ..CornerRadius::ZERO
        };
        p.rect_filled(r, 5, t.cards);
        let head = Rect::from_min_size(r.min, vec2(r.width(), header_h));
        if tint {
            p.rect_filled(head, top, t.cards.lerp_to_gamma(stripe, 0.10));
        }
        p.rect_filled(
            Rect::from_min_size(r.min, vec2(r.width(), 3.0 * s)),
            top,
            stripe,
        );
        p.hline(r.x_range(), head.max.y, Stroke::new(1.0, t.lines));
        for i in 1..rows {
            let y = head.max.y + row_h * i as f32;
            p.hline(r.x_range(), y, Stroke::new(1.0, t.lines));
        }
        r
    };
    let row_y = |r: Rect, i: usize| r.min.y + header_h + row_h * (i as f32 + 0.5);

    // The selected table, ringed in the accent colour.
    let t1 = table(at(18.0, 22.0), 132.0, 3, PREVIEW_TEAL, true);
    let head_y = t1.min.y + 1.5 * s + header_h / 2.0;
    let schema = p.text(
        pos2(t1.min.x + pad, head_y),
        Align2::LEFT_CENTER,
        "sales.",
        title_font.clone(),
        t.muted,
    );
    p.text(
        pos2(schema.max.x, head_y),
        Align2::LEFT_CENTER,
        "orders",
        title_font.clone(),
        t.text,
    );
    let rows: [(&str, &str, Option<Color32>, bool); 3] = [
        ("id", "bigint", Some(t.pk), false),
        ("user_id", "bigint", Some(t.accent), false),
        ("placed_at", "timestamptz", None, true),
    ];
    for (i, (name, ty, marker, nullable)) in rows.into_iter().enumerate() {
        let y = row_y(t1, i);
        if let Some(c) = marker {
            p.circle_filled(pos2(t1.min.x + pad + 3.0 * s, y), 3.0 * s, c);
        }
        p.text(
            pos2(t1.min.x + pad + 11.0 * s, y),
            Align2::LEFT_CENTER,
            name,
            row_font.clone(),
            t.text,
        );
        let mut right = t1.max.x - pad;
        if nullable {
            let q = p.text(
                pos2(right, y),
                Align2::RIGHT_CENTER,
                "?",
                type_font.clone(),
                t.related,
            );
            right = q.min.x;
        }
        p.text(
            pos2(right, y),
            Align2::RIGHT_CENTER,
            ty,
            type_font.clone(),
            t.muted,
        );
    }
    p.rect_stroke(t1, 5, Stroke::new(2.0, t.accent), StrokeKind::Outside);

    // The relationship line and the related table.
    p.line_segment(
        [at(150.0, 58.0), at(184.0, 58.0)],
        Stroke::new(2.0, t.accent),
    );
    let t2 = table(at(184.0, 40.0), 96.0, 2, PREVIEW_COBALT, false);
    p.text(
        pos2(t2.min.x + pad, t2.min.y + 1.5 * s + header_h / 2.0),
        Align2::LEFT_CENTER,
        "users",
        title_font.clone(),
        t.text,
    );
    for (i, name) in ["email", "created_at"].into_iter().enumerate() {
        p.text(
            pos2(t2.min.x + pad, row_y(t2, i)),
            Align2::LEFT_CENTER,
            name,
            row_font.clone(),
            t.muted,
        );
    }
    p.rect_stroke(t2, 5, Stroke::new(1.0, t.lines), StrokeKind::Outside);

    // An accent button in the corner.
    let label = p.layout_no_wrap("Export".to_owned(), title_font, t.accent_ink);
    let size = vec2(label.size().x + 18.0 * s, 22.0 * s);
    let button = Rect::from_min_size(area.max - vec2(12.0 * s, 10.0 * s) - size, size);
    p.rect_filled(button, 5, t.accent);
    p.galley(button.center() - label.size() / 2.0, label, t.accent_ink);
}

fn canvas(ui: &mut egui::Ui, prefs: &mut Prefs, t: &Tokens) -> bool {
    let mut changed = false;
    page_title(
        ui,
        t,
        "Canvas",
        "How the diagram responds to the mouse and what it shows.",
    );
    ui.horizontal(|ui| {
        ui.label(RichText::new("Mouse wheel").strong().color(t.text));
        ui.add_space(8.0);
        changed |= ui
            .radio_value(&mut prefs.scroll, ScrollBehavior::Pan, "pans")
            .changed();
        changed |= ui
            .radio_value(&mut prefs.scroll, ScrollBehavior::Zoom, "zooms")
            .changed();
    });
    ui.add_space(4.0);
    changed |= ui
        .checkbox(&mut prefs.minimap, "Show the minimap")
        .changed();
    changed |= ui
        .checkbox(
            &mut prefs.snap_to_grid,
            "Snap tables to a grid while dragging",
        )
        .changed();
    changed
}

fn docker(ui: &mut egui::Ui, prefs: &mut Prefs, t: &Tokens, focus_eula: bool) -> bool {
    let mut changed = false;
    page_title(
        ui,
        t,
        "Docker",
        "Server databases are built in throwaway containers. SQLite and pasted SQL work \
         without Docker.",
    );
    changed |= ui
        .checkbox(
            &mut prefs.docker_allow_remote,
            "Allow remote Docker engines (tcp:// and ssh:// endpoints)",
        )
        .changed();
    let eula = ui.checkbox(
        &mut prefs.accept_mssql_eula,
        "I accept the SQL Server container license terms",
    );
    if focus_eula {
        eula.scroll_to_me(Some(Align::Center));
        eula.request_focus();
    }
    changed |= eula.changed();
    ui.hyperlink_to("SQL Server license terms", MSSQL_EULA_URL);
    changed
}

fn trusted_folders(ui: &mut egui::Ui, prefs: &mut Prefs, t: &Tokens) -> bool {
    let mut changed = false;
    page_title(
        ui,
        t,
        "Trusted folders",
        "Projects you allowed SchemaHouse to build. Revoke one to be asked again next time.",
    );
    let folders: Vec<String> = prefs.trust.trusted_folders.iter().cloned().collect();
    if folders.is_empty() {
        ui.label(weak(ui, "None yet."));
    }
    ui.spacing_mut().item_spacing.y = 2.0;
    for f in folders {
        egui::Frame::new()
            .fill(t.panels)
            .corner_radius(theme::WIDGET_RADIUS)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(display_path(std::path::Path::new(&f)).display().to_string());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Revoke").clicked() {
                            prefs.trust.trusted_folders.remove(&f);
                            prefs.trust.auto_run.remove(&f);
                            changed = true;
                        }
                    });
                });
            });
    }
    changed
}
