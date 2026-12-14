//! Viewpoints and table-subset projection (focus-views plan KTD3, KTD5).
//!
//! [`project`] turns any table subset (a viewpoint, a focus, a path) into a
//! sub-schema and a document that the existing geometry, layout and export
//! code draw unchanged. [`new_id`], [`check_name`] and [`suggest_name`]
//! hold the naming rules for viewpoints.

use std::collections::BTreeMap;

use crate::diagram::{DiagramDoc, TableLayout, Viewpoint, ViewpointTable};
use crate::ident::QualifiedName;
use crate::schema::SchemaModel;

/// Longest viewpoint name, in characters.
pub const MAX_NAME_CHARS: usize = 100;

/// Longest slug part of a viewpoint id, in characters.
const MAX_SLUG_CHARS: usize = 40;

/// A table subset ready for drawing: the member tables only, and one
/// layout entry per member.
#[derive(Debug, Clone, PartialEq)]
pub struct Projection {
    pub schema: SchemaModel,
    pub doc: DiagramDoc,
}

/// Projects the members named by `positions` (KTD3).
///
/// Members missing from `schema` are skipped. The sub-schema holds only
/// the members (with the enums and composite types, and the unrepresented
/// objects attached to a member). Each member's entry takes its position
/// from `positions` and its colour, collapse, table note and lint
/// suppressions from `doc`'s entry; it is never hidden and has no area.
/// The projected document keeps `doc`'s source and lint settings and has
/// no schema settings, areas, canvas notes or viewpoints, so whole-diagram
/// hiding never applies (R10) and areas and notes are absent (R16).
pub fn project(
    schema: &SchemaModel,
    doc: &DiagramDoc,
    positions: &BTreeMap<QualifiedName, ViewpointTable>,
) -> Projection {
    let mut sub = SchemaModel {
        enums: schema.enums.clone(),
        composites: schema.composites.clone(),
        ..SchemaModel::default()
    };
    let mut out = DiagramDoc {
        source: doc.source.clone(),
        lint: doc.lint.clone(),
        schemas: BTreeMap::new(),
        tables: BTreeMap::new(),
        areas: BTreeMap::new(),
        notes: BTreeMap::new(),
        viewpoints: BTreeMap::new(),
    };
    for (name, pos) in positions {
        let Some(table) = schema.table(name) else {
            continue;
        };
        sub.insert_table(table.clone());
        let shared = doc.table(name);
        out.tables.insert(
            name.clone(),
            TableLayout {
                x: pos.x,
                y: pos.y,
                collapsed: shared.is_some_and(|t| t.collapsed),
                color: shared.and_then(|t| t.color.clone()),
                hidden: false,
                area: None,
                note: shared.and_then(|t| t.note.clone()),
                suppress: shared.map(|t| t.suppress.clone()).unwrap_or_default(),
            },
        );
    }
    sub.unrepresented = schema
        .unrepresented
        .iter()
        .filter(|o| o.table.as_ref().is_some_and(|t| sub.tables.contains_key(t)))
        .cloned()
        .collect();
    Projection {
        schema: sub,
        doc: out,
    }
}

/// A new viewpoint id for `name` (KTD5): a slug of the name plus a short
/// hex suffix from `random`, never one of `existing`'s ids. The slug keeps
/// ASCII letters and digits, lowercased, with every other run of
/// characters turned into one `-`; a name with none falls back to
/// `viewpoint`. `random` is the caller's random source, so tests stay
/// deterministic. Should it keep repeating taken suffixes, a counter is
/// appended instead, so this always ends.
pub fn new_id(
    name: &str,
    existing: &BTreeMap<String, Viewpoint>,
    mut random: impl FnMut() -> u32,
) -> String {
    let slug = slug(name);
    for _ in 0..16 {
        let id = format!("{slug}-{:04x}", random() & 0xffff);
        if !existing.contains_key(&id) {
            return id;
        }
    }
    let base = format!("{slug}-{:04x}", random() & 0xffff);
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| !existing.contains_key(id))
        .expect("an unused counter exists")
}

fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in name.chars() {
        if out.len() >= MAX_SLUG_CHARS {
            break;
        }
        if c.is_ascii_alphanumeric() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c.to_ascii_lowercase());
        } else {
            gap = true;
        }
    }
    if out.is_empty() {
        "viewpoint".into()
    } else {
        out
    }
}

/// Why a viewpoint name was refused ([`check_name`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameProblem {
    #[error("Enter a name.")]
    Empty,
    #[error("Use at most {MAX_NAME_CHARS} characters.")]
    TooLong,
    #[error("A viewpoint with this name already exists.")]
    Taken,
}

/// Checks a name typed for a new viewpoint, or for renaming viewpoint
/// `renaming`, and returns it trimmed (KTD5): non-empty, at most
/// [`MAX_NAME_CHARS`] characters, and unique within `existing` ignoring
/// case (the viewpoint being renamed does not count).
pub fn check_name(
    name: &str,
    existing: &BTreeMap<String, Viewpoint>,
    renaming: Option<&str>,
) -> Result<String, NameProblem> {
    let name = name.trim();
    if name.is_empty() {
        return Err(NameProblem::Empty);
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(NameProblem::TooLong);
    }
    if is_taken(name, existing, renaming) {
        return Err(NameProblem::Taken);
    }
    Ok(name.to_string())
}

/// `name` if it is free in `existing`, else the first free `"<name> 2"`,
/// `"<name> 3"`, ... (the name prompt's suggestion on a clash).
pub fn suggest_name(name: &str, existing: &BTreeMap<String, Viewpoint>) -> String {
    let name = name.trim();
    if !is_taken(name, existing, None) {
        return name.to_string();
    }
    (2..)
        .map(|n| format!("{name} {n}"))
        .find(|candidate| !is_taken(candidate, existing, None))
        .expect("an unused number exists")
}

fn is_taken(name: &str, existing: &BTreeMap<String, Viewpoint>, except: Option<&str>) -> bool {
    let lower = name.to_lowercase();
    existing
        .iter()
        .any(|(id, v)| Some(id.as_str()) != except && v.name.trim().to_lowercase() == lower)
}
