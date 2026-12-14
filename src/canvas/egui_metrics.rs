//! `sh_geometry::TextMetrics` backed by egui's fonts.
//!
//! [`EguiMetrics`] holds a clone of the `egui::Context` (which is `Send +
//! Sync`) and measures through `Context::fonts_mut`, so geometry jobs can use
//! it from tokio worker threads. Fonts exist only after the first frame, so
//! the app creates it on the first frame and uses [`AppMetrics::Approx`]
//! before that (and in headless state-machine tests).
//!
//! These metrics are for drawing and hit-testing only. Layout and placement
//! measure with the canonical layout metric in `sh_pipeline` (KTD1).
//!
//! Parity with `sh-export` (KTD2, KTD3): the export measures with Ubuntu
//! Light, egui's default proportional face, and with Hack, egui's default
//! monospace face, for column types; it applies **no bold factor** to titles.
//! The app frame uses IBM Plex, so this impl measures (and the canvas draws)
//! with two named families instead, which `crate::app::fonts::install`
//! installs: [`TextStyle::ColumnType`] uses [`DIAGRAM_MONO_FAMILY`] (egui's
//! default monospace chain, Hack first), every other [`TextStyle`] uses
//! [`DIAGRAM_FAMILY`] (egui's default proportional chain, Ubuntu Light
//! first), always at `TextStyle::font_size()`. The families must be installed
//! before the canvas lays out text.

use std::sync::LazyLock;

use eframe::egui;
use egui::{Color32, FontFamily, FontId};
use sh_geometry::{ApproxMetrics, Size, TextMetrics, TextStyle};

/// Name of the font family canvas table text uses (Ubuntu Light, the face
/// `sh-export` measures and embeds).
pub const DIAGRAM_FAMILY: &str = "diagram";

/// Name of the font family canvas column types use (Hack, the monospace face
/// `sh-export` measures and embeds for them).
pub const DIAGRAM_MONO_FAMILY: &str = "diagram-mono";

static DIAGRAM: LazyLock<FontFamily> = LazyLock::new(|| FontFamily::Name(DIAGRAM_FAMILY.into()));
static DIAGRAM_MONO: LazyLock<FontFamily> =
    LazyLock::new(|| FontFamily::Name(DIAGRAM_MONO_FAMILY.into()));

/// The diagram font family ([`DIAGRAM_FAMILY`]).
pub fn diagram_family() -> FontFamily {
    DIAGRAM.clone()
}

/// The diagram's monospace font family ([`DIAGRAM_MONO_FAMILY`]).
pub fn diagram_mono_family() -> FontFamily {
    DIAGRAM_MONO.clone()
}

/// Measures text with the egui context's diagram fonts.
#[derive(Clone)]
pub struct EguiMetrics {
    ctx: egui::Context,
}

impl std::fmt::Debug for EguiMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EguiMetrics")
    }
}

impl EguiMetrics {
    /// `ctx` must have run at least one frame (egui has no fonts before).
    pub fn new(ctx: egui::Context) -> Self {
        EguiMetrics { ctx }
    }

    /// The font a [`TextStyle`] is drawn with (canvas and metrics agree):
    /// [`diagram_mono_family`] for [`TextStyle::ColumnType`], else
    /// [`diagram_family`].
    pub fn font_id(style: TextStyle) -> FontId {
        let family = match style {
            TextStyle::ColumnType => diagram_mono_family(),
            TextStyle::Title | TextStyle::Column | TextStyle::Small => diagram_family(),
        };
        FontId::new(style.font_size(), family)
    }
}

impl TextMetrics for EguiMetrics {
    fn measure(&self, text: &str, style: TextStyle) -> Size {
        let font = Self::font_id(style);
        self.ctx.fonts_mut(|f| {
            let line = f.row_height(&font);
            if text.is_empty() {
                return Size::new(0.0, line);
            }
            // Single line: newlines would break the row geometry.
            let one_line: String = text
                .chars()
                .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
                .collect();
            let galley = f.layout_no_wrap(one_line, font.clone(), Color32::WHITE);
            Size::new(galley.size().x, line)
        })
    }
}

/// The metrics the canvas draws and hit-tests with. Drawing only: layout
/// and placement never receive them. Every coordinate a document stores is
/// computed with the canonical layout metric (`sh_pipeline::layout_metrics`,
/// KTD1), so it does not depend on the display, the egui frame or whether
/// the first frame has run.
#[derive(Debug, Clone)]
pub enum AppMetrics {
    Egui(EguiMetrics),
    Approx(ApproxMetrics),
}

impl Default for AppMetrics {
    fn default() -> Self {
        AppMetrics::Approx(ApproxMetrics)
    }
}

impl AppMetrics {
    pub fn is_egui(&self) -> bool {
        matches!(self, AppMetrics::Egui(_))
    }
}

impl TextMetrics for AppMetrics {
    fn measure(&self, text: &str, style: TextStyle) -> Size {
        match self {
            AppMetrics::Egui(m) => m.measure(text, style),
            AppMetrics::Approx(m) => m.measure(text, style),
        }
    }
}
