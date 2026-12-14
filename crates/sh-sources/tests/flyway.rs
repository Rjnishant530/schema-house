//! The Flyway adapter (U8; R1, R2, R4, R6 to R14, AE2, AE7): versioned
//! scripts in Flyway's version order, then repeatables by description, with
//! callbacks at Flyway's positions, baselines, per-script transaction
//! settings, placeholders from the project config, the schema preamble and
//! the URL scheme as the dialect; undo scripts are never applied. The shared
//! `fixtures/flyway-*` projects render to goldens (rewrite with
//! `SH_UPDATE_GOLDEN=1`).

mod common;

use std::path::{Path, PathBuf};

use common::*;
use sh_model::Dialect;
use sh_sources::flyway::{FLYWAY_ID, FlywayAdapter};
use sh_sources::{
    AdapterError, Confidence, Detection, HintOrigin, MigrationAdapter, MigrationUnit,
    PlaceholderSyntax, RenderEnv, SidecarLocation, WatchMode, default_registry, render,
    required_values,
};

const SPRING: &str = "src/main/resources/db/migration";

/// A temp repo (with `.git`) whose `src/main/resources/db/migration` holds
/// `files` and whose root holds `root_files`. Returns
/// `(tempdir, repo, location)`.
fn project(
    files: &[(&str, &str)],
    root_files: &[(&str, &str)],
) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo, ".git/HEAD", "ref: refs/heads/main\n");
    let dir = join(&repo, SPRING);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files {
        write(&dir, name, text);
    }
    for (name, text) in root_files {
        write(&repo, name, text);
    }
    (tmp, repo, dir)
}

fn join(base: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .fold(base.to_path_buf(), |p, part| p.join(part))
}

fn units_of(files: &[(&str, &str)]) -> Result<Vec<MigrationUnit>, AdapterError> {
    let (tmp, _, dir) = project(files, &[]);
    FlywayAdapter.units(&open(&dir, tmp.path()))
}

const SQL: &str = "SELECT 1;\n";

fn env(dialect: Dialect) -> RenderEnv {
    RenderEnv {
        dialect,
        database: "schemahouse".into(),
        user: "postgres".into(),
        working_directory: "migration".into(),
    }
}

// ------------------------------------------------------------------ AE2

#[test]
fn ae2_spring_boot_repo_root_offers_the_location_and_never_applies_undo() {
    let (tmp, repo, dir) = project(
        &[
            ("V1__init.sql", "CREATE TABLE users (id INT);\n"),
            ("V2__orders.sql", "CREATE TABLE orders (id INT);\n"),
            ("U2__orders.sql", "DROP TABLE orders;\n"),
            ("R__reporting_views.sql", "CREATE VIEW v AS SELECT 1;\n"),
        ],
        &[],
    );
    let d = default_registry().detect_folder(&open(&repo, tmp.path()));
    let folder = match &d {
        Detection::Detected {
            folder, adapter_id, ..
        } => {
            assert_eq!(*adapter_id, FLYWAY_ID);
            folder.clone()
        }
        Detection::NotFound {
            candidate_folders, ..
        } => {
            assert_eq!(candidate_folders.len(), 1, "{d:?}");
            assert_eq!(candidate_folders[0].best().adapter_id, FLYWAY_ID);
            candidate_folders[0].folder.clone()
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(folder.dir(), std::fs::canonicalize(&dir).unwrap());
    assert_eq!(FlywayAdapter.detect(&folder), Confidence::High);
    assert_eq!(
        default_registry().get(FLYWAY_ID).unwrap().display_name(),
        "Flyway"
    );

    let units = FlywayAdapter.units(&folder).unwrap();
    assert_eq!(
        ids(&units),
        ["V1__init.sql", "V2__orders.sql", "R__reporting_views.sql"]
    );
    assert!(units.iter().all(|u| !u.up_sql.contains("DROP")));
    let repeatable: Vec<bool> = units.iter().map(|u| u.repeatable).collect();
    assert_eq!(repeatable, [false, false, true]);
    assert!(units.windows(2).all(|w| w[0].order_key < w[1].order_key));
    assert_eq!(
        FlywayAdapter.sidecar_location(&folder),
        SidecarLocation::Folder
    );
    assert_eq!(FlywayAdapter.watch_mode(), WatchMode::Recursive);
}

// ------------------------------------------------------------------ order

#[test]
fn versions_compare_numerically_part_by_part() {
    let units = units_of(&[
        ("V1_1__a.sql", SQL),
        ("V1.10__b.sql", SQL),
        ("V1.2__c.sql", SQL),
        ("V2__d.sql", SQL),
        ("V010__e.sql", SQL),
    ])
    .unwrap();
    assert_eq!(
        ids(&units),
        [
            "V1_1__a.sql",
            "V1.2__c.sql",
            "V1.10__b.sql",
            "V2__d.sql",
            "V010__e.sql"
        ]
    );
}

#[test]
fn one_version_twice_is_malformed_naming_both() {
    let err = units_of(&[("V1__a.sql", SQL), ("V1.0__b.sql", SQL)]).unwrap_err();
    let AdapterError::Malformed { reason, .. } = &err else {
        panic!("{err:?}");
    };
    assert!(
        reason.contains("V1__a.sql") && reason.contains("V1.0__b.sql"),
        "{reason}"
    );
}

#[test]
fn repeatables_follow_versioned_by_case_sensitive_description() {
    let units = units_of(&[("R__b.sql", SQL), ("R__A.sql", SQL), ("V1__x.sql", SQL)]).unwrap();
    assert_eq!(ids(&units), ["V1__x.sql", "R__A.sql", "R__b.sql"]);
    let err = units_of(&[("R__a.sql", SQL), ("sub/R__a.sql", SQL)]).unwrap_err();
    assert!(matches!(err, AdapterError::Malformed { .. }), "{err:?}");
}

#[test]
fn names_flyway_does_not_recognize_are_ignored() {
    let units = units_of(&[
        ("V1__a.sql", SQL),
        ("V2__.sql", SQL),
        ("Vendor__x.sql", SQL),
        ("V1.a__x.sql", SQL),
        ("R1__x.sql", SQL),
        ("notes.sql", SQL),
        ("V3__readme.md", SQL),
    ])
    .unwrap();
    assert_eq!(ids(&units), ["V1__a.sql", "V2__.sql"]);
}

#[test]
fn baseline_replaces_the_versions_at_or_below_it() {
    let units = units_of(&[
        ("B5__baseline.sql", SQL),
        ("B2__old.sql", SQL),
        ("V3__x.sql", SQL),
        ("V5__same.sql", SQL),
        ("V6__y.sql", SQL),
        ("R__v.sql", SQL),
    ])
    .unwrap();
    assert_eq!(ids(&units), ["B5__baseline.sql", "V6__y.sql", "R__v.sql"]);
}

#[test]
fn scripts_in_subfolders_join_the_version_order() {
    let units = units_of(&[
        ("V1__a.sql", SQL),
        ("orders/V1_5__b.sql", SQL),
        ("deep/er/V3__c.sql", SQL),
        ("V2__d.sql", SQL),
    ])
    .unwrap();
    assert_eq!(
        ids(&units),
        ["V1__a.sql", "V1_5__b.sql", "V2__d.sql", "V3__c.sql"]
    );
    assert!(
        units[1]
            .source_path
            .ends_with(Path::new("orders").join("V1_5__b.sql"))
    );
}

#[test]
fn an_empty_location_has_no_migrations() {
    let err = units_of(&[("U1__a.sql", SQL), ("afterMigrate.sql", SQL)]).unwrap_err();
    assert!(matches!(err, AdapterError::NoMigrations { .. }), "{err:?}");
}

// ------------------------------------------------------------------ callbacks

#[test]
fn callbacks_run_at_flyways_positions_and_are_repeatable() {
    let units = units_of(&[
        ("afterMigrate.sql", SQL),
        ("afterMigrate__z.sql", SQL),
        ("afterMigrate__a.sql", SQL),
        ("beforeMigrate.sql", SQL),
        ("afterVersioned.sql", SQL),
        ("beforeRepeatables.sql", SQL),
        ("afterMigrateApplied.sql", SQL),
        ("beforeValidate.sql", SQL),
        ("afterValidate.sql", SQL),
        ("beforeCreateSchema.sql", SQL),
        ("createSchema.sql", SQL),
        ("afterMigrateError.sql", SQL),
        ("beforeClean.sql", SQL),
        ("R__r.sql", SQL),
        ("V1__v.sql", SQL),
    ])
    .unwrap();
    assert_eq!(
        ids(&units),
        [
            "beforeValidate.sql",
            "afterValidate.sql",
            "createSchema.sql",
            "beforeCreateSchema.sql",
            "beforeMigrate.sql",
            "V1__v.sql",
            "afterVersioned.sql",
            "beforeRepeatables.sql",
            "R__r.sql",
            "afterMigrateApplied.sql",
            "afterMigrate.sql",
            "afterMigrate__a.sql",
            "afterMigrate__z.sql",
        ]
    );
    for u in &units {
        assert_eq!(u.repeatable, u.id != "V1__v.sql", "{}", u.id);
    }
    assert!(units.windows(2).all(|w| w[0].order_key < w[1].order_key));
}

#[test]
fn before_repeatables_fires_only_with_repeatables() {
    let units = units_of(&[
        ("beforeRepeatables.sql", SQL),
        ("afterVersioned.sql", SQL),
        ("V1__v.sql", SQL),
    ])
    .unwrap();
    assert_eq!(ids(&units), ["V1__v.sql", "afterVersioned.sql"]);
}

#[test]
fn per_statement_per_migration_and_per_connection_callbacks_refuse_the_folder() {
    for name in [
        "beforeEachMigrateStatement.sql",
        "afterEachMigrate.sql",
        "beforeEachMigrate__log.sql",
        "afterConnect.sql",
        "sub/beforeConnect.sql",
    ] {
        let err = units_of(&[("V1__v.sql", SQL), (name, SQL)]).unwrap_err();
        let AdapterError::Unsupported { path, reason } = &err else {
            panic!("{name}: {err:?}");
        };
        assert_eq!(file_name(path), name.rsplit('/').next().unwrap());
        assert!(reason.contains("callback"), "{reason}");
    }
}

#[test]
fn skip_default_callbacks_and_validate_on_migrate_are_honored() {
    let (tmp, _, dir) = project(
        &[
            ("V1__v.sql", SQL),
            ("afterMigrate.sql", SQL),
            ("beforeValidate.sql", SQL),
        ],
        &[(
            "flyway.toml",
            "[flyway]\nlocations = [\"classpath:db/migration\"]\nvalidateOnMigrate = false\n",
        )],
    );
    let folder = open(&dir, tmp.path());
    assert_eq!(
        ids(&FlywayAdapter.units(&folder).unwrap()),
        ["V1__v.sql", "afterMigrate.sql"]
    );
    write(
        &dir.join("../../../../.."),
        "flyway.toml",
        "[flyway]\nlocations = [\"classpath:db/migration\"]\nskipDefaultCallbacks = true\n",
    );
    assert_eq!(ids(&FlywayAdapter.units(&folder).unwrap()), ["V1__v.sql"]);
}

// ------------------------------------------------------------------ script config

#[test]
fn sql_conf_turns_off_the_transaction_and_is_a_context_file() {
    let (tmp, repo, dir) = project(
        &[
            ("V1__a.sql", SQL),
            ("V2__x.sql", SQL),
            ("V2__x.sql.conf", "executeInTransaction=false\n"),
            ("sub/R__v.sql", SQL),
        ],
        &[(
            "flyway.toml",
            "[flyway]\nlocations = [\"classpath:db/migration\"]\n",
        )],
    );
    let folder = open(&dir, tmp.path());
    let units = FlywayAdapter.units(&folder).unwrap();
    let tx: Vec<bool> = units.iter().map(|u| u.transactional).collect();
    assert_eq!(tx, [true, false, true]);

    let files = FlywayAdapter.context_files(&folder).unwrap();
    let names: Vec<String> = files.iter().map(|p| file_name(p)).collect();
    assert!(names.contains(&"flyway.toml".to_string()), "{names:?}");
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(files.iter().all(|f| f.starts_with(folder.bound())));
    let before = sh_sources::context_fingerprint(&folder, &files).unwrap();
    // A new migration is not a context change; a new script setting is.
    write(&dir, "V3__y.sql", SQL);
    let files = FlywayAdapter.context_files(&folder).unwrap();
    assert_eq!(
        sh_sources::context_fingerprint(&folder, &files).unwrap(),
        before
    );
    write(&dir, "sub/R__v.sql.conf", "executeInTransaction=false\n");
    let files = FlywayAdapter.context_files(&folder).unwrap();
    assert_eq!(files.len(), 3);
    assert_ne!(
        sh_sources::context_fingerprint(&folder, &files).unwrap(),
        before
    );
    assert!(repo.join("flyway.toml").is_file());

    assert!(FlywayAdapter.is_migration_file(Path::new("x/V3__a.sql")));
    assert!(FlywayAdapter.is_migration_file(Path::new("x/V3__a.sql.conf")));
    assert!(!FlywayAdapter.is_migration_file(Path::new("x/schemahouse.toml")));
}

#[test]
fn a_bad_or_unsupported_script_setting_names_the_key_not_the_value() {
    let err = units_of(&[
        ("V1__a.sql", SQL),
        ("V1__a.sql.conf", "executeInTransaction=perhaps\n"),
    ])
    .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("executeInTransaction"), "{text}");
    assert!(!text.contains("perhaps"), "{text}");
    let err = units_of(&[
        ("V1__a.sql", SQL),
        ("V1__a.sql.conf", "shouldExecute=${env}==prod\n"),
    ])
    .unwrap_err();
    assert!(matches!(err, AdapterError::Unsupported { .. }), "{err:?}");
    assert!(err.to_string().contains("shouldExecute"), "{err}");
}

// ------------------------------------------------------------------ config

#[test]
fn two_locations_are_unsupported() {
    let (tmp, repo, dir) = project(
        &[("V1__a.sql", SQL)],
        &[(
            "flyway.toml",
            "[flyway]\nlocations = [\"classpath:db/migration\", \"filesystem:other\"]\n",
        )],
    );
    write(&repo, "other/V2__b.sql", SQL);
    let folder = open(&dir, tmp.path());
    let d = default_registry().detect_folder(&folder);
    assert!(matches!(d, Detection::Unsupported { .. }), "{d:?}");
    let err = FlywayAdapter.units(&folder).unwrap_err();
    assert!(err.to_string().contains("`locations`"), "{err}");
}

#[test]
fn a_config_folder_redirects_to_its_location() {
    let (tmp, repo, dir) = project(
        &[("V1__a.sql", SQL)],
        &[(
            "flyway.toml",
            "[flyway]\nlocations = [\"classpath:db/migration\"]\n",
        )],
    );
    let d = default_registry().detect_folder(&open(&repo, tmp.path()));
    let Detection::MemberOfProject { project, .. } = &d else {
        panic!("{d:?}");
    };
    assert_eq!(project.dir(), std::fs::canonicalize(&dir).unwrap());
}

#[test]
fn naming_and_target_settings_flyway_would_follow_are_unsupported() {
    for (key, value) in [
        ("sqlMigrationPrefix", "\"M\""),
        ("target", "\"2\""),
        ("cherryPick", "[\"1\"]"),
        ("skipExecutingMigrations", "true"),
    ] {
        let (tmp, _, dir) = project(
            &[("V1__a.sql", SQL)],
            &[(
                "flyway.toml",
                &format!("[flyway]\nlocations = [\"classpath:db/migration\"]\n{key} = {value}\n"),
            )],
        );
        let err = FlywayAdapter.units(&open(&dir, tmp.path())).unwrap_err();
        assert!(matches!(err, AdapterError::Unsupported { .. }), "{err:?}");
        assert!(err.to_string().contains(key), "{err}");
    }
    // Defaults spelled out are fine.
    let (tmp, _, dir) = project(
        &[("V1__a.sql", SQL)],
        &[(
            "flyway.toml",
            "[flyway]\nlocations = [\"classpath:db/migration\"]\nsqlMigrationPrefix = \"V\"\ntarget = \"latest\"\n",
        )],
    );
    assert!(FlywayAdapter.units(&open(&dir, tmp.path())).is_ok());
}

// ------------------------------------------------------------------ dialect

const SECRET_URL: &str = "jdbc:postgresql://admin:hunter2@db.internal:5432/app";

#[test]
fn a_single_environment_url_decides_the_dialect_by_its_scheme_only() {
    let (tmp, _, dir) = project(
        &[("V1__a.sql", SQL)],
        &[(
            "flyway.toml",
            &format!(
                "[environments.default]\nurl = \"{SECRET_URL}\"\nuser = \"admin\"\npassword = \"hunter2\"\n\n[flyway]\nlocations = [\"classpath:db/migration\"]\n"
            ),
        )],
    );
    let folder = open(&dir, tmp.path());
    let hints = FlywayAdapter.dialect_hints(&folder);
    assert!(hints.problems.is_empty(), "{:?}", hints.problems);
    assert_eq!(hints.hints.len(), 1);
    assert_eq!(hints.hints[0].dialect, Dialect::PostgreSql);
    assert!(
        matches!(&hints.hints[0].origin, HintOrigin::UrlScheme { file } if file_name(file) == "flyway.toml")
    );
    let debug = format!("{hints:?}");
    assert!(
        !debug.contains("hunter2") && !debug.contains("admin"),
        "{debug}"
    );
}

#[test]
fn an_h2_url_refuses_the_folder_naming_h2_and_nothing_else() {
    let (tmp, _, dir) = project(
        &[("V1__a.sql", SQL)],
        &[(
            "flyway.conf",
            "flyway.url=jdbc:h2:mem:sa;PASSWORD=hunter2\nflyway.user=sa\nflyway.password=hunter2\nflyway.locations=classpath:db/migration\n",
        )],
    );
    let folder = open(&dir, tmp.path());
    let err = FlywayAdapter.units(&folder).unwrap_err();
    let AdapterError::UnsupportedDialect { database, path } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(*database, "H2");
    assert_eq!(file_name(path), "flyway.conf");
    assert!(!err.to_string().contains("hunter2"), "{err}");
    let hints = FlywayAdapter.dialect_hints(&folder);
    assert!(!format!("{hints:?}").contains("hunter2"));
}

#[test]
fn an_env_reference_url_is_no_evidence_and_never_read() {
    let (tmp, _, dir) = project(
        &[("V1__a.sql", SQL)],
        &[(
            "flyway.toml",
            "[environments.default]\nurl = \"${env.DB_URL}\"\n[flyway]\nlocations = [\"classpath:db/migration\"]\n",
        )],
    );
    let folder = open(&dir, tmp.path());
    let hints = FlywayAdapter.dialect_hints(&folder);
    assert!(
        hints.hints.is_empty() && hints.problems.is_empty(),
        "{hints:?}"
    );
    assert!(FlywayAdapter.units(&folder).is_ok());
}

// ------------------------------------------------------------------ placeholders

#[test]
fn placeholders_come_from_the_config_and_env_references_need_a_throwaway_value() {
    let (tmp, _, dir) = project(
        &[(
            "V1__a.sql",
            "CREATE TABLE ${tbl} (id INT);\nCREATE TABLE ${secret_tbl} (id INT);\nCREATE TABLE ${app_schema}.t (id INT);\n",
        )],
        &[(
            "flyway.toml",
            "[flyway]\nlocations = [\"classpath:db/migration\"]\n[flyway.placeholders]\ntbl = \"things\"\nsecret_tbl = \"${env.SECRET_TABLE}\"\n",
        )],
    );
    let folder = open(&dir, tmp.path());
    let units = FlywayAdapter.units(&folder).unwrap();
    let sub = units[0].substitution.as_ref().expect("flyway substitution");
    assert!(matches!(sub.syntax, PlaceholderSyntax::Flyway { .. }));
    assert_eq!(sub.defined.get("tbl").map(String::as_str), Some("things"));
    assert!(!sub.defined.contains_key("secret_tbl"));
    // AE7: names the project does not define are asked for.
    assert_eq!(
        required_values(&units).unwrap(),
        ["app_schema", "secret_tbl"]
    );
    let values = [
        ("app_schema".to_string(), "s".to_string()),
        ("secret_tbl".to_string(), "x".to_string()),
    ]
    .into_iter()
    .collect();
    let sql = render(&units[0], &values, &env(Dialect::PostgreSql)).unwrap();
    assert!(
        sql.starts_with("CREATE TABLE things (id INT);\nCREATE TABLE x"),
        "{sql}"
    );
    // The committed text is what is fingerprinted (R11).
    assert!(units[0].up_sql.contains("${tbl}"));
}

#[test]
fn placeholder_syntax_settings_and_replacement_off() {
    let (tmp, repo, dir) = project(
        &[("V1__a.sql", "CREATE TABLE @[t] (id INT);\n")],
        &[(
            "flyway.conf",
            "flyway.locations=classpath:db/migration\nflyway.placeholderPrefix=@[\nflyway.placeholderSuffix=]\nflyway.placeholders.t=things\n",
        )],
    );
    let folder = open(&dir, tmp.path());
    let units = FlywayAdapter.units(&folder).unwrap();
    let sql = render(&units[0], &Default::default(), &env(Dialect::PostgreSql)).unwrap();
    assert_eq!(sql, "CREATE TABLE things (id INT);\n");

    write(
        &repo,
        "flyway.conf",
        "flyway.locations=classpath:db/migration\nflyway.placeholderReplacement=false\n",
    );
    let units = FlywayAdapter.units(&folder).unwrap();
    assert_eq!(units[0].substitution, None);

    // Per script.
    write(&dir, "V1__a.sql.conf", "placeholderReplacement=false\n");
    std::fs::remove_file(repo.join("flyway.conf")).unwrap();
    let units = FlywayAdapter.units(&folder).unwrap();
    assert_eq!(units[0].substitution, None);
}

// ------------------------------------------------------------------ schemas

#[test]
fn default_schema_and_schemas_give_a_postgres_preamble() {
    let (tmp, _, dir) = project(
        &[(
            "V1__a.sql",
            "CREATE TABLE users (id INT); -- ${flyway:defaultSchema}\n",
        )],
        &[(
            "flyway.toml",
            "[environments.default]\nschemas = [\"app\", \"audit\"]\n\n[flyway]\nlocations = [\"classpath:db/migration\"]\ndefaultSchema = \"app\"\n",
        )],
    );
    let folder = open(&dir, tmp.path());
    let p = FlywayAdapter
        .preamble(&folder, Dialect::PostgreSql)
        .unwrap()
        .expect("a preamble");
    assert_eq!(
        p.setup,
        "CREATE SCHEMA IF NOT EXISTS \"app\";\nCREATE SCHEMA IF NOT EXISTS \"audit\";\n"
    );
    assert_eq!(p.session, "SET search_path TO \"app\", \"$user\", public; ");
    assert!(!p.session.contains('\n'));
    let units = FlywayAdapter.units(&folder).unwrap();
    let sql = render(&units[0], &Default::default(), &env(Dialect::PostgreSql)).unwrap();
    assert!(sql.ends_with("-- app\n"), "{sql}");

    let err = FlywayAdapter.preamble(&folder, Dialect::MySql).unwrap_err();
    assert!(matches!(err, AdapterError::Unsupported { .. }), "{err:?}");
    assert!(err.to_string().contains("defaultSchema"), "{err}");

    // Without schema settings there is no preamble, on any dialect.
    let (tmp, _, dir) = project(&[("V1__a.sql", SQL)], &[]);
    let folder = open(&dir, tmp.path());
    assert_eq!(
        FlywayAdapter.preamble(&folder, Dialect::MySql).unwrap(),
        None
    );
}

#[test]
fn schemas_alone_use_the_first_and_create_schemas_false_skips_creation() {
    let (tmp, _, dir) = project(
        &[("V1__a.sql", SQL)],
        &[(
            "flyway.conf",
            "flyway.locations=classpath:db/migration\nflyway.schemas=b,c\nflyway.createSchemas=false\n",
        )],
    );
    let folder = open(&dir, tmp.path());
    let p = FlywayAdapter
        .preamble(&folder, Dialect::PostgreSql)
        .unwrap()
        .unwrap();
    assert_eq!(p.setup, "");
    assert_eq!(p.session, "SET search_path TO \"b\", \"$user\", public; ");
}

// ------------------------------------------------------------------ code migrations

#[test]
fn java_or_kotlin_migrations_refuse_the_folder_naming_the_first() {
    for (rel, name) in [
        ("src/main/java/db/migration", "V3__Backfill.java"),
        ("src/main/kotlin/db/migration", "V3__Backfill.kt"),
    ] {
        let (tmp, repo, dir) = project(&[("V1__a.sql", SQL)], &[]);
        write(&join(&repo, rel), "Helper.java", "class Helper {}\n");
        write(&join(&repo, rel), "sub/R__Later.java", "class X {}\n");
        write(&join(&repo, rel), name, "class X {}\n");
        let err = FlywayAdapter.units(&open(&dir, tmp.path())).unwrap_err();
        let AdapterError::Unsupported { path, reason } = &err else {
            panic!("{err:?}");
        };
        assert_eq!(file_name(path), name);
        assert!(reason.contains(name), "{reason}");
    }
    // A helper class alone is fine.
    let (tmp, repo, dir) = project(&[("V1__a.sql", SQL)], &[]);
    write(
        &join(&repo, "src/main/java/db/migration"),
        "Helper.java",
        "class H {}\n",
    );
    assert!(FlywayAdapter.units(&open(&dir, tmp.path())).is_ok());
}

// ------------------------------------------------------------------ fixtures

#[test]
fn golden_flyway_spring_postgres_fixture() {
    let rel = "flyway-spring-postgres/src/main/resources/db/migration";
    let out = render_fixture(rel);
    assert!(out.contains("adapter: flyway (High)"), "{out}");
    assert!(!out.contains("U2__"), "{out}");
    assert_golden("flyway/spring-postgres.txt", &out);
}

#[test]
fn golden_flyway_cli_mysql_fixture() {
    let rel = "flyway-cli-mysql/sql";
    let out = render_fixture(rel);
    assert!(out.contains("dialect: mysql"), "{out}");
    assert_golden("flyway/cli-mysql.txt", &out);
}

#[test]
fn golden_flyway_schemas_postgres_fixture() {
    let rel = "flyway-schemas-postgres/sql";
    let out = render_fixture(rel);
    assert!(out.contains("dialect: postgresql"), "{out}");
    assert_golden("flyway/schemas-postgres.txt", &out);
    let folder = sh_sources::SourceFolder::open(&fixture(rel)).unwrap();
    assert!(
        FlywayAdapter
            .preamble(&folder, Dialect::PostgreSql)
            .unwrap()
            .is_some()
    );
}
