//! Text measurement with the bundled fonts that resvg renders with (KTD10, KTD3).
//!
//! Two faces, both taken from the `epaint_default_fonts` crate (data only, no egui
//! dependency), exactly the bytes the canvas draws with:
//!
//! | [`DiagramFace`] | Face | Text styles |
//! |---|---|---|
//! | [`DiagramFace::Sans`] | Ubuntu Light (egui's default proportional face) | titles, column names, badges, labels, notes |
//! | [`DiagramFace::Mono`] | Hack Regular (egui's default monospace face) | column types ([`TextStyle::ColumnType`]) |
//!
//! Using the very same bytes as the canvas (the app's `diagram` and `diagram-mono`
//! font families) keeps the canvas and the exported SVG/PNG table sizes in
//! agreement (metrics parity).
//!
//! Text is shaped with `harfrust`, the shaper `usvg` uses for layout, so measured
//! widths match what resvg draws (kerning included). Characters Hack has no glyph
//! for are measured with Ubuntu Light, the next face in the canvas' `diagram-mono`
//! chain and the face resvg falls back to.
//!
//! **Bold:** no bold face is bundled (egui has none either), so [`TextStyle::Title`]
//! is measured and drawn with the same face; the SVG emphasises titles with size and
//! color only. This keeps parity with the egui canvas, which cannot bold either.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use harfrust::{Buffer, Direction, Font, ShapeOptions, ShapePlan, ShapePlanKey, ShaperFont};
use resvg::usvg::fontdb;
use sh_geometry::{Size, TextMetrics, TextStyle};

/// Entries kept in each width cache before it is cleared.
const WIDTH_CACHE_LIMIT: usize = 100_000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The sans face's bytes (egui's default proportional font, Ubuntu Light).
pub const FONT_DATA: &[u8] = epaint_default_fonts::UBUNTU_LIGHT;

/// The family name the sans face registers under in `fontdb`; the SVG's root
/// `font-family` names it first.
pub const FONT_FAMILY: &str = "Ubuntu";

/// The sans face's weight (Light). The SVG requests it so viewers that have the
/// Ubuntu family installed pick the same face.
pub const FONT_WEIGHT: u16 = 300;

/// The mono face's bytes (egui's default monospace font, Hack Regular), used for
/// column types.
pub const MONO_FONT_DATA: &[u8] = epaint_default_fonts::HACK_REGULAR;

/// The family name the mono face registers under in `fontdb`; column type
/// `<text>` elements name it first.
pub const MONO_FONT_FAMILY: &str = "Hack";

/// The mono face's weight (Regular).
pub const MONO_FONT_WEIGHT: u16 = 400;

/// The bundled face a [`TextStyle`] is measured and drawn with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagramFace {
    /// Ubuntu Light: everything except column types.
    Sans,
    /// Hack Regular: column types.
    Mono,
}

impl DiagramFace {
    pub const ALL: [DiagramFace; 2] = [DiagramFace::Sans, DiagramFace::Mono];

    /// [`DiagramFace::Mono`] for [`TextStyle::ColumnType`], else
    /// [`DiagramFace::Sans`]. The app's `EguiMetrics` maps styles the same way.
    pub fn of(style: TextStyle) -> Self {
        match style {
            TextStyle::ColumnType => DiagramFace::Mono,
            TextStyle::Title | TextStyle::Column | TextStyle::Small => DiagramFace::Sans,
        }
    }

    /// The face's TrueType bytes.
    pub fn data(self) -> &'static [u8] {
        match self {
            DiagramFace::Sans => FONT_DATA,
            DiagramFace::Mono => MONO_FONT_DATA,
        }
    }

    /// The family name the face registers under.
    pub fn family(self) -> &'static str {
        match self {
            DiagramFace::Sans => FONT_FAMILY,
            DiagramFace::Mono => MONO_FONT_FAMILY,
        }
    }

    /// The face's weight.
    pub fn weight(self) -> u16 {
        match self {
            DiagramFace::Sans => FONT_WEIGHT,
            DiagramFace::Mono => MONO_FONT_WEIGHT,
        }
    }
}

/// A `fontdb` database holding only the two bundled faces: `sans-serif`, `serif`,
/// `cursive` and `fantasy` map to Ubuntu, `monospace` to Hack. Rendering never
/// consults system fonts, so PNG output is identical on every machine.
pub fn font_database() -> fontdb::Database {
    let mut db = fontdb::Database::new();
    for face in DiagramFace::ALL {
        db.load_font_data(face.data().to_vec());
    }
    db.set_sans_serif_family(FONT_FAMILY);
    db.set_serif_family(FONT_FAMILY);
    db.set_monospace_family(MONO_FONT_FAMILY);
    db.set_cursive_family(FONT_FAMILY);
    db.set_fantasy_family(FONT_FAMILY);
    db
}

/// One bundled face, ready to shape.
#[derive(Clone)]
struct ShapedFace {
    font: Font,
    units_per_em: f32,
    /// `(ascender - descender + line_gap) / units_per_em`.
    line_height_em: f32,
    /// `(ascender + descender) / 2 / units_per_em` (descender is negative).
    baseline_em: f32,
    plans: Arc<Mutex<Vec<ShapePlan>>>,
}

impl ShapedFace {
    fn new(data: &'static [u8]) -> Self {
        // The bundled fonts are valid TrueType files; failing here is a build defect.
        let font = Font::new(data, 0).expect("bundled font parses");
        let metrics = font.metrics();
        let units_per_em = f32::from(metrics.units_per_em);
        let (line_height_em, baseline_em) = metrics
            .hhea_line
            .map(|l| {
                let (asc, desc, gap) = (
                    l.ascender.to_f32(),
                    l.descender.to_f32(),
                    l.line_gap.to_f32(),
                );
                (
                    (asc - desc + gap) / units_per_em,
                    (asc + desc) / 2.0 / units_per_em,
                )
            })
            .filter(|(h, b)| h.is_finite() && *h > 0.0 && b.is_finite())
            .unwrap_or((1.25, 0.35));
        ShapedFace {
            font,
            units_per_em,
            line_height_em,
            baseline_em,
            plans: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Sum of shaped advances of `text`, in font units.
    fn shape_units(&self, text: &str) -> i64 {
        if text.is_empty() {
            return 0;
        }
        let mut buffer = Buffer::new();
        buffer.push_str(text);
        buffer.set_direction(Direction::LeftToRight);
        buffer.guess_segment_properties();
        let key = ShapePlanKey::new(&self.font, buffer.script(), Direction::LeftToRight)
            .language(buffer.language());
        let shaper = ShaperFont::new(&self.font);
        let mut plans = lock(&self.plans);
        let index = match plans.iter().position(|p| key.matches(p)) {
            Some(i) => i,
            None => {
                plans.push(ShapePlan::new(
                    &self.font,
                    Direction::LeftToRight,
                    buffer.script(),
                    buffer.language(),
                    &[],
                ));
                plans.len() - 1
            }
        };
        let options = ShapeOptions::new().plan(Some(&plans[index]));
        if harfrust::shape(&shaper, &mut buffer, options).is_err() {
            return 0;
        }
        buffer
            .glyph_positions()
            .iter()
            .map(|p| i64::from(p.x_advance))
            .sum()
    }
}

/// Shaped advances of one string: `(mono units, sans units)`. Sans text has no
/// mono part; mono text has a sans part only for characters Hack lacks.
type Units = (i64, i64);

/// [`TextMetrics`] backed by the bundled fonts, shaped like resvg shapes them.
/// [`TextStyle::ColumnType`] is measured in Hack, every other style in Ubuntu Light
/// ([`DiagramFace::of`]).
///
/// Cheap to clone (fonts and caches are shared). Thread-safe: shape plans and
/// per-string widths (font units, so one entry serves every size) are cached behind
/// mutexes.
#[derive(Clone)]
pub struct ResvgMetrics {
    sans: ShapedFace,
    mono: ShapedFace,
    /// Shaped advances per string, one cache per [`DiagramFace`]; shaping is
    /// size-independent.
    sans_widths: Arc<Mutex<HashMap<String, Units>>>,
    mono_widths: Arc<Mutex<HashMap<String, Units>>>,
}

impl std::fmt::Debug for ResvgMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResvgMetrics")
            .field("units_per_em", &self.sans.units_per_em)
            .field("mono_units_per_em", &self.mono.units_per_em)
            .finish_non_exhaustive()
    }
}

impl Default for ResvgMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl ResvgMetrics {
    pub fn new() -> Self {
        ResvgMetrics {
            sans: ShapedFace::new(FONT_DATA),
            mono: ShapedFace::new(MONO_FONT_DATA),
            sans_widths: Arc::new(Mutex::new(HashMap::new())),
            mono_widths: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn face(&self, face: DiagramFace) -> &ShapedFace {
        match face {
            DiagramFace::Sans => &self.sans,
            DiagramFace::Mono => &self.mono,
        }
    }

    /// Line height for `style` in diagram units (from the style's face).
    pub fn line_height(&self, style: TextStyle) -> f32 {
        self.face(DiagramFace::of(style)).line_height_em * style.font_size()
    }

    /// Offset from a line's vertical center to its baseline for `style`: drawing text
    /// at `y = center + baseline_offset` centers the font's ascender..descender box.
    pub fn baseline_offset(&self, style: TextStyle) -> f32 {
        self.face(DiagramFace::of(style)).baseline_em * style.font_size()
    }

    /// Advance width of `text` in the sans face at `font_size`, in diagram units.
    pub fn advance(&self, text: &str, font_size: f32) -> f32 {
        self.advance_in(DiagramFace::Sans, text, font_size)
    }

    /// Advance width of `text` in `face` at `font_size`, in diagram units.
    pub fn advance_in(&self, face: DiagramFace, text: &str, font_size: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let cache = match face {
            DiagramFace::Sans => &self.sans_widths,
            DiagramFace::Mono => &self.mono_widths,
        };
        let cached = lock(cache).get(text).copied();
        let (mono, sans) = match cached {
            Some(u) => u,
            None => {
                let u = match face {
                    DiagramFace::Sans => (0, self.sans.shape_units(text)),
                    DiagramFace::Mono => self.mono_units(text),
                };
                let mut widths = lock(cache);
                if widths.len() >= WIDTH_CACHE_LIMIT {
                    widths.clear();
                }
                widths.insert(text.to_owned(), u);
                u
            }
        };
        let mut w = mono as f32 * font_size / self.mono.units_per_em;
        if sans != 0 {
            w += sans as f32 * font_size / self.sans.units_per_em;
        }
        w
    }

    /// `text` split into runs by the face resvg draws them in when they are written
    /// in the sans face: characters Ubuntu Light lacks and Hack has form Hack runs.
    /// Writing each run with its face explicitly keeps the drawn text equal to its
    /// measured width (resvg would otherwise switch whole runs to the fallback face).
    pub(crate) fn sans_runs<'t>(&self, text: &'t str) -> Vec<(DiagramFace, &'t str)> {
        let hack = ShaperFont::new(&self.mono.font);
        let ubuntu = ShaperFont::new(&self.sans.font);
        let face = |c: char| {
            if ubuntu.nominal_glyph(u32::from(c)).is_none()
                && hack.nominal_glyph(u32::from(c)).is_some()
            {
                DiagramFace::Mono
            } else {
                DiagramFace::Sans
            }
        };
        let mut runs: Vec<(DiagramFace, &str)> = Vec::new();
        let mut start = 0;
        let mut current = None;
        for (i, c) in text.char_indices() {
            let f = face(c);
            if let Some(prev) = current
                && prev != f
            {
                runs.push((prev, &text[start..i]));
                start = i;
            }
            current = Some(f);
        }
        if let Some(f) = current {
            runs.push((f, &text[start..]));
        }
        runs
    }

    /// Mono advances of `text`: runs of characters Hack covers are shaped with
    /// Hack, runs of characters it lacks (and Ubuntu Light has) with Ubuntu Light.
    fn mono_units(&self, text: &str) -> Units {
        let hack = ShaperFont::new(&self.mono.font);
        let ubuntu = ShaperFont::new(&self.sans.font);
        let use_sans = |c: char| {
            hack.nominal_glyph(u32::from(c)).is_none()
                && ubuntu.nominal_glyph(u32::from(c)).is_some()
        };
        if !text.chars().any(use_sans) {
            return (self.mono.shape_units(text), 0);
        }
        let (mut mono, mut sans) = (0, 0);
        let mut run_start = 0;
        let mut run_sans = false;
        for (i, c) in text.char_indices() {
            let s = use_sans(c);
            if i > 0 && s != run_sans {
                let run = &text[run_start..i];
                if run_sans {
                    sans += self.sans.shape_units(run);
                } else {
                    mono += self.mono.shape_units(run);
                }
                run_start = i;
            }
            run_sans = s;
        }
        let run = &text[run_start..];
        if run_sans {
            sans += self.sans.shape_units(run);
        } else {
            mono += self.mono.shape_units(run);
        }
        (mono, sans)
    }
}

impl TextMetrics for ResvgMetrics {
    fn measure(&self, text: &str, style: TextStyle) -> Size {
        Size::new(
            self.advance_in(DiagramFace::of(style), text, style.font_size()),
            self.line_height(style),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sans_runs_split_off_characters_only_hack_has() {
        let m = ResvgMetrics::new();
        assert_eq!(m.sans_runs("added"), vec![(DiagramFace::Sans, "added")]);
        assert_eq!(
            m.sans_runs("→ renamed"),
            vec![(DiagramFace::Mono, "→"), (DiagramFace::Sans, " renamed")]
        );
        assert!(m.sans_runs("").is_empty());
    }

    #[test]
    fn metrics_are_deterministic_and_scale_with_font_size() {
        let m = ResvgMetrics::new();
        assert_eq!(m.measure("", TextStyle::Column).w, 0.0);
        assert!(m.measure("", TextStyle::Column).h > 0.0);
        let a = m.measure("orders.user_id", TextStyle::Column).w;
        assert_eq!(
            a,
            ResvgMetrics::new()
                .measure("orders.user_id", TextStyle::Column)
                .w
        );
        // Titles use the same face (no bold): width scales with size only.
        let title = m.measure("orders.user_id", TextStyle::Title).w;
        assert!((title / a - 14.0 / 13.0).abs() < 1e-4, "{title} {a}");
        // The ellipsis and non-Latin text have real advances.
        assert!(m.measure(sh_geometry::ELLIPSIS, TextStyle::Column).w > 3.0);
        assert!(m.measure("Ünïcödé", TextStyle::Column).w > 30.0);
    }

    #[test]
    fn column_types_are_measured_in_hack_with_equal_advances() {
        let m = ResvgMetrics::new();
        assert_eq!(DiagramFace::of(TextStyle::ColumnType), DiagramFace::Mono);
        for style in [TextStyle::Title, TextStyle::Column, TextStyle::Small] {
            assert_eq!(DiagramFace::of(style), DiagramFace::Sans);
        }
        let size = TextStyle::ColumnType.font_size();
        // Monospace: every ASCII character (and the ellipsis) has one advance.
        let one = m.measure("i", TextStyle::ColumnType).w;
        assert!(one > 0.0);
        for s in ["W", "(", "?", " ", "2", sh_geometry::ELLIPSIS] {
            assert_eq!(m.measure(s, TextStyle::ColumnType).w, one, "{s:?}");
        }
        let label = "numeric(12, 2)?";
        let w = m.measure(label, TextStyle::ColumnType).w;
        assert!((w - one * label.len() as f32).abs() < 1e-3, "{w}");
        assert_eq!(w, m.advance_in(DiagramFace::Mono, label, size));
        // And it differs from the sans measurement of the same text.
        assert!((w - m.advance(label, size)).abs() > 2.0);
        assert!(m.line_height(TextStyle::ColumnType) > 0.0);
    }

    #[test]
    fn characters_hack_lacks_fall_back_to_ubuntu_light() {
        let m = ResvgMetrics::new();
        let size = TextStyle::ColumnType.font_size();
        // U+0181 (Latin capital B with hook) is in Ubuntu Light but not in Hack.
        let hooked_b = "\u{181}";
        let w = m.advance_in(DiagramFace::Mono, hooked_b, size);
        assert_eq!(w, m.advance(hooked_b, size));
        let mixed = format!("int{hooked_b}x");
        let expected = m.advance_in(DiagramFace::Mono, "int", size)
            + m.advance(hooked_b, size)
            + m.advance_in(DiagramFace::Mono, "x", size);
        let got = m.advance_in(DiagramFace::Mono, &mixed, size);
        assert!((got - expected).abs() < 1e-3, "{got} {expected}");
    }

    #[test]
    fn metrics_are_shareable_across_threads() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ResvgMetrics>();
    }

    #[test]
    fn database_holds_only_the_two_bundled_faces() {
        let db = font_database();
        let mut faces: Vec<_> = db
            .faces()
            .map(|f| (f.families[0].0.clone(), f.weight.0, f.monospaced))
            .collect();
        faces.sort();
        assert_eq!(
            faces,
            vec![
                (MONO_FONT_FAMILY.to_owned(), MONO_FONT_WEIGHT, true),
                (FONT_FAMILY.to_owned(), FONT_WEIGHT, false),
            ]
        );
        assert_eq!(db.family_name(&fontdb::Family::Monospace), MONO_FONT_FAMILY);
        assert_eq!(db.family_name(&fontdb::Family::SansSerif), FONT_FAMILY);
    }
}
