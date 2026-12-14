//! `check <folder>` (R5, AE3): whether the committed diagram includes every
//! migration. Needs no Docker and writes nothing.

use std::path::Path;

use sh_pipeline::{CommittedStatus, Refusal, StatusClass};
use sh_project::UnitRef;
use sh_sources::Registry;

use crate::exit::Outcome;
use crate::open::open;
use crate::output::value;

pub fn run(folder: &Path, registry: &Registry) -> Outcome {
    match open(folder, registry) {
        Ok(committed) => outcome(&committed),
        Err(refused) => refused,
    }
}

/// The status line and details for a committed project.
pub fn outcome(c: &CommittedStatus) -> Outcome {
    match &c.class {
        StatusClass::InSync => Outcome::success(format!(
            "in sync: the diagram includes every migration (last: {})",
            c.last_included().map_or("none".into(), value)
        )),
        StatusClass::NewMigrations(n) => {
            let mut o =
                Outcome::gate_failed(format!("stale: {}", count(n.added.len(), "new migration")))
                    .details(n.added.iter().map(file_name));
            if n.is_out_of_order() {
                o = o.detail(format!(
                    "note: {} sort before migrations the diagram already includes",
                    names(&n.out_of_order)
                ));
            }
            o
        }
        StatusClass::NeedsRebuild(n) => {
            let mut o = Outcome::gate_failed("stale: the diagram needs a rebuild");
            if n.context_changed {
                o = o.detail("a migration tool config changed");
            }
            o.details(
                n.edited_repeatables
                    .iter()
                    .map(|u| format!("edited repeatable migration: {}", file_name(u))),
            )
            .details(added(&n.added))
        }
        StatusClass::HistoryRewritten(h) => Outcome::gate_failed(
            "stale: history rewritten: migrations the diagram includes were edited or removed",
        )
        .details(h.edited.iter().map(|u| format!("edited: {}", file_name(u))))
        .details(h.removed.iter().map(|id| format!("removed: {}", value(id))))
        .details(added(&h.added)),
        StatusClass::FormatChanged { from, to } => Outcome::gate_failed(format!(
            "stale: the migrations now read as {to}, not {from}; the diagram needs a rebuild"
        )),
        StatusClass::NoSnapshot => Outcome::gate_failed(
            "stale: there is no schemahouse.snapshot.json yet; the diagram needs a first build",
        ),
        StatusClass::Conflicted { files } => refused(&c.class).details(
            files
                .iter()
                .map(|f| value(&f.display().to_string()).into_owned()),
        ),
        StatusClass::Unreadable { .. }
        | StatusClass::NoDiagram
        | StatusClass::Unsupported { .. }
        | StatusClass::SourceError { .. } => refused(&c.class),
    }
}

fn refused(class: &StatusClass) -> Outcome {
    Outcome::input_error(Refusal::Status(class.clone()))
}

/// "1 <what> is" / "2 <what>s are" not in the diagram.
pub fn count(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what} is not in the diagram")
    } else {
        format!("{n} {what}s are not in the diagram")
    }
}

fn names(units: &[UnitRef]) -> String {
    units.iter().map(file_name).collect::<Vec<_>>().join(", ")
}

fn added(units: &[UnitRef]) -> impl Iterator<Item = String> + '_ {
    units.iter().map(|u| format!("new: {}", file_name(u)))
}

/// A unit's file name, escaped for one line of output.
fn file_name(unit: &UnitRef) -> String {
    value(&unit.file_name()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_file_names_are_escaped_for_output() {
        let hostile = UnitRef {
            id: "2".into(),
            file: "sql/V2__x\n::error::x\x1b[2J.sql".into(),
        };
        let plain = UnitRef {
            id: "1".into(),
            file: "sql/V1__init.sql".into(),
        };
        let lines: Vec<String> = added(&[plain.clone(), hostile.clone()]).collect();
        assert_eq!(
            lines,
            [
                "new: V1__init.sql",
                "new: V2__x\\u{A}::error::x\\u{1B}[2J.sql"
            ]
        );
        assert_eq!(
            names(&[plain, hostile]),
            "V1__init.sql, V2__x\\u{A}::error::x\\u{1B}[2J.sql"
        );
    }
}
