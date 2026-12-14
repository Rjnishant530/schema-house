//! Layered layout of a foreign-key graph: components → rust-sugiyama → real-size
//! correction → packing (KTD11).
//!
//! Layers run left to right (referenced tables first) because relationship lines anchor on
//! the left/right borders of tables. rust-sugiyama only decides each table's layer and its
//! order and approximate position within the layer; the correction pass then assigns
//! coordinates from the real table sizes: each layer is a column as wide as its widest
//! table, and tables in a column are stacked with at least `node_gap` between them, as
//! close as possible to their Sugiyama position. Overlap is impossible by construction.
//!
//! rust-sugiyama 0.4.0 notes (read from its source):
//! - it asserts on graphs whose only cycles are self-loops (cycle removal reverses the loop,
//!   which is still a loop), so self-references and duplicate edges are removed first;
//! - its internals use `HashMap`s; positions come out in hash order, so we key everything
//!   by node index and only use its layer/order/position values;
//! - any panic or malformed output is caught and replaced by a deterministic BFS layering.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};

use petgraph::stable_graph::{NodeIndex, StableDiGraph};
use rust_sugiyama::configure::{Config, CrossingMinimization, RankingType};
use sh_model::Area;

use crate::pack::{grid, pack_rows, target_width};
use crate::{Graph, LayoutConfig, LayoutResult};

/// Positions (top-left, relative to the block's top-left at `(0, 0)`) indexed like the
/// input sizes, and the block's size.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Block {
    pub positions: Vec<(i64, i64)>,
    pub w: i64,
    pub h: i64,
}

impl Block {
    fn fits(&self, w: i64, h: i64) -> bool {
        self.w <= w && self.h <= h
    }
}

/// Lays out a whole graph: connected components (≥ 2 tables) are laid out in layers and
/// packed into rows, largest first (ties: smallest table index, i.e. name order); isolated
/// tables follow in a name-ordered grid below. `max_width` caps the packing row width.
pub(crate) fn layout_graph(
    sizes: &[(i64, i64)],
    edges: &[(usize, usize)],
    cfg: &LayoutConfig,
    max_width: Option<i64>,
) -> Block {
    let n = sizes.len();
    if n == 0 {
        return Block::default();
    }
    let comps = components_of(n, edges);
    // Node → (component, index within it), to bucket edges in one pass.
    let mut home = vec![(0usize, 0usize); n];
    for (c, comp) in comps.iter().enumerate() {
        for (l, &g) in comp.iter().enumerate() {
            home[g] = (c, l);
        }
    }
    let mut comp_edges: Vec<Vec<(usize, usize)>> = vec![Vec::new(); comps.len()];
    for &(a, b) in edges {
        comp_edges[home[a].0].push((home[a].1, home[b].1));
    }
    let mut components: Vec<(Vec<usize>, Block)> = Vec::new();
    let mut isolated: Vec<usize> = Vec::new();
    for (comp, local_edges) in comps.into_iter().zip(comp_edges) {
        if comp.len() == 1 {
            isolated.push(comp[0]);
            continue;
        }
        let local_sizes: Vec<(i64, i64)> = comp.iter().map(|&i| sizes[i]).collect();
        let block = layered_component(&local_sizes, &local_edges, cfg);
        components.push((comp, block));
    }
    components.sort_by(|a, b| {
        let area = |c: &(Vec<usize>, Block)| c.1.w as i128 * c.1.h as i128;
        area(b).cmp(&area(a)).then(a.0[0].cmp(&b.0[0]))
    });

    let comp_sizes: Vec<(i64, i64)> = components.iter().map(|c| (c.1.w, c.1.h)).collect();
    let iso_sizes: Vec<(i64, i64)> = isolated.iter().map(|&i| sizes[i]).collect();
    let all: Vec<(i64, i64)> = comp_sizes.iter().chain(&iso_sizes).copied().collect();
    let mut width = target_width(&all, cfg.component_gap as i64, cfg.aspect_ratio);
    if let Some(max) = max_width {
        width = width.min(max.max(1));
    }

    let mut out = Block {
        positions: vec![(0, 0); n],
        w: 0,
        h: 0,
    };
    let packed = pack_rows(&comp_sizes, width, cfg.component_gap as i64);
    for ((comp, block), &(ox, oy)) in components.iter().zip(&packed.positions) {
        for (&g, &(x, y)) in comp.iter().zip(&block.positions) {
            out.positions[g] = (ox + x, oy + y);
        }
    }
    out.w = packed.w;
    out.h = packed.h;

    if !isolated.is_empty() {
        let top = if components.is_empty() {
            0
        } else {
            packed.h + cfg.component_gap as i64
        };
        let g = grid(&iso_sizes, width.max(packed.w), cfg.grid_gap as i64);
        for (&i, &(x, y)) in isolated.iter().zip(&g.positions) {
            out.positions[i] = (x, top + y);
        }
        out.w = out.w.max(g.w);
        out.h = top + g.h;
    }
    out
}

/// Connected components (undirected), each sorted, ordered by smallest member.
fn components_of(n: usize, edges: &[(usize, usize)]) -> Vec<Vec<usize>> {
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    for &(a, b) in edges {
        let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
        if ra != rb {
            // Smaller index becomes the root, so roots are each component's minimum.
            let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
            parent[hi] = lo;
        }
    }
    let mut by_root: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..n {
        let r = find(&mut parent, i);
        by_root[r].push(i);
    }
    by_root.into_iter().filter(|c| !c.is_empty()).collect()
}

/// One layer's tables in top-to-bottom order, each with its desired center along the layer.
type Layer = Vec<(usize, f64)>;

/// Layout of one connected component (indexes and edges local to it).
fn layered_component(sizes: &[(i64, i64)], edges: &[(usize, usize)], cfg: &LayoutConfig) -> Block {
    let layers =
        sugiyama_layers(sizes, edges, cfg).unwrap_or_else(|| bfs_layers(sizes.len(), edges));
    correct_sizes(sizes, &layers, cfg)
}

/// Layers from rust-sugiyama, or `None` if it panicked or returned something unusable.
fn sugiyama_layers(
    sizes: &[(i64, i64)],
    edges: &[(usize, usize)],
    cfg: &LayoutConfig,
) -> Option<Vec<Layer>> {
    let n = sizes.len();
    let mut graph: StableDiGraph<(), ()> = StableDiGraph::with_capacity(n, edges.len());
    for _ in 0..n {
        graph.add_node(());
    }
    for &(a, b) in edges {
        if a != b {
            graph.add_edge(NodeIndex::new(a), NodeIndex::new(b), ());
        }
    }
    let config = Config {
        minimum_length: 1,
        vertex_spacing: cfg.node_gap.max(0) as f64,
        dummy_vertices: true,
        dummy_size: 1.0,
        ranking_type: RankingType::MinimizeEdgeLength,
        c_minimization: CrossingMinimization::Barycenter,
        transpose: n <= cfg.transpose_limit,
    };
    // Sugiyama lays out top to bottom; we want left to right, so its "width" along a layer
    // is our table height.
    let size_of = |id: NodeIndex, _: &()| {
        let (w, h) = sizes[id.index()];
        (h as f64, w as f64)
    };
    let layouts = catch_unwind(AssertUnwindSafe(|| {
        rust_sugiyama::from_graph(&graph, &size_of, &config)
    }))
    .ok()?;

    // (node, along-layer position, layer coordinate); every node exactly once, all finite.
    let mut seen = vec![false; n];
    let mut coords: Vec<(usize, f64, f64)> = Vec::with_capacity(n);
    for (positions, _, _) in layouts {
        for (id, (x, y)) in positions {
            let i = id.index();
            if i >= n || seen[i] || !x.is_finite() || !y.is_finite() {
                return None;
            }
            seen[i] = true;
            coords.push((i, x, y));
        }
    }
    if seen.iter().any(|s| !s) {
        return None;
    }
    let mut ranks: Vec<f64> = coords.iter().map(|c| c.2).collect();
    ranks.sort_by(f64::total_cmp);
    ranks.dedup();
    let mut layers: Vec<Layer> = vec![Vec::new(); ranks.len()];
    for &(i, x, y) in &coords {
        let r = ranks
            .binary_search_by(|v| v.total_cmp(&y))
            .expect("rank present");
        layers[r].push((i, x));
    }
    for layer in &mut layers {
        layer.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    }
    Some(layers)
}

/// Deterministic fallback: breadth-first layers from the first table (undirected), in
/// discovery order; no preferred positions (tables are simply stacked).
fn bfs_layers(n: usize, edges: &[(usize, usize)]) -> Vec<Layer> {
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(a, b) in edges {
        if a != b {
            adj[a].push(b);
            adj[b].push(a);
        }
    }
    for a in &mut adj {
        a.sort_unstable();
        a.dedup();
    }
    let mut depth = vec![usize::MAX; n];
    let mut layers: Vec<Layer> = Vec::new();
    for start in 0..n {
        if depth[start] != usize::MAX {
            continue;
        }
        depth[start] = 0;
        let mut queue = VecDeque::from([start]);
        while let Some(v) = queue.pop_front() {
            let d = depth[v];
            if layers.len() <= d {
                layers.resize(d + 1, Vec::new());
            }
            layers[d].push((v, f64::NEG_INFINITY));
            for &w in &adj[v] {
                if depth[w] == usize::MAX {
                    depth[w] = d + 1;
                    queue.push_back(w);
                }
            }
        }
    }
    layers
}

/// Real-size coordinate pass: columns left to right, each `layer_gap` past the previous
/// column's widest table; tables in a column stacked with `node_gap`, each as close to its
/// desired center as the stacking allows. The result is shifted to start at `(0, 0)`.
///
/// A layer whose stack would be taller than the wrap limit (`max(column_wrap_height,
/// tallest table, √(component area / aspect_ratio))`, plus 25 % slack) — typically the
/// children of a hub table — is wrapped into balanced sub-columns (stacked from the top,
/// in layer order). Other layers' preferred positions are then compressed into the limit
/// so parents stay level with their now shorter child columns.
fn correct_sizes(sizes: &[(i64, i64)], layers: &[Layer], cfg: &LayoutConfig) -> Block {
    let gap = cfg.node_gap.max(0) as i64;
    let layer_gap = cfg.layer_gap.max(0) as i64;
    let sub_gap = (layer_gap / 2).max(gap);
    let limit = wrap_limit(sizes, gap, cfg);
    let stack = |layer: &Layer| {
        layer.iter().map(|&(i, _)| sizes[i].1).sum::<i64>() + gap * (layer.len() as i64 - 1).max(0)
    };
    let splits: Vec<i64> = layers
        .iter()
        .map(|l| {
            let s = stack(l);
            if l.len() > 1 && s > limit + limit / 4 {
                ceil_div(s, limit).clamp(1, l.len() as i64)
            } else {
                1
            }
        })
        .collect();
    let any_wrap = splits.iter().any(|&k| k > 1);
    let centers = layers
        .iter()
        .flatten()
        .map(|c| c.1)
        .filter(|c| c.is_finite());
    let cmin = centers.clone().fold(f64::INFINITY, f64::min);
    let cmax = centers.fold(f64::NEG_INFINITY, f64::max);
    let scale = if any_wrap && cmax > cmin {
        (limit as f64 / (cmax - cmin)).min(1.0)
    } else {
        1.0
    };

    let mut positions = vec![(0i64, 0i64); sizes.len()];
    let mut x = 0i64;
    let mut right = 0i64;
    for (layer, &k) in layers.iter().zip(&splits) {
        let mut col_w = 0;
        if k == 1 {
            let mut prev_bottom: Option<i64> = None;
            for &(i, center) in layer {
                let (w, h) = sizes[i];
                let desired = if center.is_finite() {
                    ((center - cmin) * scale - h as f64 / 2.0)
                        .round()
                        .clamp(-1e12, 1e12) as i64
                } else {
                    i64::MIN / 4
                };
                let top = match prev_bottom {
                    Some(b) => desired.max(b + gap),
                    None if center.is_finite() => desired,
                    None => 0,
                };
                positions[i] = (x, top);
                prev_bottom = Some(top + h);
                col_w = col_w.max(w);
            }
        } else {
            let target = ceil_div(stack(layer), k);
            let (mut top, mut in_col, mut cols_left) = (0i64, 0usize, k);
            for &(i, _) in layer {
                let (w, h) = sizes[i];
                if in_col > 0 && cols_left > 1 && top + h > target {
                    x += col_w + sub_gap;
                    (col_w, top, in_col) = (0, 0, 0);
                    cols_left -= 1;
                }
                positions[i] = (x, top);
                top += h + gap;
                in_col += 1;
                col_w = col_w.max(w);
            }
        }
        right = x + col_w;
        x = right + layer_gap;
    }
    let min_y = positions.iter().map(|p| p.1).min().unwrap_or(0);
    let mut h = 0;
    for (p, s) in positions.iter_mut().zip(sizes) {
        p.1 -= min_y;
        h = h.max(p.1 + s.1);
    }
    Block {
        positions,
        w: right,
        h,
    }
}

/// `ceil(a / b)` for `a >= 0`, `b >= 1`.
fn ceil_div(a: i64, b: i64) -> i64 {
    let b = b.max(1);
    (a.max(0) + b - 1) / b
}

/// Column height above which a layer is wrapped (see [`correct_sizes`]); at least 1.
fn wrap_limit(sizes: &[(i64, i64)], gap: i64, cfg: &LayoutConfig) -> i64 {
    let tallest = sizes.iter().map(|s| s.1).max().unwrap_or(0);
    let area: f64 = sizes
        .iter()
        .map(|&(w, h)| (w + gap) as f64 * (h + gap) as f64)
        .sum();
    let aspect = if cfg.aspect_ratio.is_finite() && cfg.aspect_ratio > 0.0 {
        cfg.aspect_ratio
    } else {
        1.0
    };
    let ideal = (area / aspect).sqrt().ceil();
    let ideal = if ideal.is_finite() {
        ideal.min(1e12) as i64
    } else {
        0
    };
    ideal
        .max(tallest)
        .max(cfg.column_wrap_height.max(0) as i64)
        .max(1)
}

/// [`crate::LayoutScope::Area`]: arranges `g` inside the area's padded inner rectangle and
/// never outside the area. Tries, in order, and keeps the first that fits:
/// 1. the regular layered layout (rows capped to the area width);
/// 2. the layered layout with every gap shrunk to `tight_gap`;
/// 3. a tight shelf pack, tallest tables first.
///
/// If even that doesn't fit, the shelf pack is squeezed proportionally into the area: every
/// table stays inside (order preserved), but tables overlap. A table larger than the inner
/// rectangle is pinned to its top/left edge. The area never grows.
pub(crate) fn layout_in_area(g: &Graph, area: &Area, cfg: &LayoutConfig) -> LayoutResult {
    if g.names.is_empty() {
        return LayoutResult::default();
    }
    let pad = cfg.area_padding.max(0) as i64;
    let label = cfg.area_label_height.max(0) as i64;
    let (ax, ay, aw, ah) = (area.x as i64, area.y as i64, area.w as i64, area.h as i64);
    // Shrink the padding when the area is too small for it.
    let pad_x = pad.min(aw / 2);
    let top = (pad + label).min(ah / 2);
    let pad_bottom = pad.min((ah - top).max(0) / 2);
    let origin = (ax + pad_x, ay + top);
    let inner_w = (aw - 2 * pad_x).max(0);
    let inner_h = (ah - top - pad_bottom).max(0);

    let regular = layout_graph(&g.sizes, &g.edges, cfg, Some(inner_w));
    if regular.fits(inner_w, inner_h) {
        return g.result(&regular.positions, origin);
    }
    let t = cfg.tight_gap.max(0);
    let tight_cfg = LayoutConfig {
        layer_gap: t * 2,
        node_gap: t,
        component_gap: t,
        grid_gap: t,
        ..cfg.clone()
    };
    let tight = layout_graph(&g.sizes, &g.edges, &tight_cfg, Some(inner_w));
    if tight.fits(inner_w, inner_h) {
        return g.result(&tight.positions, origin);
    }

    let mut order: Vec<usize> = (0..g.sizes.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(g.sizes[i].1), i));
    let ordered: Vec<(i64, i64)> = order.iter().map(|&i| g.sizes[i]).collect();
    let shelf = pack_rows(&ordered, inner_w, t as i64);
    let mut positions = vec![(0i64, 0i64); g.sizes.len()];
    for (&i, &(x, y)) in order.iter().zip(&shelf.positions) {
        let (w, h) = g.sizes[i];
        positions[i] = (
            squeeze(x, w, shelf.w, inner_w),
            squeeze(y, h, shelf.h, inner_h),
        );
    }
    g.result(&positions, origin)
}

/// Maps offset `v` of an item of extent `s` in a span of `total` into a span of `avail`,
/// keeping `v + s <= avail` whenever `s <= avail`.
fn squeeze(v: i64, s: i64, total: i64, avail: i64) -> i64 {
    if total <= avail {
        v
    } else if s >= avail {
        0
    } else {
        // total > avail > s, so total - s > 0; v <= total - s keeps the result <= avail - s.
        (v as i128 * (avail - s) as i128 / (total - s) as i128) as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_are_sorted_and_ordered_by_minimum() {
        let c = components_of(6, &[(4, 1), (2, 5)]);
        assert_eq!(c, vec![vec![0], vec![1, 4], vec![2, 5], vec![3]]);
    }

    #[test]
    fn sugiyama_handles_two_cycle_and_layers_parents_first() {
        let cfg = LayoutConfig::default();
        let sizes = [(200, 100), (200, 100), (200, 100)];
        let layers = sugiyama_layers(&sizes, &[(0, 1), (1, 0), (0, 2)], &cfg).unwrap();
        let total: usize = layers.iter().map(|l| l.len()).sum();
        assert_eq!(total, 3);
        let chain = sugiyama_layers(&sizes, &[(0, 1), (1, 2)], &cfg).unwrap();
        assert_eq!(
            chain.iter().map(|l| l[0].0).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn sugiyama_succeeds_on_random_cyclic_graphs() {
        // Guards against silently running on the BFS fallback.
        let cfg = LayoutConfig::default();
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for n in [2usize, 5, 30, 200] {
            let sizes: Vec<(i64, i64)> = (0..n)
                .map(|i| (160 + i as i64 % 90, 56 + i as i64 % 200))
                .collect();
            let mut edges: Vec<(usize, usize)> = (1..n).map(|i| (next(i), i)).collect();
            edges.extend(
                (0..n / 3)
                    .map(|_| (next(n), next(n)))
                    .filter(|(a, b)| a != b),
            );
            edges.sort_unstable();
            edges.dedup();
            let layers = sugiyama_layers(&sizes, &edges, &cfg).expect("sugiyama result");
            assert_eq!(layers.iter().map(|l| l.len()).sum::<usize>(), n);
        }
    }

    #[test]
    fn bfs_fallback_and_correction_never_overlap() {
        let sizes = [(100, 50), (300, 80), (120, 40), (90, 200)];
        let layers = bfs_layers(4, &[(0, 1), (0, 2), (2, 3)]);
        assert_eq!(layers.len(), 3);
        let b = correct_sizes(&sizes, &layers, &LayoutConfig::default());
        for i in 0..4 {
            for j in i + 1..4 {
                let (a, s) = (b.positions[i], sizes[i]);
                let (c, t) = (b.positions[j], sizes[j]);
                let disjoint =
                    a.0 + s.0 <= c.0 || c.0 + t.0 <= a.0 || a.1 + s.1 <= c.1 || c.1 + t.1 <= a.1;
                assert!(disjoint, "{i} and {j} overlap");
            }
        }
    }

    #[test]
    fn squeeze_keeps_items_inside() {
        assert_eq!(squeeze(50, 10, 100, 200), 50);
        assert_eq!(squeeze(90, 10, 100, 50), 40);
        assert_eq!(squeeze(0, 10, 100, 50), 0);
        assert_eq!(squeeze(5, 80, 100, 50), 0);
    }
}
