//! Layout constants shared by the canvas, export and auto-layout.

/// Sizes and spacing of table boxes and edges, in diagram units (pixels at zoom 1.0).
///
/// Heights are fixed by the style (not measured) so every [`crate::TextMetrics`]
/// implementation yields identical table heights; only widths depend on metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct GeometryStyle {
    /// Height of the title bar; also the full height of a collapsed table.
    pub header_height: f32,
    /// Height of one column row.
    pub row_height: f32,
    /// Horizontal inner padding on both sides of the header and rows.
    pub padding_x: f32,
    /// Space reserved at the start of each row for the PK/FK badge.
    pub badge_width: f32,
    /// Minimum gap between a column's name and its type.
    pub column_gap: f32,
    /// Table width bounds; text that doesn't fit is elided by the renderer.
    pub min_width: f32,
    pub max_width: f32,
    /// Length of the straight horizontal segment leaving each anchor (room for markers).
    pub edge_stub: f32,
    /// How far a self-referencing loop extends beyond the table border (>= `edge_stub`).
    pub self_loop_offset: f32,
    /// Extent of a cardinality marker, used to inflate edge bounds for culling.
    pub marker_size: f32,
    /// Title shows `schema.name` (unquoted) when the schema is non-empty; else `name`.
    pub qualified_titles: bool,
    /// Cell size of the uniform-grid spatial index.
    pub spatial_cell: f32,
}

impl Default for GeometryStyle {
    fn default() -> Self {
        GeometryStyle {
            header_height: 32.0,
            row_height: 24.0,
            padding_x: 10.0,
            badge_width: 18.0,
            column_gap: 16.0,
            min_width: 160.0,
            max_width: 420.0,
            edge_stub: 20.0,
            self_loop_offset: 28.0,
            marker_size: 12.0,
            qualified_titles: true,
            spatial_cell: 256.0,
        }
    }
}
