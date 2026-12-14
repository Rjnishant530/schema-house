//! Conflict resolver (R17, AE6): "Use mine", "Use theirs", "Merge per
//! table" with per-entry choices. sh-project already wrote a backup of the
//! conflicted file before this dialog appears. Also the external-change
//! merge (the toml changed on disk while local edits were pending).

use std::collections::BTreeMap;

use eframe::egui::{self, Ui};
use sh_project::{MergeKey, MergeOutcome, Side};

use super::{ConflictState, ExternalMergeState, modal, weak};
use crate::app::actions::{DiagramChoice, UiAction};
use crate::app::prefs::display_path;

/// One row per conflicted entry, labelled by [`MergeOutcome::label`] (a
/// viewpoint by its name rather than its id).
fn choices_ui(
    ui: &mut Ui,
    choices: &mut BTreeMap<MergeKey, Side>,
    outcome: &MergeOutcome,
    mine: &str,
    theirs: &str,
) {
    egui::ScrollArea::vertical()
        .max_height(220.0)
        .show(ui, |ui| {
            for (key, side) in choices.iter_mut() {
                let label = outcome.label(key);
                ui.horizontal(|ui| {
                    ui.label(&label);
                    ui.radio_value(side, Side::Mine, format!("{mine} ({label})"));
                    ui.radio_value(side, Side::Theirs, format!("{theirs} ({label})"));
                });
            }
        });
}

pub(super) fn show(ctx: &egui::Context, c: &mut ConflictState) -> (Option<UiAction>, bool) {
    modal(
        ctx,
        "conflict",
        "SchemaHouse files have merge conflicts",
        560.0,
        |ui| {
            let mut out = None;
            if let Some(d) = &c.diagram {
                ui.label(format!(
                    "{} has git conflict markers. A backup was saved as {}.",
                    file_name(&d.path),
                    file_name(&d.backup)
                ));
                if d.written_by_newer() {
                    ui.label(
                        "One side was written by a newer SchemaHouse. Resolving it here would                          drop that side's settings: update SchemaHouse to resolve this file.",
                    );
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            d.mine().is_some(),
                            egui::Button::new(format!("Use mine ({})", d.labels.ours)),
                        )
                        .clicked()
                    {
                        out = Some(UiAction::ResolveDiagram(DiagramChoice::UseMine));
                    }
                    if ui
                        .add_enabled(
                            d.theirs().is_some(),
                            egui::Button::new(format!("Use theirs ({})", d.labels.theirs)),
                        )
                        .clicked()
                    {
                        out = Some(UiAction::ResolveDiagram(DiagramChoice::UseTheirs));
                    }
                    if ui
                        .add_enabled(c.merge.is_some(), egui::Button::new("Merge per table"))
                        .clicked()
                    {
                        c.show_merge = true;
                    }
                });
                if c.show_merge
                    && let Some(m) = &c.merge
                {
                    ui.separator();
                    if m.is_clean() {
                        ui.label("Every table merges cleanly.");
                    } else {
                        ui.label(format!(
                            "{} entries differ on both sides. Choose a side for each:",
                            m.conflicts.len()
                        ));
                        let (mine, theirs) = (d.labels.ours.clone(), d.labels.theirs.clone());
                        choices_ui(ui, &mut c.choices, m, &mine, &theirs);
                    }
                    if ui.button("Apply merge").clicked() {
                        out = Some(UiAction::ResolveDiagram(DiagramChoice::MergePerTable(
                            c.choices.clone(),
                        )));
                    }
                }
                ui.separator();
            }
            if let Some(s) = &c.snapshot {
                ui.label(format!(
                "{} has git conflict markers (backup: {}). Pick a side; migrations from the other side are offered afterwards.",
                file_name(&s.path),
                file_name(&s.backup)
            ));
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            s.ours.is_ok(),
                            egui::Button::new(format!("Use mine ({})", s.labels.ours)),
                        )
                        .clicked()
                    {
                        out = Some(UiAction::ResolveSnapshot(Side::Mine));
                    }
                    if ui
                        .add_enabled(
                            s.theirs.is_ok(),
                            egui::Button::new(format!("Use theirs ({})", s.labels.theirs)),
                        )
                        .clicked()
                    {
                        out = Some(UiAction::ResolveSnapshot(Side::Theirs));
                    }
                });
                ui.separator();
            }
            for u in &c.unreadable {
                ui.label(format!("{}: {}", file_name(&u.path), u.message));
                if let Some(b) = &u.backup {
                    ui.label(weak(ui, format!("Backup: {}", display_path(b).display())));
                }
                ui.label(weak(
                    ui,
                    "Resolve this file in your editor; SchemaHouse won't overwrite it.",
                ));
            }
            if c.diagram.is_none() && c.snapshot.is_none() && ui.button("Close").clicked() {
                out = Some(UiAction::CloseDialog);
            }
            out
        },
    )
}

pub(super) fn external(
    ctx: &egui::Context,
    m: &mut ExternalMergeState,
) -> (Option<UiAction>, bool) {
    modal(
        ctx,
        "external-merge",
        "schemahouse.toml changed on disk",
        520.0,
        |ui| {
            ui.label(
                "The file changed outside SchemaHouse while you had unsaved layout changes. \
             These entries changed on both sides:",
            );
            choices_ui(ui, &mut m.choices, &m.outcome, "Mine", "On disk");
            ui.add_space(8.0);
            ui.button("Apply")
                .clicked()
                .then(|| UiAction::ResolveExternal(m.choices.clone()))
        },
    )
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| display_path(p).display().to_string())
}
