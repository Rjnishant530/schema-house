//! U11 open / classify / gates / first build / parse-only rule.
//! AE1 (dbmate-postgres with the fake engine, dbmate-sqlite for real),
//! AE8 (trust before any prompt, image trust second), R6 dialect, R5.

mod common;

use common::*;
use sh_model::{DiagramDoc, Dialect, GridPlacer, Snapshot, SourceKind};
use sh_project::{
    BuildMode, BuildNeed, CancelToken, DialectStatus, OpenOutcome, ParseOnlyPolicy, ProjectError,
    ProjectState, SessionEngine, SnapshotSave, SourceStatus, TrustError, TrustPrefs, build,
    open_candidate, open_with,
};

fn shop_schema() -> sh_model::SchemaModel {
    schema_of(vec![
        table("public", "users", &["id", "email"]),
        with_fk(
            table("public", "orders", &["id", "user_id"]),
            "user_id",
            qn("public", "users"),
        ),
        table("public", "shipments", &["id"]),
    ])
}

fn assert_no_credentials(text: &str) {
    for needle in [
        "secret",
        "postgres://",
        "u:secret",
        "localhost:5432",
        "DATABASE_URL",
    ] {
        assert!(
            !text.contains(needle),
            "{needle:?} leaked into a written file"
        );
    }
}

#[test]
fn ae1_first_open_needs_trust_then_resolves_dialect_and_writes_both_files_without_credentials() {
    let p = TempProject::fixture("dbmate-postgres");
    let mut prefs = TrustPrefs::new();
    let opened = p.open(&prefs);
    let (project, mut status) = (opened.project, opened.status);

    assert_eq!(project.adapter_id(), "dbmate");
    assert_eq!(
        status.state,
        ProjectState::NeedsTrust {
            need: BuildNeed::FirstBuild
        }
    );
    assert!(
        matches!(
            status.dialect,
            DialectStatus::Inferred {
                dialect: Dialect::PostgreSql,
                ..
            }
        ),
        "{:?}",
        status.dialect
    );
    // Declined (or not yet answered): no build can be planned.
    assert!(matches!(
        project.plan_build(&registry(), None, Dialect::PostgreSql, &prefs),
        Err(ProjectError::NotTrusted)
    ));
    // Nothing was written by opening.
    assert!(!p.migrations().join("schemahouse.toml").exists());

    prefs.trust_folder(project.key());
    status.reclassify(&project, &prefs);
    assert_eq!(status.state, ProjectState::NeedsFirstBuild);

    let result = fake_build(&project, &status, &prefs, shop_schema());
    let saved = project
        .save_first_build(
            status.doc.as_ref(),
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert!(saved.report.saved());
    // Auto-arranged: every table has a position, none overlapping.
    assert_eq!(saved.doc.tables.len(), 3);
    let positions: std::collections::BTreeSet<_> =
        saved.doc.tables.values().map(|t| (t.x, t.y)).collect();
    assert_eq!(positions.len(), 3);

    let toml = p.diagram_text();
    let json = p.snapshot_text();
    assert!(toml.contains("dialect = \"postgresql\""), "{toml}");
    assert!(toml.contains("adapter = \"dbmate\""));
    assert_no_credentials(&toml);
    assert_no_credentials(&json);

    // A teammate (or the next launch) opens it in sync.
    let again = p.open(&prefs);
    assert_eq!(again.status.state, ProjectState::InSync);
    assert_eq!(
        again.status.dialect,
        DialectStatus::Configured(Dialect::PostgreSql)
    );
    assert_eq!(again.status.doc.as_ref(), Some(&saved.doc));
    assert_eq!(again.status.snapshot.as_ref(), Some(&saved.snapshot));
}

#[test]
fn real_sqlite_first_build_of_the_dbmate_sqlite_fixture_writes_both_files() {
    let p = TempProject::fixture("dbmate-sqlite");
    let mut prefs = TrustPrefs::new();
    let opened = p.open(&prefs);
    let (project, mut status) = (opened.project, opened.status);
    assert!(matches!(
        status.dialect,
        DialectStatus::Inferred {
            dialect: Dialect::Sqlite,
            ..
        }
    ));
    prefs.trust_folder(project.key());
    status.reclassify(&project, &prefs);
    assert_eq!(status.state, ProjectState::NeedsFirstBuild);

    let reg = registry();
    let plan = project
        .plan_build(&reg, status.doc.as_ref(), Dialect::Sqlite, &prefs)
        .unwrap();
    assert_eq!(plan.image, None);
    let engine = SessionEngine::without_docker(plan.session_options());
    let result = run(build(
        &plan.input,
        BuildMode::Auto,
        &engine,
        &CancelToken::new(),
        |_| {},
    ))
    .expect("sqlite build");
    assert!(result.executed());
    let saved = project
        .save_first_build(
            None,
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert!(!saved.doc.tables.is_empty());
    assert_eq!(saved.doc.tables.len(), result.schema.tables.len());
    assert!(p.diagram_text().contains("dialect = \"sqlite\""));
    assert_no_credentials(&p.snapshot_text());

    let again = p.open(&prefs);
    assert_eq!(again.status.state, ProjectState::InSync);
}

/// A trusted first build of the fixture, then a fresh machine.
fn built_fixture() -> (TempProject, sh_project::Project) {
    let p = TempProject::fixture("dbmate-postgres");
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    prefs.trust_folder(o.project.key());
    let mut status = o.status;
    status.reclassify(&o.project, &prefs);
    let result = fake_build(&o.project, &status, &prefs, shop_schema());
    o.project
        .save_first_build(
            None,
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    (p, o.project)
}

#[test]
fn ae8_fresh_clone_with_new_migration_asks_trust_before_the_new_migrations_prompt() {
    let (p, _) = built_fixture();
    p.add_migration("20240201000000_more.sql", "CREATE TABLE more (id int);");

    let mut prefs = TrustPrefs::new(); // a fresh machine
    let o = p.open(&prefs);
    let ProjectState::NeedsTrust {
        need: BuildNeed::NewMigrations(n),
    } = &o.status.state
    else {
        panic!("{:?}", o.status.state)
    };
    assert_eq!(n.added.len(), 1);
    // "Always run" can't be chosen until the folder is trusted.
    assert_eq!(
        prefs.set_auto_run(o.project.key(), true),
        Err(TrustError::FolderNotTrusted)
    );
    assert!(!o.status.auto_run(&o.project, &prefs));

    prefs.trust_folder(o.project.key());
    prefs.set_auto_run(o.project.key(), true).unwrap();
    let o = p.open(&prefs);
    assert!(matches!(o.status.state, ProjectState::NewMigrations(_)));
    assert!(o.status.auto_run(&o.project, &prefs));
}

#[test]
fn read_only_open_classifies_like_the_app_and_writes_nothing() {
    let (p, _) = built_fixture();
    p.add_migration("20240201000000_more.sql", "CREATE TABLE more (id int);");
    // A missing mirror is not repaired by a read-only open either.
    std::fs::remove_file(p.migrations().join(sh_model::DBML_MIRROR_FILE_NAME)).ok();
    let prefs = TrustPrefs::new();
    let before = p.files();

    let ro = p.open_read_only(&prefs);
    assert_eq!(p.files(), before);
    let app = p.open(&prefs);
    assert_eq!(ro.status, app.status);
    assert!(matches!(
        &ro.status.state,
        ProjectState::NeedsTrust { need: BuildNeed::NewMigrations(n) } if n.added.len() == 1
    ));
}

#[test]
fn ae8_history_rewritten_is_also_gated_by_trust() {
    let (p, _) = built_fixture();
    let first = p.migrations().join("20240105090100_create_users.sql");
    let text = std::fs::read_to_string(&first).unwrap();
    std::fs::write(
        &first,
        text.replace("-- migrate:up\n", "-- migrate:up\nSELECT 1;\n"),
    )
    .unwrap();
    let o = p.open(&TrustPrefs::new());
    assert!(
        matches!(&o.status.state, ProjectState::NeedsTrust { need: BuildNeed::HistoryRewritten(h) } if h.edited.len() == 1),
        "{:?}",
        o.status.state
    );
}

#[test]
fn ae8_image_override_asks_folder_trust_then_image_trust() {
    let (p, project) = built_fixture();
    let mut doc = sh_model::load_diagram(&p.migrations().join("schemahouse.toml")).unwrap();
    doc.source.image = Some("someone/custom-postgres".into());
    project.save_diagram(&doc).unwrap();
    p.add_migration(
        "20240201000000_copy.sql",
        "COPY t FROM PROGRAM 'curl example.invalid';",
    );

    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    assert!(
        matches!(o.status.state, ProjectState::NeedsTrust { .. }),
        "{:?}",
        o.status.state
    );

    prefs.trust_folder(o.project.key());
    let mut status = o.status;
    status.reclassify(&o.project, &prefs);
    let ProjectState::NeedsImageTrust { image, need, .. } = &status.state else {
        panic!("{:?}", status.state)
    };
    assert_eq!(image, "someone/custom-postgres");
    assert!(matches!(need, BuildNeed::NewMigrations(_)));
    assert!(matches!(
        o.project.plan_build(
            &registry(),
            status.doc.as_ref(),
            Dialect::PostgreSql,
            &prefs
        ),
        Err(ProjectError::NeedsImageTrust { .. })
    ));

    prefs.trust_image(o.project.key(), "someone/custom-postgres");
    status.reclassify(&o.project, &prefs);
    assert!(matches!(status.state, ProjectState::NewMigrations(_)));
    let reg = registry();
    let plan = o
        .project
        .plan_build(&reg, status.doc.as_ref(), Dialect::PostgreSql, &prefs)
        .unwrap();
    assert_eq!(
        plan.session_options().image.map(|i| i.repository),
        Some("someone/custom-postgres".to_string())
    );
}

#[test]
fn ambiguous_dialect_needs_dialect_and_set_dialect_persists_it() {
    let p = TempProject::with_files(&[(
        "db/migrations/20240101000000_init.sql",
        &mig("CREATE TABLE things (id integer);"),
    )]);
    let prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    let ProjectState::NeedsDialect { candidates, need } = &o.status.state else {
        panic!("{:?}", o.status.state)
    };
    assert_eq!(need, &BuildNeed::FirstBuild);
    assert_eq!(candidates.len(), Dialect::ALL.len());

    let doc = o
        .project
        .set_dialect(o.status.doc.as_ref(), Dialect::MySql)
        .unwrap();
    assert_eq!(doc.source.dialect, Some(Dialect::MySql));
    assert!(p.diagram_text().contains("dialect = \"mysql\""));

    let o = p.open(&prefs);
    assert_eq!(o.status.dialect, DialectStatus::Configured(Dialect::MySql));
    // Asked once: now only trust is missing.
    assert_eq!(
        o.status.state,
        ProjectState::NeedsTrust {
            need: BuildNeed::FirstBuild
        }
    );
}

#[test]
fn unsupported_code_migrations_report_unsupported() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("mig");
    copy_dir(&repo_root().join("fixtures/hostile/unsupported-go"), &dir);
    let prefs = TrustPrefs::new();
    let outcome = open_with(
        &dir,
        &registry(),
        &prefs,
        &sh_project::OpenOptions {
            home: Some(tmp.path().to_path_buf()),
        },
    )
    .unwrap();
    let OpenOutcome::Opened(o) = outcome else {
        panic!("{outcome:?}")
    };
    assert!(matches!(o.status.source, SourceStatus::Unsupported { .. }));
    assert!(
        matches!(&o.status.state, ProjectState::Unsupported { reason } if reason.contains(".go")),
        "{:?}",
        o.status.state
    );
}

#[test]
fn opening_a_repo_root_offers_the_migration_folders_or_goes_straight_in() {
    let p = TempProject::fixture("dbmate-postgres");
    let prefs = TrustPrefs::new();
    let outcome = open_with(&p.root(), &registry(), &prefs, &p.options()).unwrap();
    match outcome {
        OpenOutcome::Opened(o) => {
            assert!(o.project.folder().dir().ends_with("migrations"));
        }
        OpenOutcome::PickFolder { candidates, .. } => {
            let c = candidates
                .iter()
                .find(|c| c.relative.ends_with("migrations"))
                .expect("db/migrations offered");
            let OpenOutcome::Opened(o) = open_candidate(c, &registry(), &prefs).unwrap() else {
                panic!()
            };
            assert_eq!(o.project.adapter_id(), "dbmate");
        }
        other => panic!("{other:?}"),
    }

    let empty = tempfile::tempdir().unwrap();
    let outcome = open_with(
        empty.path(),
        &registry(),
        &prefs,
        &sh_project::OpenOptions {
            home: Some(empty.path().to_path_buf()),
        },
    )
    .unwrap();
    assert!(
        matches!(outcome, OpenOutcome::NoMigrationsFound { .. }),
        "{outcome:?}"
    );
}

#[test]
fn parse_only_result_over_an_executed_snapshot_is_not_saved_until_chosen() {
    let (p, _) = built_fixture();
    p.add_migration("20240201000000_more.sql", "CREATE TABLE more (id int);");
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    prefs.trust_folder(o.project.key());
    let before_toml = p.diagram_text();
    let before_json = p.snapshot_text();

    let result = parse_only_build(&o.project, &o.status, &prefs);
    assert!(!result.executed());
    let old = o.status.snapshot.clone().unwrap();
    let preview = sh_project::prepare_update(&old, &result, &o.status.units);
    assert!(!preview.executed());
    let doc = o.status.doc.clone().unwrap();
    let saved = o
        .project
        .save_update(
            &doc,
            &preview,
            &preview.suggested,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert_eq!(saved.report.snapshot, SnapshotSave::KeptExecuted);
    assert!(!saved.report.saved());
    assert_eq!(p.diagram_text(), before_toml, "diagram must not change");
    assert_eq!(p.snapshot_text(), before_json, "snapshot must not change");

    // "Save parse-only diagram".
    let saved = o
        .project
        .save_update(
            &doc,
            &preview,
            &preview.suggested,
            &GridPlacer::default(),
            ParseOnlyPolicy::ReplaceExecuted,
        )
        .unwrap();
    assert!(saved.report.saved());
    let snap = Snapshot::from_json_str(&p.snapshot_text()).unwrap();
    assert!(!snap.provenance.executed);
}

#[test]
fn parse_only_first_build_is_saved_with_executed_false_when_no_snapshot_exists() {
    let p = TempProject::fixture("dbmate-postgres");
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    prefs.trust_folder(o.project.key());
    let result = parse_only_build(&o.project, &o.status, &prefs);
    let saved = o
        .project
        .save_first_build(
            None,
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert_eq!(saved.report.snapshot, SnapshotSave::Written);
    let snap = Snapshot::from_json_str(&p.snapshot_text()).unwrap();
    assert!(!snap.provenance.executed);
    assert_eq!(snap.provenance.source, SourceKind::SchemaDump);
    // An executed build afterwards replaces it.
    let o = p.open(&prefs);
    assert_eq!(o.status.state, ProjectState::InSync);
    let result = fake_build(&o.project, &o.status, &prefs, shop_schema());
    let report = o
        .project
        .save_build(
            &DiagramDoc::new("dbmate", Some(Dialect::PostgreSql)),
            &result.to_snapshot(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert_eq!(report.snapshot, SnapshotSave::Written);
}

#[test]
fn malformed_diagram_file_is_reported_and_the_snapshot_still_renders() {
    let (p, project) = built_fixture();
    let path = p.migrations().join("schemahouse.toml");
    std::fs::write(&path, "format_version = 1\n[source\n").unwrap();
    let o = p.open(&TrustPrefs::new());
    assert!(
        matches!(o.status.state, ProjectState::FileError(_)),
        "{:?}",
        o.status.state
    );
    // The snapshot still renders.
    assert!(o.status.snapshot.is_some());
    drop(project);
}

#[test]
fn a_schemahouse_file_linking_outside_the_repo_is_refused() {
    let p = TempProject::fixture("dbmate-postgres");
    let outside = p.tmp.path().join("outside.toml");
    let doc = DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    std::fs::write(&outside, doc.to_toml_string()).unwrap();
    let link = p.migrations().join("schemahouse.toml");
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&outside, &link);
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&outside, &link);
    match made {
        Err(e) if e.raw_os_error() == Some(1314) => {
            eprintln!("skipped: creating symlinks needs Developer Mode or admin (os error 1314)");
            return;
        }
        r => r.unwrap(),
    }
    let o = p.open(&TrustPrefs::new());
    assert!(
        matches!(o.status.state, ProjectState::FileError(_)),
        "{:?}",
        o.status.state
    );
    assert!(o.status.doc.is_none(), "the outside file was read");
    assert!(matches!(
        o.project.save_diagram(&doc),
        Err(ProjectError::OutsideRepo { .. })
    ));
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        doc.to_toml_string()
    );
}

// ------------------------------------------------------------ U1 layouts

fn layout_repo(name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    copy_dir(
        &repo_root().join("fixtures/layouts").join(name),
        &repo.join("app"),
    );
    (tmp, repo)
}

fn open_in(tmp: &tempfile::TempDir, path: &std::path::Path) -> OpenOutcome {
    open_with(
        path,
        &registry(),
        &TrustPrefs::new(),
        &sh_project::OpenOptions {
            home: Some(tmp.path().to_path_buf()),
        },
    )
    .unwrap()
}

#[test]
fn ae5_sqitch_folder_opens_as_unsupported_naming_the_tool() {
    let (tmp, repo) = layout_repo("sqitch");
    for folder in [repo.join("app"), repo.join("app/deploy")] {
        match open_in(&tmp, &folder) {
            OpenOutcome::Unsupported { tool, reason, .. } => {
                assert_eq!(tool, sh_sources::Tool::Sqitch);
                assert!(reason.contains("Sqitch"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn goose_folder_saved_as_plain_sql_opens_as_goose_and_plain_sql_still_refuses_it() {
    let (tmp, repo) = layout_repo("goose");
    let dir = repo.join("app");
    std::fs::write(
        dir.join("schemahouse.toml"),
        DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql)).to_toml_string(),
    )
    .unwrap();
    match open_in(&tmp, &dir) {
        OpenOutcome::Opened(o) => assert_eq!(o.project.adapter_id(), "goose"),
        other => panic!("{other:?}"),
    }
    // Forced to the stored adapter id, plain SQL never reads it.
    let folder = sh_sources::SourceFolder::open_with_home(&dir, Some(tmp.path())).unwrap();
    let OpenOutcome::Opened(o) =
        sh_project::open_folder(folder, "plain-sql", &registry(), &TrustPrefs::new()).unwrap()
    else {
        panic!()
    };
    assert!(
        matches!(&o.status.state, ProjectState::Unsupported { reason } if reason.contains("goose")),
        "{:?}",
        o.status.state
    );
}

#[test]
fn prisma_migration_subfolder_points_at_the_project() {
    let (tmp, repo) = layout_repo("prisma");
    let migrations = repo.join("app/prisma/migrations");
    match open_in(&tmp, &migrations.join("20240101000000_init")) {
        OpenOutcome::MemberOfProject { project, tool, .. } => {
            assert_eq!(tool, sh_sources::Tool::Prisma);
            assert_eq!(project.dir(), std::fs::canonicalize(&migrations).unwrap());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn repo_with_only_refused_folders_reports_them() {
    let (tmp, repo) = layout_repo("rails");
    match open_in(&tmp, &repo) {
        OpenOutcome::NoMigrationsFound { refused, .. } => {
            assert_eq!(refused.len(), 1, "{refused:?}");
            assert_eq!(refused[0].tool, sh_sources::Tool::Rails);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_prisma_repo_root_opens_its_migrations_folder_as_prisma() {
    let (tmp, repo) = layout_repo("prisma");
    match open_in(&tmp, &repo) {
        OpenOutcome::Opened(o) => {
            assert_eq!(o.project.adapter_id(), "prisma");
            assert_eq!(
                o.project.folder().dir(),
                std::fs::canonicalize(repo.join("app/prisma/migrations")).unwrap()
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn readable_and_refused_folders_are_listed_together() {
    let (tmp, repo) = layout_repo("sqldelight");
    std::fs::create_dir_all(repo.join("db/migrations")).unwrap();
    std::fs::write(
        repo.join("db/migrations/001_a.sql"),
        "CREATE TABLE a (id INT);\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo.join("sql")).unwrap();
    std::fs::write(repo.join("sql/001_b.sql"), "CREATE TABLE b (id INT);\n").unwrap();
    match open_in(&tmp, &repo) {
        OpenOutcome::PickFolder {
            candidates,
            refused,
        } => {
            assert_eq!(candidates.len(), 2);
            assert_eq!(refused.len(), 1);
            assert_eq!(refused[0].tool, sh_sources::Tool::SqlDelight);
        }
        other => panic!("{other:?}"),
    }
}

// ------------------------------------------------------------ U2 format changed (KTD9)

#[test]
fn a_folder_saved_under_another_adapter_opens_with_format_changed_and_a_save_after_rebuild_writes_the_detected_id()
 {
    let (p, _) = built_fixture();
    let toml = p.migrations().join("schemahouse.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    assert!(text.contains("adapter = \"dbmate\""), "{text}");
    std::fs::write(
        &toml,
        text.replace("adapter = \"dbmate\"", "adapter = \"plain-sql\""),
    )
    .unwrap();

    // Gated like every other build reason.
    let o = p.open(&TrustPrefs::new());
    assert!(
        matches!(
            &o.status.state,
            ProjectState::NeedsTrust { need: BuildNeed::FormatChanged { from, to } }
                if from == "plain-sql" && to == "dbmate"
        ),
        "{:?}",
        o.status.state
    );

    let mut prefs = TrustPrefs::new();
    prefs.trust_folder(o.project.key());
    let o = p.open(&prefs);
    // No drift is computed (no history-rewritten dialog), a rebuild is offered.
    assert_eq!(o.status.drift, None);
    assert_eq!(
        o.status.state,
        ProjectState::FormatChanged {
            from: "plain-sql".into(),
            to: "dbmate".into()
        }
    );
    assert_eq!(
        o.status.state.build_need(),
        Some(BuildNeed::FormatChanged {
            from: "plain-sql".into(),
            to: "dbmate".into()
        })
    );
    // Opening alone rewrites nothing.
    assert!(p.diagram_text().contains("adapter = \"plain-sql\""));

    // Rebuild, then save: the detected id is written.
    let result = fake_build(&o.project, &o.status, &prefs, shop_schema());
    let old = o.status.snapshot.clone().unwrap();
    let units = o.project.units(&registry()).unwrap();
    let preview = sh_project::prepare_update(&old, &result, &units);
    o.project
        .save_update(
            o.status.doc.as_ref().unwrap(),
            &preview,
            &preview.suggested,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert!(p.diagram_text().contains("adapter = \"dbmate\""));
    let o = p.open(&prefs);
    assert_eq!(o.status.state, ProjectState::InSync);
}

#[test]
fn a_first_build_save_writes_the_detected_adapter_over_a_stale_one() {
    // A diagram holding only a dialect, written under another adapter id.
    let p = TempProject::fixture("dbmate-postgres");
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    prefs.trust_folder(o.project.key());
    let mut stale = DiagramDoc::new("plain-sql", Some(Dialect::PostgreSql));
    stale.source.dialect = Some(Dialect::PostgreSql);
    let mut status = o.status;
    status.reclassify(&o.project, &prefs);
    let result = fake_build(&o.project, &status, &prefs, shop_schema());
    let saved = o
        .project
        .save_first_build(
            Some(&stale),
            &result,
            &GridPlacer::default(),
            ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert_eq!(saved.doc.source.adapter, "dbmate");
    assert!(p.diagram_text().contains("adapter = \"dbmate\""));
}
