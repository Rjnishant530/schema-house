//! Drift detection (R17, KTD6): the migration units on disk against the
//! snapshot's `built_from`, and the adapter's context files against the
//! snapshot's `context_fingerprint` (KTD14).
//!
//! Repeatable units (Flyway `R__` scripts and callbacks, KTD8) run again on
//! every migrate, so editing one asks for a rebuild instead of reporting
//! history as rewritten, and their position never makes an added unit out
//! of order. A repeatable missing from disk is still history rewritten:
//! `built_from` does not record which units were repeatable.
//!
//! Comparison uses the units' normalized fingerprints (BOM stripped, LF line
//! endings), so a CRLF checkout of the same files is in sync (AE2) and
//! editing only a dbmate `down` section changes nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use sh_model::BuiltFrom;
use sh_sources::MigrationUnit;

/// A migration unit named in a drift report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitRef {
    pub id: String,
    /// The unit's file inside the migrations folder.
    pub file: PathBuf,
}

impl UnitRef {
    fn of(unit: &MigrationUnit) -> Self {
        UnitRef {
            id: unit.id.clone(),
            file: unit.source_path.clone(),
        }
    }

    /// The file name, for messages.
    pub fn file_name(&self) -> String {
        self.file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.id.clone())
    }
}

/// Units added since the snapshot (nothing applied was edited or removed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMigrations {
    /// In apply order.
    pub added: Vec<UnitRef>,
    /// The added units that sort before an already-applied one (common after
    /// merging branches). The full rebuild makes this safe; the app shows a
    /// note.
    pub out_of_order: Vec<UnitRef>,
}

impl NewMigrations {
    pub fn is_out_of_order(&self) -> bool {
        !self.out_of_order.is_empty()
    }
}

/// Applied units were edited or removed: only a full rebuild is correct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRewritten {
    /// Applied units whose normalized content changed, in apply order.
    pub edited: Vec<UnitRef>,
    /// Ids of applied units no longer on disk, in snapshot order.
    pub removed: Vec<String>,
    /// Units added at the same time, in apply order.
    pub added: Vec<UnitRef>,
}

/// Nothing applied was edited or removed, but the diagram may be stale for
/// another reason: a rebuild is wanted (KTD8, KTD14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeedsRebuild {
    /// The adapter's context files (tool configs, KTD14) differ from the
    /// ones the snapshot was built with.
    pub context_changed: bool,
    /// Repeatable units whose content changed (KTD8), in apply order. The
    /// tool would run them again, so a rebuild picks the edits up.
    pub edited_repeatables: Vec<UnitRef>,
    /// Units added at the same time, in apply order.
    pub added: Vec<UnitRef>,
}

/// The verdict of [`detect_drift`] and [`detect_drift_with_context`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drift {
    InSync,
    NewMigrations(NewMigrations),
    /// Only something other than an applied unit changed (KTD14).
    NeedsRebuild(NeedsRebuild),
    HistoryRewritten(HistoryRewritten),
}

/// Compares the units on disk (in apply order) with `built_from`.
///
/// - every applied unit present with the same fingerprint and nothing new:
///   in sync;
/// - only additions: new migrations, with the versioned ones sorting before
///   an applied versioned unit listed as out of order;
/// - only repeatable units edited (plus any additions): needs rebuild;
/// - any other applied unit edited, or any applied unit missing: history
///   rewritten.
pub fn detect_drift(built_from: &[BuiltFrom], units: &[MigrationUnit]) -> Drift {
    let applied: BTreeMap<&str, &str> = built_from
        .iter()
        .map(|b| (b.unit_id.as_str(), b.fingerprint.as_str()))
        .collect();
    let on_disk: BTreeSet<&str> = units.iter().map(|u| u.id.as_str()).collect();

    let mut added = Vec::new();
    let mut edited = Vec::new();
    let mut edited_repeatables = Vec::new();
    // Index (in `units`) of the last versioned unit that was already
    // applied; repeatables have no version to be out of order with.
    let mut last_applied: Option<usize> = None;
    for (i, unit) in units.iter().enumerate() {
        match applied.get(unit.id.as_str()) {
            None => added.push((i, unit)),
            Some(fp) => {
                if !unit.repeatable {
                    last_applied = Some(i);
                }
                if *fp != unit.fingerprint {
                    if unit.repeatable {
                        edited_repeatables.push(UnitRef::of(unit));
                    } else {
                        edited.push(UnitRef::of(unit));
                    }
                }
            }
        }
    }
    let mut seen = BTreeSet::new();
    let removed: Vec<String> = built_from
        .iter()
        .filter(|b| !on_disk.contains(b.unit_id.as_str()) && seen.insert(b.unit_id.as_str()))
        .map(|b| b.unit_id.clone())
        .collect();
    let added_refs: Vec<UnitRef> = added.iter().map(|(_, u)| UnitRef::of(u)).collect();

    if !edited.is_empty() || !removed.is_empty() {
        edited.extend(edited_repeatables);
        edited.sort_by_key(|r| units.iter().position(|u| u.id == r.id));
        return Drift::HistoryRewritten(HistoryRewritten {
            edited,
            removed,
            added: added_refs,
        });
    }
    if !edited_repeatables.is_empty() {
        return Drift::NeedsRebuild(NeedsRebuild {
            context_changed: false,
            edited_repeatables,
            added: added_refs,
        });
    }
    if added.is_empty() {
        return Drift::InSync;
    }
    let out_of_order = added
        .iter()
        .filter(|(i, u)| !u.repeatable && last_applied.is_some_and(|last| *i < last))
        .map(|(_, u)| UnitRef::of(u))
        .collect();
    Drift::NewMigrations(NewMigrations {
        added: added_refs,
        out_of_order,
    })
}

/// [`detect_drift`], plus the context-file check (KTD14): when no applied
/// unit was edited or removed but `stored` (the snapshot's
/// `context_fingerprint`) differs from `current` (the files on disk now),
/// the verdict is [`Drift::NeedsRebuild`], never history rewritten. Equal
/// fingerprints, including both absent (plain SQL, dbmate, and snapshots
/// written before the field existed), leave [`detect_drift`]'s verdict.
pub fn detect_drift_with_context(
    built_from: &[BuiltFrom],
    units: &[MigrationUnit],
    stored: Option<&str>,
    current: Option<&str>,
) -> Drift {
    let drift = detect_drift(built_from, units);
    if stored == current {
        return drift;
    }
    match drift {
        Drift::InSync => Drift::NeedsRebuild(NeedsRebuild {
            context_changed: true,
            edited_repeatables: Vec::new(),
            added: Vec::new(),
        }),
        Drift::NewMigrations(n) => Drift::NeedsRebuild(NeedsRebuild {
            context_changed: true,
            edited_repeatables: Vec::new(),
            added: n.added,
        }),
        Drift::NeedsRebuild(n) => Drift::NeedsRebuild(NeedsRebuild {
            context_changed: true,
            ..n
        }),
        h @ Drift::HistoryRewritten(_) => h,
    }
}
