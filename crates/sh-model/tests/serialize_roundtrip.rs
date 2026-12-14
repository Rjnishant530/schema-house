//! Round trips, identity, line endings and format-version handling.

mod common;

use std::collections::BTreeSet;
use std::str::FromStr;

use common::{because, lint_doc, qn, sample_doc, sample_snapshot, viewpoint_doc};
use proptest::prelude::*;
use sh_model::{
    DiagramDoc, Dialect, Error, Note, Snapshot, SuppressionKey, TableLayout, WriteOutcome,
    load_diagram, load_snapshot, save_diagram, save_snapshot,
};

#[test]
fn diagram_round_trip_keeps_every_field() {
    let doc = sample_doc();
    let text = doc.to_toml_string();
    let back = DiagramDoc::from_toml_str(&text).unwrap();
    assert_eq!(back, doc);
    // Spot-check the fields the plan names explicitly.
    assert!(back.schemas["audit"].hidden);
    assert!(back.tables[&qn("public", "a.b")].hidden);
    assert!(back.tables[&qn("public", "orders")].collapsed);
    assert_eq!(
        back.tables[&qn("public", "accounts")].color.as_deref(),
        Some("#4f7")
    );
    assert_eq!(back.areas["billing"].label, "Billing \"core\"");
    assert_eq!(back.notes["n1"].tables.len(), 2);
    assert!(back.notes["n1"].text.contains("Title\n=======\n"));
    assert!(back.is_hidden(&qn("audit", "log")));
    assert!(!back.is_hidden(&qn("public", "users")));
}

#[test]
fn exact_spelling_keys_stay_distinct() {
    let doc = sample_doc();
    let text = doc.to_toml_string();
    assert!(text.contains(r#"[tables."public"."Users"]"#));
    assert!(text.contains(r#"[tables."public"."users"]"#));
    assert!(text.contains(r#"[tables."public"."a.b"]"#));
    let back = DiagramDoc::from_toml_str(&text).unwrap();
    assert_ne!(
        back.tables[&qn("public", "Users")],
        back.tables[&qn("public", "users")]
    );
    assert_eq!(back.tables[&qn("public", "a.b")].x, -300);
    assert!(!back.tables.contains_key(&qn("public.a", "b")));

    let snap = sample_snapshot();
    let back = Snapshot::from_json_str(&snap.to_json_string()).unwrap();
    assert!(back.schema.table(&qn("public", "Users")).is_some());
    assert!(back.schema.table(&qn("public", "users")).is_some());
    assert!(back.schema.table(&qn("public", "a.b")).is_some());
}

#[test]
fn empty_schema_component_round_trips() {
    let mut doc = DiagramDoc::new("dbmate", Some(Dialect::MySql));
    doc.tables.insert(qn("", "orders"), TableLayout::at(1, 2));
    let text = doc.to_toml_string();
    assert!(text.contains(r#"[tables.""."orders"]"#));
    assert_eq!(DiagramDoc::from_toml_str(&text).unwrap(), doc);
}

#[test]
fn snapshot_round_trip_keeps_every_field() {
    let mut snap = sample_snapshot();
    let back = Snapshot::from_json_str(&snap.to_json_string()).unwrap();
    snap.schema.normalize();
    assert_eq!(back, snap);
    let accounts = back.schema.table(&qn("public", "accounts")).unwrap();
    assert_eq!(
        accounts.comment.as_deref(),
        Some("Customer accounts\nsecond line")
    );
    assert_eq!(back.schema.unrepresented_for(&accounts.name).count(), 1);
}

#[test]
fn dialect_ids_are_stable() {
    let ids: Vec<_> = Dialect::ALL.iter().map(|d| d.id()).collect();
    assert_eq!(
        ids,
        [
            "postgresql",
            "mysql",
            "mariadb",
            "sqlite",
            "cockroachdb",
            "clickhouse",
            "sqlserver",
            "oracle"
        ]
    );
    for d in Dialect::ALL {
        assert_eq!(Dialect::from_str(d.id()).unwrap(), d);
        assert_eq!(
            serde_json::to_string(&d).unwrap(),
            format!("\"{}\"", d.id())
        );
        let mut doc = DiagramDoc::new("dbmate", Some(d));
        doc.tables.insert(qn("", "t"), TableLayout::at(0, 0));
        assert_eq!(
            DiagramDoc::from_toml_str(&doc.to_toml_string())
                .unwrap()
                .source
                .dialect,
            Some(d)
        );
    }
    assert!(Dialect::from_str("Postgres").is_err());
    assert!(!Dialect::MySql.uses_schemas());
    assert!(Dialect::Oracle.uses_schemas());
}

#[test]
fn unknown_dialect_and_unknown_keys_are_rejected() {
    let bad_dialect = "format_version = 1\n[source]\nadapter = \"dbmate\"\ndialect = \"db2\"\n";
    assert!(matches!(
        DiagramDoc::from_toml_str(bad_dialect),
        Err(Error::Syntax(_))
    ));
    let unknown = "format_version = 1\n[source]\nadapter = \"dbmate\"\n[tables.\"\".\"t\"]\nx = 1\ny = 2\nz = 3\n";
    let err = DiagramDoc::from_toml_str(unknown).unwrap_err();
    assert!(matches!(err, Error::Syntax(_)), "{err}");
}

#[test]
fn crlf_file_loads_and_unchanged_save_leaves_it_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.toml");
    let crlf = sample_doc().to_toml_string().replace('\n', "\r\n");
    std::fs::write(&path, &crlf).unwrap();

    let doc = load_diagram(&path).unwrap();
    assert_eq!(doc, sample_doc());
    assert_eq!(save_diagram(&path, &doc).unwrap(), WriteOutcome::Unchanged);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), crlf);

    // Snapshot likewise.
    let spath = dir.path().join("schemahouse.snapshot.json");
    let crlf = sample_snapshot().to_json_string().replace('\n', "\r\n");
    std::fs::write(&spath, &crlf).unwrap();
    let snap = load_snapshot(&spath).unwrap();
    assert_eq!(
        save_snapshot(&spath, &snap).unwrap(),
        WriteOutcome::Unchanged
    );
    assert_eq!(std::fs::read_to_string(&spath).unwrap(), crlf);

    // A real change is written, with LF endings.
    let mut moved = doc.clone();
    moved.tables.get_mut(&qn("public", "users")).unwrap().x += 1;
    assert_eq!(save_diagram(&path, &moved).unwrap(), WriteOutcome::Written);
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(!written.contains('\r'));
    assert_eq!(load_diagram(&path).unwrap(), moved);
}

#[test]
fn bom_is_accepted() {
    let text = format!("\u{feff}{}", sample_doc().to_toml_string());
    assert_eq!(DiagramDoc::from_toml_str(&text).unwrap(), sample_doc());
}

#[test]
fn newer_format_version_is_rejected_and_file_left_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.toml");
    let text = sample_doc()
        .to_toml_string()
        .replace("format_version = 1", "format_version = 2")
        + "\n[future]\nkey = \"value\"\n";
    std::fs::write(&path, &text).unwrap();
    let err = load_diagram(&path).unwrap_err();
    assert!(
        matches!(
            err,
            Error::FormatVersionTooNew {
                found: 2,
                supported: 1
            }
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains("made by a newer SchemaHouse"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

    let spath = dir.path().join("schemahouse.snapshot.json");
    let text = sample_snapshot()
        .to_json_string()
        .replace("\"format_version\": 1", "\"format_version\": 2");
    std::fs::write(&spath, &text).unwrap();
    let err = load_snapshot(&spath).unwrap_err();
    assert!(err.to_string().contains("made by a newer SchemaHouse"));
    assert_eq!(std::fs::read_to_string(&spath).unwrap(), text);
}

#[test]
fn missing_or_bad_format_version_is_rejected() {
    let no_version = "[source]\nadapter = \"dbmate\"\n";
    assert!(matches!(
        DiagramDoc::from_toml_str(no_version),
        Err(Error::MissingFormatVersion)
    ));
    let zero = "format_version = 0\n[source]\nadapter = \"dbmate\"\n";
    assert!(matches!(
        DiagramDoc::from_toml_str(zero),
        Err(Error::InvalidFormatVersion(_))
    ));
    let string = "format_version = \"1\"\n[source]\nadapter = \"dbmate\"\n";
    assert!(DiagramDoc::from_toml_str(string).is_err());
    assert!(matches!(
        Snapshot::from_json_str("{\"format_version\": 1.5}"),
        Err(Error::InvalidFormatVersion(_))
    ));
    assert!(matches!(
        Snapshot::from_json_str("{}"),
        Err(Error::MissingFormatVersion)
    ));
}

#[test]
fn conflict_markers_are_detected() {
    let text = sample_doc().to_toml_string().replace(
        "[tables.\"public\".\"users\"]\nx = 400\n",
        "[tables.\"public\".\"users\"]\n<<<<<<< ours\nx = 400\n=======\nx = 401\n>>>>>>> theirs\n",
    );
    assert!(matches!(
        DiagramDoc::from_toml_str(&text),
        Err(Error::ConflictMarkers { .. })
    ));
    let json = format!("<<<<<<< HEAD\n{}", sample_snapshot().to_json_string());
    assert!(matches!(
        Snapshot::from_json_str(&json),
        Err(Error::ConflictMarkers { line: 1 })
    ));
}

#[test]
fn own_output_never_looks_conflicted() {
    let mut doc = sample_doc();
    doc.notes.get_mut("n2").unwrap().text = "<<<<<<< a\n=======\n>>>>>>> b\n||||||| c\nend".into();
    let text = doc.to_toml_string();
    let back = DiagramDoc::from_toml_str(&text).unwrap();
    assert_eq!(back, doc);
}

#[test]
fn qualified_name_display() {
    assert_eq!(qn("public", "users").to_string(), "public.users");
    assert_eq!(qn("public", "Users").to_string(), "public.Users");
    assert_eq!(qn("public", "a.b").to_string(), "public.\"a.b\"");
    assert_eq!(qn("", "t").to_string(), "t");
    assert_eq!(qn("s", "x\"y").to_string(), "s.\"x\"\"y\"");
}

#[test]
fn apply_script_fields() {
    let s = sh_model::ApplyScript::new("001", "select 1;\r\n", true);
    assert_eq!(s.sql, "select 1;\r\n", "sql is never normalized");
    assert!(s.transactional);
}

fn arb_text() -> impl Strategy<Value = String> {
    // Any Unicode scalar, biased toward the characters TOML must escape.
    let tricky = prop_oneof![
        Just('"'),
        Just('\\'),
        Just('\n'),
        Just('\r'),
        Just('\t'),
        Just('\u{0}'),
        Just('\u{7f}'),
        Just('\u{1b}'),
        Just('<'),
        Just('='),
        Just('\''),
        Just('\u{feff}'),
        any::<char>(),
    ];
    proptest::collection::vec(tricky, 0..40).prop_map(|v| v.into_iter().collect())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn arbitrary_strings_round_trip(
        schema in arb_text(),
        name in arb_text(),
        note in arb_text(),
        text in arb_text(),
        id in arb_text().prop_filter("ids are non-empty", |s| !s.is_empty()),
        x in -2_000_000i32..2_000_000,
    ) {
        let mut doc = DiagramDoc::new("dbmate", None);
        doc.tables.insert(
            qn(&schema, &name),
            TableLayout { note: Some(note), ..TableLayout::at(x, 0) },
        );
        doc.notes.insert(id, Note {
            text,
            tables: BTreeSet::from([qn(&schema, &name)]),
            ..Note::default()
        });
        let out = doc.to_toml_string();
        let back = DiagramDoc::from_toml_str(&out).unwrap();
        let mut expected = doc.clone();
        expected.tables.values_mut().for_each(|t| t.x = t.x.clamp(-1_000_000, 1_000_000));
        // A lone CR inside a value survives because it is escaped, so the
        // only expected difference is coordinate clamping.
        prop_assert_eq!(back, expected);
        prop_assert_eq!(out.clone(), doc.to_toml_string());
    }
}

fn dbml_doc_text(source_extra: &str) -> String {
    format!(
        "format_version = 1\n\n[source]\nadapter = \"dbml\"\ndialect = \"postgresql\"\n{source_extra}"
    )
}

#[test]
fn dbml_source_round_trips_byte_stable() {
    let text = dbml_doc_text("dbml = \"schema.dbml\"\n");
    let doc = DiagramDoc::from_toml_str(&text).unwrap();
    assert_eq!(doc.source.dbml.as_deref(), Some("schema.dbml"));
    assert_eq!(doc.source.ddl, None);
    let out = doc.to_toml_string();
    assert_eq!(out, text);
    let back = DiagramDoc::from_toml_str(&out).unwrap();
    assert_eq!(back, doc);
    assert_eq!(back.to_toml_string(), out);
    assert_eq!(DiagramDoc::new("dbml", None).source.dbml, None);
}

#[test]
fn dbml_source_is_emitted_after_ddl_position() {
    let mut doc = DiagramDoc::new("dbml", Some(Dialect::PostgreSql));
    doc.source.image = Some("img".into());
    doc.source.dbml = Some("Schema.DBML".into());
    let text = doc.to_toml_string();
    assert!(
        text.contains("image = \"img\"\ndbml = \"Schema.DBML\"\n"),
        "{text}"
    );
    assert_eq!(DiagramDoc::from_toml_str(&text).unwrap(), doc);
}

#[test]
fn bad_dbml_file_names_are_rejected() {
    let long = format!("{}.dbml", "a".repeat(1100));
    for bad in [
        "../x.dbml",
        "a/b.dbml",
        "a\\b.dbml",
        "c:x.dbml",
        "x.sql",
        "x.dbml.txt",
        "",
        ".dbml",
        ".x.dbml",
        "..",
        " x.dbml",
        "x\u{1}.dbml",
        "CON.dbml",
        long.as_str(),
    ] {
        // Serialize through the canonical writer so every value is escaped.
        let mut doc = DiagramDoc::new("dbml", Some(Dialect::PostgreSql));
        doc.source.dbml = Some(bad.to_string());
        let err = DiagramDoc::from_toml_str(&doc.to_toml_string()).unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_) | Error::StringTooLong { .. }),
            "{bad:?}: {err}"
        );
        let msg = err.to_string();
        assert!(msg.contains("[source] dbml"), "{bad:?}: {msg}");
        assert!(msg.len() < 300, "message echoes too much: {msg}");
    }
}

#[test]
fn ddl_and_dbml_together_are_rejected() {
    let text = dbml_doc_text("ddl = \"CREATE TABLE t (id int);\"\ndbml = \"schema.dbml\"\n");
    let err = DiagramDoc::from_toml_str(&text).unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err}");
    assert!(err.to_string().contains("ddl"), "{err}");
}

// ---- KTD1: format-version policy (unknown keys load read-only) -------------

/// `text` with `block` appended after a blank line.
fn with_block(text: &str, block: &str) -> String {
    format!("{text}\n{block}")
}

#[test]
fn diagram_with_an_unknown_top_level_block_loads_read_only() {
    let doc = sample_doc();
    let text = with_block(&doc.to_toml_string(), "[layers.\"x\"]\ntables = [\"a\"]\n");
    // The strict read still refuses it.
    assert!(DiagramDoc::from_toml_str(&text).is_err());

    let read = DiagramDoc::from_toml_str_lenient(&text).unwrap();
    assert_eq!(read.unknown_keys, vec!["layers".to_string()]);
    assert_eq!(read.value, doc, "every known table keeps its position");
    assert!(!read.is_clean());
}

#[test]
fn unknown_key_inside_a_table_block_is_named_with_its_path() {
    let text = "format_version = 1\n[source]\nadapter = \"dbmate\"\n\n[tables.\"public\".\"a\"]\nx = 1\ny = 2\nshade = 3\n";
    let read = DiagramDoc::from_toml_str_lenient(text).unwrap();
    assert_eq!(
        read.unknown_keys,
        vec!["tables.\"public\".\"a\".shade".to_string()]
    );
    assert_eq!(read.value.tables[&qn("public", "a")].x, 1);
    assert_eq!(read.value.tables[&qn("public", "a")].y, 2);
}

#[test]
fn unknown_keys_are_found_in_inline_tables_and_arrays_of_tables() {
    let text = "format_version = 1\n[source]\nadapter = \"dbmate\"\nfuture = true\n\n\
                [notes.\"n1\"]\nx = 1\ny = 2\nw = 3\nh = 4\n\
                tables = [{ schema = \"public\", name = \"a\", role = \"main\" }]\ntext = \"t\"\n\n\
                [[tables.\"public\".\"a\".marks]]\nkind = \"star\"\n\n\
                [tables.\"public\".\"a\"]\nx = 1\ny = 2\n";
    let read = DiagramDoc::from_toml_str_lenient(text).unwrap();
    assert_eq!(
        read.unknown_keys,
        vec![
            "notes.\"n1\".tables[0].role".to_string(),
            "source.future".to_string(),
            "tables.\"public\".\"a\".marks".to_string(),
        ]
    );
    assert_eq!(read.value.notes["n1"].tables.len(), 1);
}

#[test]
fn a_clean_diagram_reads_as_clean() {
    let read = DiagramDoc::from_toml_str_lenient(&sample_doc().to_toml_string()).unwrap();
    assert!(read.is_clean());
    assert_eq!(read.value, sample_doc());
}

#[test]
fn every_key_the_build_writes_is_known() {
    // An extra unknown key forces the key walk over the whole document: the
    // only key it may report is the extra one.
    let mut docs = vec![sample_doc(), lint_doc(), viewpoint_doc()];
    let mut ddl = DiagramDoc::new("pasted", Some(Dialect::PostgreSql));
    ddl.source.ddl = Some("CREATE TABLE t (id int);".into());
    docs.push(ddl);
    let mut dbml = DiagramDoc::new("dbml", Some(Dialect::PostgreSql));
    dbml.source.dbml = Some("schema.dbml".into());
    docs.push(dbml);
    for doc in docs {
        let text = with_block(&doc.to_toml_string(), "[zz_future]\nk = 1\n");
        let read = DiagramDoc::from_toml_str_lenient(&text).unwrap();
        assert_eq!(read.unknown_keys, vec!["zz_future".to_string()]);
        assert_eq!(read.value, doc);
    }

    let mut snap = sample_snapshot();
    snap.schema.normalize();
    // KTD14 of the migration-inputs plan: the optional context fingerprint.
    let mut with_context = snap.clone();
    with_context.provenance.context_fingerprint = Some(sh_model::fingerprint("flyway.toml"));
    for snap in [snap, with_context] {
        let text = snap
            .to_json_string()
            .replacen('{', "{\n  \"zz_future\": 1,", 1);
        let read = Snapshot::from_json_str_lenient(&text).unwrap();
        assert_eq!(read.unknown_keys, vec!["zz_future".to_string()]);
        assert_eq!(read.value, snap);
    }
}

#[test]
fn context_fingerprint_is_optional_and_omitted_when_absent() {
    let mut snap = sample_snapshot();
    snap.schema.normalize();
    // Absent: never written, so plain SQL and dbmate snapshots are unchanged
    // and a snapshot written before the field existed reads the same.
    let text = snap.to_json_string();
    assert!(!text.contains("context_fingerprint"), "{text}");
    assert_eq!(Snapshot::from_json_str(&text).unwrap(), snap);
    assert_eq!(snap.provenance.context_fingerprint, None);

    let mut with = snap.clone();
    with.provenance.context_fingerprint = Some(sh_model::fingerprint("x"));
    let text = with.to_json_string();
    assert!(text.contains("\"context_fingerprint\""), "{text}");
    assert_eq!(Snapshot::from_json_str(&text).unwrap(), with);
}

#[test]
fn newer_format_version_is_still_refused_by_the_lenient_read() {
    let text = with_block(
        &sample_doc()
            .to_toml_string()
            .replace("format_version = 1", "format_version = 2"),
        "[layers.\"x\"]\nk = 1\n",
    );
    assert!(matches!(
        DiagramDoc::from_toml_str_lenient(&text),
        Err(Error::FormatVersionTooNew {
            found: 2,
            supported: 1
        })
    ));
    let json = sample_snapshot()
        .to_json_string()
        .replace("\"format_version\": 1", "\"format_version\": 2");
    assert!(matches!(
        Snapshot::from_json_str_lenient(&json),
        Err(Error::FormatVersionTooNew {
            found: 2,
            supported: 1
        })
    ));
}

#[test]
fn an_unknown_key_never_masks_a_real_error() {
    let text = "format_version = 1\n[source]\nadapter = \"dbmate\"\n\n[tables.\"public\".\"a\"]\nx = 1.5\ny = 2\nshade = 3\n";
    assert!(matches!(
        DiagramDoc::from_toml_str_lenient(text),
        Err(Error::Syntax(_))
    ));
    let text = "format_version = 1\n[source]\nadapter = \"dbmate\"\nfuture = 1\n\n[tables.\"public\".\"a\"]\nx = 1\n";
    assert!(
        DiagramDoc::from_toml_str_lenient(text).is_err(),
        "y is missing"
    );
    // A newer dialect id is an invalid value, not an unknown key.
    let text =
        "format_version = 1\n[source]\nadapter = \"dbmate\"\ndialect = \"db2\"\nfuture = 1\n";
    assert!(DiagramDoc::from_toml_str_lenient(text).is_err());
}

#[test]
fn conflict_markers_win_over_unknown_keys() {
    let text = with_block(
        &sample_doc().to_toml_string(),
        "<<<<<<< ours\n[layers.\"x\"]\nk = 1\n=======\n>>>>>>> theirs\n",
    );
    assert!(matches!(
        DiagramDoc::from_toml_str_lenient(&text),
        Err(Error::ConflictMarkers { .. })
    ));
}

#[test]
fn unknown_keys_error_names_the_first_key_and_a_newer_schemahouse() {
    let text = "format_version = 1\n[source]\nadapter = \"dbmate\"\n\n[tables.\"public\".\"a\"]\nx = 1\ny = 2\nshade = 3\n";
    let err = DiagramDoc::from_toml_str_lenient(text)
        .unwrap()
        .into_strict()
        .unwrap_err();
    assert!(matches!(err, Error::UnknownKeys { .. }), "{err:?}");
    let msg = err.to_string();
    assert!(msg.contains("tables.\"public\".\"a\".shade"), "{msg}");
    assert!(msg.contains("newer SchemaHouse"), "{msg}");
}

#[test]
fn snapshot_with_unknown_provenance_field_loads_read_only() {
    let mut snap = sample_snapshot();
    snap.schema.normalize();
    let text = snap.to_json_string().replacen(
        "\"provenance\": {",
        "\"provenance\": {\n    \"signed_by\": \"abc\",",
        1,
    );
    assert!(Snapshot::from_json_str(&text).is_err());
    let read = Snapshot::from_json_str_lenient(&text).unwrap();
    assert_eq!(read.unknown_keys, vec!["provenance.signed_by".to_string()]);
    assert_eq!(read.value, snap);
}

#[test]
fn snapshot_with_unknown_field_inside_a_column_loads_read_only() {
    let mut snap = sample_snapshot();
    snap.schema.normalize();
    let text = snap.to_json_string().replacen(
        "\"data_type\": \"bigint\",",
        "\"data_type\": \"bigint\",\n          \"collation\": \"C\",",
        1,
    );
    let read = Snapshot::from_json_str_lenient(&text).unwrap();
    assert_eq!(read.unknown_keys.len(), 1, "{:?}", read.unknown_keys);
    assert!(
        read.unknown_keys[0].starts_with("schema.tables[")
            && read.unknown_keys[0].ends_with("].collation"),
        "{:?}",
        read.unknown_keys
    );
    assert_eq!(read.value, snap);
}

#[test]
fn older_snapshot_without_optional_fields_reads_clean() {
    let text = "{\"format_version\": 1, \"provenance\": {\"executed\": false, \"source\": \"schema_dump\", \"dialect\": \"sqlite\", \"introspector_version\": \"x\"}, \"schema\": {}}";
    let read = Snapshot::from_json_str_lenient(text).unwrap();
    assert!(read.is_clean());
    assert!(read.value.built_from.is_empty());
}

#[test]
fn load_lenient_never_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.toml");
    let text = with_block(&sample_doc().to_toml_string(), "[layers.\"x\"]\nk = 1\n");
    std::fs::write(&path, &text).unwrap();
    let read = sh_model::toml_io::load_diagram_lenient(&path).unwrap();
    assert_eq!(read.unknown_keys, vec!["layers".to_string()]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

    let spath = dir.path().join("schemahouse.snapshot.json");
    let json = sample_snapshot()
        .to_json_string()
        .replacen('{', "{\n  \"zz\": 1,", 1);
    std::fs::write(&spath, &json).unwrap();
    let read = sh_model::json_io::load_snapshot_lenient(&spath).unwrap();
    assert_eq!(read.unknown_keys, vec!["zz".to_string()]);
    assert_eq!(std::fs::read_to_string(&spath).unwrap(), json);
}

// ---- lint settings and suppressions (schema-lint plan U2) ------------------

#[test]
fn lint_settings_and_suppressions_round_trip_every_field() {
    let doc = lint_doc();
    let text = doc.to_toml_string();
    let back = DiagramDoc::from_toml_str(&text).unwrap();
    assert_eq!(back, doc);
    assert!(!back.rule_enabled("isolated-table"));
    assert!(
        !back.rule_enabled("future-rule"),
        "unknown rule ids round-trip"
    );
    assert!(back.rule_enabled("no-primary-key"));
    let accounts = &back.tables[&qn("public", "accounts")].suppress;
    assert_eq!(
        accounts[&SuppressionKey::table("no-primary-key")].reason,
        "Append-only log.\n=======\nSee ADR 7."
    );
    assert_eq!(
        accounts[&SuppressionKey::columns("fk-without-index", ["tenant,id", "user_id"])].reason,
        ""
    );
    let orders = &back.tables[&qn("public", "orders")].suppress;
    assert!(orders.contains_key(&SuppressionKey::table("future-rule")));
    assert_eq!(
        orders[&SuppressionKey::index("redundant-index", "idx_orders_user")].reason,
        "Kept for the \"planner\"."
    );
    // Re-emitting the loaded document gives the same bytes.
    assert_eq!(back.to_toml_string(), text);
}

const LINT_HEADER: &str = "format_version = 1\n\n[source]\nadapter = \"dbmate\"\n";

#[test]
fn a_suppression_before_its_table_block_loads_and_re_emits_canonically() {
    let canonical = format!(
        "{LINT_HEADER}\n[tables.\"public\".\"a\"]\nx = 1\ny = 2\ncollapsed = false\n\n\
         [[tables.\"public\".\"a\".suppress]]\nrule = \"no-primary-key\"\nreason = \"\"\n"
    );
    let reordered = format!(
        "{LINT_HEADER}\n[[tables.\"public\".\"a\".suppress]]\nrule = \"no-primary-key\"\nreason = \"\"\n\n\
         [tables.\"public\".\"a\"]\nx = 1\ny = 2\n"
    );
    let a = DiagramDoc::from_toml_str(&canonical).unwrap();
    let b = DiagramDoc::from_toml_str(&reordered).unwrap();
    assert_eq!(a, b);
    assert_eq!(b.to_toml_string(), canonical);
}

#[test]
fn a_suppression_on_a_table_without_coordinates_is_a_missing_field() {
    let text = format!(
        "{LINT_HEADER}\n[[tables.\"public\".\"a\".suppress]]\nrule = \"no-primary-key\"\nreason = \"\"\n"
    );
    let err = DiagramDoc::from_toml_str(&text).unwrap_err();
    assert!(err.to_string().contains("missing field `x`"), "{err}");
}

#[test]
fn malformed_suppressions_are_rejected() {
    let block = |body: &str| {
        format!(
            "{LINT_HEADER}\n[tables.\"public\".\"a\"]\nx = 1\ny = 2\n\n\
             [[tables.\"public\".\"a\".suppress]]\n{body}"
        )
    };
    for body in [
        // Both objects at once.
        "rule = \"r\"\ncolumns = [\"a\"]\nindex = \"i\"\n",
        // An empty rule id, column list, column name or index name.
        "rule = \"\"\n",
        "rule = \"r\"\ncolumns = []\n",
        "rule = \"r\"\ncolumns = [\"\"]\n",
        "rule = \"r\"\nindex = \"\"\n",
        // No rule.
        "reason = \"x\"\n",
        // The same finding twice.
        "rule = \"r\"\nreason = \"one\"\n\n[[tables.\"public\".\"a\".suppress]]\nrule = \"r\"\nreason = \"two\"\n",
    ] {
        assert!(
            DiagramDoc::from_toml_str(&block(body)).is_err(),
            "accepted: {body}"
        );
    }
    // A missing reason reads as empty.
    let doc = DiagramDoc::from_toml_str(&block("rule = \"r\"\n")).unwrap();
    assert_eq!(
        doc.tables[&qn("public", "a")].suppress[&SuppressionKey::table("r")],
        because("")
    );
}

#[test]
fn only_switched_off_rules_are_kept() {
    let text = format!(
        "{LINT_HEADER}\n[lint.rules.\"a-rule\"]\nenabled = true\n\n\
         [lint.rules.\"b-rule\"]\n\n[lint.rules.\"c-rule\"]\nenabled = false\n"
    );
    let doc = DiagramDoc::from_toml_str(&text).unwrap();
    assert_eq!(
        doc.lint.disabled_rules,
        BTreeSet::from(["c-rule".to_string()])
    );
    assert_eq!(
        doc.to_toml_string(),
        format!("{LINT_HEADER}\n[lint.rules.\"c-rule\"]\nenabled = false\n")
    );
    // An empty rule id is rejected.
    let bad = format!("{LINT_HEADER}\n[lint.rules.\"\"]\nenabled = false\n");
    assert!(DiagramDoc::from_toml_str(&bad).is_err());
}

#[test]
fn unknown_keys_inside_lint_blocks_are_named() {
    let text = format!(
        "{LINT_HEADER}\n[lint.rules.\"r\"]\nenabled = false\nseverity = \"error\"\n\n\
         [tables.\"public\".\"a\"]\nx = 1\ny = 2\n\n\
         [[tables.\"public\".\"a\".suppress]]\nrule = \"r\"\nexpires = \"2027\"\n"
    );
    let read = DiagramDoc::from_toml_str_lenient(&text).unwrap();
    assert_eq!(
        read.unknown_keys,
        vec![
            "lint.rules.\"r\".severity".to_string(),
            "tables.\"public\".\"a\".suppress[0].expires".to_string(),
        ]
    );
    assert!(!read.value.rule_enabled("r"));
    assert_eq!(read.value.tables[&qn("public", "a")].suppress.len(), 1);
}

// ---- viewpoints (focus-views plan U2, KTD4) --------------------------------

#[test]
fn viewpoints_round_trip_every_field() {
    let doc = viewpoint_doc();
    let text = doc.to_toml_string();
    assert_eq!(text, doc.to_toml_string(), "writing twice is identical");
    let back = DiagramDoc::from_toml_str(&text).unwrap();
    assert_eq!(back, doc);
    let billing = &back.viewpoints["billing-3f9a"];
    assert_eq!(billing.name, "Billing \"core\"");
    assert_eq!(billing.tables[&qn("", "orders")].y, 300);
    assert_eq!(billing.tables[&qn("public", "a.b")].x, -300);
    assert!(back.viewpoints["empty-ffff"].tables.is_empty());
    assert!(text.contains(
        "[viewpoints.\"billing-3f9a\".tables.\"\".\"orders\"]\nx = 0\ny = 300\nmember = true\n"
    ));
    assert_eq!(back.to_toml_string(), text);
}

#[test]
fn a_member_block_without_its_viewpoint_header_loads_named_by_the_id() {
    let text = format!(
        "{LINT_HEADER}\n[viewpoints.\"billing-3f9a\".tables.\"public\".\"a\"]\nx = 1\ny = 2\nmember = true\n"
    );
    let doc = DiagramDoc::from_toml_str(&text).unwrap();
    let v = &doc.viewpoints["billing-3f9a"];
    assert_eq!(v.name, "billing-3f9a");
    assert_eq!(
        v.tables[&qn("public", "a")],
        sh_model::ViewpointTable::at(1, 2)
    );
    // Saving writes the header back.
    assert!(
        doc.to_toml_string()
            .contains("[viewpoints.\"billing-3f9a\"]\nname = \"billing-3f9a\"\nviewpoint = true\n")
    );
}

#[test]
fn malformed_viewpoint_blocks_are_rejected() {
    let header = "[viewpoints.\"v\"]\nname = \"V\"\n";
    for body in [
        "[viewpoints.\"v\"]\nname = \"V\"\nviewpoint = false\n".to_string(),
        format!("{header}viewpoint = true\ncolor = \"#fff\"\n"),
        format!(
            "{header}\n[viewpoints.\"v\".tables.\"public\".\"a\"]\nx = 1\ny = 2\nmember = false\n"
        ),
        format!(
            "{header}\n[viewpoints.\"v\".tables.\"public\".\"a\"]\nx = 1\ny = 2\ncollapsed = true\n"
        ),
        format!("{header}\n[viewpoints.\"v\".tables.\"public\".\"a\"]\nx = 1\n"),
        format!("{header}\n[viewpoints.\"v\".tables.\"public\".\"a\"]\nx = 1.5\ny = 2\n"),
        "[viewpoints.\"\"]\nname = \"V\"\n".to_string(),
    ] {
        let text = format!("{LINT_HEADER}\n{body}");
        assert!(
            DiagramDoc::from_toml_str(&text).is_err(),
            "accepted: {body}"
        );
    }
    // The fixed lines may be missing.
    let text = format!(
        "{LINT_HEADER}\n{header}\n[viewpoints.\"v\".tables.\"public\".\"a\"]\nx = 1\ny = 2\n"
    );
    let doc = DiagramDoc::from_toml_str(&text).unwrap();
    assert_eq!(doc.viewpoints["v"].tables.len(), 1);
}

#[test]
fn unknown_keys_inside_viewpoint_blocks_are_named() {
    let text = format!(
        "{LINT_HEADER}\n[viewpoints.\"v\"]\nname = \"V\"\nviewpoint = true\nrule = \"x\"\n\n\
         [viewpoints.\"v\".tables.\"public\".\"a\"]\nx = 1\ny = 2\nmember = true\nw = 3\n"
    );
    assert!(DiagramDoc::from_toml_str(&text).is_err());
    let read = DiagramDoc::from_toml_str_lenient(&text).unwrap();
    assert_eq!(
        read.unknown_keys,
        vec![
            "viewpoints.\"v\".rule".to_string(),
            "viewpoints.\"v\".tables.\"public\".\"a\".w".to_string(),
        ]
    );
    assert_eq!(read.value.viewpoints["v"].tables.len(), 1);
}
