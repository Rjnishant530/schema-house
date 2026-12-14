//! Areas (named, colored groups) and note boxes: pure geometry helpers
//! shared by rendering, interaction and tests.
//!
//! Membership rule: a table belongs to the smallest area that contains its
//! center. Moving tables updates membership with this rule; creating an area
//! around the selection makes the selection its members.

use std::collections::{BTreeMap, BTreeSet};

use eframe::egui::{Pos2, Rect, Vec2};
use sh_geometry::DiagramGeometry;
use sh_model::{Area, DiagramDoc, Note, QualifiedName};

use super::commands::DocCommand;
use super::render::to_egui;

/// Height of an area's label bar (drag handle, double-click renames).
pub const AREA_LABEL_HEIGHT: f32 = 28.0;
/// Padding around the selection when wrapping it in a new area.
pub const AREA_PADDING: f32 = 24.0;
/// Size of a new area when nothing is selected.
pub const DEFAULT_AREA_SIZE: Vec2 = Vec2::new(480.0, 320.0);
/// Size of a new note.
pub const DEFAULT_NOTE_SIZE: Vec2 = Vec2::new(240.0, 160.0);
/// Side of the square resize handle at the bottom-right corner.
pub const RESIZE_HANDLE: f32 = 14.0;
/// Smallest area / note size a resize can produce.
pub const MIN_AREA_SIZE: Vec2 = Vec2::new(120.0, 80.0);
pub const MIN_NOTE_SIZE: Vec2 = Vec2::new(80.0, 48.0);

/// Swatches offered by color menus (tables, areas, notes).
pub const SWATCHES: [(&str, &str); 8] = [
    ("Blue", "#4c78a8"),
    ("Teal", "#2a9d8f"),
    ("Green", "#59a14f"),
    ("Yellow", "#e9c46a"),
    ("Orange", "#f28e2b"),
    ("Red", "#e15759"),
    ("Purple", "#9c6ade"),
    ("Gray", "#8d99ae"),
];

/// The swatch (hex) a table without its own colour gets: a stable hash
/// (FNV-1a over the UTF-8 bytes) of its schema name picks one of the
/// [`SWATCHES`] (KTD9). Only the schema's own name matters, so adding or
/// removing other schemas never recolours it, and teammates see the same
/// colour. Two schemas may share a swatch.
pub fn schema_swatch(schema: &str) -> &'static str {
    let mut h: u32 = 0x811c_9dc5;
    for b in schema.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    SWATCHES[(h % SWATCHES.len() as u32) as usize].1
}

pub fn area_rect(a: &Area) -> Rect {
    Rect::from_min_size(
        Pos2::new(a.x as f32, a.y as f32),
        Vec2::new(a.w as f32, a.h as f32),
    )
}

pub fn note_rect(n: &Note) -> Rect {
    Rect::from_min_size(
        Pos2::new(n.x as f32, n.y as f32),
        Vec2::new(n.w as f32, n.h as f32),
    )
}

/// The label bar along an area's top edge.
pub fn label_rect(area: Rect) -> Rect {
    Rect::from_min_max(
        area.min,
        Pos2::new(area.max.x, (area.min.y + AREA_LABEL_HEIGHT).min(area.max.y)),
    )
}

/// The resize handle in a box's bottom-right corner.
pub fn handle_rect(r: Rect) -> Rect {
    Rect::from_min_max(r.max - Vec2::splat(RESIZE_HANDLE), r.max)
}

/// The area that should own a table whose rect is `table`: the smallest
/// area containing the table's center (ties go to the lower id).
pub fn containing_area<'a>(
    areas: impl IntoIterator<Item = (&'a String, Rect)>,
    table: Rect,
) -> Option<String> {
    let c = table.center();
    areas
        .into_iter()
        .filter(|(_, r)| r.contains(c))
        .min_by(|a, b| a.1.area().total_cmp(&b.1.area()).then_with(|| a.0.cmp(b.0)))
        .map(|(id, _)| id.clone())
}

/// Membership commands after `moved` tables were dropped: one
/// `SetAreaMembership` per target area, only for tables whose area changes.
/// `rects` gives each moved table's new rect.
pub fn membership_changes(doc: &DiagramDoc, rects: &[(QualifiedName, Rect)]) -> Vec<DocCommand> {
    let mut by_target: BTreeMap<Option<String>, Vec<QualifiedName>> = BTreeMap::new();
    for (q, r) in rects {
        let target = containing_area(doc.areas.iter().map(|(id, a)| (id, area_rect(a))), *r);
        let current = doc.table(q).and_then(|l| l.area.clone());
        if target != current {
            by_target.entry(target).or_default().push(q.clone());
        }
    }
    by_target
        .into_iter()
        .map(|(area, tables)| DocCommand::SetAreaMembership { tables, area })
        .collect()
}

/// Membership commands after area `id` got the rect `new_rect` (resize):
/// visible tables whose center is now inside join it (unless a smaller area
/// owns them); members whose center left it are freed (or join another
/// area that contains them).
pub fn membership_after_area_change(
    doc: &DiagramDoc,
    geom: &DiagramGeometry,
    id: &str,
    new_rect: Rect,
) -> Vec<DocCommand> {
    let areas: Vec<(String, Rect)> = doc
        .areas
        .iter()
        .map(|(k, a)| {
            let r = if k == id { new_rect } else { area_rect(a) };
            (k.clone(), r)
        })
        .collect();
    let mut by_target: BTreeMap<Option<String>, Vec<QualifiedName>> = BTreeMap::new();
    for t in &geom.tables {
        let r = to_egui(t.rect);
        let current = doc.table(&t.name).and_then(|l| l.area.clone());
        let touches = current.as_deref() == Some(id) || new_rect.contains(r.center());
        if !touches {
            continue;
        }
        let target = containing_area(areas.iter().map(|(k, r)| (k, *r)), r);
        if target != current {
            by_target.entry(target).or_default().push(t.name.clone());
        }
    }
    by_target
        .into_iter()
        .map(|(area, tables)| DocCommand::SetAreaMembership { tables, area })
        .collect()
}

/// The rect of a new area wrapping `tables` (padding plus room for the
/// label bar), or `None` when none of them is drawn.
pub fn wrap_rect(geom: &DiagramGeometry, tables: &BTreeSet<QualifiedName>) -> Option<Rect> {
    let r = tables
        .iter()
        .filter_map(|q| geom.table(q))
        .map(|t| to_egui(t.rect))
        .reduce(|a, b| a.union(b))?;
    Some(Rect::from_min_max(
        Pos2::new(
            r.min.x - AREA_PADDING,
            r.min.y - AREA_PADDING - AREA_LABEL_HEIGHT,
        ),
        Pos2::new(r.max.x + AREA_PADDING, r.max.y + AREA_PADDING),
    ))
}

/// The `CreateArea` command for "New area": wraps `selection` when it has
/// drawn tables, else a default-size area at `at` (top-left).
pub fn new_area_command(
    doc: &DiagramDoc,
    geom: &DiagramGeometry,
    selection: &BTreeSet<QualifiedName>,
    at: Pos2,
) -> DocCommand {
    let (rect, members) = match wrap_rect(geom, selection) {
        Some(r) => (
            r,
            selection
                .iter()
                .filter(|q| geom.table(q).is_some())
                .cloned()
                .collect(),
        ),
        None => (Rect::from_min_size(at, DEFAULT_AREA_SIZE), Vec::new()),
    };
    let id = next_id("area", doc.areas.keys());
    let n = doc.areas.len() + 1;
    DocCommand::CreateArea {
        id,
        area: Area {
            x: rect.min.x.round() as i32,
            y: rect.min.y.round() as i32,
            w: rect.width().round() as i32,
            h: rect.height().round() as i32,
            label: format!("Area {n}"),
            color: Some(SWATCHES[(n - 1) % SWATCHES.len()].1.to_string()),
        },
        members,
    }
}

/// The `CreateNote` command for "New note" at `at` (top-left), attached to
/// the selected tables.
pub fn new_note_command(
    doc: &DiagramDoc,
    selection: &BTreeSet<QualifiedName>,
    at: Pos2,
) -> DocCommand {
    DocCommand::CreateNote {
        id: next_id("note", doc.notes.keys()),
        note: Note {
            x: at.x.round() as i32,
            y: at.y.round() as i32,
            w: DEFAULT_NOTE_SIZE.x as i32,
            h: DEFAULT_NOTE_SIZE.y as i32,
            color: None,
            tables: selection.clone(),
            text: "## Note\n\nDouble-click to edit. Supports **bold**, *italic*, `code`, lists and [links](https://example.com).".into(),
        },
    }
}

/// The first `prefix-N` (N ≥ 1) not in `existing`.
pub fn next_id<'a>(prefix: &str, existing: impl IntoIterator<Item = &'a String>) -> String {
    let taken: BTreeSet<&str> = existing.into_iter().map(String::as_str).collect();
    (1..)
        .map(|n| format!("{prefix}-{n}"))
        .find(|id| !taken.contains(id.as_str()))
        .unwrap_or_else(|| prefix.to_string())
}

/// Applies a resize drag of `delta` to `r` (bottom-right corner), keeping
/// at least `min`.
pub fn resized(r: Rect, delta: Vec2, min: Vec2) -> Rect {
    let size = (r.size() + delta).max(min);
    Rect::from_min_size(r.min, size)
}

/// `Area` with its rect replaced by `r` (whole units).
pub fn with_rect(a: &Area, r: Rect) -> Area {
    Area {
        x: r.min.x.round() as i32,
        y: r.min.y.round() as i32,
        w: r.width().round() as i32,
        h: r.height().round() as i32,
        ..a.clone()
    }
}

/// `Note` with its rect replaced by `r` (whole units).
pub fn note_with_rect(n: &Note, r: Rect) -> Note {
    Note {
        x: r.min.x.round() as i32,
        y: r.min.y.round() as i32,
        w: r.width().round() as i32,
        h: r.height().round() as i32,
        ..n.clone()
    }
}
