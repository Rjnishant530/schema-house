//! U11 drift detection: AE2 (in sync, also after a CRLF checkout), new
//! migrations (incl. out of order), history rewritten (edited / removed),
//! and the pure `detect_drift` rules. U2: a changed context-file
//! fingerprint (KTD14) needs a rebuild.

mod common;

use common::*;
use sh_model::{BuiltFrom, GridPlacer};
use sh_project::testing::FakeEngine;
use sh_project::{
    BuildMode, BuildNeed, CancelToken, Drift, OpenOutcome, OpenedProject, ParseOnlyPolicy,
    ProjectState, TrustPrefs, build, detect_drift, detect_drift_with_context, open_with,
};
use sh_sources::MigrationUnit;

fn schema() -> sh_model::SchemaModel {
    schema_of(vec![table("public", "users", &["id"])])
}

/// The fixture built and saved with a trusted folder; returns the prefs.
fn built(p: &TempProject) -> TrustPrefs {
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    prefs.trust_folder(o.project.key());
    let mut status = o.status;
    status.reclassify(&o.project, &prefs);
    let result = fake_build(&o.project, &status, &prefs, schema());
    o.project
        .save_first_build(
            None,
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    prefs
}

#[test]
fn ae2_matching_fingerprints_open_in_sync_without_trust_or_build() {
    let p = TempProject::fixture("dbmate-postgres");
    built(&p);
    // A teammate who never opened the folder: no trust needed to view.
    let o = p.open(&TrustPrefs::new());
    assert_eq!(o.status.state, ProjectState::InSync);
    assert_eq!(o.status.drift, Some(Drift::InSync));
    assert!(o.status.snapshot.is_some() && o.status.doc.is_some());
    assert_eq!(o.status.state.build_need(), None);
}

#[test]
fn ae2_crlf_checkout_of_the_same_files_is_in_sync() {
    let p = TempProject::fixture("dbmate-postgres");
    built(&p);
    // Windows checkout with core.autocrlf=true: migrations and both
    // SchemaHouse files get CRLF line endings.
    to_crlf(&p.migrations());
    let sample = std::fs::read(p.migrations().join("20240105090100_create_users.sql")).unwrap();
    assert!(
        sample.windows(2).any(|w| w == b"\r\n"),
        "copy really is CRLF"
    );
    assert!(
        std::fs::read(p.migrations().join("schemahouse.toml"))
            .unwrap()
            .windows(2)
            .any(|w| w == b"\r\n")
    );

    let o = p.open(&TrustPrefs::new());
    assert_eq!(o.status.state, ProjectState::InSync, "{:?}", o.status.drift);
}

#[test]
fn adding_one_file_reports_new_migrations_listing_it() {
    let p = TempProject::fixture("dbmate-postgres");
    let prefs = built(&p);
    let path = p.add_migration(
        "20240301000000_add_audit.sql",
        "CREATE TABLE audit (id int);",
    );
    let o = p.open(&prefs);
    let ProjectState::NewMigrations(n) = &o.status.state else {
        panic!("{:?}", o.status.state)
    };
    assert_eq!(n.added.len(), 1);
    assert_eq!(n.added[0].id, "20240301000000");
    assert_eq!(n.added[0].file_name(), "20240301000000_add_audit.sql");
    assert_eq!(n.added[0].file.file_name(), path.file_name());
    assert!(!n.is_out_of_order());
}

#[test]
fn editing_an_applied_unit_reports_history_rewritten_naming_the_file() {
    let p = TempProject::fixture("dbmate-postgres");
    let prefs = built(&p);
    let file = p.migrations().join("20240105090200_create_audit_log.sql");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        text.replacen("-- migrate:up\n", "-- migrate:up\n-- edited\n", 1),
    )
    .unwrap();
    let o = p.open(&prefs);
    let ProjectState::HistoryRewritten(h) = &o.status.state else {
        panic!("{:?}", o.status.state)
    };
    assert_eq!(h.edited.len(), 1);
    assert_eq!(
        h.edited[0].file_name(),
        "20240105090200_create_audit_log.sql"
    );
    assert!(h.removed.is_empty());
}

#[test]
fn editing_only_a_down_section_stays_in_sync() {
    let p = TempProject::fixture("dbmate-postgres");
    let prefs = built(&p);
    let file = p.migrations().join("20240105090100_create_users.sql");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{text}\n-- a comment in the down section\n")).unwrap();
    assert_eq!(p.open(&prefs).status.state, ProjectState::InSync);
}

#[test]
fn deleting_an_applied_unit_reports_history_rewritten() {
    let p = TempProject::fixture("dbmate-postgres");
    let prefs = built(&p);
    std::fs::remove_file(p.migrations().join("20240105090400_create_shipments.sql")).unwrap();
    let o = p.open(&prefs);
    let ProjectState::HistoryRewritten(h) = &o.status.state else {
        panic!("{:?}", o.status.state)
    };
    assert_eq!(h.removed, vec!["20240105090400".to_string()]);
}

#[test]
fn a_new_file_sorting_before_applied_ones_is_new_with_the_out_of_order_note() {
    let p = TempProject::fixture("dbmate-postgres");
    let prefs = built(&p);
    p.add_migration(
        "20240105090250_from_a_branch.sql",
        "CREATE TABLE b (id int);",
    );
    p.add_migration("20240401000000_latest.sql", "CREATE TABLE c (id int);");
    let o = p.open(&prefs);
    let ProjectState::NewMigrations(n) = &o.status.state else {
        panic!("{:?}", o.status.state)
    };
    let ids: Vec<_> = n.added.iter().map(|u| u.id.as_str()).collect();
    assert_eq!(ids, ["20240105090250", "20240401000000"]);
    assert!(n.is_out_of_order());
    let late: Vec<_> = n.out_of_order.iter().map(|u| u.id.as_str()).collect();
    assert_eq!(late, ["20240105090250"]);
    assert_eq!(
        o.status.state.build_need(),
        Some(BuildNeed::NewMigrations(n.clone()))
    );
}

fn unit(id: &str, sql: &str) -> MigrationUnit {
    MigrationUnit::new(id, id, format!("{id}.sql"), sql, true)
}

fn applied(units: &[MigrationUnit]) -> Vec<BuiltFrom> {
    units
        .iter()
        .map(|u| BuiltFrom {
            unit_id: u.id.clone(),
            fingerprint: u.fingerprint.clone(),
        })
        .collect()
}

#[test]
fn detect_drift_rules() {
    let a = unit("1", "CREATE TABLE a();");
    let b = unit("2", "CREATE TABLE b();");
    let c = unit("3", "CREATE TABLE c();");
    let built = applied(&[a.clone(), b.clone()]);

    assert_eq!(detect_drift(&built, &[a.clone(), b.clone()]), Drift::InSync);
    // CRLF + BOM copies fingerprint the same.
    let a_crlf = unit("1", "\u{feff}CREATE TABLE a();\r\n");
    let a_lf = unit("1", "CREATE TABLE a();\n");
    assert_eq!(
        detect_drift(&applied(std::slice::from_ref(&a_lf)), &[a_crlf]),
        Drift::InSync
    );

    let Drift::NewMigrations(n) = detect_drift(&built, &[a.clone(), b.clone(), c.clone()]) else {
        panic!()
    };
    assert_eq!(n.added.len(), 1);
    assert!(!n.is_out_of_order());

    // Edited and removed at once, plus an addition.
    let b2 = unit("2", "CREATE TABLE b(x int);");
    let Drift::HistoryRewritten(h) =
        detect_drift(&applied(&[a.clone(), b, c]), &[b2, unit("4", "")])
    else {
        panic!()
    };
    assert_eq!(h.edited.len(), 1);
    assert_eq!(h.removed, vec!["1".to_string(), "3".to_string()]);
    assert_eq!(h.added.len(), 1);

    // No migrations left at all.
    assert!(matches!(
        detect_drift(&built, &[]),
        Drift::HistoryRewritten(_)
    ));
}

// ------------------------------------------------------------ U2 context files (KTD14)

#[test]
fn detect_drift_with_context_rules() {
    let a = unit("1", "CREATE TABLE a();");
    let b = unit("2", "CREATE TABLE b();");
    let built = applied(std::slice::from_ref(&a));
    let both = [a.clone(), b.clone()];

    // Same (or no) context: exactly detect_drift.
    for ctx in [None, Some("x")] {
        assert_eq!(
            detect_drift_with_context(&built, std::slice::from_ref(&a), ctx, ctx),
            Drift::InSync
        );
        assert_eq!(
            detect_drift_with_context(&built, &both, ctx, ctx),
            detect_drift(&built, &both)
        );
    }
    // A different context with unchanged units: needs rebuild, carrying
    // any additions along.
    let Drift::NeedsRebuild(n) =
        detect_drift_with_context(&built, std::slice::from_ref(&a), Some("x"), Some("y"))
    else {
        panic!()
    };
    assert!(n.context_changed);
    assert!(n.added.is_empty());
    let Drift::NeedsRebuild(n) = detect_drift_with_context(&built, &both, None, Some("y")) else {
        panic!()
    };
    assert_eq!(n.added.len(), 1);
    // History rewritten still wins.
    let a2 = unit("1", "CREATE TABLE a(x int);");
    assert!(matches!(
        detect_drift_with_context(&built, &[a2], Some("x"), Some("y")),
        Drift::HistoryRewritten(_)
    ));
}

/// Plain SQL with one context file, `<repo>/tool.toml` (a stand-in for a
/// tool config such as Flyway's or Diesel's).
struct ContextSql;

const CONTEXT_FILE: &str = "tool.toml";

impl sh_sources::MigrationAdapter for ContextSql {
    fn id(&self) -> &'static str {
        "ctx-sql"
    }
    fn display_name(&self) -> &'static str {
        "Plain SQL with a tool config"
    }
    fn detect(&self, folder: &sh_sources::SourceFolder) -> sh_sources::Confidence {
        sh_sources::PlainSqlAdapter.detect(folder)
    }
    fn units(
        &self,
        folder: &sh_sources::SourceFolder,
    ) -> Result<Vec<MigrationUnit>, sh_sources::AdapterError> {
        sh_sources::PlainSqlAdapter.units(folder)
    }
    fn dialect_hints(&self, folder: &sh_sources::SourceFolder) -> sh_sources::DialectHints {
        sh_sources::PlainSqlAdapter.dialect_hints(folder)
    }
    fn sidecar_location(&self, folder: &sh_sources::SourceFolder) -> sh_sources::SidecarLocation {
        sh_sources::PlainSqlAdapter.sidecar_location(folder)
    }
    fn is_migration_file(&self, path: &std::path::Path) -> bool {
        sh_sources::PlainSqlAdapter.is_migration_file(path)
    }
    fn schema_dump(
        &self,
        _folder: &sh_sources::SourceFolder,
    ) -> Result<Option<sh_sources::SchemaDump>, sh_sources::AdapterError> {
        Ok(None)
    }
    fn context_files(
        &self,
        folder: &sh_sources::SourceFolder,
    ) -> Result<Vec<std::path::PathBuf>, sh_sources::AdapterError> {
        Ok(vec![folder.bound().join(CONTEXT_FILE)])
    }
}

fn open_in(p: &TempProject, registry: &sh_sources::Registry, prefs: &TrustPrefs) -> OpenedProject {
    match open_with(&p.migrations(), registry, prefs, &p.options()).unwrap() {
        OpenOutcome::Opened(o) => *o,
        other => panic!("{other:?}"),
    }
}

/// Builds and saves `p` through `registry` with a trusted folder.
fn build_and_save(p: &TempProject, registry: &sh_sources::Registry) -> TrustPrefs {
    let mut prefs = TrustPrefs::new();
    let o = open_in(p, registry, &prefs);
    prefs.trust_folder(o.project.key());
    let doc = o.project.set_dialect(None, pg()).unwrap();
    let plan = o
        .project
        .plan_build(registry, Some(&doc), pg(), &prefs)
        .unwrap();
    let result = run(build(
        &plan.input,
        BuildMode::Auto,
        &FakeEngine::new(schema()),
        &CancelToken::new(),
        |_| {},
    ))
    .unwrap();
    o.project
        .save_first_build(
            Some(&doc),
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    prefs
}

#[test]
fn editing_a_context_file_needs_a_rebuild_and_reverting_it_is_in_sync() {
    let p = TempProject::with_files(&[
        (
            "db/migrations/001_users.sql",
            "CREATE TABLE users (id int);\n",
        ),
        (CONTEXT_FILE, "[placeholders]\nschema = \"app\"\n"),
    ]);
    let registry = sh_sources::Registry::new().with(ContextSql);
    let prefs = build_and_save(&p, &registry);
    assert!(p.snapshot_text().contains("\"context_fingerprint\""));

    let o = open_in(&p, &registry, &prefs);
    assert_eq!(o.status.state, ProjectState::InSync);
    let fingerprints: Vec<String> = o
        .status
        .units
        .iter()
        .map(|u| u.fingerprint.clone())
        .collect();

    let ctx = p.root().join(CONTEXT_FILE);
    std::fs::write(&ctx, "[placeholders]\nschema = \"other\"\n").unwrap();
    let o = open_in(&p, &registry, &prefs);
    let after: Vec<String> = o
        .status
        .units
        .iter()
        .map(|u| u.fingerprint.clone())
        .collect();
    assert_eq!(
        after, fingerprints,
        "unit fingerprints follow the migrations only"
    );
    let ProjectState::NeedsRebuild(n) = &o.status.state else {
        panic!("{:?}", o.status.state)
    };
    assert!(n.context_changed);
    assert_eq!(
        o.status.state.build_need(),
        Some(BuildNeed::NeedsRebuild(n.clone()))
    );
    // A fresh machine is asked for trust first, as for every build reason.
    let fresh = open_in(&p, &registry, &TrustPrefs::new());
    assert!(
        matches!(
            fresh.status.state,
            ProjectState::NeedsTrust {
                need: BuildNeed::NeedsRebuild(_)
            }
        ),
        "{:?}",
        fresh.status.state
    );

    std::fs::write(&ctx, "[placeholders]\nschema = \"app\"\n").unwrap();
    let o = open_in(&p, &registry, &prefs);
    assert_eq!(o.status.state, ProjectState::InSync);

    // Deleting the context file changes the fingerprint too.
    std::fs::remove_file(&ctx).unwrap();
    let o = open_in(&p, &registry, &prefs);
    assert!(matches!(o.status.state, ProjectState::NeedsRebuild(_)));
}

#[test]
fn plain_sql_snapshots_never_gain_a_context_fingerprint_and_stay_in_sync() {
    let p = TempProject::with_files(&[(
        "db/migrations/001_users.sql",
        "CREATE TABLE users (id int);\n",
    )]);
    let registry = registry();
    let prefs = build_and_save(&p, &registry);
    let text = p.snapshot_text();
    assert!(!text.contains("context_fingerprint"), "{text}");
    let o = open_in(&p, &registry, &prefs);
    assert_eq!(o.status.state, ProjectState::InSync);
    assert_eq!(o.status.drift, Some(Drift::InSync));
}

// ------------------------------------------------------------ U8 repeatables (KTD8)

fn repeatable(id: &str, sql: &str) -> MigrationUnit {
    unit(id, sql).with_repeatable(true)
}

#[test]
fn an_edited_repeatable_needs_a_rebuild_not_a_history_alarm() {
    let v1 = unit("V1", "CREATE TABLE a();");
    let r = repeatable("R__v", "CREATE VIEW v AS SELECT 1;");
    let built = applied(&[v1.clone(), r.clone()]);
    assert_eq!(
        detect_drift(&built, &[v1.clone(), r.clone()]),
        Drift::InSync
    );

    let r2 = repeatable("R__v", "CREATE VIEW v AS SELECT 2;");
    let v2 = unit("V2", "CREATE TABLE b();");
    let Drift::NeedsRebuild(n) = detect_drift(&built, &[v1.clone(), v2.clone(), r2.clone()]) else {
        panic!()
    };
    assert!(!n.context_changed);
    let edited: Vec<&str> = n.edited_repeatables.iter().map(|u| u.id.as_str()).collect();
    assert_eq!(edited, ["R__v"]);
    let added: Vec<&str> = n.added.iter().map(|u| u.id.as_str()).collect();
    assert_eq!(added, ["V2"]);

    // A versioned edit still wins, and lists the repeatable too.
    let v1b = unit("V1", "CREATE TABLE a(x int);");
    let Drift::HistoryRewritten(h) = detect_drift(&built, &[v1b, r2.clone()]) else {
        panic!()
    };
    let edited: Vec<&str> = h.edited.iter().map(|u| u.id.as_str()).collect();
    assert_eq!(edited, ["V1", "R__v"]);

    // With a changed context too, both reasons are kept.
    let Drift::NeedsRebuild(n) =
        detect_drift_with_context(&built, &[v1.clone(), r2], Some("x"), Some("y"))
    else {
        panic!()
    };
    assert!(n.context_changed);
    assert_eq!(n.edited_repeatables.len(), 1);

    // A repeatable missing from disk is history rewritten (its kind is not
    // recorded in built_from).
    assert!(matches!(
        detect_drift(&built, std::slice::from_ref(&v1)),
        Drift::HistoryRewritten(_)
    ));
}

#[test]
fn repeatables_never_make_an_addition_out_of_order() {
    let v1 = unit("V1", "CREATE TABLE a();");
    let r = repeatable("R__v", "CREATE VIEW v AS SELECT 1;");
    let built = applied(&[v1.clone(), r.clone()]);
    // A new versioned unit sorts before the applied repeatable.
    let v2 = unit("V2", "CREATE TABLE b();");
    let Drift::NewMigrations(n) = detect_drift(&built, &[v1.clone(), v2, r.clone()]) else {
        panic!()
    };
    assert!(!n.is_out_of_order(), "{n:?}");
    // A new repeatable sorting before an applied one is not out of order.
    let r0 = repeatable("R__a", "CREATE VIEW a AS SELECT 1;");
    let Drift::NewMigrations(n) = detect_drift(&built, &[v1.clone(), r0, r.clone()]) else {
        panic!()
    };
    assert!(!n.is_out_of_order(), "{n:?}");
    // A versioned unit before an applied versioned one still is.
    let v0 = unit("V0", "CREATE TABLE z();");
    let Drift::NewMigrations(n) = detect_drift(&built, &[v0, v1, r]) else {
        panic!()
    };
    assert!(n.is_out_of_order());
}

#[test]
fn flyway_project_repeatable_and_script_config_edits_need_a_rebuild() {
    let p = TempProject::with_files(&[
        (
            "db/migrations/V1__init.sql",
            "CREATE TABLE users (id int);\n",
        ),
        (
            "db/migrations/R__reporting_views.sql",
            "CREATE VIEW v AS SELECT 1;\n",
        ),
    ]);
    let registry = registry();
    let prefs = build_and_save(&p, &registry);
    let o = open_in(&p, &registry, &prefs);
    assert_eq!(o.project.adapter_id(), "flyway");
    assert_eq!(o.status.state, ProjectState::InSync);

    // Editing the repeatable: needs rebuild, never history rewritten.
    let r = p.migrations().join("R__reporting_views.sql");
    std::fs::write(&r, "CREATE VIEW v AS SELECT 2;\n").unwrap();
    let o = open_in(&p, &registry, &prefs);
    let ProjectState::NeedsRebuild(n) = &o.status.state else {
        panic!("{:?}", o.status.state)
    };
    assert_eq!(n.edited_repeatables.len(), 1);
    assert!(!n.context_changed);
    std::fs::write(&r, "CREATE VIEW v AS SELECT 1;\n").unwrap();

    // Adding a versioned script after the applied repeatable: new
    // migrations, not out of order.
    let v3 = p.migrations().join("V3__z.sql");
    std::fs::write(&v3, "CREATE TABLE z (id int);\n").unwrap();
    let o = open_in(&p, &registry, &prefs);
    let ProjectState::NewMigrations(n) = &o.status.state else {
        panic!("{:?}", o.status.state)
    };
    assert!(!n.is_out_of_order(), "{n:?}");
    std::fs::remove_file(&v3).unwrap();

    // Adding a script's .sql.conf changes the context fingerprint.
    std::fs::write(
        p.migrations().join("V1__init.sql.conf"),
        "executeInTransaction=false\n",
    )
    .unwrap();
    let o = open_in(&p, &registry, &prefs);
    let ProjectState::NeedsRebuild(n) = &o.status.state else {
        panic!("{:?}", o.status.state)
    };
    assert!(n.context_changed);
}

#[test]
fn diesel_metadata_toml_edits_need_a_rebuild() {
    let p = TempProject::with_files(&[
        (
            "diesel.toml",
            "[migrations_directory]
dir = \"db/migrations\"
",
        ),
        (
            "db/migrations/2024-01-01-000000_create_users/up.sql",
            "CREATE TABLE users (id int);
",
        ),
        (
            "db/migrations/2024-01-02-000000_users_index/up.sql",
            "CREATE INDEX CONCURRENTLY users_id ON users (id);
",
        ),
        (
            "db/migrations/2024-01-02-000000_users_index/metadata.toml",
            "run_in_transaction = false
",
        ),
    ]);
    let registry = registry();
    let prefs = build_and_save(&p, &registry);
    assert!(p.snapshot_text().contains("\"context_fingerprint\""));
    let o = open_in(&p, &registry, &prefs);
    assert_eq!(o.project.adapter_id(), "diesel");
    assert_eq!(o.status.state, ProjectState::InSync);

    // Flipping run_in_transaction changes no migration, but needs a rebuild.
    let metadata = p
        .migrations()
        .join("2024-01-02-000000_users_index/metadata.toml");
    std::fs::write(
        &metadata,
        "run_in_transaction = true
",
    )
    .unwrap();
    let o = open_in(&p, &registry, &prefs);
    let ProjectState::NeedsRebuild(n) = &o.status.state else {
        panic!("{:?}", o.status.state)
    };
    assert!(n.context_changed);
    assert!(n.added.is_empty() && n.edited_repeatables.is_empty());
    std::fs::write(
        &metadata,
        "run_in_transaction = false
",
    )
    .unwrap();
    let o = open_in(&p, &registry, &prefs);
    assert_eq!(o.status.state, ProjectState::InSync);

    // A new migration without metadata is new, not a context change.
    let new = p.migrations().join("2024-01-03-000000_posts");
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(
        new.join("up.sql"),
        "CREATE TABLE posts (id int);
",
    )
    .unwrap();
    let o = open_in(&p, &registry, &prefs);
    assert!(
        matches!(o.status.state, ProjectState::NewMigrations(_)),
        "{:?}",
        o.status.state
    );
}
