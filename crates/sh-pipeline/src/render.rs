//! The document a status renders (R16): the saved diagram, with tables the
//! snapshot has but the layout lacks placed in memory by the canonical
//! placer (KTD1). The app shows it on open; `export` draws it; `build`
//! reconciles from it (KTD4). Nothing is written.

use sh_model::DiagramDoc;
use sh_project::{Project, ProjectStatus, first_build_doc, layout_missing};

use crate::placement::canonical_placer;

/// The saved diagram with missing tables placed, or a fresh layout of the
/// whole snapshot when there is no diagram. `None` without a snapshot.
pub fn render_doc(project: &Project, status: &ProjectStatus) -> Option<DiagramDoc> {
    let snap = status.snapshot.as_ref()?;
    let placer = canonical_placer();
    Some(match &status.doc {
        Some(doc)
            if snap
                .schema
                .tables
                .keys()
                .all(|q| doc.tables.contains_key(q)) =>
        {
            doc.clone()
        }
        Some(doc) => layout_missing(doc, &snap.schema, &placer),
        None => first_build_doc(
            project.adapter_id(),
            snap.provenance.dialect,
            None,
            &snap.schema,
            &placer,
        ),
    })
}
