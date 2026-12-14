//! Text measurement seam (KTD10).
//!
//! The app implements [`TextMetrics`] with egui fonts and `sh-export` with the bundled
//! font resvg uses; [`ApproxMetrics`] is a deterministic, font-free implementation for
//! tests and headless layout. Font sizes live on [`TextStyle`] so every implementation
//! measures the same logical styles.

use std::borrow::Cow;

use crate::geom::Size;

/// The logical text styles drawn inside a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextStyle {
    /// Table title in the header (bold).
    Title,
    /// Column name.
    Column,
    /// Column data type (right-aligned, usually dimmer).
    ColumnType,
    /// Badges, labels, notes metadata.
    Small,
}

impl TextStyle {
    pub const ALL: [TextStyle; 4] = [
        TextStyle::Title,
        TextStyle::Column,
        TextStyle::ColumnType,
        TextStyle::Small,
    ];

    /// Font size in diagram units (points at zoom 1.0). Single source of truth.
    pub fn font_size(self) -> f32 {
        match self {
            TextStyle::Title => 14.0,
            TextStyle::Column => 13.0,
            TextStyle::ColumnType => 12.0,
            TextStyle::Small => 11.0,
        }
    }

    pub fn is_bold(self) -> bool {
        matches!(self, TextStyle::Title)
    }
}

/// Measures single-line text. Implementations must be deterministic and must not
/// shape across lines: newlines are treated as ordinary characters.
pub trait TextMetrics {
    /// Size of `text` laid out on one line in `style`. Empty text has width 0 and the
    /// style's line height.
    fn measure(&self, text: &str, style: TextStyle) -> Size;
}

impl<T: TextMetrics + ?Sized> TextMetrics for &T {
    fn measure(&self, text: &str, style: TextStyle) -> Size {
        (**self).measure(text, style)
    }
}

/// Deterministic font-free metrics: fixed per-character width factors (in ems) times
/// the style's font size, `1.06x` for bold, line height `1.25 x font size`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApproxMetrics;

impl ApproxMetrics {
    pub const LINE_HEIGHT_FACTOR: f32 = 1.25;
    pub const BOLD_FACTOR: f32 = 1.06;

    /// Advance width of `c` in ems.
    pub fn char_em(c: char) -> f32 {
        match c {
            ' ' => 0.28,
            'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' | '`' => 0.28,
            '(' | ')' | '[' | ']' | '{' | '}' => 0.34,
            'f' | 't' | 'r' => 0.38,
            'm' | 'w' | 'M' | 'W' | '@' => 0.85,
            'A'..='Z' => 0.66,
            '0'..='9' => 0.56,
            c if c.is_ascii() => 0.52,
            '\u{0300}'..='\u{036F}' | '\u{200B}'..='\u{200D}' => 0.0,
            c if is_wide(c) => 1.0,
            _ => 0.6,
        }
    }
}

/// East Asian wide / fullwidth and emoji ranges (approximate).
fn is_wide(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1FAFF
        | 0x20000..=0x3FFFD)
}

impl TextMetrics for ApproxMetrics {
    fn measure(&self, text: &str, style: TextStyle) -> Size {
        let size = style.font_size();
        let ems: f32 = text.chars().map(ApproxMetrics::char_em).sum();
        let bold = if style.is_bold() {
            ApproxMetrics::BOLD_FACTOR
        } else {
            1.0
        };
        Size::new(ems * size * bold, size * ApproxMetrics::LINE_HEIGHT_FACTOR)
    }
}

/// The ellipsis appended by [`elide`].
pub const ELLIPSIS: &str = "…";

/// Shortens `text` so it fits in `max_width`, appending [`ELLIPSIS`] when cut.
///
/// Returns the text unchanged when it fits, and an empty string when not even the
/// ellipsis fits. Cuts only at char boundaries. Canvas and export both call this so
/// they truncate identically for a given metrics implementation.
pub fn elide<'a>(
    text: &'a str,
    max_width: f32,
    style: TextStyle,
    metrics: &dyn TextMetrics,
) -> Cow<'a, str> {
    if metrics.measure(text, style).w <= max_width {
        return Cow::Borrowed(text);
    }
    if metrics.measure(ELLIPSIS, style).w > max_width {
        return Cow::Borrowed("");
    }
    // Char boundaries of every prefix (excluding the full text, which didn't fit).
    let bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let fits = |n: usize| {
        let mut s = String::with_capacity(bounds[n] + ELLIPSIS.len());
        s.push_str(&text[..bounds[n]]);
        s.push_str(ELLIPSIS);
        metrics.measure(&s, style).w <= max_width
    };
    // Largest n in [0, len) with fits(n); fits(0) holds (ellipsis alone fits).
    let (mut lo, mut hi) = (0usize, bounds.len());
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let mut out = text[..bounds[lo]].trim_end().to_string();
    out.push_str(ELLIPSIS);
    Cow::Owned(out)
}
