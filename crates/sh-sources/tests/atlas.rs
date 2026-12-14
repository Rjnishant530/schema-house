//! The Atlas adapter (U9; R1, R7, R8, R13, R14): top-level `.sql` files in
//! lexical byte order, `-- atlas:txmode none` honored, a clean database
//! starting at the latest checkpoint, and the dialect taken from the scheme
//! of an `atlas.hcl` `url` or `dev` without keeping anything else. The
//! shared `fixtures/atlas-postgres` project renders to a golden (rewrite
//! with `SH_UPDATE_GOLDEN=1`).

mod common;

use std::path::{Path, PathBuf};

use common::*;
use sh_model::Dialect;
use sh_sources::atlas::{ATLAS_ID, AtlasAdapter, header_directives};
use sh_sources::{
    AdapterError, Confidence, Detection, HintOrigin, MigrationAdapter, MigrationUnit,
    SidecarLocation, WatchMode, default_registry,
};

const SUM: &str = "h1:placeholder=\n";

/// A temp repo (with `.git`) whose `migrations` folder holds `atlas.sum`
/// and `files`. Returns `(tempdir, repo, migrations folder)`.
fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "ref: refs/heads/main\n");
    let dir = repo.join("migrations");
    write(&dir, "atlas.sum", SUM);
    for (name, text) in files {
        write(&dir, name, text);
    }
    (tmp, repo, dir)
}

fn units_in(dir: &Path, home: &Path) -> Result<Vec<MigrationUnit>, AdapterError> {
    AtlasAdapter.units(&open(dir, home))
}

fn units_for(files: &[(&str, &str)]) -> Vec<MigrationUnit> {
    let (tmp, _, dir) = project(files);
    units_in(&dir, tmp.path()).unwrap()
}

fn error_for(files: &[(&str, &str)]) -> AdapterError {
    let (tmp, _, dir) = project(files);
    units_in(&dir, tmp.path()).unwrap_err()
}

const T: &str = "CREATE TABLE t (id INT);\n";

// ------------------------------------------------------------- detection

#[test]
fn an_atlas_sum_folder_is_detected_and_named_atlas() {
    let (tmp, _, dir) = project(&[("20240101000000_init.sql", T)]);
    let folder = open(&dir, tmp.path());
    assert_eq!(AtlasAdapter.detect(&folder), Confidence::High);
    let d = default_registry().detect_folder(&folder);
    assert!(
        matches!(&d, Detection::Detected { adapter_id, confidence: Confidence::High, .. }
            if *adapter_id == ATLAS_ID),
        "{d:?}"
    );
    assert_eq!(
        default_registry().get(ATLAS_ID).unwrap().display_name(),
        "Atlas"
    );
}

#[test]
fn a_folder_without_atlas_sum_is_not_atlas() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "20240101000000_init.sql", T);
    assert_eq!(
        AtlasAdapter.detect(&open(&dir, tmp.path())),
        Confidence::NotDetected
    );
}

// ------------------------------------------------------------------ order

#[test]
fn files_sort_lexically_so_a_short_version_comes_last() {
    let units = units_for(&[
        ("9_late.sql", T),
        ("20240102000000_users.sql", T),
        ("20240101000000_init.sql", T),
    ]);
    assert_eq!(
        ids(&units),
        [
            "20240101000000_init.sql",
            "20240102000000_users.sql",
            "9_late.sql"
        ]
    );
    let keys: Vec<&str> = units.iter().map(|u| u.order_key.as_str()).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "order_key is byte-sortable in apply order");
    assert_eq!(file_name(&units[2].source_path), "9_late.sql");
    assert!(units.iter().all(|u| u.transactional && !u.repeatable));
    assert!(units.iter().all(|u| u.substitution.is_none()));
}

#[test]
fn leading_zeros_make_distinct_versions() {
    let units = units_for(&[("1_b.sql", T), ("001_a.sql", T)]);
    assert_eq!(ids(&units), ["001_a.sql", "1_b.sql"]);
}

#[test]
fn one_version_twice_is_malformed_naming_both() {
    let err = error_for(&[("1_a.sql", T), ("1_b.sql", T)]);
    assert_eq!(error_tag(&err), "Malformed(1_b.sql)");
    let text = err.to_string();
    assert!(
        text.contains("1_a.sql") && text.contains("1_b.sql"),
        "{text}"
    );
}

#[test]
fn a_version_must_start_with_a_digit() {
    // Atlas accepts `1a`, `1.2`, `0` and `1-2`, and rejects the rest.
    let units = units_for(&[("1a_x.sql", T), ("1.2_y.sql", T), ("0.sql", T)]);
    assert_eq!(ids(&units), ["0.sql", "1.2_y.sql", "1a_x.sql"]);
    for name in ["init.sql", "v1_a.sql", "-1_x.sql", ".2_hidden.sql"] {
        let err = error_for(&[("1_a.sql", T), (name, T)]);
        assert_eq!(error_tag(&err), format!("Malformed({name})"));
    }
}

#[test]
fn atlas_sum_sidecars_and_other_files_are_not_units() {
    let (tmp, _, dir) = project(&[
        ("1_a.sql", T),
        ("schemahouse.toml", "adapter = \"atlas\"\n"),
        ("schemahouse.snapshot.json", "{}\n"),
        ("schemahouse.dbml", "Table t {}\n"),
        ("README.md", "# migrations\n"),
        // Atlas globs `*.sql` case-sensitively and only at the top level.
        ("2_b.SQL", "not read\n"),
        ("nested/3_c.sql", "not read\n"),
    ]);
    let units = units_in(&dir, tmp.path()).unwrap();
    assert_eq!(ids(&units), ["1_a.sql"]);
    let folder = open(&dir, tmp.path());
    assert_eq!(
        AtlasAdapter.sidecar_location(&folder),
        SidecarLocation::Folder
    );
    assert!(AtlasAdapter.context_files(&folder).unwrap().is_empty());
    assert_eq!(AtlasAdapter.watch_mode(), WatchMode::DirectChildren);
    assert_eq!(AtlasAdapter.schema_dump(&folder).unwrap(), None);
}

#[test]
fn nothing_to_apply_is_no_migrations() {
    let err = error_for(&[("README.md", "x\n")]);
    assert_eq!(error_tag(&err), "NoMigrations");
}

#[test]
fn sql_is_kept_exactly_as_on_disk() {
    let sql = "\u{feff}-- atlas:delimiter -- end\r\n\r\nSELECT 1;\r\n-- end\r\n";
    let units = units_for(&[("1_a.sql", sql)]);
    assert_eq!(units[0].up_sql, sql);
}

// ------------------------------------------------------------ directives

#[test]
fn txmode_none_makes_the_unit_non_transactional() {
    let units = units_for(&[
        ("1_a.sql", T),
        (
            "2_i.sql",
            "-- atlas:txmode none\n\nCREATE INDEX CONCURRENTLY i ON t (id);\n",
        ),
        ("3_f.sql", "-- atlas:txmode file\n\nSELECT 1;\n"),
    ]);
    let tx: Vec<bool> = units.iter().map(|u| u.transactional).collect();
    assert_eq!(tx, [true, false, true]);
}

#[test]
fn directive_spellings_atlas_accepts() {
    for text in [
        "--atlas:txmode none\n\nSELECT 1;\n",
        "-- atlas:txmode  none \n  \nSELECT 1;\n",
        "-- header\n-- atlas:txmode none\n-- more\n\nSELECT 1;\n",
        "-- atlas:txmode none\r\n\r\nSELECT 1;\r\n",
        "# atlas:txmode none\n\nSELECT 1;\n",
    ] {
        let units = units_for(&[("1_a.sql", text)]);
        assert!(!units[0].transactional, "{text:?}");
    }
}

#[test]
fn a_directive_not_in_the_file_header_is_ignored() {
    // Atlas reads directives only from comments at the very top of the
    // file that a blank line separates from the statements.
    for text in [
        "-- atlas:txmode none\nCREATE INDEX CONCURRENTLY i ON t (id);\n",
        "  -- atlas:txmode none\n\nSELECT 1;\n",
        "\u{feff}-- atlas:txmode none\n\nSELECT 1;\n",
        "SELECT 1;\n-- atlas:txmode none\n\nSELECT 2;\n",
        "-- atlas:txmode none\n",
        "-- atlas:txmode none",
    ] {
        let units = units_for(&[("1_a.sql", text)]);
        assert!(units[0].transactional, "{text:?}");
    }
}

#[test]
fn an_unknown_or_repeated_txmode_is_malformed() {
    for text in [
        "-- atlas:txmode NONE\n\nSELECT 1;\n",
        "-- atlas:txmode all\n\nSELECT 1;\n",
        "-- atlas:txmode bogus\n\nSELECT 1;\n",
        "-- atlas:txmode\n\nSELECT 1;\n",
        "-- atlas:txmode none\n-- atlas:txmode file\n\nSELECT 1;\n",
    ] {
        let err = error_for(&[("1_a.sql", T), ("2_b.sql", text)]);
        assert_eq!(error_tag(&err), "Malformed(2_b.sql)", "{text:?}");
        assert!(err.to_string().contains("txmode"), "{err}");
    }
}

#[test]
fn header_directive_parsing() {
    assert_eq!(
        header_directives("-- atlas:checkpoint v2\n-- atlas:txmode none\n\nSELECT 1;\n"),
        [("checkpoint", "v2"), ("txmode", "none")]
    );
    assert_eq!(
        header_directives("-- atlas:delimiter -- end\n\nSELECT 1;\n-- end\n"),
        [("delimiter", "-- end")]
    );
    assert!(header_directives("-- atlas:txmodenone\n\n").len() == 1);
    assert!(header_directives("-- not atlas:txmode none\n\nx").is_empty());
    assert!(header_directives("").is_empty());
}

#[test]
fn a_checkpoint_starts_a_clean_database_at_the_latest_one() {
    let cp = "-- atlas:checkpoint\n\nCREATE TABLE a (id INT);\nCREATE TABLE b (id INT);\n";
    let tagged = "-- atlas:checkpoint v3\n\nCREATE TABLE a (id INT);\n";
    let units = units_for(&[
        ("1_a.sql", "CREATE TABLE a (id INT);\n"),
        ("2_cp.sql", tagged),
        ("3_b.sql", "CREATE TABLE b (id INT);\n"),
        ("4_cp.sql", cp),
        ("5_c.sql", "CREATE TABLE c (id INT);\n"),
    ]);
    assert_eq!(ids(&units), ["4_cp.sql", "5_c.sql"]);
    assert!(units.iter().all(|u| u.transactional));
}

#[test]
fn a_checkpoint_without_the_blank_line_is_an_ordinary_file() {
    let units = units_for(&[
        ("1_a.sql", T),
        (
            "2_cp.sql",
            "-- atlas:checkpoint\nCREATE TABLE a (id INT);\n",
        ),
    ]);
    assert_eq!(ids(&units), ["1_a.sql", "2_cp.sql"]);
}

#[test]
fn files_before_the_checkpoint_are_still_checked() {
    let err = error_for(&[
        ("init.sql", T),
        ("2_cp.sql", "-- atlas:checkpoint\n\nSELECT 1;\n"),
    ]);
    assert_eq!(error_tag(&err), "Malformed(init.sql)");
}

// ------------------------------------------------------------ dialect hints

/// Hints for a project whose repo root holds `atlas.hcl` (when given) and
/// `.env` (when given). Fails when a credential leaks.
fn hints_with(hcl: Option<&str>, env: Option<&str>) -> sh_sources::DialectHints {
    let (tmp, repo, dir) = project(&[("1_a.sql", T)]);
    if let Some(hcl) = hcl {
        write(&repo, "atlas.hcl", hcl);
    }
    if let Some(env) = env {
        write(&repo, ".env", env);
    }
    let hints = AtlasAdapter.dialect_hints(&open(&dir, tmp.path()));
    let text = format!(
        "{hints:?} {}",
        hints
            .problems
            .iter()
            .map(|p| p.to_string())
            .collect::<String>()
    );
    for secret in ["secret", "dbhost", "appuser"] {
        assert!(!text.contains(secret), "a credential leaked: {text}");
    }
    drop(tmp);
    hints
}

fn tags(hints: &sh_sources::DialectHints) -> Vec<(Dialect, u32, String)> {
    hints
        .hints
        .iter()
        .map(|h| (h.dialect, h.weight, origin_tag(&h.origin)))
        .collect()
}

#[test]
fn a_docker_dev_url_gives_a_definitive_hint() {
    let hints = hints_with(
        Some("env \"local\" {\n  dev = \"docker://mysql/8/dev\"\n}\n"),
        None,
    );
    assert_eq!(
        tags(&hints),
        [(Dialect::MySql, 100, "url-scheme(atlas.hcl)".to_string())]
    );
    assert!(hints.problems.is_empty(), "{:?}", hints.problems);
}

#[test]
fn only_the_scheme_of_a_url_with_credentials_is_read() {
    let hcl = "# the target\nenv \"prod\" {\n  url = \"postgres://appuser:secret@dbhost:5432/app\"\n  \
               dev = \"docker://postgres/16/dev\"\n  migration {\n    dir = \"file://migrations\"\n  }\n}\n";
    let hints = hints_with(Some(hcl), None);
    assert_eq!(
        tags(&hints),
        [(
            Dialect::PostgreSql,
            100,
            "url-scheme(atlas.hcl)".to_string()
        )]
    );
    assert!(matches!(
        hints.hints[0].origin,
        HintOrigin::UrlScheme { .. }
    ));
}

#[test]
fn every_atlas_scheme_maps_to_its_database() {
    for (url, dialect) in [
        ("postgresql://h/db", Dialect::PostgreSql),
        ("mysql://h/db", Dialect::MySql),
        ("maria://h/db", Dialect::MariaDb),
        ("mariadb://h/db", Dialect::MariaDb),
        ("sqlite://file.db", Dialect::Sqlite),
        ("libsql://h", Dialect::Sqlite),
        ("sqlserver://h", Dialect::SqlServer),
        ("azuresql://h", Dialect::SqlServer),
        ("clickhouse://h", Dialect::ClickHouse),
        ("docker://maria/latest/dev", Dialect::MariaDb),
        ("docker://postgis/latest/dev", Dialect::PostgreSql),
        ("docker://sqlserver/2022-latest/dev", Dialect::SqlServer),
        (
            "docker+postgres://ghcr.io/org/pg:17/dev",
            Dialect::PostgreSql,
        ),
    ] {
        let hints = hints_with(Some(&format!("env {{\n  url = \"{url}\"\n}}\n")), None);
        assert_eq!(hints.hints.len(), 1, "{url}: {:?}", hints);
        assert_eq!(hints.hints[0].dialect, dialect, "{url}");
    }
}

#[test]
fn unsupported_and_unknown_schemes_are_problems_without_the_value() {
    let hints = hints_with(
        Some("env {\n  url = \"redshift://appuser:secret@dbhost/x\"\n}\n"),
        None,
    );
    assert!(hints.hints.is_empty(), "{:?}", hints.hints);
    assert!(
        matches!(
            hints.problems.as_slice(),
            [AdapterError::UnsupportedDialect {
                database: "Amazon Redshift",
                ..
            }]
        ),
        "{:?}",
        hints.problems
    );
    let hints = hints_with(Some("env {\n  url = \"secret://dbhost/x\"\n}\n"), None);
    assert!(hints.hints.is_empty(), "{:?}", hints.hints);
    assert_eq!(
        hints.problems.iter().map(error_tag).collect::<Vec<_>>(),
        ["Malformed(atlas.hcl)"]
    );
}

#[test]
fn references_and_other_keys_are_no_evidence() {
    let hcl = "variable \"url\" {\n  type = string\n}\nenv \"local\" {\n  \
               url = getenv(\"DATABASE_URL\")\n  dev = var.dev\n  src = \"file://schema.sql\"\n  \
               // url = \"mysql://x\"\n  # dev = \"mysql://x\"\n  devurl = \"mysql://x\"\n  \
               url = \"${var.secret}\"\n}\n";
    let hints = hints_with(Some(hcl), None);
    assert!(hints.hints.is_empty(), "{:?}", hints.hints);
    assert!(hints.problems.is_empty(), "{:?}", hints.problems);
}

#[test]
fn environments_naming_different_databases_give_one_hint_each() {
    let hcl = "env \"a\" {\n  url = \"mysql://h/db\"\n}\nenv \"b\" {\n  url = \"postgres://h/db\"\n  \
               dev = \"docker://postgres/16\"\n}\n";
    let hints = hints_with(Some(hcl), None);
    let dialects: Vec<Dialect> = hints.hints.iter().map(|h| h.dialect).collect();
    assert_eq!(dialects, [Dialect::MySql, Dialect::PostgreSql]);
}

#[test]
fn the_nearest_atlas_hcl_wins() {
    let (tmp, repo, dir) = project(&[("1_a.sql", T)]);
    write(&repo, "atlas.hcl", "env {\n  url = \"mysql://h/db\"\n}\n");
    write(&dir, "atlas.hcl", "env {\n  url = \"sqlite://x.db\"\n}\n");
    let hints = AtlasAdapter.dialect_hints(&open(&dir, tmp.path()));
    let dialects: Vec<Dialect> = hints.hints.iter().map(|h| h.dialect).collect();
    assert_eq!(dialects, [Dialect::Sqlite]);
}

#[test]
fn database_url_and_compose_images_support_atlas_hcl() {
    let hints = hints_with(
        None,
        Some("DATABASE_URL=mysql://appuser:secret@dbhost/db\n"),
    );
    assert_eq!(
        tags(&hints),
        [(Dialect::MySql, 60, "url-scheme(.env)".to_string())]
    );
    // DATABASE_URL is only a convention for Atlas: a scheme Atlas does not
    // know is no problem, an unsupported database still is.
    let hints = hints_with(None, Some("DATABASE_URL=docker://postgres/16\n"));
    assert!(
        hints.hints.is_empty() && hints.problems.is_empty(),
        "{hints:?}"
    );
    let hints = hints_with(None, Some("DATABASE_URL=spanner://projects/p\n"));
    assert_eq!(
        hints.problems.iter().map(error_tag).collect::<Vec<_>>(),
        ["UnsupportedDialect(.env)"]
    );

    let (tmp, repo, dir) = project(&[("1_a.sql", T)]);
    write(
        &repo,
        "docker-compose.yml",
        "services:\n  db:\n    image: postgres:16\n",
    );
    let hints = AtlasAdapter.dialect_hints(&open(&dir, tmp.path()));
    assert_eq!(
        tags(&hints),
        [(
            Dialect::PostgreSql,
            30,
            "compose-image(docker-compose.yml)".to_string()
        )]
    );
}

// ------------------------------------------------------------------ watch

#[test]
fn watched_files_are_sql_files() {
    let a = AtlasAdapter;
    for name in ["1_a.sql", "init.sql"] {
        assert!(a.is_migration_file(Path::new(name)), "{name}");
    }
    for name in [
        "atlas.sum",
        "atlas.hcl",
        "schemahouse.toml",
        "schemahouse.snapshot.json",
        "2_b.SQL",
    ] {
        assert!(!a.is_migration_file(Path::new(name)), "{name}");
    }
}

// ---------------------------------------------------------------- fixture

#[test]
fn golden_atlas_postgres_fixture() {
    let rel = "atlas-postgres/migrations";
    let mut out = render_fixture(rel);
    let registry = default_registry();
    let Detection::Detected { folder, .. } = registry.detect(&fixture(rel)).unwrap() else {
        unreachable!("render_fixture checked the detection")
    };
    let hints = AtlasAdapter.dialect_hints(&folder);
    out.push_str("hints:\n");
    for h in &hints.hints {
        out.push_str(&format!(
            "  {} {} {}\n",
            h.dialect,
            h.weight,
            origin_tag(&h.origin)
        ));
    }
    out.push_str("problems:\n");
    for e in &hints.problems {
        out.push_str(&format!("  {}\n", error_tag(e)));
    }
    assert!(!out.contains("secret"), "a credential leaked:\n{out}");
    assert!(
        out.starts_with("fixture: atlas-postgres/migrations\nadapter: atlas (High)\n"),
        "{out}"
    );
    assert!(out.contains("dialect: postgresql"), "{out}");
    let units = AtlasAdapter.units(&folder).unwrap();
    assert_eq!(units.len(), 4);
    assert!(!units[2].transactional, "the txmode none file");
    assert_golden("atlas/postgres.txt", &out);
}
