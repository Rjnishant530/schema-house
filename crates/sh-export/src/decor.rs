//! Decorations for [`crate::export_svg_decorated`]: per-table and per-edge marks,
//! ghost styling and a legend drawn over the normal diagram (migration-review U7,
//! KTD13).
//!
//! This module knows nothing about diffs: a caller (the review) maps its own states
//! to [`Tone`]s, captions, badges and legend rows. Decorations never change table
//! geometry. Captions and badges sit on a line just above a table, column glyphs just
//! left of it, the header count inside the header (the title is elided further to
//! make room), and the legend below the content. Every caller string is written as a
//! text node through the SVG writer's escaping; only fixed class names and colors
//! derived from [`Tone`] reach attributes.

use std::collections::{BTreeMap, HashMap};

use sh_geometry::{EdgeGeometry, EdgeKind, ExtraEdge};
use sh_model::QualifiedName;

use crate::color::{Rgba, Theme};

/// The color family of a mark. Every tone also has a fixed class name in the SVG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tone {
    /// Green (class `positive`).
    Positive,
    /// Red (class `negative`).
    Negative,
    /// Blue (class `accent`).
    Accent,
    /// Amber (class `warning`).
    Warning,
    /// The theme's border gray (class `neutral`).
    Neutral,
}

impl Tone {
    pub const ALL: [Tone; 5] = [
        Tone::Positive,
        Tone::Negative,
        Tone::Accent,
        Tone::Warning,
        Tone::Neutral,
    ];

    /// The tone's color in `theme`.
    pub fn color(self, theme: Theme) -> Rgba {
        let dark = theme == Theme::Dark;
        match self {
            Tone::Positive if dark => Rgba::rgb(0x66, 0xbb, 0x6a),
            Tone::Positive => Rgba::rgb(0x2e, 0x7d, 0x32),
            Tone::Negative if dark => Rgba::rgb(0xef, 0x53, 0x50),
            Tone::Negative => Rgba::rgb(0xc6, 0x28, 0x28),
            Tone::Accent if dark => Rgba::rgb(0x64, 0xb5, 0xf6),
            Tone::Accent => Rgba::rgb(0x15, 0x65, 0xc0),
            Tone::Warning if dark => Rgba::rgb(0xff, 0xb7, 0x4d),
            Tone::Warning => Rgba::rgb(0xb2, 0x6a, 0x00),
            Tone::Neutral => theme.palette().table_border,
        }
    }

    /// The fixed class name written on decorated groups.
    pub fn class(self) -> &'static str {
        match self {
            Tone::Positive => "positive",
            Tone::Negative => "negative",
            Tone::Accent => "accent",
            Tone::Warning => "warning",
            Tone::Neutral => "neutral",
        }
    }
}

/// Marks drawn over the diagram. `Decorations::default()` draws nothing extra.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Decorations {
    /// Per-table marks; tables not listed are drawn as usual.
    pub tables: BTreeMap<QualifiedName, TableDecoration>,
    /// Per-edge marks, keyed by [`EdgeKey::of`]; edges not listed are drawn as usual.
    pub edges: HashMap<EdgeKey, EdgeDecoration>,
    /// Lines drawn although their source table does not have the key in the schema
    /// (`DiagramGeometry::build_with_extra_edges`); key them as
    /// `EdgeKey { kind: EdgeKind::Extra, fk_index: <position here>, .. }`.
    pub extra_edges: Vec<ExtraEdge>,
    /// Fade every table and edge that has no decoration.
    pub dim_undecorated: bool,
    /// Rows of a legend box drawn below the content; empty draws no legend.
    pub legend: Vec<LegendRow>,
}

/// How one table is marked.
#[derive(Debug, Clone, PartialEq)]
pub struct TableDecoration {
    /// Border color (drawn thicker than usual) and caption color.
    pub tone: Tone,
    /// A ghost: dotted border (distinct from views' dashed one) and faded.
    pub ghost: bool,
    /// Text on the line above the table (e.g. a glyph and a word); empty draws none.
    pub caption: String,
    /// Short text drawn right-aligned inside the header (e.g. a removed-column count).
    pub header_count: Option<String>,
    /// Small outlined labels after the caption (e.g. constraint and index changes).
    pub badges: Vec<TableBadge>,
    /// Marked columns by name: the row is tinted and the glyph drawn left of it.
    pub columns: BTreeMap<String, ColumnDecoration>,
}

impl TableDecoration {
    /// A decoration with only a tone (no caption, count, badges or columns).
    pub fn new(tone: Tone) -> TableDecoration {
        TableDecoration {
            tone,
            ghost: false,
            caption: String::new(),
            header_count: None,
            badges: Vec::new(),
            columns: BTreeMap::new(),
        }
    }
}

/// A small outlined label on a table's caption line.
#[derive(Debug, Clone, PartialEq)]
pub struct TableBadge {
    pub tone: Tone,
    pub text: String,
}

/// How one column row is marked.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnDecoration {
    pub tone: Tone,
    /// Drawn just left of the table, on the row (e.g. `+`, `~`).
    pub glyph: String,
}

/// Identifies one drawn edge: the fields of `sh_geometry::EdgeGeometry` that
/// name its foreign key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EdgeKey {
    pub kind: EdgeKind,
    pub source: QualifiedName,
    /// The key's position in the source table's foreign keys, or in
    /// [`Decorations::extra_edges`] for [`EdgeKind::Extra`].
    pub fk_index: usize,
}

impl EdgeKey {
    pub fn of(edge: &EdgeGeometry) -> EdgeKey {
        EdgeKey {
            kind: edge.kind,
            source: edge.source.clone(),
            fk_index: edge.fk_index,
        }
    }
}

/// How one relationship line is marked.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeDecoration {
    /// Line color (drawn thicker than usual).
    pub tone: Tone,
    /// A ghost line: dashed.
    pub ghost: bool,
    /// Text at the middle of the line (e.g. a glyph); empty draws none.
    pub label: String,
}

/// One row of the legend.
#[derive(Debug, Clone, PartialEq)]
pub struct LegendRow {
    /// A sample mark before the text; `None` for a text-only row (e.g. a warning).
    pub swatch: Option<Swatch>,
    pub text: String,
}

/// A legend sample: a small table box or a line segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Swatch {
    Table { tone: Tone, ghost: bool },
    Edge { tone: Tone, ghost: bool },
}
