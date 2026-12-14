//! Diff preview (R16, AE3, AE4): what changed, with suggested renames
//! pre-checked. Apply reconciles and saves; Cancel leaves everything as it
//! was (the new-migrations message bar offers the update again).
//!
//! Below the change summary, a separate "Checks" block lists the lint
//! findings the change adds and resolves and the suppressions Apply would
//! remove (schema-lint R18, R15, KTD12). It is left out when lint has
//! nothing to say, and it never blocks Apply.

use std::collections::BTreeMap;

use eframe::egui;
use sh_lint::Finding;
use sh_model::{
    AcceptedChanges, DiagramDoc, Dialect, GridPlacer, QualifiedName, SchemaModel, SuppressionKey,
};
use sh_project::UpdatePreview;

use super::{DiffPreviewState, modal, weak};
use crate::app::actions::UiAction;
use crate::app::sidebar::finding_label;
use crate::app::state::short_name;

/// Heads the diff preview's lint block.
pub const CHECKS_HEADING: &str = "Checks";

/// A finding the change would add: "New: orders: Foreign key (customer_id)
/// has no index".
pub fn added_finding_label(f: &Finding, dialect: Option<Dialect>) -> String {
    format!("New: {}", finding_label(f, dialect, false))
}

/// A finding the change would resolve, under its old table name.
pub fn resolved_finding_label(f: &Finding, dialect: Option<Dialect>) -> String {
    format!("Resolved: {}", finding_label(f, dialect, false))
}

/// A suppression Apply would remove with its table or object (R15).
pub fn removed_suppression_label(
    table: &QualifiedName,
    key: &SuppressionKey,
    dialect: Option<Dialect>,
) -> String {
    format!(
        "Suppression will be removed: {}: {key}",
        short_name(table, dialect)
    )
}

/// The raw findings of both sides of an update, computed with the preview
/// off the UI thread: a large schema never stalls a frame (KTD2).
#[derive(Debug)]
pub struct PreviewLint {
    pub dialect: Dialect,
    /// Findings of the schema the change starts from (the saved snapshot).
    pub old: Vec<Finding>,
    /// Findings of the new schema.
    pub new: Vec<Finding>,
}

impl PreviewLint {
    pub fn check(old: &SchemaModel, new: &SchemaModel, dialect: Dialect) -> Self {
        PreviewLint {
            dialect,
            old: sh_lint::check(old, dialect),
            new: sh_lint::check(new, dialect),
        }
    }
}

/// What the change does to the open findings, after suppressions (R18).
/// Rebuilt when a rename checkbox changes; partitioning and comparing are
/// linear and cheap (KTD2).
#[derive(Debug)]
pub struct PreviewChecks {
    dialect: Dialect,
    /// The new schema's raw findings.
    new_raw: Vec<Finding>,
    /// The document the preview was opened on.
    doc: DiagramDoc,
    /// The old schema's open findings under `doc`.
    old_open: Vec<Finding>,
    /// Findings of the new schema that are open after Apply and were not
    /// open before.
    pub added: Vec<Finding>,
    /// Open findings the change makes go away (old table names).
    pub resolved: Vec<Finding>,
    /// Suppressions in the document that Apply would remove, because their
    /// table or the object they name is dropped (R15).
    pub removed: Vec<(QualifiedName, SuppressionKey)>,
    /// The block's lines, in order: added, resolved, removed. Built with
    /// the lists, not per frame.
    lines: Vec<String>,
}

impl PreviewChecks {
    pub fn new(
        lint: PreviewLint,
        doc: DiagramDoc,
        preview: &UpdatePreview,
        accepted: &AcceptedChanges,
    ) -> Self {
        let old_open = sh_lint::partition(&lint.old, &doc).open;
        let mut checks = PreviewChecks {
            dialect: lint.dialect,
            new_raw: lint.new,
            doc,
            old_open,
            added: Vec::new(),
            resolved: Vec::new(),
            removed: Vec::new(),
            lines: Vec::new(),
        };
        checks.recompute(preview, accepted);
        checks
    }

    /// True when the change adds, resolves and removes nothing: the block
    /// is left out.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.resolved.is_empty() && self.removed.is_empty()
    }

    /// The new side is partitioned by the document Apply would produce for
    /// `accepted` (KTD12), so suppressions follow accepted renames.
    pub(super) fn recompute(&mut self, preview: &UpdatePreview, accepted: &AcceptedChanges) {
        let renames = accepted.effective_renames(&preview.changes);
        // Placement does not matter here: only suppressions are read.
        let next = sh_model::reconcile(
            &self.doc,
            &preview.changes,
            accepted,
            &preview.snapshot.schema,
            &GridPlacer::default(),
        );
        let new_open = sh_lint::partition(&self.new_raw, &next).open;
        let effective = AcceptedChanges {
            renames: renames.iter().cloned().collect(),
        };
        let cmp = sh_lint::compare(&self.old_open, &new_open, &effective);
        self.added = cmp.added;
        self.resolved = cmp.resolved;
        let moved: BTreeMap<&QualifiedName, &QualifiedName> =
            renames.iter().map(|(from, to)| (from, to)).collect();
        self.removed = self
            .doc
            .tables
            .iter()
            .flat_map(|(table, layout)| {
                let to = moved.get(table).copied().unwrap_or(table);
                let kept = next.tables.get(to).map(|l| &l.suppress);
                layout
                    .suppress
                    .keys()
                    .filter(move |key| !kept.is_some_and(|k| k.contains_key(*key)))
                    .map(move |key| (table.clone(), key.clone()))
            })
            .collect();
        let d = Some(self.dialect);
        self.lines = self
            .added
            .iter()
            .map(|f| added_finding_label(f, d))
            .chain(self.resolved.iter().map(|f| resolved_finding_label(f, d)))
            .chain(
                self.removed
                    .iter()
                    .map(|(t, k)| removed_suppression_label(t, k, d)),
            )
            .collect();
    }
}

pub(super) fn show(ctx: &egui::Context, d: &mut DiffPreviewState) -> (Option<UiAction>, bool) {
    modal(ctx, "diff-preview", "Schema changes", 560.0, |ui| {
        if !d.preview.executed() {
            ui.label(weak(
                ui,
                "Parse-only result (not executed): the saved executed schema is kept unless you save this explicitly.",
            ));
        }
        let candidates = &d.preview.changes.rename_candidates;
        let mut toggled = None;
        if !candidates.is_empty() {
            ui.label("Renames");
            for c in candidates {
                let mut on = d.accepted.is_rename_accepted(&c.from, &c.to);
                if ui
                    .checkbox(
                        &mut on,
                        format!("Rename {} → {} ({})", c.from, c.to, c.how()),
                    )
                    .changed()
                {
                    toggled = Some((c.from.clone(), c.to.clone(), on));
                }
            }
            ui.separator();
        }
        if let Some((from, to, on)) = toggled {
            d.set_rename(from, to, on);
        }
        let summary = &d.summary;
        egui::ScrollArea::vertical()
            .max_height(300.0)
            .show(ui, |ui| {
                if summary.lines.is_empty() {
                    ui.label("No schema changes.");
                }
                for line in &summary.lines {
                    ui.label(line);
                }
            });
        if let Some(checks) = d.checks().filter(|c| !c.is_empty()) {
            ui.separator();
            ui.label(CHECKS_HEADING);
            egui::ScrollArea::vertical()
                .id_salt("diff-preview-checks")
                .max_height(160.0)
                .show(ui, |ui| {
                    for line in &checks.lines {
                        ui.label(line);
                    }
                });
        }
        if !d.preview.warnings.is_empty() {
            ui.collapsing(format!("Warnings ({})", d.preview.warnings.len()), |ui| {
                for w in &d.preview.warnings {
                    ui.label(w.to_string());
                }
            });
        }
        ui.add_space(10.0);
        let mut out = None;
        ui.horizontal(|ui| {
            if ui.button("Apply").clicked() {
                out = Some(UiAction::ApplyUpdate(d.accepted.clone()));
            }
            if ui.button("Cancel").clicked() {
                out = Some(UiAction::CancelUpdate);
            }
        });
        out
    })
}
