//! Goldens for the dbmate adapter (U5) over the shared `fixtures/dbmate-*`
//! projects that the engine (U8) and the build orchestrator (U10) use:
//! detection, ordered unit ids with fingerprints, dialect hints and the
//! inferred dialect, and the `db/schema.sql` dump with its freshness.
//!
//! The fixtures live inside this repository, so the repo root bounds the
//! upward `.env` / `db/schema.sql` search. Rewrite with `SH_UPDATE_GOLDEN=1`.

mod common;

use common::*;
use sh_sources::{Detection, DumpFreshness, MigrationAdapter, default_registry, infer_from_units};
use std::fmt::Write as _;

/// Stable text for `fixtures/<name>/db/migrations` read through the default
/// registry, exactly as the app opens it.
fn render(name: &str) -> String {
    let path = fixture(name).join("db").join("migrations");
    let registry = default_registry();
    let detection = registry.detect(&path).expect("open fixture");
    let Detection::Detected {
        folder,
        adapter_id,
        confidence,
    } = detection
    else {
        panic!("{name}: expected a detected format, got {detection:?}");
    };
    let adapter = registry.get(adapter_id).unwrap();
    let mut out = String::new();
    writeln!(out, "fixture: {name}").unwrap();
    writeln!(out, "adapter: {adapter_id} ({confidence:?})").unwrap();
    let units = adapter
        .units(&folder)
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    writeln!(out, "units:").unwrap();
    for u in &units {
        let tx = if u.transactional { "tx" } else { "no-tx" };
        writeln!(
            out,
            "  {} {} {tx} {}",
            u.id,
            file_name(&u.source_path),
            u.fingerprint
        )
        .unwrap();
    }
    let hints = adapter.dialect_hints(&folder);
    writeln!(out, "hints:").unwrap();
    for h in &hints.hints {
        writeln!(
            out,
            "  {} {} {}",
            h.dialect,
            h.weight,
            origin_tag(&h.origin)
        )
        .unwrap();
    }
    writeln!(out, "problems:").unwrap();
    for e in &hints.problems {
        writeln!(out, "  {}", error_tag(e)).unwrap();
    }
    let inference = infer_from_units(&hints.hints, &units);
    let ranked: Vec<String> = inference
        .ranked
        .iter()
        .map(|s| format!("{}={}", s.dialect, s.score))
        .collect();
    writeln!(
        out,
        "dialect: {} (confidence {}) [{}]",
        inference
            .dialect()
            .map_or("ambiguous".to_string(), |d| d.to_string()),
        inference.confidence(),
        ranked.join(", ")
    )
    .unwrap();
    match adapter.schema_dump(&folder) {
        Ok(None) => writeln!(out, "schema dump: none").unwrap(),
        Ok(Some(dump)) => {
            writeln!(
                out,
                "schema dump: {} versions [{}]",
                file_name(&dump.path),
                dump.recorded_versions.join(", ")
            )
            .unwrap();
            writeln!(out, "freshness: {:?}", dump.freshness(&units)).unwrap();
        }
        Err(e) => writeln!(out, "schema dump error: {}", error_tag(&e)).unwrap(),
    }
    assert!(
        !out.contains("secret"),
        "a credential from the fixture .env leaked into the render:\n{out}"
    );
    out
}

#[test]
fn golden_dbmate_postgres_fixture() {
    assert_golden("dbmate_fixtures/postgres.txt", &render("dbmate-postgres"));
}

#[test]
fn golden_dbmate_mysql_fixture() {
    assert_golden("dbmate_fixtures/mysql.txt", &render("dbmate-mysql"));
}

#[test]
fn golden_dbmate_sqlite_fixture() {
    assert_golden("dbmate_fixtures/sqlite.txt", &render("dbmate-sqlite"));
}

#[test]
fn golden_dbmate_edge_fixture() {
    assert_golden("dbmate_fixtures/edge.txt", &render("dbmate-edge"));
}

/// The pg_dump-style `db/schema.sql` of the PostgreSQL fixture records every
/// migration, so a parse-only build may use it (U10).
#[test]
fn postgres_fixture_schema_dump_is_current() {
    let path = fixture("dbmate-postgres").join("db").join("migrations");
    let Detection::Detected { folder, .. } = default_registry().detect(&path).unwrap() else {
        panic!("not detected");
    };
    let adapter = sh_sources::DbmateAdapter;
    let units = adapter.units(&folder).unwrap();
    let dump = adapter.schema_dump(&folder).unwrap().expect("schema dump");
    assert_eq!(dump.freshness(&units), DumpFreshness::Current);
    assert!(dump.is_current(&units));
    // Dropping the newest unit makes the dump know a version the folder lacks.
    assert!(!dump.is_current(&units[..units.len() - 1]));
}
