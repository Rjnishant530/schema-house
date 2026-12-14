//! The visible-only projection (KTD11, R19, AE7). The viewer is built from
//! it, so hidden tables are absent from the file, not just undrawn:
//!
//! - Hidden tables and tables in hidden schemas go, with their columns,
//!   indexes and constraints, and so does every foreign key that references
//!   one (a column loses an FK marker that pointed only there).
//! - Notes attached only to hidden tables go; mixed notes keep their
//!   visible tables.
//! - A view definition that names a hidden table becomes
//!   [`HIDDEN_DEFINITION`].
//! - Every mention of a hidden table in free text becomes [`HIDDEN`]: table
//!   and column comments, column defaults and generation expressions, check
//!   expressions, index predicates, layout notes, note text, area labels,
//!   suppression reasons and the detail of objects the canvas can't show.
//! - Hidden schemas, their enum and composite types, objects the canvas
//!   can't show that belong to them or to a hidden table, and viewpoints
//!   (which the viewer does not show) are not carried along.
//!
//! A mention is the bare or the qualified name, matched ignoring ASCII case
//! on identifier boundaries (so `internal_note` never matches `internal`),
//! also inside `"`, `` ` `` or `[]` quotes. A hidden table whose bare name is
//! also a visible table's bare name is matched only qualified, because the
//! visible table legitimately shows that word. Text that describes hidden
//! data in other words is not detectable.

use std::collections::BTreeSet;

use sh_model::{DiagramDoc, QualifiedName, SchemaModel};

/// What a mention of a hidden table becomes in free text.
pub const HIDDEN: &str = "[hidden]";

/// The definition shown for a view that names a hidden table.
pub const HIDDEN_DEFINITION: &str = "-- definition hidden: it names a hidden table";

/// The schema and document with nothing hidden left in them.
#[derive(Debug, Clone, PartialEq)]
pub struct Visible {
    pub schema: SchemaModel,
    pub doc: DiagramDoc,
}

/// Projects owned copies of `schema` and `doc` to what the viewer may show.
/// The caller's data is not changed.
pub fn project_visible(schema: &SchemaModel, doc: &DiagramDoc) -> Visible {
    let hidden: BTreeSet<&QualifiedName> = schema
        .tables
        .keys()
        .chain(doc.tables.keys())
        .filter(|q| doc.is_hidden(q))
        .collect();
    let hidden_schemas: BTreeSet<&str> = doc
        .schemas
        .iter()
        .filter(|(_, s)| s.hidden)
        .map(|(name, _)| name.as_str())
        .collect();
    let visible_bare: BTreeSet<String> = schema
        .tables
        .keys()
        .chain(doc.tables.keys())
        .filter(|q| !hidden.contains(q))
        .map(|q| q.name.to_ascii_lowercase())
        .collect();
    let mentions = Mentions::new(&hidden, &visible_bare);
    let scrub = |text: &mut String| {
        if let Some(clean) = mentions.replace(text) {
            *text = clean;
        }
    };
    let scrub_opt = |text: &mut Option<String>| {
        if let Some(t) = text {
            scrub(t);
        }
    };
    let in_hidden_schema = |q: &QualifiedName| hidden_schemas.contains(q.schema.as_str());

    let mut s = schema.clone();
    s.tables.retain(|q, _| !hidden.contains(q));
    for t in s.tables.values_mut() {
        t.foreign_keys
            .retain(|fk| !hidden.contains(&fk.referenced_table));
        scrub_opt(&mut t.comment);
        for c in &mut t.columns {
            scrub_opt(&mut c.comment);
            scrub_opt(&mut c.default);
            scrub_opt(&mut c.generated);
        }
        for c in &mut t.check_constraints {
            scrub(&mut c.expression);
        }
        for i in &mut t.indexes {
            scrub_opt(&mut i.predicate);
        }
        if let Some(def) = &mut t.view_definition
            && mentions.found(def)
        {
            *def = HIDDEN_DEFINITION.to_string();
        }
    }
    s.schemas
        .retain(|name| !hidden_schemas.contains(name.as_str()));
    s.enums.retain(|q, _| !in_hidden_schema(q));
    s.composites.retain(|q, _| !in_hidden_schema(q));
    s.unrepresented.retain(|o| {
        !hidden_schemas.contains(o.schema.as_str())
            && o.table.as_ref().is_none_or(|t| !hidden.contains(t))
    });
    for o in &mut s.unrepresented {
        scrub_opt(&mut o.detail);
    }

    let mut d = doc.clone();
    d.schemas.retain(|_, layout| !layout.hidden);
    d.tables.retain(|q, _| !hidden.contains(q));
    for layout in d.tables.values_mut() {
        scrub_opt(&mut layout.note);
        for suppression in layout.suppress.values_mut() {
            scrub(&mut suppression.reason);
        }
    }
    for area in d.areas.values_mut() {
        scrub(&mut area.label);
    }
    d.notes
        .retain(|_, n| n.tables.is_empty() || n.tables.iter().any(|t| !hidden.contains(t)));
    for note in d.notes.values_mut() {
        note.tables.retain(|t| !hidden.contains(t));
        scrub(&mut note.text);
    }
    d.viewpoints.clear();

    Visible { schema: s, doc: d }
}

/// The spellings of hidden tables' names, longest first, and the bytes they
/// can start with (either ASCII case).
struct Mentions {
    patterns: Vec<String>,
    first: [bool; 256],
}

impl Mentions {
    fn new(hidden: &BTreeSet<&QualifiedName>, visible_bare: &BTreeSet<String>) -> Mentions {
        let mut patterns = BTreeSet::new();
        for q in hidden {
            let (s, n) = (&q.schema, &q.name);
            if !s.is_empty() {
                patterns.insert(format!("{s}.{n}"));
                patterns.insert(format!("\"{s}\".\"{n}\""));
                patterns.insert(format!("`{s}`.`{n}`"));
                patterns.insert(format!("[{s}].[{n}]"));
            }
            if !n.is_empty() && !visible_bare.contains(&n.to_ascii_lowercase()) {
                patterns.insert(n.clone());
            }
        }
        let mut patterns: Vec<String> = patterns.into_iter().collect();
        patterns.sort_by_key(|p| std::cmp::Reverse(p.len()));
        let mut first = [false; 256];
        for b in patterns.iter().filter_map(|p| p.as_bytes().first()) {
            first[usize::from(b.to_ascii_lowercase())] = true;
            first[usize::from(b.to_ascii_uppercase())] = true;
        }
        Mentions { patterns, first }
    }

    /// The pattern length that matches at byte `i` of `text`, if any.
    fn at(&self, text: &[u8], i: usize) -> Option<usize> {
        if !self.first[usize::from(text[i])] || (i > 0 && is_ident(text[i - 1])) {
            return None;
        }
        self.patterns.iter().map(String::as_bytes).find_map(|p| {
            let end = i + p.len();
            let hit = end <= text.len()
                && text[i..end].eq_ignore_ascii_case(p)
                && text.get(end).is_none_or(|b| !is_ident(*b));
            hit.then_some(p.len())
        })
    }

    /// Whether `text` mentions a hidden table.
    fn found(&self, text: &str) -> bool {
        let bytes = text.as_bytes();
        !self.patterns.is_empty() && (0..bytes.len()).any(|i| self.at(bytes, i).is_some())
    }

    /// `text` with every mention replaced by [`HIDDEN`], or `None` when it
    /// mentions none.
    fn replace(&self, text: &str) -> Option<String> {
        if self.patterns.is_empty() {
            return None;
        }
        let bytes = text.as_bytes();
        let mut out: Option<Vec<u8>> = None;
        let (mut copied, mut i) = (0, 0);
        while i < bytes.len() {
            match self.at(bytes, i) {
                Some(len) => {
                    let out = out.get_or_insert_with(|| Vec::with_capacity(bytes.len()));
                    out.extend_from_slice(&bytes[copied..i]);
                    out.extend_from_slice(HIDDEN.as_bytes());
                    i += len;
                    copied = i;
                }
                None => i += 1,
            }
        }
        // Matches start and end next to ASCII bytes (or the text's ends), so
        // every cut is on a character boundary.
        out.map(|mut out| {
            out.extend_from_slice(&bytes[copied..]);
            String::from_utf8(out).expect("cuts on character boundaries")
        })
    }
}

/// Bytes that continue an identifier: ASCII letters and digits, `_`, `$`,
/// and every byte of a non-ASCII character.
fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}
