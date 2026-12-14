//! Egui-free diagram geometry (KTD10): table boxes, column anchors, orthogonal edge
//! routes, cardinality markers and a spatial index.
//!
//! One model drives canvas rendering and hit-testing, auto-layout sizing and SVG/PNG
//! export. Text is measured through [`TextMetrics`]; heights come from
//! [`GeometryStyle`] alone, so implementations only affect widths.
//!
//! Coordinates are diagram units (pixels at zoom 1.0), +x right, +y down. A table's
//! top-left corner is its `TableLayout { x, y }`.

pub mod diagram;
pub mod edges;
pub mod geom;
pub mod markers;
pub mod metrics;
pub mod spatial;
pub mod style;
pub mod table;

pub use diagram::{DiagramGeometry, DiagramHit, ExtraEdge};
pub use edges::{Anchor, EdgeGeometry, EdgeKind, route};
pub use geom::{Point, Rect, Side, Size};
pub use markers::{Cardinality, FkCardinality, fk_cardinality};
pub use metrics::{ApproxMetrics, ELLIPSIS, TextMetrics, TextStyle, elide};
pub use spatial::SpatialIndex;
pub use style::GeometryStyle;
pub use table::{
    ColumnRow, NULLABLE_MARK, TableGeometry, TableHit, elide_type, table_size, table_title,
    type_label,
};
