//! A review of the 1,000-table fixture fits the success-criteria budget
//! (migration-review plan U5). Like `tests/canvas_perf.rs` in the app, the
//! tight bound is asserted for optimized builds and debug builds assert a
//! generous one and print the timings.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use sh_model::{
    Column, DiagramDoc, Dialect, Provenance, SchemaModel, Snapshot, SourceKind, TableLayout,
};
use sh_review::{BaseLabel, BaseMode, HeadLabel, Review, ReviewHeader, ReviewInput};

/// The schema of `fixtures/large-1000`, parsed from its migrations.
fn large_schema() -> SchemaModel {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/large-1000/db/migrations");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    let sql: String = files
        .iter()
        .map(|p| {
            let text = std::fs::read_to_string(p).unwrap();
            text.split("-- migrate:down").next().unwrap().to_string()
        })
        .collect();
    let parsed = sh_ddl::parse_ddl(&sql, Dialect::Sqlite);
    assert!(parsed.warnings.is_empty());
    assert_eq!(parsed.schema.tables.len(), 1000);
    parsed.schema
}

fn grid_doc(schema: &SchemaModel) -> DiagramDoc {
    let mut d = DiagramDoc::new("dbmate", Some(Dialect::Sqlite));
    for (i, q) in schema.tables.keys().enumerate() {
        d.tables.insert(
            q.clone(),
            TableLayout::at((i % 40) as i32 * 320, (i / 40) as i32 * 260),
        );
    }
    d
}

fn snapshot(schema: SchemaModel) -> Snapshot {
    Snapshot {
        provenance: Provenance {
            executed: false,
            source: SourceKind::MigrationReplay,
            dialect: Dialect::Sqlite,
            image_digest: None,
            introspector_version: "sqlite-1".into(),
            context_fingerprint: None,
        },
        built_from: Vec::new(),
        schema,
    }
}

fn header() -> ReviewHeader {
    ReviewHeader {
        base: BaseLabel {
            label: "main".into(),
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            mode: BaseMode::MergeBase,
            is_head: false,
        },
        head: HeadLabel {
            branch: Some("feature".into()),
            commit: None,
        },
    }
}

fn budget() -> Duration {
    if cfg!(debug_assertions) {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(3)
    }
}

fn time_review(base: &SchemaModel, head: &SchemaModel) -> (Duration, Review) {
    let base_snap = snapshot(base.clone());
    let head_snap = snapshot(head.clone());
    let base_doc = grid_doc(base);
    let head_doc = grid_doc(head);
    let start = Instant::now();
    let review = Review::new(ReviewInput {
        base: &base_snap,
        base_doc: Some(&base_doc),
        head: &head_snap,
        head_doc: &head_doc,
        explicit_renames: &[],
        header: header(),
        notices: Vec::new(),
    });
    let subset = review.changed_only_subset();
    let took = start.elapsed();
    assert!(!subset.is_empty() || review.is_empty());
    (took, review)
}

#[test]
fn large_review_with_no_changes_fits_the_budget() {
    let schema = large_schema();
    let (took, review) = time_review(&schema, &schema);
    eprintln!("review, no changes: {took:?}");
    assert!(review.is_empty());
    assert!(took <= budget(), "{took:?} > {:?}", budget());
}

#[test]
fn large_review_with_every_table_changed_fits_the_budget() {
    let base = large_schema();
    let mut head = base.clone();
    for t in head.tables.values_mut() {
        t.columns.push(Column::new("review_note", "TEXT"));
    }
    let (took, review) = time_review(&base, &head);
    eprintln!("review, every table changed: {took:?}");
    assert_eq!(review.counts().tables_changed, 1000);
    assert_eq!(review.entries().len(), 1000);
    assert_eq!(review.changed_only_subset().len(), 1000);
    assert!(took <= budget(), "{took:?} > {:?}", budget());
}

/// Not in the plan's list, but ghost placement is the costliest step: half
/// the fixture removed, so 500 ghosts are placed.
#[test]
fn large_review_with_half_the_tables_removed_fits_the_budget() {
    let base = large_schema();
    let mut head = base.clone();
    let removed: Vec<_> = head.tables.keys().skip(500).cloned().collect();
    for q in &removed {
        head.tables.remove(q);
    }
    let (took, review) = time_review(&base, &head);
    eprintln!("review, 500 tables removed: {took:?}");
    assert_eq!(review.counts().tables_removed, 500);
    assert_eq!(review.ghost_positions().len(), 500);
    assert!(took <= budget(), "{took:?} > {:?}", budget());
}
