//! Colour themes (KTD1): the one place that owns every colour of the app.
//!
//! Three themes (Blueprint, Graphite, Copper), each with a light and a dark
//! token set, taken from the design canvas (`palette()` in `Main.dc.html` and
//! the token table in `Components.dc.html`). [`tokens`] hands out the token
//! set; [`style`] / [`apply`] turn it into egui visuals and [`install`] puts
//! both the light and the dark style into egui's two style slots. Light or
//! dark itself is chosen with `ctx.set_theme` from [`super::prefs::ThemePref`].
//!
//! The canvas palette is meant to be built from the same [`Tokens`] (U3).

use eframe::egui::{
    self, Color32, CornerRadius, RichText, Shadow, Stroke, Style, Theme, Visuals,
    style::WidgetVisuals,
};
use serde::{Deserialize, Serialize};

/// A colour theme. Each has a light and a dark token set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorTheme {
    /// Cobalt accent, amber for related tables. The default.
    #[default]
    Blueprint,
    /// Neutral greys with a teal accent.
    Graphite,
    /// Burnt-copper accent, blue for related tables.
    Copper,
}

impl ColorTheme {
    /// Every theme, in the order Settings shows them.
    pub const ALL: [ColorTheme; 3] = [
        ColorTheme::Blueprint,
        ColorTheme::Graphite,
        ColorTheme::Copper,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ColorTheme::Blueprint => "Blueprint",
            ColorTheme::Graphite => "Graphite",
            ColorTheme::Copper => "Copper",
        }
    }

    /// Stable id (the serialized name); usable in cache keys.
    pub fn id(self) -> &'static str {
        match self {
            ColorTheme::Blueprint => "blueprint",
            ColorTheme::Graphite => "graphite",
            ColorTheme::Copper => "copper",
        }
    }

    /// One-line description shown on the Settings card.
    pub fn description(self) -> &'static str {
        match self {
            ColorTheme::Blueprint => {
                "Cobalt ink on cool paper, amber for related tables. The default."
            }
            ColorTheme::Graphite => {
                "Neutral greys with a teal accent. Calm, close to many editor themes."
            }
            ColorTheme::Copper => {
                "Graphite with a burnt-copper accent and blue for related tables."
            }
        }
    }
}

/// Every colour role of one theme in one mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tokens {
    pub dark: bool,
    /// Canvas background.
    pub canvas: Color32,
    /// Canvas dot grid.
    pub dot: Color32,
    /// Panels (sidebar, settings navigation, status bar).
    pub panels: Color32,
    /// Cards, the top bar, windows and inputs.
    pub cards: Color32,
    /// Hairlines and borders.
    pub lines: Color32,
    pub text: Color32,
    /// Secondary text.
    pub muted: Color32,
    pub accent: Color32,
    /// Text and icons on an accent fill.
    pub accent_ink: Color32,
    /// Translucent accent tint (selected rows, current navigation item).
    pub soft: Color32,
    /// Related tables and the nullable marker.
    pub related: Color32,
    /// Translucent related tint.
    pub related_soft: Color32,
    /// Text on [`Tokens::related_soft`].
    pub related_ink: Color32,
    /// Primary-key marker.
    pub pk: Color32,
    /// Relationship lines.
    pub edge: Color32,
    pub note_fill: Color32,
    pub note_border: Color32,
    pub note_ink: Color32,
    pub area_line: Color32,
    pub area_fill: Color32,
    pub area_ink: Color32,
    /// Shadow under table cards.
    pub card_shadow: Shadow,
    /// Shadow under floating things: windows, menus, popups, the toolbar.
    pub float_shadow: Shadow,
    /// Semantic colours, the same in every theme.
    pub good: Color32,
    pub warning: Color32,
    pub error: Color32,
}

/// Radius of buttons and inputs.
pub const WIDGET_RADIUS: u8 = 7;
/// Radius of windows, menus and popups.
pub const POPUP_RADIUS: u8 = 10;

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

const fn hexa(rgb: u32, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied_const(
        (rgb >> 16) as u8,
        (rgb >> 8) as u8,
        rgb as u8,
        (alpha * 255.0 + 0.5) as u8,
    )
}

/// The per-theme part of a token set; [`finish`] adds the shared roles.
struct Base {
    canvas: u32,
    dot: u32,
    panels: u32,
    cards: u32,
    lines: u32,
    text: u32,
    muted: u32,
    accent: u32,
    accent_ink: u32,
    soft_alpha: f32,
    related: u32,
    related_ink: u32,
    pk: u32,
    edge: u32,
}

const fn finish(b: Base, dark: bool) -> Tokens {
    // Shadow ink: the light themes tint shadows with Blueprint's text colour.
    let shadow_ink = if dark { 0x000000 } else { 0x141B2B };
    Tokens {
        dark,
        canvas: hex(b.canvas),
        dot: hex(b.dot),
        panels: hex(b.panels),
        cards: hex(b.cards),
        lines: hex(b.lines),
        text: hex(b.text),
        muted: hex(b.muted),
        accent: hex(b.accent),
        accent_ink: hex(b.accent_ink),
        soft: hexa(b.accent, b.soft_alpha),
        related: hex(b.related),
        related_soft: hexa(b.related, if dark { 0.14 } else { 0.10 }),
        related_ink: hex(b.related_ink),
        pk: hex(b.pk),
        edge: hex(b.edge),
        note_fill: hex(if dark { 0x322D1B } else { 0xFFF4CF }),
        note_border: hex(if dark { 0x5E522D } else { 0xE2CC7E }),
        note_ink: hex(if dark { 0xEADFC0 } else { 0x4A3F18 }),
        area_line: hexa(0x11998E, 0.55),
        area_fill: hexa(0x11998E, 0.06),
        area_ink: hex(if dark { 0x3FC1B4 } else { 0x0D7A71 }),
        card_shadow: Shadow {
            offset: [0, 3],
            blur: 8,
            spread: 0,
            color: hexa(shadow_ink, if dark { 0.5 } else { 0.14 }),
        },
        float_shadow: Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: hexa(shadow_ink, if dark { 0.5 } else { 0.22 }),
        },
        good: hex(if dark { 0x4CC38A } else { 0x1F8A55 }),
        // The design's light warning (#B86E0A) reaches only 3.75:1 on the
        // light panels; this darker amber passes 4.5:1 in every theme.
        warning: hex(if dark { 0xF0A848 } else { 0x9C5E09 }),
        error: hex(if dark { 0xF07A6E } else { 0xC0392B }),
    }
}

static BLUEPRINT_LIGHT: Tokens = finish(
    Base {
        canvas: 0xEEF1F5,
        dot: 0xD2D8E1,
        panels: 0xF7F8FA,
        cards: 0xFFFFFF,
        lines: 0xDCE1E8,
        text: 0x141B2B,
        muted: 0x566175,
        accent: 0x2D57CF,
        accent_ink: 0xFFFFFF,
        soft_alpha: 0.10,
        related: 0xB86E0A,
        related_ink: 0x8A5206,
        pk: 0x9A6B00,
        edge: 0x8892A4,
    },
    false,
);

static BLUEPRINT_DARK: Tokens = finish(
    Base {
        canvas: 0x10131A,
        dot: 0x232937,
        panels: 0x161A22,
        cards: 0x1C212B,
        lines: 0x2A303C,
        text: 0xE4E8F0,
        muted: 0x9099AB,
        accent: 0x7F9DFF,
        accent_ink: 0x0C1220,
        soft_alpha: 0.15,
        related: 0xF0A848,
        related_ink: 0xF3BE73,
        pk: 0xE3B54A,
        edge: 0x5D6679,
    },
    true,
);

static GRAPHITE_LIGHT: Tokens = finish(
    Base {
        canvas: 0xEFF1F1,
        dot: 0xD5DADA,
        panels: 0xF8F9F9,
        cards: 0xFFFFFF,
        lines: 0xDDE1E1,
        text: 0x1B2122,
        muted: 0x586264,
        accent: 0x0E7C70,
        accent_ink: 0xFFFFFF,
        soft_alpha: 0.10,
        related: 0xB5651D,
        related_ink: 0x874814,
        pk: 0x946C00,
        edge: 0x8E9799,
    },
    false,
);

static GRAPHITE_DARK: Tokens = finish(
    Base {
        canvas: 0x111414,
        dot: 0x242A2B,
        panels: 0x171B1C,
        cards: 0x1D2223,
        lines: 0x2C3234,
        text: 0xE3E7E7,
        muted: 0x919B9D,
        accent: 0x3CC2AE,
        accent_ink: 0x081614,
        soft_alpha: 0.15,
        related: 0xE89A4C,
        related_ink: 0xF0B57A,
        pk: 0xDDB04A,
        edge: 0x5F696B,
    },
    true,
);

static COPPER_LIGHT: Tokens = finish(
    Base {
        canvas: 0xF0F0F2,
        dot: 0xD8D8DE,
        panels: 0xF8F8F9,
        cards: 0xFFFFFF,
        lines: 0xE0E0E5,
        text: 0x1D1D24,
        muted: 0x5B5B65,
        accent: 0xB4532A,
        accent_ink: 0xFFFFFF,
        soft_alpha: 0.10,
        related: 0x2F6FCB,
        related_ink: 0x1F4F99,
        pk: 0x946C00,
        edge: 0x8F8F99,
    },
    false,
);

static COPPER_DARK: Tokens = finish(
    Base {
        canvas: 0x121215,
        dot: 0x26262D,
        panels: 0x18181D,
        cards: 0x1E1E24,
        lines: 0x2E2E36,
        text: 0xE8E8EC,
        muted: 0x96969F,
        accent: 0xE58A5C,
        accent_ink: 0x1A0F09,
        soft_alpha: 0.16,
        related: 0x6FA3F0,
        related_ink: 0xA6C6F6,
        pk: 0xE0B450,
        edge: 0x62626C,
    },
    true,
);

/// The token set of `theme` in light (`dark == false`) or dark mode.
pub fn tokens(theme: ColorTheme, dark: bool) -> &'static Tokens {
    match (theme, dark) {
        (ColorTheme::Blueprint, false) => &BLUEPRINT_LIGHT,
        (ColorTheme::Blueprint, true) => &BLUEPRINT_DARK,
        (ColorTheme::Graphite, false) => &GRAPHITE_LIGHT,
        (ColorTheme::Graphite, true) => &GRAPHITE_DARK,
        (ColorTheme::Copper, false) => &COPPER_LIGHT,
        (ColorTheme::Copper, true) => &COPPER_DARK,
    }
}

/// Secondary text in the theme's muted ink.
pub fn muted(text: impl Into<String>, t: &Tokens) -> RichText {
    RichText::new(text.into()).color(t.muted)
}

/// `top` painted over the opaque `bottom` (resolves translucent tokens).
pub fn over(bottom: Color32, top: Color32) -> Color32 {
    bottom.blend(top).to_opaque()
}

/// The egui visuals for one token set.
pub fn visuals(t: &Tokens) -> Visuals {
    let mut v = if t.dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    let widget_radius = CornerRadius::same(WIDGET_RADIUS);
    let popup_radius = CornerRadius::same(POPUP_RADIUS);
    let wv = |bg: Color32, weak_bg: Color32, border: Color32, fg: Color32| WidgetVisuals {
        bg_fill: bg,
        weak_bg_fill: weak_bg,
        bg_stroke: Stroke::new(1.0, border),
        corner_radius: widget_radius,
        fg_stroke: Stroke::new(1.0, fg),
        expansion: 0.0,
    };
    let hover_fill = t
        .cards
        .lerp_to_gamma(t.text, if t.dark { 0.07 } else { 0.04 });
    let active_fill = over(t.cards, t.soft);

    v.dark_mode = t.dark;
    v.override_text_color = None;
    v.weak_text_color = Some(t.muted);
    v.widgets.noninteractive = wv(t.panels, t.panels, t.lines, t.text);
    v.widgets.inactive = wv(t.cards, t.cards, t.lines, t.text);
    v.widgets.hovered = wv(hover_fill, hover_fill, t.edge, t.text);
    v.widgets.active = wv(active_fill, active_fill, t.accent, t.text);
    v.widgets.open = wv(hover_fill, hover_fill, t.lines, t.text);
    v.selection.bg_fill = t.accent.gamma_multiply(if t.dark { 0.35 } else { 0.25 });
    v.selection.stroke = Stroke::new(1.0, t.text);
    v.hyperlink_color = t.accent;
    v.faint_bg_color = t.canvas;
    v.extreme_bg_color = if t.dark { t.canvas } else { t.cards };
    v.text_edit_bg_color = None;
    v.code_bg_color = t.canvas;
    v.warn_fg_color = t.warning;
    v.error_fg_color = t.error;
    v.window_corner_radius = popup_radius;
    v.menu_corner_radius = popup_radius;
    v.window_shadow = t.float_shadow;
    v.popup_shadow = t.float_shadow;
    v.window_fill = t.cards;
    v.window_stroke = Stroke::new(1.0, t.lines);
    v.panel_fill = t.panels;
    v.text_cursor.stroke = Stroke::new(2.0, t.accent);
    v
}

/// Applies `t` to `style`, leaving fonts, text styles, spacing and the text
/// cursor's blink timing alone.
pub fn apply(style: &mut Style, t: &Tokens) {
    let cursor = style.visuals.text_cursor.clone();
    style.visuals = visuals(t);
    style.visuals.text_cursor = egui::style::TextCursorStyle {
        stroke: style.visuals.text_cursor.stroke,
        ..cursor
    };
}

/// A full egui style for `theme` in light or dark mode.
pub fn style(theme: ColorTheme, dark: bool) -> Style {
    let mut s = Style::default();
    apply(&mut s, tokens(theme, dark));
    s
}

/// Puts `theme` into both of egui's style slots (light and dark). Whether
/// the light or the dark one is used stays with `ctx.set_theme`; when the
/// OS theme is unknown, System mode falls back to light (R2).
pub fn install(ctx: &egui::Context, theme: ColorTheme) {
    ctx.style_mut_of(Theme::Light, |s| apply(s, tokens(theme, false)));
    ctx.style_mut_of(Theme::Dark, |s| apply(s, tokens(theme, true)));
    ctx.options_mut(|o| o.fallback_theme = Theme::Light);
}

/// WCAG 2 contrast ratio between two opaque colours (1.0 to 21.0).
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    fn channel(c: u8) -> f32 {
        let c = f32::from(c) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    fn luminance(c: Color32) -> f32 {
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> impl Iterator<Item = (ColorTheme, bool, &'static Tokens)> {
        ColorTheme::ALL
            .into_iter()
            .flat_map(|t| [false, true].map(move |d| (t, d, tokens(t, d))))
    }

    #[test]
    fn token_values_match_the_design() {
        let bp = tokens(ColorTheme::Blueprint, false);
        assert_eq!(bp.panels, hex(0xF7F8FA));
        assert_eq!(bp.accent, hex(0x2D57CF));
        assert_eq!(bp.related_soft, hexa(0xB86E0A, 0.10));
        assert_eq!(tokens(ColorTheme::Graphite, true).accent, hex(0x3CC2AE));
        assert_eq!(tokens(ColorTheme::Copper, false).related, hex(0x2F6FCB));
        assert_eq!(tokens(ColorTheme::Copper, true).canvas, hex(0x121215));
        for (_, dark, t) in all() {
            assert_eq!(t.dark, dark);
            assert_eq!(t.good, hex(if dark { 0x4CC38A } else { 0x1F8A55 }));
            assert_eq!(t.error, hex(if dark { 0xF07A6E } else { 0xC0392B }));
        }
    }

    #[test]
    fn each_style_uses_its_tokens() {
        for (theme, dark, t) in all() {
            let s = style(theme, dark);
            let v = &s.visuals;
            assert_eq!(v.dark_mode, dark, "{theme:?} dark={dark}");
            assert_eq!(v.panel_fill, t.panels, "{theme:?} dark={dark}");
            assert_eq!(v.window_fill, t.cards);
            assert_eq!(v.hyperlink_color, t.accent, "{theme:?} dark={dark}");
            assert_eq!(v.text_cursor.stroke.color, t.accent);
            assert_eq!(v.text_color(), t.text);
            assert_eq!(v.weak_text_color(), t.muted);
            assert_eq!(v.widgets.inactive.corner_radius, CornerRadius::same(7));
            assert_eq!(v.window_corner_radius, CornerRadius::same(10));
            assert_eq!(v.window_shadow, t.float_shadow);
        }
    }

    #[test]
    fn text_pairs_reach_aa_contrast_in_every_theme() {
        for (theme, dark, t) in all() {
            let pairs = [
                ("text on panels", t.text, t.panels),
                ("secondary text on panels", t.muted, t.panels),
                ("secondary text on cards", t.muted, t.cards),
                ("accent ink on accent", t.accent_ink, t.accent),
                (
                    "related ink on related soft",
                    t.related_ink,
                    over(t.cards, t.related_soft),
                ),
                ("warning on panels", t.warning, t.panels),
                ("error on panels", t.error, t.panels),
            ];
            for (what, fg, bg) in pairs {
                let r = contrast_ratio(fg, bg);
                assert!(r >= 4.5, "{theme:?} dark={dark}: {what} is {r:.2}:1");
            }
        }
    }

    #[test]
    fn install_fills_both_slots_and_falls_back_to_light() {
        let ctx = egui::Context::default();
        install(&ctx, ColorTheme::Copper);
        let light = tokens(ColorTheme::Copper, false);
        let dark = tokens(ColorTheme::Copper, true);
        assert_eq!(ctx.style_of(Theme::Light).visuals.panel_fill, light.panels);
        assert_eq!(ctx.style_of(Theme::Dark).visuals.panel_fill, dark.panels);
        ctx.set_theme(egui::ThemePreference::System);
        assert_eq!(ctx.theme(), Theme::Light, "unknown OS theme means light");
    }

    #[test]
    fn contrast_ratio_extremes() {
        assert!((contrast_ratio(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(Color32::WHITE, Color32::WHITE) - 1.0).abs() < 0.001);
    }
}
