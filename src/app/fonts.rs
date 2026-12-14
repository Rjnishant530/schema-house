//! Embedded fonts (KTD2, KTD3): IBM Plex for the app frame, egui's Ubuntu
//! Light and Hack for the diagram.
//!
//! egui has no weight flag, so each Plex weight is its own font family:
//!
//! | Family | First face | Used for |
//! |---|---|---|
//! | `Proportional` | IBM Plex Sans Regular | body text, buttons, labels |
//! | `Name("plex-medium")` | IBM Plex Sans Medium | emphasis ([`medium`]) |
//! | `Name("plex-semibold")` | IBM Plex Sans SemiBold | headings ([`semibold`]) |
//! | `Monospace` | IBM Plex Mono Regular | SQL and code ([`mono`]) |
//! | `Name("diagram")` | Ubuntu Light | canvas table text ([`diagram`]) |
//! | `Name("diagram-mono")` | Hack | canvas column types ([`diagram_mono`]) |
//!
//! The `diagram` family starts with egui's default proportional chain and
//! `diagram-mono` with egui's default monospace chain (Hack, then Ubuntu
//! Light): the faces `sh-export` measures and embeds, so table widths on the
//! canvas and in SVG/PNG exports keep agreeing (R5, R6).
//!
//! Fallbacks: the Plex families continue with IBM Plex Math (a symbol
//! fallback: it has the keyboard symbols `⌘ ⇧ ⌥ ⌃ ⏎ ⌫ ⎋`, `⚠` and `✓`, which
//! no other bundled face has) and then every egui default face. The diagram
//! family ends with Plex Math too, after Ubuntu Light, so its widths do not
//! change for any glyph Ubuntu Light has; `diagram-mono` likewise ends with
//! Plex Math after egui's monospace chain. Without these fallbacks
//! `egui_kittest`, which panics on missing glyphs, could not render such
//! symbols; the real app also has egui's system-font provider behind them.
//!
//! [`install`] is called by `SchemaHouseApp` before its first frame and by
//! test harnesses through `HarnessBuilder::with_context_setup`. The fonts and
//! their licence (`assets/fonts/OFL.txt`, SIL OFL 1.1) are listed in
//! `THIRD_PARTY_NOTICES.md`.

use std::sync::{Arc, LazyLock};

use eframe::egui::{self, FontData, FontDefinitions, FontFamily, FontId, TextStyle};

use crate::canvas::egui_metrics;

/// Font-data key of IBM Plex Sans Regular.
pub const PLEX_SANS_REGULAR: &str = "IBMPlexSans-Regular";
/// Font-data key of IBM Plex Sans Medium.
pub const PLEX_SANS_MEDIUM: &str = "IBMPlexSans-Medium";
/// Font-data key of IBM Plex Sans SemiBold.
pub const PLEX_SANS_SEMIBOLD: &str = "IBMPlexSans-SemiBold";
/// Font-data key of IBM Plex Mono Regular.
pub const PLEX_MONO_REGULAR: &str = "IBMPlexMono-Regular";
/// Font-data key of IBM Plex Math Regular (the symbol fallback).
pub const PLEX_MATH_REGULAR: &str = "IBMPlexMath-Regular";

/// Name of the Plex Sans Medium family.
pub const MEDIUM_FAMILY: &str = "plex-medium";
/// Name of the Plex Sans SemiBold family.
pub const SEMIBOLD_FAMILY: &str = "plex-semibold";
/// Name of the diagram family (Ubuntu Light, matches `sh-export`).
pub const DIAGRAM_FAMILY: &str = egui_metrics::DIAGRAM_FAMILY;
/// Name of the diagram's monospace family (Hack, matches `sh-export`'s
/// column types).
pub const DIAGRAM_MONO_FAMILY: &str = egui_metrics::DIAGRAM_MONO_FAMILY;

static MEDIUM: LazyLock<FontFamily> = LazyLock::new(|| FontFamily::Name(MEDIUM_FAMILY.into()));
static SEMIBOLD: LazyLock<FontFamily> = LazyLock::new(|| FontFamily::Name(SEMIBOLD_FAMILY.into()));

/// Body text size (points).
pub const BODY_SIZE: f32 = 13.0;
/// Button text size.
pub const BUTTON_SIZE: f32 = 13.0;
/// Heading size (SemiBold).
pub const HEADING_SIZE: f32 = 15.0;
/// Small text size.
pub const SMALL_SIZE: f32 = 11.0;
/// Monospace text size.
pub const MONO_SIZE: f32 = 12.0;

/// IBM Plex Sans Regular at `size`.
pub fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

/// IBM Plex Sans Medium at `size`.
pub fn medium(size: f32) -> FontId {
    FontId::new(size, MEDIUM.clone())
}

/// IBM Plex Sans SemiBold at `size`.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, SEMIBOLD.clone())
}

/// IBM Plex Mono Regular at `size`.
pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// The diagram face (Ubuntu Light, as `sh-export` measures) at `size`.
pub fn diagram(size: f32) -> FontId {
    FontId::new(size, egui_metrics::diagram_family())
}

/// The diagram's monospace face (Hack, as `sh-export` measures column types)
/// at `size`.
pub fn diagram_mono(size: f32) -> FontId {
    FontId::new(size, egui_metrics::diagram_mono_family())
}

/// The app's font definitions: Plex first in every frame family, egui's
/// default chains behind them, the `diagram` family on egui's default
/// proportional chain and `diagram-mono` on egui's default monospace chain.
pub fn definitions() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let default_prop = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let default_mono = defs
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();

    let fonts: [(&str, &'static [u8]); 5] = [
        (
            PLEX_SANS_REGULAR,
            include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf"),
        ),
        (
            PLEX_SANS_MEDIUM,
            include_bytes!("../../assets/fonts/IBMPlexSans-Medium.ttf"),
        ),
        (
            PLEX_SANS_SEMIBOLD,
            include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf"),
        ),
        (
            PLEX_MONO_REGULAR,
            include_bytes!("../../assets/fonts/IBMPlexMono-Regular.ttf"),
        ),
        (
            PLEX_MATH_REGULAR,
            include_bytes!("../../assets/fonts/IBMPlexMath-Regular.ttf"),
        ),
    ];
    for (name, bytes) in fonts {
        defs.font_data
            .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    }

    // The Plex face, Plex Math for symbols, then every egui default face
    // (Hack last for the proportional families).
    let chain = |first: &str, rest: &[String]| -> Vec<String> {
        let mut v = vec![first.to_owned(), PLEX_MATH_REGULAR.to_owned()];
        for name in rest.iter().chain(default_mono.iter()) {
            if !v.contains(name) {
                v.push(name.clone());
            }
        }
        v
    };
    defs.families.insert(
        FontFamily::Proportional,
        chain(PLEX_SANS_REGULAR, &default_prop),
    );
    defs.families
        .insert(MEDIUM.clone(), chain(PLEX_SANS_MEDIUM, &default_prop));
    defs.families
        .insert(SEMIBOLD.clone(), chain(PLEX_SANS_SEMIBOLD, &default_prop));
    defs.families.insert(
        FontFamily::Monospace,
        chain(PLEX_MONO_REGULAR, &default_mono),
    );
    // egui's default proportional chain (Ubuntu Light first, the face
    // sh-export uses), then Plex Math for symbols Ubuntu Light lacks.
    let mut diagram = default_prop;
    diagram.push(PLEX_MATH_REGULAR.to_owned());
    defs.families
        .insert(egui_metrics::diagram_family(), diagram);
    // egui's default monospace chain (Hack, then Ubuntu Light: the faces
    // sh-export measures column types with), then Plex Math.
    let mut diagram_mono = default_mono;
    diagram_mono.push(PLEX_MATH_REGULAR.to_owned());
    defs.families
        .insert(egui_metrics::diagram_mono_family(), diagram_mono);
    defs
}

/// Sets the five standard text styles to the Plex sizes on `style`.
pub fn apply_text_styles(style: &mut egui::Style) {
    let ts = &mut style.text_styles;
    ts.insert(TextStyle::Body, regular(BODY_SIZE));
    ts.insert(TextStyle::Button, regular(BUTTON_SIZE));
    ts.insert(TextStyle::Heading, semibold(HEADING_SIZE));
    ts.insert(TextStyle::Small, regular(SMALL_SIZE));
    ts.insert(TextStyle::Monospace, mono(MONO_SIZE));
}

/// Installs the app fonts and the Plex text styles (in both the light and
/// the dark style slot). Call once, before the first frame if possible;
/// egui applies it right away when no text was laid out yet this pass.
/// Calling it again is harmless (egui skips identical definitions).
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(definitions());
    ctx.all_styles_mut(apply_text_styles);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_family_starts_with_its_face_and_keeps_egui_fallbacks() {
        let defs = definitions();
        let fam = |f: &FontFamily| defs.families.get(f).cloned().unwrap();
        assert_eq!(fam(&FontFamily::Proportional)[0], PLEX_SANS_REGULAR);
        assert_eq!(fam(&MEDIUM)[0], PLEX_SANS_MEDIUM);
        assert_eq!(fam(&SEMIBOLD)[0], PLEX_SANS_SEMIBOLD);
        assert_eq!(fam(&FontFamily::Monospace)[0], PLEX_MONO_REGULAR);
        let default = FontDefinitions::default();
        let default_prop = &default.families[&FontFamily::Proportional];
        let diagram = fam(&egui_metrics::diagram_family());
        assert_eq!(
            &diagram[..default_prop.len()],
            &default_prop[..],
            "diagram family must start with egui's default proportional chain"
        );
        assert_eq!(diagram[0], "Ubuntu-Light");
        assert_eq!(diagram.last().unwrap(), PLEX_MATH_REGULAR);
        let default_mono = &default.families[&FontFamily::Monospace];
        let diagram_mono = fam(&egui_metrics::diagram_mono_family());
        assert_eq!(
            &diagram_mono[..default_mono.len()],
            &default_mono[..],
            "diagram-mono family must start with egui's default monospace chain"
        );
        assert_eq!(diagram_mono[..2], ["Hack", "Ubuntu-Light"]);
        assert_eq!(diagram_mono.last().unwrap(), PLEX_MATH_REGULAR);
        for f in [
            FontFamily::Proportional,
            MEDIUM.clone(),
            SEMIBOLD.clone(),
            FontFamily::Monospace,
        ] {
            let chain = fam(&f);
            assert_eq!(chain[1], PLEX_MATH_REGULAR, "{f:?}");
            for name in default.font_data.keys() {
                assert!(chain.contains(name), "{f:?} lacks fallback {name}");
            }
        }
        for name in defs.families.values().flatten() {
            assert!(defs.font_data.contains_key(name), "{name} has no data");
        }
    }

    #[test]
    fn embedded_fonts_are_truetype() {
        for name in [
            PLEX_SANS_REGULAR,
            PLEX_SANS_MEDIUM,
            PLEX_SANS_SEMIBOLD,
            PLEX_MONO_REGULAR,
            PLEX_MATH_REGULAR,
        ] {
            let data = &definitions().font_data[name];
            assert_eq!(&data.bytes()[..4], &[0, 1, 0, 0], "{name}");
        }
    }

    #[test]
    fn every_family_lays_out_text_after_install() {
        let ctx = egui::Context::default();
        install(&ctx);
        ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Panic);
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        ctx.fonts_mut(|f| {
            for font in [
                regular(13.0),
                medium(13.0),
                semibold(15.0),
                mono(12.0),
                diagram(13.0),
                diagram_mono(12.0),
            ] {
                let g = f.layout_no_wrap(
                    "orders.user_id ⌘K ✓".into(),
                    font.clone(),
                    egui::Color32::WHITE,
                );
                assert!(g.size().x > 50.0, "{font:?}: {:?}", g.size());
            }
        });
    }

    #[test]
    fn symbol_label_renders_under_kittest() {
        use egui_kittest::kittest::Queryable as _;
        let mut h = egui_kittest::Harness::builder()
            .with_context_setup(install)
            .build_ui(|ui| {
                ui.label("⌘K  ✓ saved");
                ui.heading("Heading ⌘ ✓");
                ui.label(egui::RichText::new("⌘ ✓").font(medium(13.0)));
                ui.label(egui::RichText::new("SELECT ✓ ⌘").monospace());
                ui.label(egui::RichText::new("⌘ ✓").font(diagram(13.0)));
                ui.label(egui::RichText::new("⌘ ✓").font(diagram_mono(12.0)));
            });
        h.run();
        h.get_by_label("⌘K  ✓ saved");
    }

    #[test]
    fn install_sets_plex_text_styles_in_both_slots() {
        let ctx = egui::Context::default();
        install(&ctx);
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let s = ctx.style_of(theme);
            assert_eq!(s.text_styles[&TextStyle::Body], regular(13.0));
            assert_eq!(s.text_styles[&TextStyle::Heading], semibold(15.0));
            assert_eq!(s.text_styles[&TextStyle::Small], regular(11.0));
            assert_eq!(s.text_styles[&TextStyle::Monospace], mono(12.0));
        }
    }
}
