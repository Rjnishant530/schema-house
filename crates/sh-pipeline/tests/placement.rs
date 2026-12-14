//! The canonical layout metric (KTD1): placement and Arrange give the same
//! coordinates on every OS, keep existing tables where they are, and match
//! the sh-layout engines driven with `ResvgMetrics` directly.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sh_export::ResvgMetrics;
use sh_geometry::GeometryStyle;
use sh_layout::{LayoutPlacer, LayoutScope};
use sh_model::{
    AcceptedChanges, ChangeSet, DiagramDoc, Dialect, Placer, QualifiedName, SchemaModel,
    TableLayout, reconcile,
};
use sh_pipeline::{canonical_ghosts, canonical_layout, canonical_placer};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
        .join("db/migrations")
}

/// The `-- migrate:up` sections of a dbmate folder, in file-name order.
fn up_sql(dir: &Path) -> String {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "sql"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| {
            let text = std::fs::read_to_string(p).unwrap();
            let up = text.split("-- migrate:down").next().unwrap().to_string();
            up + "\n"
        })
        .collect()
}

fn schema_of(sql: &str) -> SchemaModel {
    sh_ddl::parse_ddl(sql, Dialect::Sqlite).schema
}

/// What the app and the CLI do with tables a layout lacks: reconcile with
/// them as added tables (`sh_project::layout_missing`).
fn layout_missing(doc: &DiagramDoc, schema: &SchemaModel, placer: &dyn Placer) -> DiagramDoc {
    let changes = ChangeSet {
        added_tables: schema
            .tables
            .keys()
            .filter(|t| !doc.tables.contains_key(*t))
            .cloned()
            .collect(),
        ..ChangeSet::default()
    };
    reconcile(doc, &changes, &AcceptedChanges::none(), schema, placer)
}

fn positions(doc: &DiagramDoc) -> BTreeMap<String, (i32, i32)> {
    doc.tables
        .iter()
        .map(|(q, l)| (q.to_string(), (l.x, l.y)))
        .collect()
}

const AUDIT_LOG: &str = "CREATE TABLE audit_log (id INTEGER PRIMARY KEY, \
     author_id INTEGER REFERENCES authors (id), action TEXT NOT NULL);";

/// `fixtures/dbmate-sqlite`, laid out on an empty canvas, then with
/// `audit_log` added.
fn sqlite_fixture_docs() -> (DiagramDoc, DiagramDoc) {
    let sql = up_sql(&fixture("dbmate-sqlite"));
    let placer = canonical_placer();
    let empty = DiagramDoc::new("dbmate", Some(Dialect::Sqlite));
    let first = layout_missing(&empty, &schema_of(&sql), &placer);
    let grown = layout_missing(&first, &schema_of(&format!("{sql}{AUDIT_LOG}")), &placer);
    (first, grown)
}

#[test]
fn placing_the_same_tables_twice_gives_identical_coordinates() {
    let (first_a, grown_a) = sqlite_fixture_docs();
    let (first_b, grown_b) = sqlite_fixture_docs();
    assert_eq!(positions(&first_a), positions(&first_b));
    assert_eq!(positions(&grown_a), positions(&grown_b));
}

/// AE1 (placement half). Pinned so a change of metric, font or algorithm
/// shows up, and so CI proves the same numbers on Windows, macOS and Linux.
#[test]
fn dbmate_sqlite_plus_one_table_places_at_the_golden_coordinates() {
    let (first, grown) = sqlite_fixture_docs();
    let golden_first: BTreeMap<String, (i32, i32)> = [
        ("authors", (0, 12)),
        ("book_tags", (583, 216)),
        ("books", (291, 0)),
        ("editions", (583, 36)),
        ("loans", (872, 12)),
        ("open_loans", (0, 416)),
        ("tags", (291, 228)),
    ]
    .into_iter()
    .map(|(n, p)| (n.to_string(), p))
    .collect();
    assert_eq!(positions(&first), golden_first);

    let mut golden_grown = golden_first;
    golden_grown.insert("audit_log".into(), (2, -172));
    assert_eq!(positions(&grown), golden_grown, "no other table moves");
}

#[test]
fn existing_tables_keep_their_coordinates_when_ten_tables_are_added_to_large_1000() {
    let sql = up_sql(&fixture("large-1000"));
    let schema = schema_of(&sql);
    assert_eq!(schema.tables.len(), 1000);
    // A hand-arranged grid, like a committed layout.
    let mut doc = DiagramDoc::new("dbmate", Some(Dialect::Sqlite));
    for (i, q) in schema.tables.keys().enumerate() {
        let (i, cols) = (i as i32, 40);
        doc.tables.insert(
            q.clone(),
            TableLayout::at((i % cols) * 320, (i / cols) * 260),
        );
    }
    let added: String = (0..10)
        .map(|i| {
            format!(
                "CREATE TABLE extra_{i} (id INTEGER PRIMARY KEY, \
                 parent_id INTEGER REFERENCES t{:04} (id));\n",
                i * 97
            )
        })
        .collect();
    let grown_schema = schema_of(&format!("{sql}{added}"));

    let grown = layout_missing(&doc, &grown_schema, &canonical_placer());

    assert_eq!(grown.tables.len(), 1010);
    for (q, l) in &doc.tables {
        let now = &grown.tables[q];
        assert_eq!((now.x, now.y), (l.x, l.y), "{q} moved");
    }
    let new: Vec<&QualifiedName> = grown
        .tables
        .keys()
        .filter(|q| !doc.tables.contains_key(*q))
        .collect();
    assert_eq!(new.len(), 10);
}

#[test]
fn the_canonical_placer_is_layout_placer_over_resvg_metrics() {
    let sql = format!("{}{AUDIT_LOG}", up_sql(&fixture("dbmate-sqlite")));
    let schema = schema_of(&sql);
    let empty = DiagramDoc::new("dbmate", Some(Dialect::Sqlite));
    let direct = layout_missing(&empty, &schema, &LayoutPlacer::new(ResvgMetrics::new()));
    let canonical = layout_missing(&empty, &schema, &canonical_placer());
    assert_eq!(positions(&canonical), positions(&direct));
}

#[test]
fn canonical_layout_matches_the_layered_layout_over_resvg_metrics() {
    let schema = schema_of(&up_sql(&fixture("dbmate-sqlite")));
    let mut doc = DiagramDoc::new("dbmate", Some(Dialect::Sqlite));
    for (i, q) in schema.tables.keys().enumerate() {
        doc.tables
            .insert(q.clone(), TableLayout::at(i as i32 * 500, 100));
    }
    for scope in [LayoutScope::All, LayoutScope::Schema(String::new())] {
        let direct = sh_layout::layout(
            &schema,
            &doc,
            &scope,
            &ResvgMetrics::new(),
            &GeometryStyle::default(),
        )
        .unwrap();
        let canonical = canonical_layout(&schema, &doc, &scope).unwrap();
        assert_eq!(canonical, direct, "{scope:?}");
        assert!(!canonical.is_empty());
    }
}

#[test]
fn canonical_ghosts_match_ghost_placement_over_resvg_metrics() {
    // Base: the fixture; head: the fixture without two tables, one of which kept a
    // free base slot and one whose slot a head table now occupies.
    let base = schema_of(&up_sql(&fixture("dbmate-sqlite")));
    let names: Vec<QualifiedName> = base.tables.keys().cloned().collect();
    assert!(names.len() >= 3);
    let mut base_doc = DiagramDoc::new("dbmate", Some(Dialect::Sqlite));
    for (i, q) in names.iter().enumerate() {
        base_doc
            .tables
            .insert(q.clone(), TableLayout::at(i as i32 * 500, 100));
    }
    let (gone_free, gone_taken) = (&names[0], &names[1]);
    let mut head = base.clone();
    head.tables.remove(gone_free);
    head.tables.remove(gone_taken);
    let mut head_doc = base_doc.clone();
    head_doc.tables.remove(gone_free);
    head_doc.tables.remove(gone_taken);
    head_doc.tables.get_mut(&names[2]).unwrap().x = 500;
    let ghosts = [gone_taken.clone(), gone_free.clone()];
    let input = sh_layout::GhostInput {
        head_schema: &head,
        head_doc: &head_doc,
        base_schema: &base,
        base_doc: Some(&base_doc),
        ghosts: &ghosts,
    };
    let direct = sh_layout::place_ghosts(
        &input,
        &ResvgMetrics::new(),
        &GeometryStyle::default(),
        &sh_layout::LayoutConfig::default(),
    );
    let canonical = canonical_ghosts(&input);
    assert_eq!(canonical, direct);
    assert_eq!(canonical.positions[gone_free], (0, 100));
    assert_ne!(canonical.positions[gone_taken], (500, 100));
}
