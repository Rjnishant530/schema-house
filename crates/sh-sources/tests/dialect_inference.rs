//! Dialect inference (U4, R6): SQL markers plus adapter hints, ranked, with
//! "ambiguous" whenever the caller must ask.

mod common;

use std::path::PathBuf;

use common::*;
use sh_model::Dialect;
use sh_sources::dialect::{DECIDE_THRESHOLD, HIGH_CONFIDENCE, SQL_EVIDENCE_CAP};
use sh_sources::{
    DialectHint, DialectOutcome, HintOrigin, HintStrength, MigrationAdapter, PlainSqlAdapter,
    SourceFolder, infer_dialect, infer_from_units,
};

fn infer_fixture(rel: &str) -> sh_sources::DialectInference {
    let folder = SourceFolder::open(&fixture(rel)).unwrap();
    let units = PlainSqlAdapter.units(&folder).unwrap();
    let hints = PlainSqlAdapter.dialect_hints(&folder);
    assert!(hints.hints.is_empty() && hints.problems.is_empty());
    infer_from_units(&hints.hints, &units)
}

fn ambiguous(outcome: &DialectOutcome) -> Vec<Dialect> {
    match outcome {
        DialectOutcome::Ambiguous { candidates } => candidates.clone(),
        other => panic!("expected ambiguous, got {other:?}"),
    }
}

fn hint(dialect: Dialect, strength: HintStrength) -> DialectHint {
    DialectHint::new(
        dialect,
        strength,
        HintOrigin::UrlScheme {
            file: PathBuf::from(".env"),
        },
    )
}

#[test]
fn clear_postgres_markers_infer_postgres_with_high_confidence() {
    let inf = infer_fixture("plain-sql/postgres");
    assert_eq!(inf.dialect(), Some(Dialect::PostgreSql));
    assert!(inf.confidence() >= HIGH_CONFIDENCE, "{inf:?}");
    assert_eq!(inf.ranked[0].dialect, Dialect::PostgreSql);
    assert!(inf.ranked[0].score <= SQL_EVIDENCE_CAP);
    let markers: Vec<&str> = inf
        .evidence
        .iter()
        .filter_map(|h| match h.origin {
            HintOrigin::SqlMarker { marker, .. } => Some(marker),
            _ => None,
        })
        .collect();
    for m in [
        "JSONB",
        "TIMESTAMPTZ",
        "SERIAL",
        "::",
        "$$",
        "CREATE EXTENSION",
    ] {
        assert!(markers.contains(&m), "missing {m} in {markers:?}");
    }
}

#[test]
fn clear_mysql_and_sqlite_markers_decide() {
    let inf = infer_fixture("plain-sql/mysql");
    assert_eq!(inf.dialect(), Some(Dialect::MySql));
    assert!(inf.confidence() >= HIGH_CONFIDENCE);
    let inf = infer_fixture("plain-sql/sqlite");
    assert_eq!(inf.dialect(), Some(Dialect::Sqlite));
    assert!(inf.confidence() >= HIGH_CONFIDENCE);
}

#[test]
fn ansi_only_sql_is_ambiguous_with_no_evidence() {
    let inf = infer_fixture("plain-sql/ansi");
    assert_eq!(ambiguous(&inf.outcome), Vec::<Dialect>::new());
    assert!(inf.ranked.is_empty());
    assert_eq!(inf.dialect(), None);
}

#[test]
fn markers_inside_comments_and_strings_do_not_count() {
    let inf = infer_fixture("plain-sql/markers-in-comments");
    assert_eq!(ambiguous(&inf.outcome), Vec::<Dialect>::new());
}

#[test]
fn conflicting_markers_are_ambiguous_and_list_both() {
    let inf = infer_fixture("plain-sql/conflicting");
    let c = ambiguous(&inf.outcome);
    assert!(
        c.contains(&Dialect::PostgreSql) && c.contains(&Dialect::MySql),
        "{c:?}"
    );
}

#[test]
fn one_weak_marker_is_below_the_threshold() {
    let inf = infer_dialect(&[], ["SELECT a::text FROM t;"]);
    assert_eq!(ambiguous(&inf.outcome), [Dialect::PostgreSql]);
    let inf = infer_dialect(&[], ["CREATE TABLE t (d JSONB);"]);
    assert_eq!(inf.dialect(), Some(Dialect::PostgreSql));
    assert!(inf.confidence() >= DECIDE_THRESHOLD);
}

#[test]
fn other_dialect_markers() {
    let cases = [
        (
            "CREATE TABLE e (id UInt64, s LowCardinality(String)) ENGINE = MergeTree ORDER BY id;",
            Dialect::ClickHouse,
        ),
        (
            "CREATE TABLE [dbo].[t] (id INT IDENTITY(1,1), n NVARCHAR(50));\nGO\n",
            Dialect::SqlServer,
        ),
        (
            "CREATE TABLE t (id NUMBER(10), name VARCHAR2(50), alt NVARCHAR2(9));",
            Dialect::Oracle,
        ),
    ];
    for (sql, expected) in cases {
        let inf = infer_dialect(&[], [sql]);
        assert_eq!(inf.dialect(), Some(expected), "{sql}: {inf:?}");
    }
}

#[test]
fn definitive_adapter_hint_decides_without_sql_markers() {
    let inf = infer_dialect(
        &[hint(Dialect::PostgreSql, HintStrength::Definitive)],
        ["CREATE TABLE t (id INT);"],
    );
    assert_eq!(inf.dialect(), Some(Dialect::PostgreSql));
    assert_eq!(inf.confidence(), 100);
    assert_eq!(inf.evidence.len(), 1);
}

#[test]
fn adapter_hint_contradicted_by_strong_sql_is_ambiguous() {
    let pg_sql =
        std::fs::read_to_string(fixture("plain-sql/postgres/001_create_users.sql")).unwrap();
    let inf = infer_dialect(
        &[hint(Dialect::MySql, HintStrength::Definitive)],
        [pg_sql.as_str()],
    );
    let c = ambiguous(&inf.outcome);
    assert!(
        c.contains(&Dialect::MySql) && c.contains(&Dialect::PostgreSql),
        "{c:?}"
    );
}

#[test]
fn stray_weak_marker_does_not_override_a_definitive_hint() {
    let inf = infer_dialect(
        &[hint(Dialect::PostgreSql, HintStrength::Definitive)],
        ["CREATE TABLE t (id INT UNSIGNED, d JSONB);"],
    );
    assert_eq!(inf.dialect(), Some(Dialect::PostgreSql));
}

#[test]
fn mysql_scheme_plus_mariadb_image_infers_mariadb() {
    let hints = [
        hint(Dialect::MySql, HintStrength::Definitive),
        DialectHint::new(
            Dialect::MariaDb,
            HintStrength::Supporting,
            HintOrigin::ComposeImage {
                file: PathBuf::from("docker-compose.yml"),
            },
        ),
    ];
    let mysql_sql = std::fs::read_to_string(fixture("plain-sql/mysql/1_users.sql")).unwrap();
    let inf = infer_dialect(&hints, [mysql_sql.as_str()]);
    assert_eq!(inf.dialect(), Some(Dialect::MariaDb), "{inf:?}");
    assert!(!inf.ranked.iter().any(|s| s.dialect == Dialect::MySql));
}

#[test]
fn postgres_family_folds_into_cockroach_when_hinted() {
    let hints = [DialectHint::new(
        Dialect::CockroachDb,
        HintStrength::Supporting,
        HintOrigin::ComposeImage {
            file: PathBuf::from("compose.yml"),
        },
    )];
    let inf = infer_dialect(&hints, ["CREATE TABLE t (d JSONB, at TIMESTAMPTZ);"]);
    assert_eq!(inf.dialect(), Some(Dialect::CockroachDb));
}

#[test]
fn ranking_is_deterministic() {
    let sql = ["CREATE TABLE `a` (`id` INT); CREATE TABLE b (d JSONB);"];
    let a = infer_dialect(&[], sql);
    let b = infer_dialect(&[], sql);
    assert_eq!(a, b);
    // Equal scores rank in Dialect::ALL order.
    let order: Vec<Dialect> = a.ranked.iter().map(|s| s.dialect).collect();
    assert_eq!(order, [Dialect::PostgreSql, Dialect::MySql]);
}
