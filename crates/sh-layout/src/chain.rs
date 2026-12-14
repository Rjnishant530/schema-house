//! Chain layout (focus-views KTD8): the tables of a foreign-key path left
//! to right in path order, `layer_gap` apart and vertically centred on one
//! line, each sized like every other layout (`table_size`).

use std::collections::BTreeMap;

use sh_geometry::{GeometryStyle, TextMetrics};
use sh_model::limits::clamp_coord;
use sh_model::{DiagramDoc, QualifiedName, SchemaModel};

use crate::{LayoutConfig, LayoutResult, table_block_size};

/// Positions for `path` (first table at the origin, the next ones to its
/// right). A table named twice keeps its first place. Pure and
/// deterministic: equal input gives equal coordinates.
pub fn chain_layout(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    path: &[QualifiedName],
    metrics: &dyn TextMetrics,
    style: &GeometryStyle,
    config: &LayoutConfig,
) -> LayoutResult {
    let sizes: Vec<(i64, i64)> = path
        .iter()
        .map(|n| table_block_size(schema, doc, n, metrics, style))
        .collect();
    let tallest = sizes.iter().map(|s| s.1).max().unwrap_or(0);
    let mut positions = BTreeMap::new();
    let mut x = 0i64;
    for (name, &(w, h)) in path.iter().zip(&sizes) {
        if positions.contains_key(name) {
            continue;
        }
        positions.insert(
            name.clone(),
            (clamp_coord(x), clamp_coord((tallest - h) / 2)),
        );
        x += w + i64::from(config.layer_gap);
    }
    LayoutResult { positions }
}
