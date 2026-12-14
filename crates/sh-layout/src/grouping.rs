//! AI arrangement (KTD11): the model proposes groups (name + membership), never
//! coordinates; this module validates them and lays them out, so AI output can never
//! produce overlapping or off-canvas layouts.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use sh_geometry::{GeometryStyle, TextMetrics};
use sh_model::limits::{MAX_AREAS, MAX_IDENT_BYTES, clamp_coord, clamp_size};
use sh_model::{DiagramDoc, QualifiedName, SchemaModel};

use crate::pack::{pack_rows, target_width};
use crate::{Graph, LayeredLayout, current_top_left, layered, truncate};

/// One proposed group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiGroup {
    /// Becomes the area label. Must be non-blank, at most `MAX_IDENT_BYTES`, unique.
    pub name: String,
    /// Member tables. Order is not significant (members are laid out by FK structure,
    /// then name). May be empty: such a group is ignored (no area).
    pub tables: Vec<QualifiedName>,
    /// Position of the group among groups: ascending; groups without `order` come after
    /// all ordered ones; ties keep input order.
    pub order: Option<u32>,
}

/// The validated shape of an AI arrangement answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiGroupings {
    pub groups: Vec<AiGroup>,
}

/// A proposed area for one group: its rectangle (contains every member) and members
/// (sorted). The caller picks area ids and sets each member's `TableLayout::area`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupArea {
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub tables: Vec<QualifiedName>,
}

/// Positions for every visible table (grouped and ungrouped) plus one area per non-empty
/// group, in group order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupingResult {
    pub positions: BTreeMap<QualifiedName, (i32, i32)>,
    pub areas: Vec<GroupArea>,
}

/// Why an AI arrangement was rejected. Nothing is applied on error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupingError {
    /// More groups than a diagram may have areas (`MAX_AREAS`).
    TooManyGroups { limit: usize, actual: usize },
    /// Group number `group` (0-based, input order) has a blank name.
    EmptyName { group: usize },
    /// Group name longer than `MAX_IDENT_BYTES` bytes.
    NameTooLong {
        group: usize,
        limit: usize,
        actual: usize,
    },
    /// Two groups share a name.
    DuplicateName(String),
    /// A group names a table that isn't in the schema.
    UnknownTable { group: String, table: QualifiedName },
    /// A group names a hidden table (or a table of a hidden schema).
    HiddenTable { group: String, table: QualifiedName },
    /// A table appears twice (in one group or in two).
    DuplicateTable { table: QualifiedName },
}

impl fmt::Display for GroupingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let t = |q: &QualifiedName| truncate(&q.to_string());
        match self {
            GroupingError::TooManyGroups { limit, actual } => {
                write!(f, "too many groups: {actual} (limit {limit})")
            }
            GroupingError::EmptyName { group } => write!(f, "group {} has no name", group + 1),
            GroupingError::NameTooLong {
                group,
                limit,
                actual,
            } => write!(
                f,
                "group {} name is {actual} bytes (limit {limit})",
                group + 1
            ),
            GroupingError::DuplicateName(n) => {
                write!(f, "two groups are named \"{}\"", truncate(n))
            }
            GroupingError::UnknownTable { group, table } => write!(
                f,
                "group \"{}\" names unknown table {}",
                truncate(group),
                t(table)
            ),
            GroupingError::HiddenTable { group, table } => write!(
                f,
                "group \"{}\" names hidden table {}",
                truncate(group),
                t(table)
            ),
            GroupingError::DuplicateTable { table } => {
                write!(f, "table {} is in more than one group", t(table))
            }
        }
    }
}

impl std::error::Error for GroupingError {}

/// [`LayeredLayout::default()`]`.apply_groupings(...)`.
pub fn apply_groupings(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    groupings: &AiGroupings,
    metrics: &dyn TextMetrics,
    style: &GeometryStyle,
) -> Result<GroupingResult, GroupingError> {
    LayeredLayout::default().apply_groupings(schema, doc, groupings, metrics, style)
}

impl LayeredLayout {
    /// Validates `groupings`, lays out each group's members (FKs inside the group only),
    /// wraps each in a padded area, then packs the areas (in group order) and a final
    /// block of ungrouped visible tables into rows. The whole arrangement starts at the
    /// top-left of the visible tables' current positions (or `(0, 0)`). Pure.
    pub fn apply_groupings(
        &self,
        schema: &SchemaModel,
        doc: &DiagramDoc,
        groupings: &AiGroupings,
        metrics: &dyn TextMetrics,
        style: &GeometryStyle,
    ) -> Result<GroupingResult, GroupingError> {
        validate(schema, doc, groupings)?;
        let cfg = &self.config;

        let mut order: Vec<usize> = (0..groupings.groups.len())
            .filter(|&i| !groupings.groups[i].tables.is_empty())
            .collect();
        order.sort_by_key(|&i| {
            let o = groupings.groups[i].order;
            (o.is_none(), o, i)
        });

        let pad = cfg.area_padding.max(0) as i64;
        let label_h = cfg.area_label_height.max(0) as i64;
        // (graph, block, group)
        let mut blocks: Vec<(Graph, layered::Block, Option<&AiGroup>)> = Vec::new();
        let mut grouped: BTreeSet<&QualifiedName> = BTreeSet::new();
        for &i in &order {
            let group = &groupings.groups[i];
            let mut names = group.tables.clone();
            names.sort();
            grouped.extend(group.tables.iter());
            let g = Graph::from_names(names, schema, doc, metrics, style);
            let b = layered::layout_graph(&g.sizes, &g.edges, cfg, None);
            blocks.push((g, b, Some(group)));
        }
        let ungrouped = Graph::build(schema, doc, metrics, style, |n| !grouped.contains(n));
        if !ungrouped.names.is_empty() {
            let b = layered::layout_graph(&ungrouped.sizes, &ungrouped.edges, cfg, None);
            blocks.push((ungrouped, b, None));
        }

        // Outer size of each block: areas get padding and label space.
        let outer: Vec<(i64, i64)> = blocks
            .iter()
            .map(|(_, b, group)| match group {
                Some(_) => (b.w + 2 * pad, b.h + 2 * pad + label_h),
                None => (b.w, b.h),
            })
            .collect();
        let gap = cfg.component_gap.max(0) as i64;
        let packed = pack_rows(&outer, target_width(&outer, gap, cfg.aspect_ratio), gap);

        let visible = schema.tables.keys().filter(|n| !doc.is_hidden(n));
        let origin = current_top_left(visible, doc).unwrap_or((0, 0));
        let mut result = GroupingResult::default();
        for (((g, b, group), &(ox, oy)), &(w, h)) in
            blocks.iter().zip(&packed.positions).zip(&outer)
        {
            let (bx, by) = (origin.0 + ox, origin.1 + oy);
            let inner = match group {
                Some(_) => (bx + pad, by + pad + label_h),
                None => (bx, by),
            };
            result
                .positions
                .extend(g.result(&b.positions, inner).positions);
            if let Some(group) = group {
                result.areas.push(GroupArea {
                    label: group.name.clone(),
                    x: clamp_coord(bx),
                    y: clamp_coord(by),
                    w: clamp_size(w),
                    h: clamp_size(h),
                    tables: g.names.clone(),
                });
            }
        }
        Ok(result)
    }
}

fn validate(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    groupings: &AiGroupings,
) -> Result<(), GroupingError> {
    let groups = &groupings.groups;
    if groups.len() > MAX_AREAS {
        return Err(GroupingError::TooManyGroups {
            limit: MAX_AREAS,
            actual: groups.len(),
        });
    }
    let mut names: BTreeSet<&str> = BTreeSet::new();
    let mut seen: BTreeSet<&QualifiedName> = BTreeSet::new();
    for (i, g) in groups.iter().enumerate() {
        if g.name.trim().is_empty() {
            return Err(GroupingError::EmptyName { group: i });
        }
        if g.name.len() > MAX_IDENT_BYTES {
            return Err(GroupingError::NameTooLong {
                group: i,
                limit: MAX_IDENT_BYTES,
                actual: g.name.len(),
            });
        }
        if !names.insert(g.name.as_str()) {
            return Err(GroupingError::DuplicateName(g.name.clone()));
        }
        for t in &g.tables {
            if schema.table(t).is_none() {
                return Err(GroupingError::UnknownTable {
                    group: g.name.clone(),
                    table: t.clone(),
                });
            }
            if doc.is_hidden(t) {
                return Err(GroupingError::HiddenTable {
                    group: g.name.clone(),
                    table: t.clone(),
                });
            }
            if !seen.insert(t) {
                return Err(GroupingError::DuplicateTable { table: t.clone() });
            }
        }
    }
    Ok(())
}
