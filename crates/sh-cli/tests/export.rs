//! `schemahouse-cli export` end to end (R13, R15, R16, R24, AE8): the bytes
//! equal `sh-pipeline`'s committed-view export (the app's), and no
//! SchemaHouse file is ever written.

mod common;

use common::*;
use sh_model::QualifiedName;
use sh_pipeline::{ExportFormat, ExportOptions, export_bytes};

/// What `sh-pipeline` exports for the committed files (the app's bytes
/// when its state equals them).
fn expected(p: &TempProject, format: ExportFormat, options: ExportOptions) -> Vec<u8> {
    let view = p.committed().view().expect("a committed view");
    let options = ExportOptions {
        version: env!("CARGO_PKG_VERSION").into(),
        ..options
    };
    export_bytes(&view.input(), format, &options).expect("export")
}

fn export(p: &TempProject, format: &str, out: &std::path::Path, extra: &[&str]) -> Run {
    let folder = p.migrations();
    let mut args = vec![
        "export",
        path_str(&folder),
        "--format",
        format,
        "--output",
        path_str(out),
    ];
    args.extend_from_slice(extra);
    p.cli(&args)
}

#[test]
fn html_is_byte_identical_to_the_pipeline_committed_view_export() {
    let p = TempProject::built("dbmate-sqlite");
    let before = p.files();
    let out = p.tmp.path().join("viewer.html");
    let r = export(&p, "html", &out, &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.stdout.starts_with("exported:"), "{r:?}");
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(
        bytes,
        expected(&p, ExportFormat::Html, ExportOptions::default())
    );
    assert_eq!(p.files(), before, "no SchemaHouse file changed");

    // Repeated exports give identical bytes.
    let again = p.tmp.path().join("again.html");
    assert_eq!(export(&p, "html", &again, &[]).code, 0);
    assert_eq!(std::fs::read(&again).unwrap(), bytes);
}

#[test]
fn every_format_with_its_options_equals_the_pipeline_bytes() {
    let p = TempProject::built("dbmate-sqlite");
    let dark_x2_transparent = ExportOptions {
        theme: sh_export::Theme::Dark,
        scale: sh_export::PngScale::X2,
        transparent: true,
        ..ExportOptions::default()
    };
    let cases: [(&str, ExportFormat, &[&str], ExportOptions); 6] = [
        ("svg", ExportFormat::Svg, &[], ExportOptions::default()),
        (
            "svg",
            ExportFormat::Svg,
            &["--theme", "dark"],
            ExportOptions {
                theme: sh_export::Theme::Dark,
                ..ExportOptions::default()
            },
        ),
        ("png", ExportFormat::Png, &[], ExportOptions::default()),
        (
            "png",
            ExportFormat::Png,
            &["--theme", "dark", "--scale", "2", "--transparent"],
            dark_x2_transparent,
        ),
        ("dbml", ExportFormat::Dbml, &[], ExportOptions::default()),
        ("sql", ExportFormat::Sql, &[], ExportOptions::default()),
    ];
    for (i, (name, format, extra, options)) in cases.into_iter().enumerate() {
        let out = p.tmp.path().join(format!("out{i}.{name}"));
        let r = export(&p, name, &out, extra);
        assert_eq!(r.code, 0, "{name} {extra:?}: {r:?}");
        assert_eq!(
            std::fs::read(&out).unwrap(),
            expected(&p, format, options),
            "{name} {extra:?}"
        );
    }
}

#[test]
fn ae8_a_stale_snapshot_and_an_unplaced_table_export_without_touching_the_toml() {
    let p = TempProject::built("dbmate-sqlite");
    let authors = QualifiedName::unqualified("authors");
    let mut doc = p.diagram();
    assert!(doc.tables.remove(&authors).is_some());
    p.write_diagram(&doc);
    p.add_migration(
        "20240301090000_one.sql",
        "CREATE TABLE one (id INTEGER PRIMARY KEY);",
    );
    p.add_migration(
        "20240301090100_two.sql",
        "CREATE TABLE two (id INTEGER PRIMARY KEY);",
    );
    let before = p.files();
    let out = p.tmp.path().join("viewer.html");
    let r = export(&p, "html", &out, &[]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(
        r.stdout.contains("2 migrations"),
        "the stale warning: {r:?}"
    );
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(
        bytes,
        expected(&p, ExportFormat::Html, ExportOptions::default())
    );
    let view = p.committed().view().unwrap();
    assert!(view.doc.tables.contains_key(&authors), "placed in memory");
    assert_eq!(view.meta.build.stale_count, 2);
    assert_eq!(p.files(), before, "schemahouse.toml unchanged");
}

#[test]
fn an_output_that_is_a_schemahouse_file_is_refused_and_nothing_changes() {
    let p = TempProject::built("dbmate-sqlite");
    let before = p.files();
    let dotted = p
        .migrations()
        .join("db")
        .join("..")
        .join("schemahouse.dbml");
    for (format, target) in [
        ("dbml", p.diagram_path()),
        ("svg", p.snapshot_path()),
        ("dbml", p.mirror_path()),
        ("dbml", dotted),
        ("dbml", p.tmp.path().join("other.schemahouse.toml")),
    ] {
        let r = export(&p, format, &target, &[]);
        assert_eq!(r.code, 2, "{target:?}: {r:?}");
        assert!(r.stderr.contains("SchemaHouse file"), "{r:?}");
    }
    assert_eq!(p.files(), before);
    assert!(!p.tmp.path().join("other.schemahouse.toml").exists());
}

#[test]
fn an_unwritable_output_exits_4() {
    let p = TempProject::built("dbmate-sqlite");
    let out = p.tmp.path().join("missing-dir").join("viewer.svg");
    let r = export(&p, "svg", &out, &[]);
    assert_eq!(r.code, 4, "{r:?}");
    assert!(!out.exists());
}

#[test]
fn a_project_without_a_snapshot_has_nothing_to_export() {
    let p = TempProject::created("dbmate-sqlite", None);
    let out = p.tmp.path().join("viewer.html");
    let r = export(&p, "html", &out, &[]);
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.stderr.contains("build the diagram first"), "{r:?}");
    assert!(!out.exists());
}

#[test]
fn a_missing_or_bad_format_or_output_is_a_usage_error() {
    let p = TempProject::built("dbmate-sqlite");
    let folder = path_str(&p.migrations()).to_string();
    for args in [
        vec!["export", folder.as_str(), "--format", "html"],
        vec!["export", folder.as_str(), "--output", "x.html"],
        vec![
            "export",
            folder.as_str(),
            "--format",
            "pdf",
            "--output",
            "x.pdf",
        ],
        vec![
            "export",
            folder.as_str(),
            "--format",
            "png",
            "--output",
            "x.png",
            "--scale",
            "3",
        ],
    ] {
        let r = p.cli(&args);
        assert_eq!(r.code, 2, "{args:?}: {r:?}");
    }
}
