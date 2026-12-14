//! Export dispatch and the committed view (KTD7): one function turns a
//! schema, a document and options into the bytes of every format, and the
//! committed view builds those inputs from the committed files without
//! writing anything (R13, R15, R16, R24, AE8).

mod common;

use common::*;
use sh_export::{BuildInfo, PngOptions, PngScale, SvgOptions, Theme, ViewerMeta};
use sh_model::{Column, DiagramDoc, Dialect, QualifiedName, SchemaModel, Table, TableLayout};
use sh_pipeline::{
    CommittedStatus, DBML_FALLBACK_DIALECT, ExportFailure, ExportFormat, ExportInput,
    ExportOptions, ReadStatus, StatusClass, build_info, export_bytes, layout_metrics, read_status,
};
use sh_sources::default_registry;

fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn schema() -> SchemaModel {
    let mut s = SchemaModel::new();
    for n in ["alpha_table", "beta_table"] {
        let mut t = Table::new(qn(n));
        t.columns.push(Column::new("id", "integer"));
        s.insert_table(t);
    }
    s
}

fn doc(dialect: Option<Dialect>) -> DiagramDoc {
    let mut d = DiagramDoc::new("plain-sql", dialect);
    d.tables.insert(qn("alpha_table"), TableLayout::at(0, 0));
    d.tables.insert(qn("beta_table"), TableLayout::at(400, 0));
    d.tables.get_mut(&qn("alpha_table")).unwrap().color = Some("#3498db".into());
    d
}

fn bytes(input: &ExportInput, format: ExportFormat, opts: &ExportOptions) -> Vec<u8> {
    export_bytes(input, format, opts).unwrap()
}

/// What the app's Export dialog wrote before the dispatch moved into the
/// pipeline (the match in `src/app/export_dialog.rs`).
#[test]
fn every_format_equals_the_app_dialog_output_before_the_move() {
    let schema = schema();
    let doc = doc(Some(Dialect::PostgreSql));
    let input = ExportInput {
        schema: &schema,
        doc: &doc,
        title: "shop",
        dialect: Some(Dialect::MySql),
        build: None,
    };
    for theme in [Theme::Light, Theme::Dark] {
        let opts = ExportOptions {
            theme,
            ..ExportOptions::default()
        };
        let svg_opts = SvgOptions {
            theme,
            ..SvgOptions::default()
        };
        let expected = sh_export::export_svg(&schema, &doc, &svg_opts);
        assert_eq!(bytes(&input, ExportFormat::Svg, &opts), expected.as_bytes());

        let unfilled = sh_export::export_svg(&schema, &doc, &svg_opts);
        for scale in PngScale::ALL {
            for transparent in [false, true] {
                let opts = ExportOptions {
                    theme,
                    scale,
                    transparent,
                    ..ExportOptions::default()
                };
                let expected = sh_export::export_png(
                    &unfilled,
                    &PngOptions {
                        scale,
                        background: (!transparent).then(|| theme.background()),
                    },
                )
                .unwrap();
                assert_eq!(
                    bytes(&input, ExportFormat::Png, &opts),
                    expected,
                    "{theme:?} {scale:?} transparent={transparent}"
                );
            }
        }
    }

    let opts = ExportOptions::default();
    // SQL: the document's dialect.
    assert_eq!(
        bytes(&input, ExportFormat::Sql, &opts),
        sh_export::export_sql(&schema, Dialect::PostgreSql).as_bytes()
    );
    // DBML: the status dialect, with the colours and the title.
    let dbml = bytes(&input, ExportFormat::Dbml, &opts);
    assert_eq!(
        dbml,
        sh_dbml::emit(&schema, Dialect::MySql, Some(&doc), Some("shop")).as_bytes()
    );
    assert!(String::from_utf8(dbml).unwrap().contains("#3498db"));
}

#[test]
fn a_selection_draws_only_the_selected_tables() {
    let schema = schema();
    let doc = doc(Some(Dialect::PostgreSql));
    let input = ExportInput {
        schema: &schema,
        doc: &doc,
        title: "shop",
        dialect: None,
        build: None,
    };
    let opts = ExportOptions {
        selection: Some([qn("beta_table")].into()),
        ..ExportOptions::default()
    };
    let svg = String::from_utf8(bytes(&input, ExportFormat::Svg, &opts)).unwrap();
    assert!(svg.contains("beta_table") && !svg.contains("alpha_table"));
}

#[test]
fn dbml_without_a_dialect_uses_postgresql_and_sql_without_one_fails() {
    let schema = schema();
    let doc = doc(None);
    let input = ExportInput {
        schema: &schema,
        doc: &doc,
        title: "shop",
        dialect: None,
        build: None,
    };
    let opts = ExportOptions::default();
    assert_eq!(DBML_FALLBACK_DIALECT, Dialect::PostgreSql);
    assert_eq!(
        bytes(&input, ExportFormat::Dbml, &opts),
        sh_dbml::emit(&schema, Dialect::PostgreSql, Some(&doc), Some("shop")).as_bytes()
    );
    let err = export_bytes(&input, ExportFormat::Sql, &opts).unwrap_err();
    assert!(matches!(err, ExportFailure::NoDialect), "{err:?}");
    assert_eq!(err.to_string(), "the project has no dialect yet");
}

#[test]
fn an_oversized_png_fails_with_too_large() {
    let schema = schema();
    let mut doc = doc(Some(Dialect::PostgreSql));
    doc.tables.get_mut(&qn("beta_table")).unwrap().x = 1_000_000;
    let input = ExportInput {
        schema: &schema,
        doc: &doc,
        title: "shop",
        dialect: None,
        build: None,
    };
    let err = export_bytes(&input, ExportFormat::Png, &ExportOptions::default()).unwrap_err();
    assert!(
        matches!(
            err,
            ExportFailure::Png(sh_export::ExportError::TooLarge { .. })
        ),
        "{err:?}"
    );
}

#[test]
fn two_exports_of_the_same_inputs_are_byte_identical() {
    let schema = schema();
    let doc = doc(Some(Dialect::PostgreSql));
    let input = ExportInput {
        schema: &schema,
        doc: &doc,
        title: "shop",
        dialect: None,
        build: None,
    };
    let opts = ExportOptions {
        theme: Theme::Dark,
        scale: PngScale::X2,
        ..ExportOptions::default()
    };
    for format in [
        ExportFormat::Svg,
        ExportFormat::Png,
        ExportFormat::Sql,
        ExportFormat::Dbml,
        ExportFormat::Html,
    ] {
        assert_eq!(
            bytes(&input, format, &opts),
            bytes(&input, format, &opts),
            "{format:?}"
        );
    }
}

#[test]
fn formats_name_their_extensions() {
    let ext: Vec<_> = [
        ExportFormat::Svg,
        ExportFormat::Png,
        ExportFormat::Sql,
        ExportFormat::Dbml,
        ExportFormat::Html,
    ]
    .map(ExportFormat::extension)
    .into();
    assert_eq!(ext, ["svg", "png", "sql", "dbml", "html"]);
}

// ---- The committed view ----

fn status_of(p: &TempProject) -> CommittedStatus {
    match read_status(&p.migrations(), &default_registry(), &p.options()).unwrap() {
        ReadStatus::Opened(s) => *s,
        other => panic!("expected an opened project, got {other:?}"),
    }
}

fn built() -> TempProject {
    let p = TempProject::fixture("dbmate-sqlite");
    p.first_build();
    p
}

#[test]
fn ae8_a_table_missing_from_the_layout_is_exported_and_nothing_is_written() {
    let p = built();
    let authors = QualifiedName::new("", "authors");
    let mut doc = p.diagram();
    assert!(doc.tables.remove(&authors).is_some());
    p.write_diagram(&doc);
    let before = p.files();

    let s = status_of(&p);
    let view = s.view().expect("a committed view");
    assert!(view.doc.tables.contains_key(&authors));
    assert_eq!(view.doc, s.render().unwrap());
    let svg = export_bytes(&view.input(), ExportFormat::Svg, &ExportOptions::default()).unwrap();
    let svg = String::from_utf8(svg).unwrap();
    assert!(svg.contains(">authors<"), "the missing table is drawn");
    let dbml = export_bytes(&view.input(), ExportFormat::Dbml, &ExportOptions::default()).unwrap();
    assert!(String::from_utf8(dbml).unwrap().contains("Table authors"));

    assert_eq!(p.files(), before, "exporting wrote a file");
    assert_eq!(p.diagram(), doc, "the toml still lacks the table");
}

#[test]
fn the_view_carries_the_committed_metadata() {
    let p = built();
    let s = status_of(&p);
    let view = s.view().unwrap();
    let m = &view.meta;
    assert_eq!(m.title, "migrations", "the project folder's name");
    assert_eq!(m.dialect, Some(Dialect::Sqlite));
    assert_eq!(m.build.last_unit.as_deref(), Some("20240301080400"));
    assert!(!m.build.executed, "the fixture's first build is parse-only");
    assert!(!m.build.stale);
    assert_eq!(m.build.stale_count, 0);
    assert!(!m.build.history_rewritten);
    let input = view.input();
    assert_eq!(input.title, "migrations");
    assert_eq!(input.dialect, Some(Dialect::Sqlite));
    assert_eq!(view.schema, s.status.snapshot.as_ref().unwrap().schema);
}

#[test]
fn a_view_two_migrations_behind_reports_two_and_the_last_included_unit() {
    let p = built();
    p.add_migration(
        "20240301080500_create_audit_log.sql",
        "CREATE TABLE audit_log (id INTEGER PRIMARY KEY);",
    );
    p.add_migration(
        "20240301080600_create_events.sql",
        "CREATE TABLE events (id INTEGER PRIMARY KEY);",
    );
    let view = status_of(&p).view().unwrap();
    assert!(view.meta.build.stale);
    assert_eq!(view.meta.build.stale_count, 2);
    assert!(!view.meta.build.history_rewritten);
    assert_eq!(view.meta.build.last_unit.as_deref(), Some("20240301080400"));
    // The new migrations are not in the exported schema.
    assert!(
        view.schema
            .table(&QualifiedName::new("", "audit_log"))
            .is_none()
    );
}

#[test]
fn a_rewritten_history_is_flagged() {
    let p = built();
    let first = p.migrations().join("20240301080000_create_authors.sql");
    let text = std::fs::read_to_string(&first).unwrap();
    std::fs::write(
        &first,
        text.replace("-- migrate:up\n", "-- migrate:up\nSELECT 1;\n"),
    )
    .unwrap();
    let view = status_of(&p).view().unwrap();
    assert!(view.meta.build.stale && view.meta.build.history_rewritten);
    assert_eq!(view.meta.build.stale_count, 0);
}

#[test]
fn a_toml_without_a_snapshot_is_refused_naming_the_snapshot() {
    let p = built();
    std::fs::remove_file(p.snapshot_path()).unwrap();
    let before = p.files();
    let err = status_of(&p).view().unwrap_err();
    assert_eq!(err.0, StatusClass::NoSnapshot);
    let msg = err.to_string();
    assert!(msg.contains("schemahouse.snapshot.json"), "{msg}");
    assert_eq!(p.files(), before);
}

#[test]
fn conflicted_unreadable_and_missing_tomls_are_refused() {
    let p = built();
    let toml = std::fs::read_to_string(p.diagram_path()).unwrap();
    std::fs::write(
        p.diagram_path(),
        format!("<<<<<<< HEAD\n{toml}=======\n{toml}>>>>>>> other\n"),
    )
    .unwrap();
    let before = p.files();
    let err = status_of(&p).view().unwrap_err();
    assert!(
        matches!(err.0, StatusClass::Conflicted { .. }),
        "{:?}",
        err.0
    );
    assert!(err.to_string().contains("conflict"), "{err}");
    assert_eq!(p.files(), before, "no conflict backup");

    std::fs::write(p.diagram_path(), "this is [not toml").unwrap();
    let err = status_of(&p).view().unwrap_err();
    assert!(
        matches!(err.0, StatusClass::Unreadable { .. }),
        "{:?}",
        err.0
    );

    std::fs::remove_file(p.diagram_path()).unwrap();
    let err = status_of(&p).view().unwrap_err();
    assert_eq!(err.0, StatusClass::NoDiagram);
    assert!(err.to_string().contains("SchemaHouse app"), "{err}");
}

// ---- HTML (R14, R15) ----

/// HTML is the viewer of the whole diagram: `export_html` with the input's
/// title, dialect and build information and the options' version. The
/// theme and selection do not apply (the viewer follows the system theme).
#[test]
fn html_is_the_viewer_with_the_header_metadata() {
    let schema = schema();
    let doc = doc(Some(Dialect::PostgreSql));
    let build = BuildInfo {
        last_unit: Some("20240301080400".into()),
        executed: true,
        stale: true,
        stale_count: 2,
        history_rewritten: false,
    };
    let input = ExportInput {
        schema: &schema,
        doc: &doc,
        title: "shop",
        dialect: Some(Dialect::MySql),
        build: Some(build.clone()),
    };
    let opts = ExportOptions {
        version: "9.8.7".into(),
        ..ExportOptions::default()
    };
    let meta = ViewerMeta {
        title: "shop".into(),
        dialect: Some(Dialect::MySql),
        version: "9.8.7".into(),
        build: Some(build),
    };
    let expected = sh_export::export_html_with_metrics(&schema, &doc, &meta, layout_metrics());
    let html = bytes(&input, ExportFormat::Html, &opts);
    assert!(html == expected.into_bytes(), "HTML is export_html");

    let themed = ExportOptions {
        theme: Theme::Dark,
        scale: PngScale::X4,
        transparent: true,
        selection: Some([qn("alpha_table")].into()),
        ..opts.clone()
    };
    assert!(
        bytes(&input, ExportFormat::Html, &themed) == html,
        "theme, scale and selection do not change the viewer"
    );
}

/// A DBML document or pasted SQL has no build information: the header
/// shows only the title and dialect.
#[test]
fn html_without_build_information_shows_only_title_and_dialect() {
    let schema = schema();
    let doc = doc(Some(Dialect::PostgreSql));
    let input = ExportInput {
        schema: &schema,
        doc: &doc,
        title: "shop",
        dialect: Some(Dialect::PostgreSql),
        build: None,
    };
    let html =
        String::from_utf8(bytes(&input, ExportFormat::Html, &ExportOptions::default())).unwrap();
    assert!(html.contains("\"build\":null"), "no build in the data");
    assert!(!html.contains("Last migration"));
    assert!(html.contains("PostgreSQL"));
}

/// The committed view carries its build information into the viewer
/// (R24), and the app's mapping of an opened project's status
/// ([`build_info`]) gives the same values, so app and CLI headers match.
#[test]
fn the_committed_view_feeds_the_viewer_header() {
    let p = built();
    p.add_migration(
        "20240301080500_create_audit_log.sql",
        "CREATE TABLE audit_log (id INTEGER PRIMARY KEY);",
    );
    p.add_migration(
        "20240301080600_create_events.sql",
        "CREATE TABLE events (id INTEGER PRIMARY KEY);",
    );
    let s = status_of(&p);
    let view = s.view().unwrap();
    let expected = BuildInfo {
        last_unit: Some("20240301080400".into()),
        executed: false,
        stale: true,
        stale_count: 2,
        history_rewritten: false,
    };
    assert_eq!(view.input().build, Some(expected.clone()));
    assert_eq!(view.meta.build, expected);
    assert_eq!(build_info(&s.project, &s.status), expected);
    let html = String::from_utf8(
        export_bytes(&view.input(), ExportFormat::Html, &ExportOptions::default()).unwrap(),
    )
    .unwrap();
    assert!(html.contains("2 migrations not included"), "stale warning");
    assert!(html.contains("20240301080400"), "last migration");
}

/// An opened project without a snapshot, or in sync, maps like the view.
#[test]
fn build_info_of_an_in_sync_project_and_of_one_without_a_snapshot() {
    let p = built();
    let s = status_of(&p);
    assert_eq!(
        build_info(&s.project, &s.status),
        s.view().unwrap().meta.build
    );
    std::fs::remove_file(p.snapshot_path()).unwrap();
    let s = status_of(&p);
    assert_eq!(
        build_info(&s.project, &s.status),
        BuildInfo {
            stale: true,
            ..BuildInfo::default()
        }
    );
}
