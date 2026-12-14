//! Migration-review plan U2 (base loading) and U3 (base snapshot
//! staleness), on real temporary git repositories. Tests skip with a
//! `SKIPPED:` note when git is missing or older than 2.44. Real runs go
//! through a recording runner and end by asserting the hardening prefix.

#[macro_use]
#[path = "common/git_repo.rs"]
mod git_repo;
#[path = "common/mod.rs"]
mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};

use common::{mig, qn, schema_of, table};
use git_repo::{Recorder, Repo, assert_hardened, file_url, git_at, git_stdin, marker_command};
use sh_model::{BuiltFrom, DiagramDoc, Dialect, Provenance, Snapshot, SourceKind};
use sh_project::git::{GitInvocation, GitOutput, GitRunError, GitRunner};
use sh_project::{
    BaseChoice, BaseError, BaseFacts, BaseMode, Drift, FullRefName, GitReader, HeadFacts, HeadSide,
    OpenOptions, OpenOutcome, Project, ReviewBase, ReviewPaths, Staleness, TrustPrefs,
    check_staleness, check_staleness_in, detect_drift, load_base, open_with,
};
use sh_sources::{
    AdapterError, Confidence, DialectHints, MigrationAdapter, MigrationUnit, Registry, SchemaDump,
    SidecarLocation, SourceFolder, default_registry,
};

const MIG: &str = "db/migrations";
const SNAP: &str = "db/migrations/schemahouse.snapshot.json";
const TOML: &str = "db/migrations/schemahouse.toml";

// ---------------------------------------------------------------------------
// Helpers

fn pg_snapshot(units: &[MigrationUnit], tables: &[&str], executed: bool) -> Snapshot {
    Snapshot {
        provenance: Provenance {
            executed,
            source: if executed {
                SourceKind::Database
            } else {
                SourceKind::MigrationReplay
            },
            dialect: Dialect::PostgreSql,
            image_digest: None,
            introspector_version: "test/1".into(),
            context_fingerprint: None,
        },
        built_from: units
            .iter()
            .map(|u| BuiltFrom {
                unit_id: u.id.clone(),
                fingerprint: u.fingerprint.clone(),
            })
            .collect(),
        schema: schema_of(tables.iter().map(|t| table("public", t, &["id"])).collect()),
    }
}

fn folder_of(repo: &Repo, dir: &str) -> SourceFolder {
    SourceFolder::open_with_home(&repo.root().join(dir), Some(repo.root())).unwrap()
}

/// The dbmate units now in the working tree.
fn dbmate_units(repo: &Repo) -> Vec<MigrationUnit> {
    sh_sources::DbmateAdapter
        .units(&folder_of(repo, MIG))
        .unwrap()
}

fn open_project(repo: &Repo, dir: &str) -> Project {
    let options = OpenOptions {
        home: Some(repo.root().to_path_buf()),
    };
    match open_with(
        &repo.root().join(dir),
        &default_registry(),
        &TrustPrefs::default(),
        &options,
    )
    .unwrap()
    {
        OpenOutcome::Opened(o) => o.project,
        other => panic!("expected an opened project, got {other:?}"),
    }
}

fn add_migration(repo: &Repo, name: &str, up: &str) {
    repo.write(&format!("{MIG}/{name}"), mig(up).as_bytes());
}

/// Writes a snapshot built from every migration in the working tree, with
/// `tables`, and commits everything.
fn commit_built(repo: &Repo, tables: &[&str], msg: &str) -> String {
    let units = dbmate_units(repo);
    repo.write(
        SNAP,
        pg_snapshot(&units, tables, true)
            .to_json_string()
            .as_bytes(),
    );
    repo.commit_all(msg)
}

fn dbmate_toml() -> String {
    DiagramDoc::new("dbmate", Some(Dialect::PostgreSql)).to_toml_string()
}

fn at(commit: &str) -> BaseChoice {
    BaseChoice::Typed {
        input: commit.to_owned(),
        mode: BaseMode::Tip,
    }
}

fn branch(name: &str, mode: BaseMode) -> BaseChoice {
    BaseChoice::Ref {
        full_name: FullRefName::parse(name).unwrap(),
        mode,
    }
}

fn short(commit: &str) -> &str {
    &commit[..12]
}

/// The review fixture (AE1, AE4):
///
/// - `c0` (trunk): a README only, no migrations folder
/// - `pre` (trunk, tag `pre`): the first migration, no snapshot
/// - `a` (trunk): the snapshot (`users`) and `schemahouse.toml`
/// - `b` (trunk): adds `invoices`
/// - `feature/audit`, forked at `a`: adds `audit_log`; checked out
///
/// `refs/remotes/origin/HEAD` points at `refs/remotes/origin/trunk` (= `b`),
/// so the default base is `origin/trunk`.
struct Fixture {
    repo: Repo,
    c0: String,
    pre: String,
    a: String,
    b: String,
    feature: String,
}

fn fixture() -> Fixture {
    let repo = Repo::new();
    repo.write("README", b"r\n");
    let c0 = repo.commit_all("readme");
    add_migration(&repo, "001_users.sql", "CREATE TABLE users (id int);");
    let pre = repo.commit_all("first migration");
    repo.git(&["tag", "pre"]);
    repo.write(TOML, dbmate_toml().as_bytes());
    let a = commit_built(&repo, &["users"], "snapshot");
    repo.git(&["checkout", "-q", "-b", "feature/audit"]);
    add_migration(&repo, "003_audit.sql", "CREATE TABLE audit_log (id int);");
    let feature = commit_built(&repo, &["users", "audit_log"], "audit");
    repo.git(&["checkout", "-q", "trunk"]);
    add_migration(&repo, "002_invoices.sql", "CREATE TABLE invoices (id int);");
    let b = commit_built(&repo, &["users", "invoices"], "invoices");
    repo.git(&["update-ref", "refs/remotes/origin/trunk", &b]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/trunk",
    ]);
    repo.git(&["checkout", "-q", "feature/audit"]);
    Fixture {
        repo,
        c0,
        pre,
        a,
        b,
        feature,
    }
}

impl Fixture {
    /// A commit on top of `a` (detached) holding `files`; the checkout
    /// returns to `feature/audit`.
    fn variant(&self, files: &[(&str, &[u8])]) -> String {
        self.repo.git(&["checkout", "-q", "--detach", &self.a]);
        for (path, bytes) in files {
            self.repo.write(path, bytes);
        }
        let c = self.repo.commit_all("variant");
        self.repo.git(&["checkout", "-q", "feature/audit"]);
        c
    }

    fn paths(&self) -> ReviewPaths {
        ReviewPaths::of(&open_project(&self.repo, MIG)).expect("project inside the repository")
    }

    fn head_snapshot(&self) -> Snapshot {
        pg_snapshot(&dbmate_units(&self.repo), &["users", "audit_log"], true)
    }

    fn load(&self, choice: &BaseChoice) -> Result<ReviewBase, BaseError> {
        let rec = Recorder::new();
        let result = self.load_with(&rec, choice);
        assert_hardened(&rec.calls());
        result
    }

    fn load_with(&self, rec: &Recorder, choice: &BaseChoice) -> Result<ReviewBase, BaseError> {
        let reader = GitReader::open(rec, self.repo.root(), self.repo.root()).unwrap();
        let snapshot = self.head_snapshot();
        let units = dbmate_units(&self.repo);
        load_base(
            &reader,
            choice,
            &self.paths(),
            &HeadSide {
                snapshot: &snapshot,
                units: &units,
            },
        )
    }
}

fn has_table(base: &ReviewBase, name: &str) -> bool {
    base.snapshot
        .schema
        .tables
        .contains_key(&qn("public", name))
}

// ---------------------------------------------------------------------------
// U2: resolving the base and the header facts

#[test]
fn review_paths_are_repository_relative() {
    require_git!();
    let f = fixture();
    assert_eq!(
        f.paths(),
        ReviewPaths {
            sidecar_dir: MIG.into(),
            migrations_dir: MIG.into(),
        }
    );
    assert_eq!(f.paths().snapshot_path(), SNAP);
    assert_eq!(f.paths().diagram_path(), TOML);
}

/// Covers AE1: the default base is the merge-base with the default branch,
/// so a table the default branch gained later is not in the base.
#[test]
fn default_base_is_the_merge_base_with_the_default_branch() {
    require_git!();
    let f = fixture();
    let base = f.load(&BaseChoice::Default).unwrap();
    assert_eq!(base.base.commit.as_str(), f.a);
    assert_eq!(base.base.mode, BaseMode::MergeBase);
    assert_eq!(base.base.label, "origin/trunk");
    assert_eq!(base.base.short_id(), short(&f.a));
    assert!(!base.base.multiple_merge_bases);
    assert!(!base.base.is_head);
    assert_eq!(
        base.base.describe(),
        format!("origin/trunk (merge-base {})", short(&f.a))
    );
    assert_eq!(base.head.label(), "working copy of feature/audit");
    assert_eq!(base.head.commit.as_ref().unwrap().as_str(), f.feature);
    assert!(has_table(&base, "users"));
    assert!(!has_table(&base, "invoices"));
    assert!(base.doc.is_some());
    assert!(base.notices.is_empty(), "{:?}", base.notices);
    // The same inputs give the same result.
    assert_eq!(f.load(&BaseChoice::Default).unwrap(), base);
}

#[test]
fn detached_head_is_labelled_by_its_short_id() {
    require_git!();
    let f = fixture();
    f.repo.git(&["checkout", "-q", "--detach", &f.feature]);
    let base = f.load(&BaseChoice::Default).unwrap();
    assert_eq!(base.head.branch, None);
    assert_eq!(
        base.head.label(),
        format!("working copy of {}", short(&f.feature))
    );
}

#[test]
fn tip_mode_pins_the_branch_tip() {
    require_git!();
    let f = fixture();
    let base = f.load(&branch("refs/heads/trunk", BaseMode::Tip)).unwrap();
    assert_eq!(base.base.commit.as_str(), f.b);
    assert_eq!(base.base.mode, BaseMode::Tip);
    assert_eq!(base.base.label, "trunk");
    assert_eq!(base.base.describe(), format!("trunk (tip {})", short(&f.b)));
    assert!(has_table(&base, "invoices"));
}

#[test]
fn typed_ref_with_merge_base_mode() {
    require_git!();
    let f = fixture();
    let base = f
        .load(&BaseChoice::Typed {
            input: "trunk".into(),
            mode: BaseMode::MergeBase,
        })
        .unwrap();
    assert_eq!(base.base.commit.as_str(), f.a);
    assert_eq!(base.base.label, "trunk");
}

#[test]
fn invalid_typed_ref_is_refused_before_any_git_call() {
    require_git!();
    let f = fixture();
    let err = f
        .load(&BaseChoice::Typed {
            input: "HEAD@{1}".into(),
            mode: BaseMode::Tip,
        })
        .unwrap_err();
    assert!(
        matches!(err, BaseError::Git(sh_project::GitReadError::InvalidRef(_))),
        "{err:?}"
    );
}

#[test]
fn a_base_equal_to_head_is_valid_and_flagged() {
    require_git!();
    let f = fixture();
    let base = f
        .load(&branch("refs/heads/feature/audit", BaseMode::MergeBase))
        .unwrap();
    assert!(base.base.is_head);
    assert_eq!(base.base.commit.as_str(), f.feature);
}

#[test]
fn no_default_branch_asks_for_a_pick() {
    require_git!();
    let repo = Repo::new();
    repo.git(&["checkout", "-q", "-b", "feature"]);
    add_migration(&repo, "001_users.sql", "CREATE TABLE users (id int);");
    repo.write(TOML, dbmate_toml().as_bytes());
    commit_built(&repo, &["users"], "one");
    let rec = Recorder::new();
    let reader = GitReader::open(&rec, repo.root(), repo.root()).unwrap();
    let snapshot = pg_snapshot(&[], &[], true);
    let paths = ReviewPaths::of(&open_project(&repo, MIG)).unwrap();
    let err = load_base(
        &reader,
        &BaseChoice::Default,
        &paths,
        &HeadSide {
            snapshot: &snapshot,
            units: &[],
        },
    )
    .unwrap_err();
    assert_eq!(err, BaseError::NoDefaultBranch);
    assert_eq!(err.to_string(), "No default branch found; choose a base");
    assert_hardened(&rec.calls());
}

#[test]
fn unrelated_histories_say_no_common_ancestor() {
    require_git!();
    let f = fixture();
    f.repo.git(&["checkout", "-q", "--orphan", "other"]);
    f.repo.write("x.txt", b"x\n");
    f.repo.commit_all("unrelated");
    f.repo.git(&["checkout", "-q", "-f", "feature/audit"]);
    let err = f
        .load(&branch("refs/heads/other", BaseMode::MergeBase))
        .unwrap_err();
    assert_eq!(err, BaseError::NoCommonAncestor);
    assert_eq!(
        err.to_string(),
        "no common ancestor; compare with the tip instead"
    );
}

#[test]
fn shallow_history_without_the_merge_base_says_so() {
    require_git!();
    let f = fixture();
    let tmp = tempfile::tempdir().unwrap();
    git_at(
        tmp.path(),
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            "--no-single-branch",
            &file_url(f.repo.root()),
            "clone",
        ],
    );
    let clone = tmp.path().join("clone");
    let rec = Recorder::new();
    let reader = GitReader::open(&rec, &clone, &clone).unwrap();
    let snapshot = pg_snapshot(&[], &[], true);
    let paths = ReviewPaths {
        sidecar_dir: MIG.into(),
        migrations_dir: MIG.into(),
    };
    let err = load_base(
        &reader,
        &branch("refs/remotes/origin/trunk", BaseMode::MergeBase),
        &paths,
        &HeadSide {
            snapshot: &snapshot,
            units: &[],
        },
    )
    .unwrap_err();
    assert_eq!(err, BaseError::HistoryTooShallow);
    assert_eq!(
        err.to_string(),
        "history too shallow; deepen it with your git tool"
    );
    assert_hardened(&rec.calls());
}

// ---------------------------------------------------------------------------
// U2: reading and validating the base files

/// Covers AE4: a commit that predates the snapshot.
#[test]
fn a_commit_without_a_snapshot_is_no_snapshot() {
    require_git!();
    let f = fixture();
    let err = f
        .load(&BaseChoice::Typed {
            input: "pre".into(),
            mode: BaseMode::Tip,
        })
        .unwrap_err();
    assert_eq!(
        err,
        BaseError::NoSnapshot {
            commit: sh_project::Oid::parse(&f.pre).unwrap(),
        }
    );
    let text = err.to_string();
    assert!(text.contains(short(&f.pre)), "{text}");
    assert!(text.contains("schemahouse.snapshot.json"), "{text}");
}

#[test]
fn a_commit_without_the_project_folder_is_folder_absent() {
    require_git!();
    let f = fixture();
    let err = f.load(&at(&f.c0)).unwrap_err();
    assert_eq!(
        err,
        BaseError::FolderAbsent {
            commit: sh_project::Oid::parse(&f.c0).unwrap(),
            folder: MIG.into(),
        }
    );
    let no_snapshot = BaseError::NoSnapshot {
        commit: sh_project::Oid::parse(&f.c0).unwrap(),
    };
    assert_ne!(err.to_string(), no_snapshot.to_string());
    assert!(err.to_string().contains(MIG));
}

#[test]
fn a_snapshot_with_conflict_markers_is_invalid() {
    require_git!();
    let f = fixture();
    let c = f.variant(&[(
        SNAP,
        b"{\n<<<<<<< ours\n  \"a\": 1\n=======\n  \"a\": 2\n>>>>>>> theirs\n}\n",
    )]);
    match f.load(&at(&c)).unwrap_err() {
        BaseError::Invalid { file, reason } => {
            assert_eq!(file, "schemahouse.snapshot.json");
            assert!(reason.contains("line 2"), "{reason}");
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn a_git_lfs_pointer_is_invalid() {
    require_git!();
    let f = fixture();
    let c = f.variant(&[(
        SNAP,
        b"version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 12345\n",
    )]);
    let err = f.load(&at(&c)).unwrap_err();
    assert_eq!(
        err,
        BaseError::Invalid {
            file: "schemahouse.snapshot.json".into(),
            reason: "stored in Git LFS; not readable without a checkout".into(),
        }
    );
}

#[test]
fn a_snapshot_from_a_newer_format_is_invalid() {
    require_git!();
    let f = fixture();
    let text = pg_snapshot(&[], &["users"], true).to_json_string();
    let newer = text.replacen("\"format_version\": 1", "\"format_version\": 99", 1);
    assert_ne!(newer, text, "fixture did not change the format version");
    let c = f.variant(&[(SNAP, newer.as_bytes())]);
    match f.load(&at(&c)).unwrap_err() {
        BaseError::Invalid { file, reason } => {
            assert_eq!(file, "schemahouse.snapshot.json");
            assert!(reason.contains("newer SchemaHouse"), "{reason}");
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
}

/// The format-version policy: unknown keys load for display, flagged.
#[test]
fn a_snapshot_with_unknown_keys_loads_with_a_notice() {
    require_git!();
    let f = fixture();
    let text = pg_snapshot(&[], &["users"], true).to_json_string();
    let future = text.replacen("{\n", "{\n  \"zz_future\": 1,\n", 1);
    let c = f.variant(&[(SNAP, future.as_bytes())]);
    let base = f.load(&at(&c)).unwrap();
    assert!(has_table(&base, "users"));
    match base.notices.as_slice() {
        [sh_project::BaseNotice::ReadOnly { file, message }] => {
            assert_eq!(file, "schemahouse.snapshot.json");
            assert!(message.contains("zz_future"), "{message}");
        }
        other => panic!("expected one read-only notice, got {other:?}"),
    }
}

#[test]
fn a_missing_base_toml_loads_without_a_layout() {
    require_git!();
    let f = fixture();
    f.repo.git(&["checkout", "-q", "--detach", &f.a]);
    f.repo.git(&["rm", "-q", TOML]);
    let c = f.repo.commit_all("no toml");
    f.repo.git(&["checkout", "-q", "feature/audit"]);
    let base = f.load(&at(&c)).unwrap();
    assert_eq!(base.doc, None);
    assert!(has_table(&base, "users"));
}

#[test]
fn an_invalid_base_toml_is_invalid() {
    require_git!();
    let f = fixture();
    let c = f.variant(&[(TOML, b"this is = = not toml\n")]);
    match f.load(&at(&c)).unwrap_err() {
        BaseError::Invalid { file, .. } => assert_eq!(file, "schemahouse.toml"),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn an_oversized_snapshot_is_too_large_without_reading_it() {
    require_git!();
    let f = fixture();
    let cap = sh_model::limits::MAX_SNAPSHOT_FILE_BYTES;
    let big = vec![b' '; cap as usize + 1];
    let c = f.variant(&[(SNAP, &big)]);
    let rec = Recorder::new();
    let err = f.load_with(&rec, &at(&c)).unwrap_err();
    assert_eq!(
        err,
        BaseError::TooLarge {
            file: "schemahouse.snapshot.json".into(),
            size: cap + 1,
        }
    );
    assert!(
        !rec.calls()
            .iter()
            .any(|args| args.iter().any(|a| a == "--batch")),
        "the oversized blob was transferred"
    );
}

/// Covers AE6.
#[test]
fn provenance_differences_are_named() {
    require_git!();
    let f = fixture();
    let rec = Recorder::new();
    let reader = GitReader::open(&rec, f.repo.root(), f.repo.root()).unwrap();
    let mut head = f.head_snapshot();
    head.provenance.executed = false;
    head.provenance.introspector_version = "test/2".into();
    let units = dbmate_units(&f.repo);
    let base = load_base(
        &reader,
        &BaseChoice::Default,
        &f.paths(),
        &HeadSide {
            snapshot: &head,
            units: &units,
        },
    )
    .unwrap();
    match base.notices.as_slice() {
        [sh_project::BaseNotice::ProvenanceDiffers(d)] => {
            assert_eq!(d.executed, Some((true, false)));
            assert_eq!(d.dialect, None);
            assert_eq!(
                d.introspector_version,
                Some(("test/1".into(), "test/2".into()))
            );
        }
        other => panic!("expected one provenance notice, got {other:?}"),
    }
    let text = base.notices[0].to_string();
    assert!(text.contains("executed versus parse-only"), "{text}");
    assert!(text.contains("test/1 versus test/2"), "{text}");
    assert!(text.contains("may come from"), "{text}");
}

/// KTD9: renames come from head migrations that are built into the head
/// snapshot and absent from the base; an unbuilt one on disk never counts.
#[test]
fn explicit_renames_come_from_built_head_migrations_only() {
    require_git!();
    let f = fixture();
    add_migration(
        &f.repo,
        "004_rename.sql",
        "ALTER TABLE users RENAME TO accounts;",
    );
    let built = dbmate_units(&f.repo);
    let head = pg_snapshot(&built, &["accounts", "audit_log"], true);
    add_migration(
        &f.repo,
        "005_unbuilt.sql",
        "ALTER TABLE accounts RENAME TO members;",
    );
    let on_disk = dbmate_units(&f.repo);
    assert_eq!(on_disk.len(), built.len() + 1);
    let rec = Recorder::new();
    let reader = GitReader::open(&rec, f.repo.root(), f.repo.root()).unwrap();
    let base = load_base(
        &reader,
        &BaseChoice::Default,
        &f.paths(),
        &HeadSide {
            snapshot: &head,
            units: &on_disk,
        },
    )
    .unwrap();
    assert_eq!(
        base.renames,
        vec![(qn("public", "users"), qn("public", "accounts"))]
    );
}

/// Covers AE8 (partial-clone variant): the base snapshot blob was never
/// fetched. Nothing is fetched and the review says it is not local.
#[test]
fn an_unfetched_base_snapshot_is_not_local() {
    require_git!();
    let f = fixture();
    let tmp = tempfile::tempdir().unwrap();
    let url = promisor(&f.repo, tmp.path());
    git_at(
        tmp.path(),
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            "--no-checkout",
            "--branch",
            "feature/audit",
            &url,
            "clone",
        ],
    );
    let clone = tmp.path().join("clone");
    let marker = tmp.path().join("marker");
    git_at(
        &clone,
        &[
            "config",
            "remote.origin.uploadpack",
            &marker_command(&marker),
        ],
    );
    let rec = Recorder::new();
    let reader = GitReader::open(&rec, &clone, &clone).unwrap();
    let snapshot = pg_snapshot(&[], &[], true);
    let err = load_base(
        &reader,
        &at(&f.a),
        &ReviewPaths {
            sidecar_dir: MIG.into(),
            migrations_dir: MIG.into(),
        },
        &HeadSide {
            snapshot: &snapshot,
            units: &[],
        },
    )
    .unwrap_err();
    match &err {
        BaseError::NotLocal { what } => assert_eq!(what, "schemahouse.snapshot.json"),
        other => panic!("expected NotLocal, got {other:?}"),
    }
    assert!(err.to_string().contains("fetch"), "{err}");
    assert!(!marker.exists(), "a lazy fetch ran: {:#?}", rec.calls());
    assert_hardened(&rec.calls());
}

/// A bare "remote" of `repo` that serves partial clones; its URL.
fn promisor(repo: &Repo, dir: &Path) -> String {
    git_at(
        dir,
        &[
            "clone",
            "-q",
            "--bare",
            &file_url(repo.root()),
            "remote.git",
        ],
    );
    let remote = dir.join("remote.git");
    git_at(&remote, &["config", "uploadpack.allowFilter", "true"]);
    git_at(
        &remote,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    file_url(&remote)
}

// ---------------------------------------------------------------------------
// U3: base snapshot staleness (KTD8)

/// Runs the staleness check of `base` with a fresh temporary parent, and
/// asserts nothing is left behind in it.
fn stale_with(
    runner: &dyn GitRunner,
    repo_root: &Path,
    base: &ReviewBase,
    paths: &ReviewPaths,
    head_adapter: &str,
    registry: &Registry,
) -> Staleness {
    let parent = tempfile::tempdir().unwrap();
    let reader = GitReader::open(runner, repo_root, repo_root).unwrap();
    let result = check_staleness(
        &reader,
        base,
        paths,
        head_adapter,
        registry,
        Some(parent.path()),
    );
    let left: Vec<_> = std::fs::read_dir(parent.path()).unwrap().collect();
    assert!(left.is_empty(), "temporary files left behind: {left:?}");
    result
}

/// A [`ReviewBase`] for `commit` holding `snapshot` and `doc`, as U2 would
/// have loaded it.
fn review_base_at(commit: &str, snapshot: Snapshot, doc: Option<DiagramDoc>) -> ReviewBase {
    ReviewBase {
        base: BaseFacts {
            commit: sh_project::Oid::parse(commit).unwrap(),
            label: "base".into(),
            mode: BaseMode::Tip,
            multiple_merge_bases: false,
            is_head: false,
        },
        head: HeadFacts {
            branch: None,
            commit: None,
        },
        snapshot,
        doc,
        notices: Vec::new(),
        renames: Vec::new(),
    }
}

fn dbmate_paths() -> ReviewPaths {
    ReviewPaths {
        sidecar_dir: MIG.into(),
        migrations_dir: MIG.into(),
    }
}

/// A dbmate repository with `n` migrations committed, plus the snapshot
/// built from the first `built` of them. Returns the repo, the commit and
/// the snapshot.
fn dbmate_repo(n: usize, built: usize) -> (Repo, String, Snapshot) {
    let repo = Repo::new();
    repo.write(TOML, dbmate_toml().as_bytes());
    for i in 1..=n {
        add_migration(
            &repo,
            &format!("{i:03}_t{i}.sql"),
            &format!("CREATE TABLE t{i} (id int);"),
        );
    }
    let units = dbmate_units(&repo);
    let snapshot = pg_snapshot(&units[..built], &["t1"], true);
    repo.write(SNAP, snapshot.to_json_string().as_bytes());
    let commit = repo.commit_all("migrations");
    (repo, commit, snapshot)
}

/// Checks the base at `commit` (layout from the commit's toml) with the
/// real git, recorded and hardened.
fn stale(repo: &Repo, commit: &str, snapshot: &Snapshot) -> Staleness {
    let rec = Recorder::new();
    let base = review_base_at(commit, snapshot.clone(), Some(dbmate_doc()));
    let result = stale_with(
        &rec,
        repo.root(),
        &base,
        &dbmate_paths(),
        "dbmate",
        &default_registry(),
    );
    assert_hardened(&rec.calls());
    result
}

fn dbmate_doc() -> DiagramDoc {
    DiagramDoc::new("dbmate", Some(Dialect::PostgreSql))
}

/// Staleness agrees with `detect_drift` on the same units.
fn assert_agrees_with_drift(result: &Staleness, snapshot: &Snapshot, units: &[MigrationUnit]) {
    let in_sync = detect_drift(&snapshot.built_from, units) == Drift::InSync;
    assert_eq!(*result == Staleness::Fresh, in_sync, "{result:?}");
}

/// Covers AE3.
#[test]
fn a_snapshot_built_from_fewer_migrations_is_stale() {
    require_git!();
    let (repo, commit, snapshot) = dbmate_repo(30, 28);
    let result = stale(&repo, &commit, &snapshot);
    assert_eq!(
        result,
        Staleness::Stale {
            missing: 2,
            differing: 0,
            extra: 0,
            settings_differ: false,
        }
    );
    assert_eq!(
        result.notice().unwrap(),
        "Base snapshot is stale: 2 migrations at this commit are not in it"
    );
    assert_agrees_with_drift(&result, &snapshot, &dbmate_units(&repo));
}

#[test]
fn a_snapshot_built_from_every_migration_is_fresh() {
    require_git!();
    let (repo, commit, snapshot) = dbmate_repo(3, 3);
    let result = stale(&repo, &commit, &snapshot);
    assert_eq!(result, Staleness::Fresh);
    assert_eq!(result.notice(), None);
    assert_agrees_with_drift(&result, &snapshot, &dbmate_units(&repo));
}

#[test]
fn a_changed_down_section_is_still_fresh() {
    require_git!();
    let (repo, _, snapshot) = dbmate_repo(2, 2);
    let path = format!("{MIG}/001_t1.sql");
    repo.write(
        &path,
        b"-- migrate:up\nCREATE TABLE t1 (id int);\n\n-- migrate:down\nDROP TABLE t1;\n",
    );
    let commit = repo.commit_all("edit down");
    let result = stale(&repo, &commit, &snapshot);
    assert_eq!(result, Staleness::Fresh);
    assert_agrees_with_drift(&result, &snapshot, &dbmate_units(&repo));
}

#[test]
fn a_changed_up_section_differs() {
    require_git!();
    let (repo, _, snapshot) = dbmate_repo(2, 2);
    add_migration(&repo, "001_t1.sql", "CREATE TABLE t1 (id bigint);");
    let commit = repo.commit_all("edit up");
    let result = stale(&repo, &commit, &snapshot);
    assert_eq!(
        result,
        Staleness::Stale {
            missing: 0,
            differing: 1,
            extra: 0,
            settings_differ: false,
        }
    );
    assert_eq!(
        result.notice().unwrap(),
        "Base snapshot is stale: 1 migration at this commit differs from it"
    );
    assert_agrees_with_drift(&result, &snapshot, &dbmate_units(&repo));
}

#[test]
fn a_deleted_migration_counts_as_differing() {
    require_git!();
    let (repo, _, snapshot) = dbmate_repo(2, 2);
    std::fs::remove_file(repo.root().join(MIG).join("002_t2.sql")).unwrap();
    let commit = repo.commit_all("delete");
    let result = stale(&repo, &commit, &snapshot);
    assert_eq!(
        result,
        Staleness::Stale {
            missing: 0,
            differing: 0,
            extra: 1,
            settings_differ: false,
        }
    );
    assert_eq!(
        result.notice().unwrap(),
        "Base snapshot is stale: 1 migration at this commit differs from it"
    );
    assert_agrees_with_drift(&result, &snapshot, &dbmate_units(&repo));
}

/// Adds `path` with `content` and `mode` to the index only (names this
/// file system cannot hold, symlinks), then commits.
fn commit_index_entries(repo: &Repo, entries: &[(&str, &str, &[u8])], msg: &str) -> String {
    for (mode, path, content) in entries {
        let oid = git_stdin(repo.root(), &["hash-object", "-w", "--stdin"], content);
        git_at(
            repo.root(),
            &[
                "-c",
                "core.protectNTFS=false",
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("{mode},{oid},{path}"),
            ],
        );
    }
    repo.git(&["commit", "-q", "-m", msg]);
    repo.git(&["rev-parse", "HEAD"])
}

#[test]
fn symlinks_and_subfolders_are_skipped() {
    require_git!();
    let (repo, _, snapshot) = dbmate_repo(2, 2);
    let commit = commit_index_entries(
        &repo,
        &[
            ("120000", "db/migrations/009_link.sql", b"001_t1.sql"),
            (
                "100644",
                "db/migrations/sub/010_nested.sql",
                mig("CREATE TABLE nested (id int);").as_bytes(),
            ),
        ],
        "link and subfolder",
    );
    assert_eq!(stale(&repo, &commit, &snapshot), Staleness::Fresh);
}

#[test]
fn names_this_system_cannot_hold_are_not_checked() {
    require_git!();
    let tab_name = "db/migrations/011_a\tb.sql";
    let cases: [(&[&str], &str); 6] = [
        (&["db/migrations/CON.sql"], "CON.sql"),
        (&["db/migrations/com1.txt.sql"], "com1.txt.sql"),
        (&["db/migrations/012_a.sql."], "012_a.sql."),
        (&["db/migrations/013_a?.sql"], "013_a?.sql"),
        (&[tab_name], "011_a"),
        (
            &["db/migrations/014_x.sql", "db/migrations/014_X.sql"],
            "014_",
        ),
    ];
    for (paths, named) in cases {
        let (repo, _, snapshot) = dbmate_repo(1, 1);
        let body = mig("SELECT 1;");
        let entries: Vec<(&str, &str, &[u8])> = paths
            .iter()
            .map(|p| ("100644", *p, body.as_bytes()))
            .collect();
        let commit = commit_index_entries(&repo, &entries, "bad name");
        match stale(&repo, &commit, &snapshot) {
            Staleness::NotChecked { reason } => {
                assert!(reason.contains(named), "{paths:?}: {reason}")
            }
            other => panic!("{paths:?}: expected NotChecked, got {other:?}"),
        }
    }
}

/// Stands in for an 8.3 short-name or normalisation collision: the file
/// already exists, so `create_new` fails.
#[test]
fn an_existing_file_in_the_temporary_directory_is_not_checked() {
    require_git!();
    let (repo, commit, snapshot) = dbmate_repo(2, 2);
    let root = tempfile::tempdir().unwrap();
    let clash = root.path().join("db/migrations/002_t2.sql");
    std::fs::create_dir_all(clash.parent().unwrap()).unwrap();
    std::fs::write(&clash, b"x").unwrap();
    let rec = Recorder::new();
    let reader = GitReader::open(&rec, repo.root(), repo.root()).unwrap();
    let base = review_base_at(&commit, snapshot, Some(dbmate_doc()));
    match check_staleness_in(
        &reader,
        &base,
        &dbmate_paths(),
        "dbmate",
        &default_registry(),
        root.path(),
    ) {
        Staleness::NotChecked { reason } => assert!(reason.contains("002_t2.sql"), "{reason}"),
        other => panic!("expected NotChecked, got {other:?}"),
    }
}

#[test]
fn an_unknown_adapter_in_the_base_toml_is_not_checked() {
    require_git!();
    let (repo, commit, snapshot) = dbmate_repo(2, 2);
    let rec = Recorder::new();
    let base = review_base_at(
        &commit,
        snapshot,
        Some(DiagramDoc::new("liquibase-xml", Some(Dialect::PostgreSql))),
    );
    let result = stale_with(
        &rec,
        repo.root(),
        &base,
        &dbmate_paths(),
        "dbmate",
        &default_registry(),
    );
    match &result {
        Staleness::NotChecked { reason } => assert!(reason.contains("liquibase-xml"), "{reason}"),
        other => panic!("expected NotChecked, got {other:?}"),
    }
    assert_eq!(
        result.notice().unwrap(),
        format!(
            "Base snapshot freshness not checked: {}",
            match &result {
                Staleness::NotChecked { reason } => reason.as_str(),
                _ => unreachable!(),
            }
        )
    );
}

#[test]
fn without_a_base_toml_the_head_adapter_is_used() {
    require_git!();
    let (repo, commit, snapshot) = dbmate_repo(2, 1);
    let rec = Recorder::new();
    let base = review_base_at(&commit, snapshot, None);
    let result = stale_with(
        &rec,
        repo.root(),
        &base,
        &dbmate_paths(),
        "dbmate",
        &default_registry(),
    );
    assert_eq!(
        result,
        Staleness::Stale {
            missing: 1,
            differing: 0,
            extra: 0,
            settings_differ: false,
        }
    );
}

/// Rewrites the size column of `ls-tree -l` output.
struct InflatedSizes {
    inner: Recorder,
    size: u64,
}

impl GitRunner for InflatedSizes {
    fn run(&self, inv: &GitInvocation<'_>) -> Result<GitOutput, GitRunError> {
        let mut out = self.inner.run(inv)?;
        let is_sized_ls_tree =
            inv.args.iter().any(|a| a == "ls-tree") && inv.args.iter().any(|a| a == "-l");
        if is_sized_ls_tree {
            let mut stdout = Vec::new();
            for record in out.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
                let tab = record.iter().position(|b| *b == b'\t').unwrap();
                let meta = String::from_utf8_lossy(&record[..tab]);
                let fields: Vec<&str> = meta.split_whitespace().collect();
                let size = if fields[1] == "blob" {
                    self.size.to_string()
                } else {
                    fields[3].to_owned()
                };
                stdout.extend_from_slice(
                    format!("{} {} {} {size}\t", fields[0], fields[1], fields[2]).as_bytes(),
                );
                stdout.extend_from_slice(&record[tab + 1..]);
                stdout.push(0);
            }
            out.stdout = stdout;
        }
        Ok(out)
    }
}

#[test]
fn migrations_over_the_total_size_cap_are_not_checked() {
    require_git!();
    let (repo, commit, snapshot) = dbmate_repo(40, 40);
    let runner = InflatedSizes {
        inner: Recorder::new(),
        size: 15 << 20,
    };
    let base = review_base_at(&commit, snapshot, Some(dbmate_doc()));
    let result = stale_with(
        &runner,
        repo.root(),
        &base,
        &dbmate_paths(),
        "dbmate",
        &default_registry(),
    );
    match result {
        Staleness::NotChecked { reason } => assert!(reason.contains("512 MiB"), "{reason}"),
        other => panic!("expected NotChecked, got {other:?}"),
    }
    let calls = runner.inner.calls();
    assert!(
        !calls.iter().any(|args| args.iter().any(|a| a == "--batch")),
        "blobs were read: {calls:#?}"
    );
    assert_hardened(&calls);
}

#[test]
fn an_unfetched_migration_blob_is_not_checked() {
    require_git!();
    let (repo, commit, snapshot) = dbmate_repo(2, 2);
    let tmp = tempfile::tempdir().unwrap();
    let url = promisor(&repo, tmp.path());
    git_at(
        tmp.path(),
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            "--no-checkout",
            "--branch",
            "trunk",
            &url,
            "clone",
        ],
    );
    let clone = tmp.path().join("clone");
    let marker = tmp.path().join("marker");
    git_at(
        &clone,
        &[
            "config",
            "remote.origin.uploadpack",
            &marker_command(&marker),
        ],
    );
    let rec = Recorder::new();
    let base = review_base_at(&commit, snapshot, Some(dbmate_doc()));
    match stale_with(
        &rec,
        &clone,
        &base,
        &dbmate_paths(),
        "dbmate",
        &default_registry(),
    ) {
        Staleness::NotChecked { reason } => {
            assert!(reason.contains("not available locally"), "{reason}")
        }
        other => panic!("expected NotChecked, got {other:?}"),
    }
    assert!(!marker.exists(), "a lazy fetch ran: {:#?}", rec.calls());
    assert_hardened(&rec.calls());
}

/// Records which adapter methods were called and what an upward `.env`
/// search found.
#[derive(Default)]
struct Calls {
    hints: bool,
    dump: bool,
    env_found: Vec<std::path::PathBuf>,
}

struct RecordingAdapter(Arc<Mutex<Calls>>);

impl MigrationAdapter for RecordingAdapter {
    fn id(&self) -> &'static str {
        "recording"
    }
    fn display_name(&self) -> &'static str {
        "Recording"
    }
    fn detect(&self, _folder: &SourceFolder) -> Confidence {
        Confidence::NotDetected
    }
    fn units(&self, folder: &SourceFolder) -> Result<Vec<MigrationUnit>, AdapterError> {
        self.0.lock().unwrap().env_found = folder.find_upward(|n| n == ".env");
        let mut units = Vec::new();
        for entry in folder.entries()? {
            if entry.name.ends_with(".sql") {
                let sql = folder.read_migration_file(&entry.path)?;
                units.push(MigrationUnit::new(
                    entry.name.clone(),
                    entry.name.clone(),
                    entry.path.clone(),
                    sql,
                    true,
                ));
            }
        }
        Ok(units)
    }
    fn dialect_hints(&self, _folder: &SourceFolder) -> DialectHints {
        self.0.lock().unwrap().hints = true;
        DialectHints::default()
    }
    fn sidecar_location(&self, _folder: &SourceFolder) -> SidecarLocation {
        SidecarLocation::Folder
    }
    fn is_migration_file(&self, _path: &Path) -> bool {
        false
    }
    fn schema_dump(&self, _folder: &SourceFolder) -> Result<Option<SchemaDump>, AdapterError> {
        self.0.lock().unwrap().dump = true;
        Ok(None)
    }
}

/// The adapter's `dialect_hints` and `schema_dump` are never called, and
/// the upward search stops at the temporary root: a `.env` above it is
/// never seen.
#[test]
fn only_units_are_read_and_nothing_above_the_temporary_root() {
    require_git!();
    let repo = Repo::new();
    repo.write(".env", b"DATABASE_URL=postgres://x\n");
    repo.write(&format!("{MIG}/001.sql"), b"CREATE TABLE a (id int);\n");
    let calls = Arc::new(Mutex::new(Calls::default()));
    let mut registry = default_registry();
    registry.register(Box::new(RecordingAdapter(calls.clone())));
    let units = RecordingAdapter(Arc::default())
        .units(&folder_of(&repo, MIG))
        .unwrap();
    let snapshot = pg_snapshot(&units, &["a"], true);
    let commit = repo.commit_all("recording");

    let parent = tempfile::tempdir().unwrap();
    std::fs::write(parent.path().join(".env"), b"DATABASE_URL=mysql://x\n").unwrap();
    let rec = Recorder::new();
    let reader = GitReader::open(&rec, repo.root(), repo.root()).unwrap();
    let base = review_base_at(
        &commit,
        snapshot,
        Some(DiagramDoc::new("recording", Some(Dialect::PostgreSql))),
    );
    let result = check_staleness(
        &reader,
        &base,
        &dbmate_paths(),
        "dbmate",
        &registry,
        Some(parent.path()),
    );
    assert_eq!(result, Staleness::Fresh);
    let calls = calls.lock().unwrap();
    assert!(!calls.hints, "dialect_hints was called");
    assert!(!calls.dump, "schema_dump was called");
    assert!(calls.env_found.is_empty(), "found {:?}", calls.env_found);
    let left: Vec<_> = std::fs::read_dir(parent.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, [std::ffi::OsString::from(".env")]);
}

// Flyway and Diesel: recursive folders and context files.

/// A repository holding a copy of `fixtures/<name>` at its root; the
/// project is opened on `dir`.
fn fixture_repo(name: &str) -> Repo {
    let repo = Repo::new();
    common::copy_dir(
        &common::repo_root().join("fixtures").join(name),
        repo.root(),
    );
    repo
}

/// The units and context fingerprint `adapter` reads from the working tree.
fn built_snapshot(repo: &Repo, dir: &str, adapter: &dyn MigrationAdapter) -> Snapshot {
    let folder = folder_of(repo, dir);
    let units = adapter.units(&folder).unwrap();
    let files = adapter.context_files(&folder).unwrap();
    let mut snapshot = pg_snapshot(&units, &["users"], true);
    snapshot.provenance.context_fingerprint =
        sh_sources::context_fingerprint(&folder, &files).unwrap();
    snapshot
}

fn paths_of(repo: &Repo, dir: &str) -> ReviewPaths {
    ReviewPaths::of(&open_project(repo, dir)).unwrap()
}

#[test]
fn flyway_settings_changed_after_the_build_are_stale_only_with_a_context_fingerprint() {
    require_git!();
    let repo = fixture_repo("flyway-schemas-postgres");
    let adapter = sh_sources::FlywayAdapter;
    let snapshot = built_snapshot(&repo, "sql", &adapter);
    assert!(snapshot.provenance.context_fingerprint.is_some());
    let paths = paths_of(&repo, "sql");
    let built = repo.commit_all("flyway");

    let rec = Recorder::new();
    let fresh = stale_with(
        &rec,
        repo.root(),
        &review_base_at(&built, snapshot.clone(), None),
        &paths,
        adapter.id(),
        &default_registry(),
    );
    assert_eq!(fresh, Staleness::Fresh);

    let toml = std::fs::read_to_string(repo.root().join("flyway.toml")).unwrap();
    repo.write(
        "flyway.toml",
        toml.replace("user = \"app\"", "user = \"other\"")
            .as_bytes(),
    );
    let changed = repo.commit_all("settings");
    let result = stale_with(
        &rec,
        repo.root(),
        &review_base_at(&changed, snapshot.clone(), None),
        &paths,
        adapter.id(),
        &default_registry(),
    );
    assert_eq!(
        result,
        Staleness::Stale {
            missing: 0,
            differing: 0,
            extra: 0,
            settings_differ: true,
        }
    );
    assert_eq!(
        result.notice().unwrap(),
        "Base snapshot is stale: migration settings differ"
    );

    let mut without = snapshot;
    without.provenance.context_fingerprint = None;
    let result = stale_with(
        &rec,
        repo.root(),
        &review_base_at(&changed, without, None),
        &paths,
        adapter.id(),
        &default_registry(),
    );
    assert_eq!(result, Staleness::Fresh);
    assert_hardened(&rec.calls());
}

#[test]
fn a_flyway_location_nested_three_levels_deep_is_read_with_one_listing() {
    require_git!();
    let repo = fixture_repo("flyway-schemas-postgres");
    repo.write(
        "sql/a/b/c/V3__deep.sql",
        b"CREATE TABLE app.deep (id int);\n",
    );
    let adapter = sh_sources::FlywayAdapter;
    let snapshot = built_snapshot(&repo, "sql", &adapter);
    assert!(
        snapshot.built_from.iter().any(|b| b.unit_id.contains('3')),
        "{:?}",
        snapshot.built_from
    );
    let paths = paths_of(&repo, "sql");
    let commit = repo.commit_all("deep");
    let rec = Recorder::new();
    let result = stale_with(
        &rec,
        repo.root(),
        &review_base_at(&commit, snapshot, None),
        &paths,
        adapter.id(),
        &default_registry(),
    );
    assert_eq!(result, Staleness::Fresh);
    let recursive = rec
        .calls()
        .into_iter()
        .filter(|args| args.iter().any(|a| a == "ls-tree") && args.iter().any(|a| a == "-r"))
        .count();
    assert_eq!(recursive, 1);
    assert_hardened(&rec.calls());
}

/// One subfolder per migration plus `metadata.toml` and `diesel.toml`:
/// the materialised folder yields the units the head adapter reads from
/// the same commit.
#[test]
fn a_diesel_folder_is_materialised_recursively() {
    require_git!();
    let repo = fixture_repo("diesel-postgres");
    let adapter = sh_sources::DieselAdapter;
    let snapshot = built_snapshot(&repo, "migrations", &adapter);
    assert!(snapshot.built_from.len() >= 3, "{:?}", snapshot.built_from);
    let paths = paths_of(&repo, "migrations");
    let commit = repo.commit_all("diesel");
    let rec = Recorder::new();
    let result = stale_with(
        &rec,
        repo.root(),
        &review_base_at(&commit, snapshot, None),
        &paths,
        adapter.id(),
        &default_registry(),
    );
    assert_eq!(result, Staleness::Fresh);
    assert_hardened(&rec.calls());
}
