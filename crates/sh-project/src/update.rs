//! The new-migration flow (R16, KTD8) and the first build's layout.
//!
//! After a successful rebuild: [`prepare_update`] diffs the saved snapshot
//! against the new schema, with explicit renames extracted (by `sh-ddl`)
//! from the new units only; the app shows the preview; on Apply,
//! [`apply_update`] reconciles the layout with the placer the app injects.
//! [`first_build_doc`] lays out every table when there is no diagram yet.
//! All pure: saving is [`crate::Project::save_build`].

use std::collections::BTreeSet;

use sh_model::{
    AcceptedChanges, ChangeSet, ChangeSummary, DiagramDoc, Dialect, Placer, QualifiedName,
    SchemaModel, Snapshot, diff, reconcile,
};
use sh_sources::MigrationUnit;

use crate::build::{BuildResult, BuildWarning};

/// The diff preview for a rebuild over an existing diagram.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdatePreview {
    /// Old snapshot schema → new schema, with rename candidates.
    pub changes: ChangeSet,
    /// Every rename candidate pre-checked (the preview's initial state).
    pub suggested: AcceptedChanges,
    /// `changes.summary(&suggested)`; recompute with [`Self::summary`] when
    /// the developer toggles renames.
    pub summary: ChangeSummary,
    /// The new snapshot to save on Apply.
    pub snapshot: Snapshot,
    /// Build warnings (parse-only replay problems, ...).
    pub warnings: Vec<BuildWarning>,
}

impl UpdatePreview {
    pub fn summary(&self, accepted: &AcceptedChanges) -> ChangeSummary {
        self.changes.summary(accepted)
    }

    /// False for a parse-only result ("Not executed" banner).
    pub fn executed(&self) -> bool {
        self.snapshot.provenance.executed
    }
}

/// The units whose (id, fingerprint) the old snapshot was not built from:
/// added units, plus edited ones after a history rewrite. Apply order.
pub fn new_units<'u>(old: &Snapshot, units: &'u [MigrationUnit]) -> Vec<&'u MigrationUnit> {
    let applied: BTreeSet<(&str, &str)> = old
        .built_from
        .iter()
        .map(|b| (b.unit_id.as_str(), b.fingerprint.as_str()))
        .collect();
    units
        .iter()
        .filter(|u| !applied.contains(&(u.id.as_str(), u.fingerprint.as_str())))
        .collect()
}

/// Explicit renames (`ALTER TABLE a RENAME TO b`, ...) in the new units only,
/// in apply order.
pub fn explicit_renames_in(
    old: &Snapshot,
    units: &[MigrationUnit],
    dialect: Dialect,
) -> Vec<(QualifiedName, QualifiedName)> {
    new_units(old, units)
        .into_iter()
        .flat_map(|u| sh_ddl::explicit_renames(&u.up_sql, dialect))
        .collect()
}

/// Builds the diff preview. `units` are the units on disk (e.g.
/// [`crate::Project::units`]); only those the build actually ran (by id and
/// fingerprint in `result.built_from`) and the old snapshot didn't are
/// scanned for rename statements.
pub fn prepare_update(
    old: &Snapshot,
    result: &BuildResult,
    units: &[MigrationUnit],
) -> UpdatePreview {
    let ran: BTreeSet<(&str, &str)> = result
        .built_from
        .iter()
        .map(|b| (b.unit_id.as_str(), b.fingerprint.as_str()))
        .collect();
    let ran_units: Vec<MigrationUnit> = units
        .iter()
        .filter(|u| ran.contains(&(u.id.as_str(), u.fingerprint.as_str())))
        .cloned()
        .collect();
    let renames = explicit_renames_in(old, &ran_units, result.provenance.dialect);
    let changes = diff(&old.schema, &result.schema, &renames);
    let suggested = AcceptedChanges::suggested(&changes);
    let summary = changes.summary(&suggested);
    UpdatePreview {
        changes,
        suggested,
        summary,
        snapshot: result.to_snapshot(),
        warnings: result.warnings.clone(),
    }
}

/// Applies an accepted preview to the document as it is now (KTD9: an undo
/// fence for the app). Dropped tables leave, accepted renames keep their
/// layout, new tables go where `placer` puts them, nothing else moves. A
/// document without a dialect gets the snapshot's.
pub fn apply_update(
    doc: &DiagramDoc,
    preview: &UpdatePreview,
    accepted: &AcceptedChanges,
    placer: &dyn Placer,
) -> (DiagramDoc, Snapshot) {
    let mut out = reconcile(
        doc,
        &preview.changes,
        accepted,
        &preview.snapshot.schema,
        placer,
    );
    if out.source.dialect.is_none() {
        out.source.dialect = Some(preview.snapshot.provenance.dialect);
    }
    (out, preview.snapshot.clone())
}

/// The diagram after a first build: every table placed by `placer` on an
/// empty canvas (the app injects sh-layout's full auto-layout). Entries an
/// `existing` document already has (e.g. one holding only the chosen
/// dialect) are kept. The adapter and dialect are written into `[source]`.
pub fn first_build_doc(
    adapter_id: &str,
    dialect: Dialect,
    existing: Option<&DiagramDoc>,
    schema: &SchemaModel,
    placer: &dyn Placer,
) -> DiagramDoc {
    let mut doc = existing
        .cloned()
        .unwrap_or_else(|| DiagramDoc::new(adapter_id, Some(dialect)));
    doc.source.adapter = adapter_id.to_string();
    doc.source.dialect = Some(dialect);
    layout_missing(&doc, schema, placer)
}

/// Places tables of `schema` that `doc` has no entry for and drops entries
/// for tables `schema` no longer has (used for a first build and for
/// pasted-SQL sessions, which keep no snapshot).
pub fn layout_missing(doc: &DiagramDoc, schema: &SchemaModel, placer: &dyn Placer) -> DiagramDoc {
    let changes = ChangeSet {
        added_tables: schema
            .tables
            .keys()
            .filter(|t| !doc.tables.contains_key(*t))
            .cloned()
            .collect(),
        removed_tables: doc
            .tables
            .keys()
            .filter(|t| !schema.tables.contains_key(*t))
            .cloned()
            .collect(),
        ..ChangeSet::default()
    };
    reconcile(doc, &changes, &AcceptedChanges::none(), schema, placer)
}
