//! Uniform-grid spatial index over rectangles, for culling, hit-testing and the
//! placer's free-space search.

use std::collections::HashMap;

use crate::geom::{Point, Rect, Size};

/// Default grid cell size (diagram units).
pub const DEFAULT_CELL: f32 = 256.0;

/// Rings searched by [`SpatialIndex::free_slot_near`] before falling back to the
/// first free spot below everything.
const MAX_RINGS: i64 = 400;

/// Maps ids to rectangles in a sparse uniform grid.
///
/// Ids are caller-chosen `usize`s, stored densely (use indexes such as positions in
/// [`crate::DiagramGeometry::tables`]). All results are sorted ascending by id, so they
/// are deterministic; [`SpatialIndex::hit`] returns the highest id (top-most in draw
/// order). Intersection is open: rectangles that only touch do not intersect
/// (see [`Rect::intersects`]); point hits are closed (see [`Rect::contains`]).
#[derive(Debug, Clone)]
pub struct SpatialIndex {
    cell: f32,
    cells: HashMap<(i32, i32), Vec<usize>>,
    items: Vec<Option<Rect>>,
    len: usize,
}

impl Default for SpatialIndex {
    fn default() -> Self {
        SpatialIndex::new(DEFAULT_CELL)
    }
}

impl SpatialIndex {
    /// Empty index with the given cell size (non-positive or non-finite → default).
    pub fn new(cell: f32) -> Self {
        let cell = if cell.is_finite() && cell > 0.0 {
            cell
        } else {
            DEFAULT_CELL
        };
        SpatialIndex {
            cell,
            cells: HashMap::new(),
            items: Vec::new(),
            len: 0,
        }
    }

    /// Index with ids `0..n` in iteration order and the default cell size.
    pub fn from_rects(rects: impl IntoIterator<Item = Rect>) -> Self {
        let mut idx = SpatialIndex::default();
        for (i, r) in rects.into_iter().enumerate() {
            idx.insert(i, r);
        }
        idx
    }

    pub fn cell_size(&self) -> f32 {
        self.cell
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.cells.clear();
        self.items.clear();
        self.len = 0;
    }

    pub fn get(&self, id: usize) -> Option<Rect> {
        self.items.get(id).copied().flatten()
    }

    /// Inserts or replaces (moves) `id`.
    pub fn insert(&mut self, id: usize, rect: Rect) {
        self.remove(id);
        if self.items.len() <= id {
            self.items.resize(id + 1, None);
        }
        self.items[id] = Some(rect);
        self.len += 1;
        let (x0, y0, x1, y1) = self.cell_range(&rect);
        for cy in y0..=y1 {
            for cx in x0..=x1 {
                self.cells.entry((cx, cy)).or_default().push(id);
            }
        }
    }

    /// Removes `id`, returning its rectangle.
    pub fn remove(&mut self, id: usize) -> Option<Rect> {
        let rect = self.items.get_mut(id)?.take()?;
        self.len -= 1;
        let (x0, y0, x1, y1) = self.cell_range(&rect);
        for cy in y0..=y1 {
            for cx in x0..=x1 {
                if let Some(v) = self.cells.get_mut(&(cx, cy)) {
                    v.retain(|&i| i != id);
                    if v.is_empty() {
                        self.cells.remove(&(cx, cy));
                    }
                }
            }
        }
        Some(rect)
    }

    /// Ids whose rectangles intersect `rect`, ascending.
    pub fn query(&self, rect: Rect) -> Vec<usize> {
        let mut out = Vec::new();
        self.visit_candidates(&rect, |id, r| {
            if r.intersects(&rect) {
                out.push(id);
            }
            false
        });
        out.sort_unstable();
        out.dedup();
        out
    }

    /// True if any indexed rectangle intersects `rect` (early exit).
    pub fn intersects_any(&self, rect: Rect) -> bool {
        let mut hit = false;
        self.visit_candidates(&rect, |_, r| {
            hit = r.intersects(&rect);
            hit
        });
        hit
    }

    /// Ids whose rectangles contain `p` (border inclusive), ascending.
    pub fn hits(&self, p: Point) -> Vec<usize> {
        let Some(v) = self.cells.get(&self.cell_of(p)) else {
            return Vec::new();
        };
        let mut out: Vec<usize> = v
            .iter()
            .copied()
            .filter(|&id| self.get(id).is_some_and(|r| r.contains(p)))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Top-most (highest id) rectangle containing `p`.
    pub fn hit(&self, p: Point) -> Option<usize> {
        self.hits(p).pop()
    }

    /// Bounding box of every indexed rectangle.
    pub fn bounds(&self) -> Option<Rect> {
        self.items
            .iter()
            .flatten()
            .copied()
            .reduce(|a, b| a.union(&b))
    }

    /// A `size` rectangle near `center` whose `margin`-expanded box intersects nothing.
    ///
    /// Searches square rings of lattice points around `center` (step
    /// `max(margin, min(w, h) / 2, 8)`) and returns the candidate nearest to `center`
    /// (Euclidean; ties broken by a fixed ring order), so the result is deterministic.
    /// Candidate top-left corners are rounded to whole units, so the result can be
    /// stored as integer coordinates as-is. If nothing is free within the search radius
    /// it falls back to directly below everything indexed.
    pub fn free_slot_near(&self, center: Point, size: Size, margin: f32) -> Rect {
        let margin = if margin.is_finite() {
            margin.max(0.0)
        } else {
            0.0
        };
        let candidate = |c: Point| {
            let min = Point::new((c.x - size.w / 2.0).round(), (c.y - size.h / 2.0).round());
            Rect::from_min_size(min, size)
        };
        let is_free = |r: &Rect| !self.intersects_any(r.expand(margin));

        let first = candidate(center);
        if self.is_empty() || is_free(&first) {
            return first;
        }
        let step = margin.max(size.w.min(size.h) / 2.0).max(8.0);
        let mut best: Option<(f32, Rect)> = None;
        for k in 1..=MAX_RINGS {
            // Every candidate on ring k is at least k * step away.
            if best.is_some_and(|(d, _)| k as f32 * step >= d) {
                break;
            }
            for j in -k..=k {
                let edge_row = j.abs() == k;
                let mut i = -k;
                while i <= k {
                    let d = ((i * i + j * j) as f32).sqrt() * step;
                    if best.is_none_or(|(bd, _)| d < bd) {
                        let r = candidate(center.translate(i as f32 * step, j as f32 * step));
                        if is_free(&r) {
                            best = Some((d, r));
                        }
                    }
                    i += if edge_row { 1 } else { 2 * k };
                }
            }
        }
        if let Some((_, r)) = best {
            return r;
        }
        let below = self.bounds().map_or(center.y, |b| b.max.y) + margin + size.h / 2.0 + 1.0;
        candidate(Point::new(center.x, below))
    }

    fn cell_coord(&self, v: f32) -> i32 {
        // `as` saturates (NaN → 0), so this never panics.
        (v / self.cell).floor() as i32
    }

    fn cell_of(&self, p: Point) -> (i32, i32) {
        (self.cell_coord(p.x), self.cell_coord(p.y))
    }

    fn cell_range(&self, r: &Rect) -> (i32, i32, i32, i32) {
        let (x0, y0) = self.cell_of(r.min);
        let (x1, y1) = self.cell_of(r.max);
        (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    }

    /// Calls `f(id, rect)` for every item possibly intersecting `rect` (may repeat ids);
    /// stops early when `f` returns true. Scans items linearly when the query covers
    /// more cells than there are items, so huge viewports stay cheap.
    fn visit_candidates(&self, rect: &Rect, mut f: impl FnMut(usize, &Rect) -> bool) {
        let (x0, y0, x1, y1) = self.cell_range(rect);
        let span = (x1 as i64 - x0 as i64 + 1) * (y1 as i64 - y0 as i64 + 1);
        if span > self.cells.len().max(self.len) as i64 {
            for (id, r) in self.items.iter().enumerate() {
                if let Some(r) = r
                    && f(id, r)
                {
                    return;
                }
            }
            return;
        }
        for cy in y0..=y1 {
            for cx in x0..=x1 {
                if let Some(v) = self.cells.get(&(cx, cy)) {
                    for &id in v {
                        if let Some(r) = &self.items[id]
                            && f(id, r)
                        {
                            return;
                        }
                    }
                }
            }
        }
    }
}
