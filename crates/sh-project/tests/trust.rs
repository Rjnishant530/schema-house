//! U11 trust: local preferences (folder trust, image trust, "Always run",
//! env placeholder values), the gates every build passes, and that nothing
//! about trust is written into the project folder.

mod common;

use common::*;
use sh_model::Dialect;
use sh_project::{
    BuildNeed, LocalPrefs, ProjectError, ProjectKey, ProjectState, TrustError, TrustPrefs,
};

fn key(folder: &str, repo: &str) -> ProjectKey {
    ProjectKey {
        folder: folder.into(),
        repo: repo.into(),
    }
}

#[test]
fn always_run_needs_folder_trust_and_revoking_trust_clears_it() {
    let k = key("/r/db/migrations", "/r");
    let mut prefs = TrustPrefs::new();
    assert_eq!(
        prefs.set_auto_run(&k, true),
        Err(TrustError::FolderNotTrusted)
    );
    assert!(!prefs.auto_run(&k));
    // Turning it off is always allowed.
    assert_eq!(prefs.set_auto_run(&k, false), Ok(()));

    prefs.trust_folder(&k);
    prefs.set_auto_run(&k, true).unwrap();
    assert!(prefs.auto_run(&k));
    prefs.revoke_folder(&k);
    assert!(!prefs.is_folder_trusted(&k));
    assert!(!prefs.auto_run(&k));
    prefs.trust_folder(&k);
    assert!(
        !prefs.auto_run(&k),
        "revoking trust also dropped Always run"
    );
}

#[test]
fn image_trust_is_per_repo_and_exact_value() {
    let a = key("/a/db/migrations", "/a");
    let b = key("/b/db/migrations", "/b");
    let mut prefs = TrustPrefs::new();
    prefs.trust_image(&a, "someone/custom-postgres");
    assert!(prefs.is_image_trusted(&a, "someone/custom-postgres"));
    assert!(prefs.is_image_trusted(&a, "  someone/custom-postgres "));
    assert!(!prefs.is_image_trusted(&a, "someone/custom-postgres:17"));
    assert!(!prefs.is_image_trusted(&b, "someone/custom-postgres"));
    prefs.revoke_image(&a, "someone/custom-postgres");
    assert!(!prefs.is_image_trusted(&a, "someone/custom-postgres"));
}

#[test]
fn env_placeholder_values_are_local_per_folder() {
    let a = key("/a", "/a");
    let mut prefs = TrustPrefs::new();
    assert_eq!(prefs.env_value(&a, "SCHEMA"), None);
    prefs.set_env_value(&a, "SCHEMA", "app");
    assert_eq!(prefs.env_value(&a, "SCHEMA").as_deref(), Some("app"));
    assert_eq!(prefs.env_value(&key("/b", "/b"), "SCHEMA"), None);
    prefs.clear_env_values(&a);
    assert_eq!(prefs.env_value(&a, "SCHEMA"), None);
}

#[test]
fn prefs_round_trip_through_serde_and_tolerate_missing_fields() {
    let k = key("/r/m", "/r");
    let mut prefs = TrustPrefs::new();
    prefs.trust_folder(&k);
    prefs.set_auto_run(&k, true).unwrap();
    prefs.trust_image(&k, "img/x:1");
    prefs.set_env_value(&k, "A", "b");
    let json = serde_json::to_string(&prefs).unwrap();
    let back: TrustPrefs = serde_json::from_str(&json).unwrap();
    assert_eq!(back, prefs);
    // Older stored prefs without some fields still load.
    let old: TrustPrefs = serde_json::from_str(r#"{"trusted_folders":["/r/m"]}"#).unwrap();
    assert!(old.is_folder_trusted(&k));
}

#[test]
fn every_build_path_passes_the_gates_and_trust_is_never_written_to_the_folder() {
    let p = TempProject::fixture("dbmate-postgres");
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    let before: Vec<_> = std::fs::read_dir(p.migrations())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();

    assert!(matches!(
        o.project.check_gates(None, Dialect::PostgreSql, &prefs),
        Err(ProjectError::NotTrusted)
    ));
    prefs.trust_folder(o.project.key());
    prefs.set_auto_run(o.project.key(), true).unwrap();
    prefs.set_env_value(o.project.key(), "X", "y");
    assert_eq!(
        o.project
            .check_gates(None, Dialect::PostgreSql, &prefs)
            .unwrap(),
        None
    );
    // SQLite runs in-process: no image, still needs folder trust.
    assert_eq!(
        o.project
            .check_gates(None, Dialect::Sqlite, &prefs)
            .unwrap(),
        None
    );
    assert!(matches!(
        o.project
            .check_gates(None, Dialect::Sqlite, &TrustPrefs::new()),
        Err(ProjectError::NotTrusted)
    ));

    let after: Vec<_> = std::fs::read_dir(p.migrations())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(before, after, "trusting wrote into the project folder");

    let mut status = o.status;
    status.reclassify(&o.project, &prefs);
    assert_eq!(status.state, ProjectState::NeedsFirstBuild);
    assert!(status.auto_run(&o.project, &prefs));
}

#[test]
fn a_malformed_image_override_is_reported_not_pulled() {
    let p = TempProject::fixture("dbmate-postgres");
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    prefs.trust_folder(o.project.key());
    let mut doc = sh_model::DiagramDoc::new("dbmate", Some(Dialect::PostgreSql));
    doc.source.image = Some("UPPER CASE/not valid".into());
    o.project.save_diagram(&doc).unwrap();
    let o = p.open(&prefs);
    assert!(
        matches!(
            &o.status.state,
            ProjectState::InvalidImage {
                need: BuildNeed::FirstBuild,
                ..
            }
        ),
        "{:?}",
        o.status.state
    );
}

#[test]
fn trust_keys_are_canonical_folder_and_repo() {
    let p = TempProject::fixture("dbmate-postgres");
    let o = p.open(&TrustPrefs::new());
    let k = o.project.key();
    let canon = |p: std::path::PathBuf| std::fs::canonicalize(p).unwrap();
    assert_eq!(std::path::Path::new(&k.folder), canon(p.migrations()));
    assert_eq!(std::path::Path::new(&k.repo), canon(p.root()));
    // Opening via a non-canonical path gives the same key.
    let o2 = p.open_path(
        &p.migrations().join("..").join("migrations"),
        &TrustPrefs::new(),
    );
    assert_eq!(o2.project.key(), k);
}

/// U4 (R10, A7): placeholder values live in local preferences per
/// migrations folder, reach the build input, and are never written under
/// the repo, not even by a saved build.
#[test]
fn placeholder_values_reach_the_build_and_never_the_repo() {
    const VALUE: &str = "throwaway-value-7f3a";
    let p = TempProject::fixture("dbmate-postgres");
    let mut prefs = TrustPrefs::new();
    let o = p.open(&prefs);
    prefs.trust_folder(o.project.key());
    prefs.set_env_value(o.project.key(), "app_schema", VALUE);
    let other = key("/elsewhere/db/migrations", "/elsewhere");
    assert!(prefs.env_values(&other).is_empty());
    assert_eq!(
        prefs.env_values(o.project.key()),
        std::collections::BTreeMap::from([("app_schema".to_string(), VALUE.to_string())])
    );

    let registry = registry();
    let plan = o
        .project
        .plan_build(&registry, None, Dialect::PostgreSql, &prefs)
        .unwrap();
    assert_eq!(
        plan.input.values.get("app_schema").map(String::as_str),
        Some(VALUE)
    );

    let mut status = o.status;
    status.reclassify(&o.project, &prefs);
    let result = fake_build(
        &o.project,
        &status,
        &prefs,
        schema_of(vec![table("public", "users", &["id"])]),
    );
    o.project
        .save_first_build(
            None,
            &result,
            &sh_model::GridPlacer::default(),
            sh_project::ParseOnlyPolicy::KeepExecuted,
        )
        .unwrap();
    assert!(p.diagram_text().contains("dbmate"));
    for entry in walk(&p.root()) {
        let bytes = std::fs::read(&entry).unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains(VALUE),
            "{} holds a placeholder value",
            entry.display()
        );
    }
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}
