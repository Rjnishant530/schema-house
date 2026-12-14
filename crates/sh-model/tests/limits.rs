//! KTD17 caps: every over-limit input is an error, never a panic.

mod common;

use common::{qn, sample_doc, sample_snapshot};
use sh_model::limits::{self, MAX_DIAGRAM_FILE_BYTES, MAX_SNAPSHOT_FILE_BYTES};
use sh_model::{
    Column, DiagramDoc, Error, Snapshot, Suppression, SuppressionKey, Table, TableLayout,
    load_diagram, load_snapshot, save_diagram,
};

const HEADER: &str = "format_version = 1\n\n[source]\nadapter = \"dbmate\"\n";

fn table_block(x: &str) -> String {
    format!("{HEADER}\n[tables.\"public\".\"t\"]\nx = {x}\ny = 0\n")
}

#[test]
fn oversized_diagram_file_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.toml");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(MAX_DIAGRAM_FILE_BYTES + 1).unwrap();
    drop(file);
    assert!(matches!(
        load_diagram(&path),
        Err(Error::FileTooLarge { .. })
    ));
    // The string entry point applies the same cap.
    let mut text = String::from(HEADER);
    text.push('#');
    text.push_str(&"x".repeat(MAX_DIAGRAM_FILE_BYTES as usize));
    assert!(matches!(
        DiagramDoc::from_toml_str(&text),
        Err(Error::FileTooLarge { .. })
    ));
}

#[test]
fn oversized_snapshot_file_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.snapshot.json");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(MAX_SNAPSHOT_FILE_BYTES + 1).unwrap();
    drop(file);
    assert!(matches!(
        load_snapshot(&path),
        Err(Error::FileTooLarge { .. })
    ));
}

#[test]
fn deeply_nested_json_is_rejected() {
    // Nesting in an unknown key, in a known key, and at the top level: all
    // are errors, none overflows the stack.
    let depth = 100_000;
    let open = "[".repeat(depth);
    let close = "]".repeat(depth);
    for json in [
        format!("{{\"format_version\": 1, \"x\": {open}{close}}}"),
        format!("{{\"format_version\": 1, \"provenance\": {open}{close}}}"),
        format!("{{\"format_version\": 1, \"schema\": {{\"tables\": {open}{close}}}}}"),
        format!("{open}{close}"),
        "{\"a\":".repeat(depth),
    ] {
        assert!(Snapshot::from_json_str(&json).is_err());
        assert!(Snapshot::from_json_str_lenient(&json).is_err());
    }
}

#[test]
fn serde_json_recursion_limit_is_what_limits_says() {
    let nested = |d: usize| format!("{}{}", "[".repeat(d), "]".repeat(d));
    let err =
        serde_json::from_str::<serde_json::Value>(&nested(limits::MAX_JSON_DEPTH + 1)).unwrap_err();
    assert!(err.to_string().contains("recursion limit"), "{err}");
    assert!(serde_json::from_str::<serde_json::Value>(&nested(limits::MAX_JSON_DEPTH)).is_ok());
}

#[test]
fn deeply_nested_toml_is_rejected() {
    let depth = 100_000;
    let text = format!(
        "{HEADER}junk = {}{}\n",
        "[".repeat(depth),
        "]".repeat(depth)
    );
    assert!(DiagramDoc::from_toml_str(&text).is_err());
    let text = format!(
        "{HEADER}junk = {}1{}\n",
        "{a=".repeat(depth),
        "}".repeat(depth)
    );
    assert!(DiagramDoc::from_toml_str(&text).is_err());
    // The lenient read (KTD1) fails the same way: `junk` is unknown, but the
    // nesting is still an error and never overflows the stack.
    for text in [
        format!(
            "{HEADER}junk = {}{}
",
            "[".repeat(depth),
            "]".repeat(depth)
        ),
        format!(
            "{HEADER}junk = {}1{}
",
            "{a=".repeat(depth),
            "}".repeat(depth)
        ),
    ] {
        assert!(DiagramDoc::from_toml_str_lenient(&text).is_err());
    }
}

#[test]
fn float_coordinate_is_rejected() {
    for bad in ["9e30", "1.5", "inf", "nan", "\"10\"", "true"] {
        let err = DiagramDoc::from_toml_str(&table_block(bad)).unwrap_err();
        assert!(matches!(err, Error::Syntax(_)), "{bad}: {err}");
    }
}

#[test]
fn out_of_range_integer_coordinates_are_clamped() {
    let doc = DiagramDoc::from_toml_str(&table_block("9223372036854775807")).unwrap();
    assert_eq!(doc.tables[&qn("public", "t")].x, limits::COORD_MAX);
    let doc = DiagramDoc::from_toml_str(&table_block("-5000000")).unwrap();
    assert_eq!(doc.tables[&qn("public", "t")].x, limits::COORD_MIN);

    // And on write.
    let mut doc = DiagramDoc::new("dbmate", None);
    doc.tables
        .insert(qn("public", "t"), TableLayout::at(i32::MAX, i32::MIN));
    let back = DiagramDoc::from_toml_str(&doc.to_toml_string()).unwrap();
    assert_eq!(
        (
            back.tables[&qn("public", "t")].x,
            back.tables[&qn("public", "t")].y
        ),
        (limits::COORD_MAX, limits::COORD_MIN)
    );
}

#[test]
fn one_megabyte_name_is_rejected() {
    let name = "n".repeat(1024 * 1024);
    let text = format!("{HEADER}\n[tables.\"public\".\"{name}\"]\nx = 0\ny = 0\n");
    let err = DiagramDoc::from_toml_str(&text).unwrap_err();
    assert!(matches!(err, Error::StringTooLong { .. }), "{err}");
    assert!(err.to_string().len() < 300, "error must not echo the name");

    let mut snap = sample_snapshot();
    let mut t = Table::new(qn("public", &name));
    t.columns.push(Column::new("id", "int"));
    snap.schema.insert_table(t);
    let json = snap.to_json_string();
    let err = Snapshot::from_json_str(&json).unwrap_err();
    assert!(matches!(err, Error::StringTooLong { .. }), "{err}");

    // Saving refuses too, so we never write a file we cannot read back.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.toml");
    let mut doc = sample_doc();
    doc.tables
        .insert(qn("public", &name), TableLayout::at(0, 0));
    assert!(matches!(
        save_diagram(&path, &doc),
        Err(Error::StringTooLong { .. })
    ));
    assert!(!path.exists());
}

#[test]
fn long_note_text_is_rejected() {
    let text = "a".repeat(limits::MAX_TEXT_BYTES + 1);
    let toml = format!("{HEADER}\n[notes.\"n\"]\nx = 0\ny = 0\nw = 1\nh = 1\ntext = \"{text}\"\n");
    assert!(matches!(
        DiagramDoc::from_toml_str(&toml),
        Err(Error::StringTooLong { .. })
    ));
}

#[test]
fn too_many_tables_is_rejected() {
    let mut text = String::from(HEADER);
    for i in 0..=limits::MAX_TABLES {
        text.push_str(&format!("[tables.s.t{i}]\nx = 0\ny = 0\n"));
    }
    assert!(matches!(
        DiagramDoc::from_toml_str(&text),
        Err(Error::TooMany { .. })
    ));
}

#[test]
fn invalid_color_and_empty_ids_are_rejected() {
    let text = format!("{HEADER}\n[tables.\"\".\"t\"]\nx = 0\ny = 0\ncolor = \"red\"\n");
    assert!(matches!(
        DiagramDoc::from_toml_str(&text),
        Err(Error::Invalid(_))
    ));
    let text = format!("{HEADER}\n[areas.\"\"]\nx = 0\ny = 0\nw = 1\nh = 1\n");
    assert!(matches!(
        DiagramDoc::from_toml_str(&text),
        Err(Error::Invalid(_))
    ));
    assert!(limits::is_valid_color("#abc"));
    assert!(limits::is_valid_color("#AABBCCDD"));
    assert!(!limits::is_valid_color("#abcde"));
    assert!(!limits::is_valid_color("abc"));
}

#[test]
fn non_utf8_and_garbage_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.toml");
    std::fs::write(&path, [0xff, 0xfe, 0x00, 0x41]).unwrap();
    assert!(matches!(load_diagram(&path), Err(Error::NotUtf8)));
    assert!(DiagramDoc::from_toml_str("=== not toml").is_err());
    assert!(Snapshot::from_json_str("not json").is_err());
    assert!(Snapshot::from_json_str("").is_err());
    assert!(DiagramDoc::from_toml_str("").is_err());
}

#[test]
fn missing_file_is_an_io_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        load_diagram(&dir.path().join("nope.toml")),
        Err(Error::Io { .. })
    ));
}

#[test]
fn mismatched_table_key_is_rejected_on_save() {
    let mut snap = sample_snapshot();
    let t = Table::new(qn("public", "real"));
    snap.schema.tables.insert(qn("public", "other"), t);
    assert!(matches!(
        limits::check_snapshot(&snap),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn duplicate_tables_in_json_are_rejected() {
    let snap = sample_snapshot();
    let mut value: serde_json::Value = serde_json::from_str(&snap.to_json_string()).unwrap();
    let tables = value["schema"]["tables"].as_array_mut().unwrap();
    let first = tables[0].clone();
    tables.push(first);
    let err = Snapshot::from_json_str(&value.to_string()).unwrap_err();
    assert!(err.to_string().contains("duplicate table"), "{err}");
}

// ---- lint settings and suppressions (schema-lint plan U2) ------------------

#[test]
fn too_many_suppressions_on_a_table_are_rejected() {
    let mut text = format!("{HEADER}\n[tables.\"public\".\"t\"]\nx = 0\ny = 0\n");
    for i in 0..=limits::MAX_SUPPRESSIONS_PER_TABLE {
        text.push_str(&format!(
            "[[tables.\"public\".\"t\".suppress]]\nrule = \"r\"\nindex = \"i{i}\"\n"
        ));
    }
    assert!(matches!(
        DiagramDoc::from_toml_str(&text),
        Err(Error::TooMany { .. })
    ));

    let mut doc = sample_doc();
    let t = doc.tables.get_mut(&qn("public", "users")).unwrap();
    for i in 0..=limits::MAX_SUPPRESSIONS_PER_TABLE {
        t.suppress.insert(
            SuppressionKey::index("r", format!("i{i}")),
            Suppression::default(),
        );
    }
    assert!(matches!(
        limits::check_diagram(&doc),
        Err(Error::TooMany { .. })
    ));
}

#[test]
fn too_many_rule_switches_are_rejected() {
    let mut text = String::from(HEADER);
    for i in 0..=limits::MAX_LINT_RULES {
        text.push_str(&format!("[lint.rules.\"r{i}\"]\nenabled = false\n"));
    }
    assert!(matches!(
        DiagramDoc::from_toml_str(&text),
        Err(Error::TooMany { .. })
    ));
}

#[test]
fn long_suppression_reason_and_rule_id_are_rejected() {
    let reason = "a".repeat(limits::MAX_TEXT_BYTES + 1);
    let text = format!(
        "{HEADER}\n[tables.\"public\".\"t\"]\nx = 0\ny = 0\n\n\
         [[tables.\"public\".\"t\".suppress]]\nrule = \"r\"\nreason = \"{reason}\"\n"
    );
    let err = DiagramDoc::from_toml_str(&text).unwrap_err();
    assert!(matches!(err, Error::StringTooLong { .. }), "{err}");

    let rule = "r".repeat(limits::MAX_IDENT_BYTES + 1);
    let text = format!("{HEADER}\n[lint.rules.\"{rule}\"]\nenabled = false\n");
    let err = DiagramDoc::from_toml_str(&text).unwrap_err();
    assert!(matches!(err, Error::StringTooLong { .. }), "{err}");

    // Saving refuses too.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.toml");
    let mut doc = sample_doc();
    doc.tables
        .get_mut(&qn("public", "users"))
        .unwrap()
        .suppress
        .insert(SuppressionKey::table("r"), Suppression { reason });
    assert!(matches!(
        save_diagram(&path, &doc),
        Err(Error::StringTooLong { .. })
    ));
    assert!(!path.exists());
}

// ---- viewpoints (focus-views plan U2, KTD6) --------------------------------

#[test]
fn too_many_viewpoints_or_members_are_rejected() {
    let mut text = String::from(HEADER);
    for i in 0..=limits::MAX_VIEWPOINTS {
        text.push_str(&format!("[viewpoints.\"v{i}\"]\nname = \"V{i}\"\n"));
    }
    assert!(matches!(
        DiagramDoc::from_toml_str(&text),
        Err(Error::TooMany { .. })
    ));

    let mut text = format!("{HEADER}\n[viewpoints.\"v\"]\nname = \"V\"\n");
    for i in 0..=limits::MAX_VIEWPOINT_TABLES {
        text.push_str(&format!("[viewpoints.v.tables.s.t{i}]\nx = 0\ny = 0\n"));
    }
    assert!(matches!(
        DiagramDoc::from_toml_str(&text),
        Err(Error::TooMany { .. })
    ));

    // check_diagram, on save, too.
    let mut doc = sample_doc();
    for i in 0..=limits::MAX_VIEWPOINTS {
        doc.viewpoints
            .insert(format!("v{i}"), sh_model::Viewpoint::default());
    }
    assert!(matches!(
        limits::check_diagram(&doc),
        Err(Error::TooMany { .. })
    ));
    let mut doc = sample_doc();
    let mut v = sh_model::Viewpoint::default();
    for i in 0..=limits::MAX_VIEWPOINT_TABLES {
        v.tables.insert(
            qn("s", &format!("t{i}")),
            sh_model::ViewpointTable::at(0, 0),
        );
    }
    doc.viewpoints.insert("v".into(), v);
    assert!(matches!(
        limits::check_diagram(&doc),
        Err(Error::TooMany { .. })
    ));
}

#[test]
fn out_of_range_member_coordinates_are_clamped() {
    let text = format!(
        "{HEADER}\n[viewpoints.\"v\".tables.\"public\".\"t\"]\nx = 9223372036854775807\ny = -5000000\n"
    );
    let doc = DiagramDoc::from_toml_str(&text).unwrap();
    assert_eq!(
        doc.viewpoints["v"].tables[&qn("public", "t")],
        sh_model::ViewpointTable::at(limits::COORD_MAX, limits::COORD_MIN)
    );
    let mut doc = DiagramDoc::new("dbmate", None);
    doc.viewpoints.insert(
        "v".into(),
        sh_model::Viewpoint {
            name: "V".into(),
            tables: [(
                qn("public", "t"),
                sh_model::ViewpointTable::at(i32::MAX, i32::MIN),
            )]
            .into(),
        },
    );
    let back = DiagramDoc::from_toml_str(&doc.to_toml_string()).unwrap();
    assert_eq!(
        back.viewpoints["v"].tables[&qn("public", "t")],
        sh_model::ViewpointTable::at(limits::COORD_MAX, limits::COORD_MIN)
    );
}

#[test]
fn long_viewpoint_ids_names_and_member_names_are_rejected() {
    let long = "n".repeat(limits::MAX_IDENT_BYTES + 1);
    for body in [
        format!("[viewpoints.\"{long}\"]\nname = \"V\"\n"),
        format!("[viewpoints.\"v\"]\nname = \"{long}\"\n"),
        format!("[viewpoints.\"v\".tables.\"public\".\"{long}\"]\nx = 0\ny = 0\n"),
    ] {
        let err = DiagramDoc::from_toml_str(&format!("{HEADER}\n{body}")).unwrap_err();
        assert!(matches!(err, Error::StringTooLong { .. }), "{err}");
        assert!(err.to_string().len() < 300, "error must not echo the name");
    }
}
