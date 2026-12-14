//! Packing of rectangular blocks (components, group areas, isolated tables).
//!
//! All sizes and offsets are whole diagram units (`i64`), so packed output can be stored
//! as integer coordinates without rounding and never overlaps.

/// Offsets of packed items (top-left, relative to the packing's own top-left) and the
/// packing's total size.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Packed {
    pub positions: Vec<(i64, i64)>,
    pub w: i64,
    pub h: i64,
}

/// Row width that makes packing `sizes` (with `gap`) come out roughly `aspect` wide per
/// unit of height; never narrower than the widest item.
pub(crate) fn target_width(sizes: &[(i64, i64)], gap: i64, aspect: f64) -> i64 {
    let widest = sizes.iter().map(|s| s.0).max().unwrap_or(0);
    let area: f64 = sizes
        .iter()
        .map(|&(w, h)| (w + gap) as f64 * (h + gap) as f64)
        .sum();
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        1.0
    };
    let ideal = (area * aspect).sqrt().ceil();
    let ideal = if ideal.is_finite() {
        ideal.min(i64::MAX as f64 / 4.0) as i64
    } else {
        0
    };
    ideal.max(widest)
}

/// Shelf packing: items go left to right in the given order, top-aligned; a new row starts
/// when the next item would pass `max_width`. An item wider than `max_width` gets a row of
/// its own.
pub(crate) fn pack_rows(sizes: &[(i64, i64)], max_width: i64, gap: i64) -> Packed {
    let mut out = Packed {
        positions: Vec::with_capacity(sizes.len()),
        ..Packed::default()
    };
    let (mut x, mut y, mut row_h) = (0i64, 0i64, 0i64);
    for &(w, h) in sizes {
        if x > 0 && x + w > max_width {
            y += row_h + gap;
            x = 0;
            row_h = 0;
        }
        out.positions.push((x, y));
        out.w = out.w.max(x + w);
        out.h = out.h.max(y + h);
        row_h = row_h.max(h);
        x += w + gap;
    }
    out
}

/// A grid in the given order (row-major), with as many columns as fit in `max_width` at
/// the average item width. Each column is as wide as its widest item, each row as tall as
/// its tallest, so cells never overlap.
pub(crate) fn grid(sizes: &[(i64, i64)], max_width: i64, gap: i64) -> Packed {
    let n = sizes.len();
    if n == 0 {
        return Packed::default();
    }
    let avg_w = sizes.iter().map(|s| s.0).sum::<i64>() / n as i64;
    let cols = ((max_width + gap) / (avg_w + gap).max(1)).clamp(1, n as i64) as usize;
    let rows = n.div_ceil(cols);
    let mut col_w = vec![0i64; cols];
    let mut row_h = vec![0i64; rows];
    for (i, &(w, h)) in sizes.iter().enumerate() {
        col_w[i % cols] = col_w[i % cols].max(w);
        row_h[i / cols] = row_h[i / cols].max(h);
    }
    let col_x: Vec<i64> = col_w
        .iter()
        .scan(0i64, |x, w| {
            let at = *x;
            *x += w + gap;
            Some(at)
        })
        .collect();
    let row_y: Vec<i64> = row_h
        .iter()
        .scan(0i64, |y, h| {
            let at = *y;
            *y += h + gap;
            Some(at)
        })
        .collect();
    Packed {
        positions: (0..n).map(|i| (col_x[i % cols], row_y[i / cols])).collect(),
        w: col_x[cols - 1] + col_w[cols - 1],
        h: row_y[rows - 1] + row_h[rows - 1],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_wrap_and_never_overlap() {
        let p = pack_rows(&[(100, 50), (100, 80), (100, 20), (300, 10)], 250, 10);
        assert_eq!(p.positions, vec![(0, 0), (110, 0), (0, 90), (0, 120)]);
        assert_eq!((p.w, p.h), (300, 130));
    }

    #[test]
    fn grid_uses_column_and_row_maxima() {
        let p = grid(&[(100, 50), (200, 30), (150, 70)], 330, 10);
        assert_eq!(p.positions, vec![(0, 0), (160, 0), (0, 60)]);
        assert_eq!((p.w, p.h), (360, 130));
        assert_eq!(grid(&[], 100, 10), Packed::default());
    }

    #[test]
    fn target_width_is_at_least_widest() {
        assert_eq!(target_width(&[(500, 10)], 0, 1.0), 500);
        assert!(target_width(&[(100, 100); 100], 0, 1.0) >= 1000);
    }
}
