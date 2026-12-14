//! Throwaway values for placeholders (U4; R10, R11, R14, AE7, KTD7):
//! Flyway `${name}` placeholders and goose `ENVSUB` regions are rendered
//! between the adapter and the engine, never into `up_sql`, so fingerprints
//! follow the committed files.

use std::collections::BTreeMap;

use sh_model::Dialect;
use sh_sources::{
    AdapterError, FlywayPlaceholders, MigrationUnit, RenderEnv, Substitution, SubstitutionError,
    render, render_all, required_values, uses_substitution,
};

fn env(dialect: Dialect) -> RenderEnv {
    RenderEnv {
        dialect,
        database: "schemahouse".into(),
        user: "postgres".into(),
        working_directory: "migration".into(),
    }
}

fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn unit(name: &str, sql: &str, sub: Option<Substitution>) -> MigrationUnit {
    MigrationUnit::new(name, name, format!("db/migration/{name}"), sql, true).with_substitution(sub)
}

fn flyway(sql: &str) -> MigrationUnit {
    unit(
        "V1__init.sql",
        sql,
        Substitution::flyway(FlywayPlaceholders::default()),
    )
}

fn goose(sql: &str) -> MigrationUnit {
    unit("00001_init.sql", sql, Some(Substitution::goose()))
}

fn needs(err: SubstitutionError) -> Vec<String> {
    match err {
        SubstitutionError::NeedsValues { names } => names,
        other => panic!("expected NeedsValues, got {other:?}"),
    }
}

// ------------------------------------------------------------------ Flyway

/// AE7: an undefined placeholder needs a throwaway value; the stored value
/// is rendered, and changing it never changes the unit's fingerprint (R11).
#[test]
fn flyway_placeholder_without_a_value_is_required_and_rendered_once_stored() {
    let u = flyway("CREATE SCHEMA ${app_schema};\nCREATE TABLE ${app_schema}.t (id int);\n");
    let fingerprint = u.fingerprint.clone();
    assert_eq!(
        required_values(std::slice::from_ref(&u)).unwrap(),
        ["app_schema"]
    );
    let err = render(&u, &BTreeMap::new(), &env(Dialect::PostgreSql)).unwrap_err();
    assert_eq!(needs(err), ["app_schema"]);

    let sql = render(
        &u,
        &values(&[("app_schema", "app")]),
        &env(Dialect::PostgreSql),
    )
    .unwrap();
    assert_eq!(sql, "CREATE SCHEMA app;\nCREATE TABLE app.t (id int);\n");
    let other = render(
        &u,
        &values(&[("app_schema", "other")]),
        &env(Dialect::PostgreSql),
    )
    .unwrap();
    assert_eq!(
        other,
        "CREATE SCHEMA other;\nCREATE TABLE other.t (id int);\n"
    );
    // An empty value is accepted and rendered as empty text.
    let empty = render(
        &u,
        &values(&[("app_schema", "")]),
        &env(Dialect::PostgreSql),
    )
    .unwrap();
    assert_eq!(
        empty,
        "CREATE SCHEMA ;
CREATE TABLE .t (id int);
"
    );
    assert_eq!(u.fingerprint, fingerprint, "values never reach up_sql");
    assert!(u.up_sql.contains("${app_schema}"));
}

#[test]
fn flyway_values_defined_by_the_project_are_used_without_asking_and_win() {
    let sub = Substitution::flyway(FlywayPlaceholders {
        values: values(&[("owner", "app_owner")]),
        ..FlywayPlaceholders::default()
    });
    let u = unit("V1__a.sql", "ALTER TABLE t OWNER TO ${owner};", sub);
    assert!(
        required_values(std::slice::from_ref(&u))
            .unwrap()
            .is_empty()
    );
    let sql = render(
        &u,
        &values(&[("owner", "local")]),
        &env(Dialect::PostgreSql),
    )
    .unwrap();
    assert_eq!(sql, "ALTER TABLE t OWNER TO app_owner;");
}

#[test]
fn flyway_default_schema_follows_config_then_dialect() {
    let u = flyway("CREATE TABLE ${flyway:defaultSchema}.t (id int);");
    assert!(
        required_values(std::slice::from_ref(&u))
            .unwrap()
            .is_empty()
    );
    let none = BTreeMap::new();
    assert_eq!(
        render(&u, &none, &env(Dialect::PostgreSql)).unwrap(),
        "CREATE TABLE public.t (id int);"
    );
    assert_eq!(
        render(&u, &none, &env(Dialect::SqlServer)).unwrap(),
        "CREATE TABLE dbo.t (id int);"
    );
    assert_eq!(
        render(&u, &none, &env(Dialect::MySql)).unwrap(),
        "CREATE TABLE schemahouse.t (id int);"
    );
    let configured = unit(
        "V1__a.sql",
        "CREATE TABLE ${flyway:defaultSchema}.t (id int);",
        Substitution::flyway(FlywayPlaceholders {
            default_schema: Some("sales".into()),
            ..FlywayPlaceholders::default()
        }),
    );
    assert_eq!(
        render(&configured, &none, &env(Dialect::PostgreSql)).unwrap(),
        "CREATE TABLE sales.t (id int);"
    );
}

#[test]
fn flyway_built_ins_are_fixed_and_need_no_value() {
    let u = flyway(
        "-- ${flyway:database} ${flyway:user} ${flyway:filename} ${flyway:table} \
         ${flyway:environment} ${flyway:workingDirectory} ${flyway:timestamp}",
    );
    assert!(
        required_values(std::slice::from_ref(&u))
            .unwrap()
            .is_empty()
    );
    let sql = render(&u, &BTreeMap::new(), &env(Dialect::PostgreSql)).unwrap();
    assert_eq!(
        sql,
        "-- schemahouse postgres V1__init.sql flyway_schema_history default migration \
         2000-01-01 00:00:00"
    );
    // Reproducible: the same text on every render.
    assert_eq!(
        render(&u, &BTreeMap::new(), &env(Dialect::PostgreSql)).unwrap(),
        sql
    );
}

#[test]
fn flyway_custom_prefix_and_suffix_are_honored() {
    let sub = Substitution::flyway(FlywayPlaceholders {
        prefix: "#[".into(),
        suffix: "]".into(),
        ..FlywayPlaceholders::default()
    });
    let u = unit(
        "V1__a.sql",
        "CREATE TABLE #[p]_t (v text DEFAULT '${x}');",
        sub,
    );
    assert_eq!(required_values(std::slice::from_ref(&u)).unwrap(), ["p"]);
    assert_eq!(
        render(&u, &values(&[("p", "app")]), &env(Dialect::PostgreSql)).unwrap(),
        "CREATE TABLE app_t (v text DEFAULT '${x}');"
    );
}

#[test]
fn flyway_placeholder_replacement_off_leaves_text_literal() {
    assert_eq!(
        Substitution::flyway(FlywayPlaceholders {
            replacement: false,
            ..FlywayPlaceholders::default()
        }),
        None
    );
    let u = unit("V1__a.sql", "SELECT '${x}';", None);
    assert!(!uses_substitution(std::slice::from_ref(&u)));
    assert!(
        required_values(std::slice::from_ref(&u))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        render(&u, &BTreeMap::new(), &env(Dialect::PostgreSql)).unwrap(),
        "SELECT '${x}';"
    );
}

#[test]
fn flyway_placeholders_never_span_lines_and_names_keep_their_case() {
    let u = flyway("SELECT '${a\n}', '${}', ${Name};");
    assert_eq!(required_values(std::slice::from_ref(&u)).unwrap(), ["Name"]);
    assert_eq!(
        render(&u, &values(&[("Name", "1")]), &env(Dialect::PostgreSql)).unwrap(),
        "SELECT '${a\n}', '${}', 1;"
    );
    // `name` is a different placeholder.
    let err = render(&u, &values(&[("name", "1")]), &env(Dialect::PostgreSql)).unwrap_err();
    assert_eq!(needs(err), ["Name"]);
}

// ------------------------------------------------------------------ goose

#[test]
fn goose_substitutes_only_inside_envsub_regions() {
    let sql = "-- +goose Up\n\
               CREATE TABLE ${TABLE_PREFIX}_a (id int);\n\
               -- +goose ENVSUB ON\n\
               CREATE TABLE ${TABLE_PREFIX}_b (id int);\n\
               -- +goose ENVSUB OFF\n\
               CREATE TABLE ${TABLE_PREFIX}_c (id int);\n";
    let u = goose(sql);
    assert_eq!(
        required_values(std::slice::from_ref(&u)).unwrap(),
        ["TABLE_PREFIX"]
    );
    let out = render(
        &u,
        &values(&[("TABLE_PREFIX", "app")]),
        &env(Dialect::PostgreSql),
    )
    .unwrap();
    assert_eq!(
        out,
        "-- +goose Up\n\
         CREATE TABLE ${TABLE_PREFIX}_a (id int);\n\
         -- +goose ENVSUB ON\n\
         CREATE TABLE app_b (id int);\n\
         -- +goose ENVSUB OFF\n\
         CREATE TABLE ${TABLE_PREFIX}_c (id int);\n"
    );
}

#[test]
fn goose_defaults_in_the_sql_need_no_value() {
    let u = goose(
        "-- +goose envsub on\r\n\
         CREATE TABLE ${TABLE_PREFIX:-app}_a (id int);\r\n\
         CREATE TABLE ${SUFFIX-x}_b (id int);\r\n",
    );
    assert!(
        required_values(std::slice::from_ref(&u))
            .unwrap()
            .is_empty()
    );
    let none = BTreeMap::new();
    assert_eq!(
        render(&u, &none, &env(Dialect::PostgreSql)).unwrap(),
        "-- +goose envsub on\r\nCREATE TABLE app_a (id int);\r\nCREATE TABLE x_b (id int);\r\n"
    );
    // A stored value wins; an empty one counts as set only for `-`.
    let set = values(&[("TABLE_PREFIX", ""), ("SUFFIX", "")]);
    assert_eq!(
        render(&u, &set, &env(Dialect::PostgreSql)).unwrap(),
        "-- +goose envsub on\r\nCREATE TABLE app_a (id int);\r\nCREATE TABLE _b (id int);\r\n"
    );
    let set = values(&[("TABLE_PREFIX", "t"), ("SUFFIX", "s")]);
    assert_eq!(
        render(&u, &set, &env(Dialect::PostgreSql)).unwrap(),
        "-- +goose envsub on\r\nCREATE TABLE t_a (id int);\r\nCREATE TABLE s_b (id int);\r\n"
    );
}

#[test]
fn goose_bare_names_substrings_and_escapes() {
    let u = goose(
        "-- +goose ENVSUB ON\n\
         SELECT '$OWNER', '${OWNER:1:3}', '${OWNER:2}', '$$', '$1', 'a$';\n",
    );
    assert_eq!(
        required_values(std::slice::from_ref(&u)).unwrap(),
        ["OWNER"]
    );
    assert_eq!(
        render(
            &u,
            &values(&[("OWNER", "abcdef")]),
            &env(Dialect::PostgreSql)
        )
        .unwrap(),
        "-- +goose ENVSUB ON\nSELECT 'abcdef', 'bcd', 'cdef', '$', '$1', 'a$';\n"
    );
}

#[test]
fn goose_unsupported_forms_are_malformed_with_their_line() {
    for bad in ["${VAR?message}", "${1}", "${VAR", "${VAR:x}"] {
        let u = goose(&format!(
            "-- +goose ENVSUB ON\nSELECT 1;\nSELECT '{bad}';\n"
        ));
        let err = required_values(std::slice::from_ref(&u)).unwrap_err();
        match &err {
            AdapterError::Malformed { path, reason } => {
                assert!(path.ends_with("00001_init.sql"), "{path:?}");
                assert!(reason.contains("line 3"), "{bad}: {reason}");
            }
            other => panic!("{bad}: {other:?}"),
        }
        assert!(matches!(
            render(&u, &BTreeMap::new(), &env(Dialect::PostgreSql)),
            Err(SubstitutionError::Adapter(AdapterError::Malformed { .. }))
        ));
    }
}

// ------------------------------------------------------------------ many units

#[test]
fn render_all_checks_every_unit_before_rendering_any() {
    let units = vec![
        flyway("CREATE TABLE ${b}_t (id int);"),
        unit("V2__plain.sql", "CREATE TABLE plain (id int);", None),
        flyway("CREATE TABLE ${a}_t (id int); -- ${b}"),
    ];
    assert!(uses_substitution(&units));
    assert_eq!(required_values(&units).unwrap(), ["a", "b"]);
    let err = render_all(&units, &values(&[("a", "1")]), &env(Dialect::PostgreSql)).unwrap_err();
    assert_eq!(needs(err), ["b"]);
    let out = render_all(
        &units,
        &values(&[("a", "1"), ("b", "2")]),
        &env(Dialect::PostgreSql),
    )
    .unwrap();
    assert_eq!(
        out,
        [
            "CREATE TABLE 2_t (id int);",
            "CREATE TABLE plain (id int);",
            "CREATE TABLE 1_t (id int); -- 2",
        ]
    );
    assert!(!uses_substitution(&units[1..2]));
}

#[test]
fn needs_values_message_names_the_placeholders_only() {
    let err = SubstitutionError::NeedsValues {
        names: vec!["a".into(), "b".into()],
    };
    assert_eq!(err.to_string(), "values are needed for a, b");
}
