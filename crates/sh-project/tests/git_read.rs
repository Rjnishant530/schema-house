//! Migration-review plan U1: the hardened read-only git reader (KTD1 to
//! KTD4, KTD6). Temp-repo tests skip with a `SKIPPED:` note when git is
//! missing or older than 2.44. Real runs go through a recording runner and
//! end by asserting the hardening prefix and the forbidden-argument rules.

#[macro_use]
#[path = "common/git_repo.rs"]
mod git_repo;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use git_repo::{
    Recorder, Repo, assert_hardened, file_url, git_at, git_stdin, is_preflight_read,
    marker_command, marker_script, network_cases, sh_path, slow_program,
};
use sh_project::git::{
    GitInvocation, GitLimits, GitOutput, GitRunError, GitRunner, HARDENING_ARGS,
};
use sh_project::git_read::MAX_LOG_COMMITS;
use sh_project::{
    BlobRead, CancelToken, Checkout, DirRead, FullRefName, GitReadError, GitReader, MergeBase, Oid,
    ProcessGitRunner, RefKind, TreeEntryKind, UnavailableReason, WorktreeHead,
};

const SNAP: &str = "db/schemahouse.snapshot.json";
const MIB: u64 = 1 << 20;

fn oid(s: &str) -> Oid {
    Oid::parse(s).unwrap_or_else(|| panic!("not an id: {s:?}"))
}

fn open<'a>(runner: &'a dyn GitRunner, repo: &Repo) -> GitReader<'a> {
    GitReader::open(runner, repo.root(), repo.root()).unwrap()
}

/// A repository with history on `trunk` and a branch `main` forked from it:
///
/// - c1 (trunk): adds `db/m/1.sql`, `db/m/2.sql`, the snapshot
/// - c2 (trunk): deletes `db/m/2.sql`, adds `notes.txt`
/// - c3 (trunk): re-adds `db/m/2.sql`, moves `old/3.sql` → `db/m/3.sql`
///   (`old/3.sql` was added in c1 too)
/// - main: forked at c2, one commit
struct Fixture {
    repo: Repo,
    c1: String,
    c2: String,
    c3: String,
    main: String,
}

fn fixture() -> Fixture {
    let repo = Repo::new();
    repo.write("db/m/1.sql", b"create table a (id int);\n");
    repo.write("db/m/2.sql", b"create table b (id int);\n");
    repo.write("old/3.sql", b"create table c (id int);\n");
    repo.write(SNAP, b"{\"v\": 1}\n");
    let c1 = repo.commit_all("first: add migrations");
    std::fs::remove_file(repo.root().join("db/m/2.sql")).unwrap();
    repo.write("notes.txt", b"n\n");
    let c2 = repo.commit_all("second");
    repo.git(&["branch", "main"]);
    repo.write("db/m/2.sql", b"create table b2 (id int);\n");
    repo.git(&["mv", "old/3.sql", "db/m/3.sql"]);
    repo.write(SNAP, b"{\"v\": 3}\n");
    let c3 = repo.commit_all("third");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("other.txt", b"o\n");
    let main = repo.commit_all("on main");
    repo.git(&["checkout", "-q", "trunk"]);
    Fixture {
        repo,
        c1,
        c2,
        c3,
        main,
    }
}

// ---------------------------------------------------------------------------
// Happy path

#[test]
fn resolve_commit_returns_the_full_id() {
    require_git!();
    let f = fixture();
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    assert_eq!(r.resolve_commit("main").unwrap(), oid(&f.main));
    assert_eq!(r.resolve_commit("trunk").unwrap(), oid(&f.c3));
    assert_eq!(r.resolve_commit("refs/heads/main").unwrap(), oid(&f.main));
    assert_eq!(r.resolve_commit("trunk~1").unwrap(), oid(&f.c2));
    assert_eq!(r.resolve_commit(&f.c1[..7]).unwrap(), oid(&f.c1));
    assert_eq!(r.resolve_commit(&f.c1).unwrap(), oid(&f.c1));
    assert_eq!(r.resolve_commit("nope"), Err(GitReadError::NotFound));
    assert_eq!(r.resolve_commit("trunk~50"), Err(GitReadError::NotFound));
    let head = r.head().unwrap();
    assert_eq!(head.branch.as_deref(), Some("trunk"));
    assert_eq!(head.commit, Some(oid(&f.c3)));
    assert!(!r.is_shallow().unwrap());
    assert_eq!(r.prefix(), "");
    assert_hardened(&rec.calls());
}

#[test]
fn main_tilde_three_resolves() {
    require_git!();
    let repo = Repo::new();
    let mut ids = Vec::new();
    for i in 0..4 {
        repo.write("f", format!("{i}\n").as_bytes());
        ids.push(repo.commit_all(&format!("c{i}")));
    }
    repo.git(&["branch", "main"]);
    let rec = Recorder::new();
    let r = open(&rec, &repo);
    assert_eq!(r.resolve_commit("main~3").unwrap(), oid(&ids[0]));
    assert_hardened(&rec.calls());
}

#[test]
fn merge_base_returns_the_fork_point() {
    require_git!();
    let f = fixture();
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    assert_eq!(
        r.merge_base(&oid(&f.c3), &oid(&f.main)).unwrap(),
        MergeBase::One(oid(&f.c2))
    );
    // A merge-base equal to one side is valid.
    assert_eq!(
        r.merge_base(&oid(&f.c3), &oid(&f.c1)).unwrap(),
        MergeBase::One(oid(&f.c1))
    );
    assert_hardened(&rec.calls());
}

#[test]
fn unrelated_histories_have_no_merge_base() {
    require_git!();
    let f = fixture();
    f.repo.git(&["checkout", "-q", "--orphan", "lonely"]);
    f.repo.write("x", b"x\n");
    let lonely = f.repo.commit_all("lonely");
    f.repo.git(&["checkout", "-q", "trunk"]);
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    assert_eq!(
        r.merge_base(&oid(&f.c3), &oid(&lonely)).unwrap(),
        MergeBase::Unrelated
    );
}

#[test]
fn several_merge_bases_pick_the_lowest_id() {
    require_git!();
    // Criss-cross: a and b each merge the other's first commit.
    let repo = Repo::new();
    repo.write("base", b"0\n");
    repo.commit_all("base");
    repo.git(&["branch", "b"]);
    repo.write("a1", b"1\n");
    let a1 = repo.commit_all("a1");
    repo.git(&["checkout", "-q", "b"]);
    repo.write("b1", b"1\n");
    let b1 = repo.commit_all("b1");
    repo.git(&["merge", "-q", "--no-edit", "trunk"]);
    repo.write("b2", b"2\n");
    let b_tip = repo.commit_all("b2");
    repo.git(&["checkout", "-q", "trunk"]);
    repo.git(&["merge", "-q", "--no-edit", &b1]);
    repo.write("a2", b"2\n");
    let a_tip = repo.commit_all("a2");
    let rec = Recorder::new();
    let r = open(&rec, &repo);
    let lowest = a1.clone().min(b1.clone());
    assert_eq!(
        r.merge_base(&oid(&a_tip), &oid(&b_tip)).unwrap(),
        MergeBase::Several(oid(&lowest))
    );
}

#[test]
fn blob_at_reads_an_older_commit_not_the_working_tree() {
    require_git!();
    let f = fixture();
    f.repo.write(SNAP, b"{\"v\": \"working\"}\n");
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    assert_eq!(
        r.blob_at(&oid(&f.c1), SNAP, MIB).unwrap(),
        BlobRead::Found(b"{\"v\": 1}\n".to_vec())
    );
    assert_eq!(
        r.blob_at(&oid(&f.c3), SNAP, MIB).unwrap(),
        BlobRead::Found(b"{\"v\": 3}\n".to_vec())
    );
    assert_eq!(
        r.blob_at(&oid(&f.c2), "db/m/2.sql", MIB).unwrap(),
        BlobRead::Absent
    );
    assert_eq!(
        r.blob_at(&oid(&f.c1), "db/m", MIB).unwrap(),
        BlobRead::Absent
    );
    assert!(r.blob_at(&oid(&f.c1), "../x", MIB).is_err());
    assert_hardened(&rec.calls());
}

#[test]
fn blob_at_in_a_subfolder_project() {
    require_git!();
    let f = fixture();
    let rec = Recorder::new();
    let r = GitReader::open(&rec, f.repo.root(), &f.repo.root().join("db")).unwrap();
    assert_eq!(r.prefix(), "db/");
    let path = format!("{}schemahouse.snapshot.json", r.prefix());
    assert_eq!(
        r.blob_at(&oid(&f.c1), &path, MIB).unwrap(),
        BlobRead::Found(b"{\"v\": 1}\n".to_vec())
    );
}

#[test]
fn list_dir_returns_direct_children_with_sizes() {
    require_git!();
    let f = fixture();
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    let DirRead::Entries(entries) = r.list_dir(&oid(&f.c3), "db", false).unwrap() else {
        panic!("db is absent");
    };
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["m", "schemahouse.snapshot.json"]);
    assert_eq!(entries[0].kind, TreeEntryKind::Tree);
    assert_eq!(entries[0].mode, "040000");
    assert_eq!(entries[0].size, None);
    let snap = &entries[1];
    assert_eq!(snap.kind, TreeEntryKind::Blob);
    assert_eq!(snap.mode, "100644");
    assert_eq!(snap.size, Some(9));
    assert_eq!(
        snap.oid.as_str(),
        f.repo.git(&["rev-parse", &format!("{}:{SNAP}", f.c3)])
    );

    let DirRead::Entries(all) = r.list_dir(&oid(&f.c3), "db", true).unwrap() else {
        panic!("db is absent");
    };
    let names: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        ["m/1.sql", "m/2.sql", "m/3.sql", "schemahouse.snapshot.json"]
    );
    assert_eq!(
        r.list_dir(&oid(&f.c3), "nope", false).unwrap(),
        DirRead::Absent
    );
    let DirRead::Entries(root) = r.list_dir(&oid(&f.c3), "", false).unwrap() else {
        panic!("root is absent");
    };
    assert!(root.iter().any(|e| e.name == "notes.txt"));
    assert_hardened(&rec.calls());
}

#[test]
fn read_blobs_returns_each_in_request_order() {
    require_git!();
    let f = fixture();
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    let a = oid(&f.repo.git(&["rev-parse", &format!("{}:db/m/1.sql", f.c1)]));
    let b = oid(&f.repo.git(&["rev-parse", &format!("{}:{SNAP}", f.c1)]));
    let reads = r
        .read_blobs(&[b.clone(), a.clone(), b.clone()], MIB, MIB)
        .unwrap();
    assert_eq!(
        reads,
        [
            BlobRead::Found(b"{\"v\": 1}\n".to_vec()),
            BlobRead::Found(b"create table a (id int);\n".to_vec()),
            BlobRead::Found(b"{\"v\": 1}\n".to_vec()),
        ]
    );
    // Per-file and total caps.
    assert_eq!(
        r.read_blobs(std::slice::from_ref(&a), 3, MIB).unwrap(),
        [BlobRead::TooLarge(25)]
    );
    assert_eq!(
        r.read_blobs(&[a.clone(), b.clone()], MIB, 30),
        Err(GitReadError::TooLarge(34))
    );
    // Stdin carries only full hex ids, one per line.
    for call in rec.full_calls() {
        if let Some(stdin) = call.stdin {
            for line in String::from_utf8(stdin).unwrap().lines() {
                assert!(Oid::parse(line).is_some(), "stdin line {line:?}");
            }
        }
    }
    assert_hardened(&rec.calls());
}

#[test]
fn added_in_reports_the_oldest_adding_commit() {
    require_git!();
    let f = fixture();
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    let files = ["db/m/1.sql", "db/m/2.sql", "db/m/3.sql", "db/m/never.sql"];
    let log = r.added_in(&["db/m"], &files, MAX_LOG_COMMITS).unwrap();
    assert!(!log.repo_shallow);
    assert!(!log.truncated);
    let by: BTreeMap<&str, &str> = log
        .by_path
        .iter()
        .map(|(p, c)| (p.as_str(), c.oid.as_str()))
        .collect();
    assert_eq!(
        by,
        BTreeMap::from([
            ("db/m/1.sql", f.c1.as_str()),
            // Deleted in c2, re-added in c3: the first addition.
            ("db/m/2.sql", f.c1.as_str()),
            // Renamed into the folder (no rename detection): the move.
            ("db/m/3.sql", f.c3.as_str()),
        ])
    );
    let first = &log.by_path["db/m/1.sql"];
    assert_eq!(first.author_name, "Test");
    assert_eq!(first.subject, "first: add migrations");
    assert_eq!(first.short_id, &f.c1[..12]);
    assert!(first.author_date.contains('T'), "{}", first.author_date);
    assert!(!first.shallow_boundary);
    // Files outside the files of interest are ignored.
    let only = r
        .added_in(&["db/m"], &["db/m/1.sql"], MAX_LOG_COMMITS)
        .unwrap();
    assert_eq!(only.by_path.len(), 1);
    assert_hardened(&rec.calls());
}

#[test]
fn added_in_in_a_shallow_clone_flags_the_boundary() {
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
            "--branch",
            "trunk",
            &file_url(f.repo.root()),
            "c",
        ],
    );
    let clone = tmp.path().join("c");
    let rec = Recorder::new();
    let r = GitReader::open(&rec, &clone, &clone).unwrap();
    let files = ["db/m/1.sql", "db/m/2.sql", "db/m/3.sql"];
    let log = r.added_in(&["db/m"], &files, MAX_LOG_COMMITS).unwrap();
    assert!(log.repo_shallow);
    assert_eq!(log.by_path.len(), 3);
    for commit in log.by_path.values() {
        assert!(commit.shallow_boundary);
        assert_eq!(commit.oid, oid(&f.c3));
    }
    assert_eq!(
        r.merge_base(&oid(&f.c3), &oid(&f.c3)).unwrap(),
        MergeBase::One(oid(&f.c3))
    );
    assert_hardened(&rec.calls());
}

#[test]
fn refs_list_branches_remotes_and_peeled_tags() {
    require_git!();
    let f = fixture();
    f.repo.git(&["tag", "-a", "-m", "release", "v1", &f.c1]);
    f.repo.git(&["tag", "light", &f.c2]);
    f.repo
        .git(&["update-ref", "refs/remotes/origin/main", &f.main]);
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    let refs = r.refs(5000).unwrap();
    let got: Vec<(&str, RefKind, &str)> = refs
        .iter()
        .map(|i| (i.name.as_str(), i.kind, i.commit.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("refs/heads/main", RefKind::Branch, f.main.as_str()),
            ("refs/heads/trunk", RefKind::Branch, f.c3.as_str()),
            ("refs/remotes/origin/main", RefKind::Remote, f.main.as_str()),
            ("refs/tags/light", RefKind::Tag, f.c2.as_str()),
            ("refs/tags/v1", RefKind::Tag, f.c1.as_str()),
        ]
    );
    assert_eq!(r.refs(2).unwrap().len(), 2);
    // An annotated tag resolves to its commit.
    assert_eq!(r.resolve_commit("v1").unwrap(), oid(&f.c1));
    assert_eq!(r.resolve_commit("origin/main").unwrap(), oid(&f.main));
    let name = FullRefName::parse("refs/tags/v1").unwrap();
    assert_eq!(r.resolve_ref(&name).unwrap(), oid(&f.c1));
    assert_hardened(&rec.calls());
}

#[test]
fn local_branches_say_which_worktree_has_them() {
    require_git!();
    let f = fixture();
    f.repo.git(&["branch", "free"]);
    let elsewhere = tempfile::tempdir().unwrap();
    let wt = elsewhere.path().join("wt");
    f.repo
        .git(&["worktree", "add", "-q", wt.to_str().unwrap(), "main"]);
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap();
    let got: Vec<(String, Option<PathBuf>)> = r
        .local_branches(100)
        .unwrap()
        .into_iter()
        .map(|b| {
            let at = match b.checkout {
                Checkout::Free => None,
                Checkout::Local(p) => Some(canon(&p)),
                Checkout::Network => panic!("{} is local", b.name),
            };
            (b.name, at)
        })
        .collect();
    assert_eq!(
        got,
        [
            ("free".to_string(), None),
            ("main".to_string(), Some(canon(&wt))),
            ("trunk".to_string(), Some(canon(f.repo.root()))),
        ]
    );
    assert_eq!(r.local_branches(1).unwrap().len(), 1);
    assert_hardened(&rec.calls());
}

#[test]
fn worktrees_list_the_main_one_first_with_their_heads() {
    require_git!();
    let f = fixture();
    let elsewhere = tempfile::tempdir().unwrap();
    let wt = elsewhere.path().join("wt");
    let detached = elsewhere.path().join("det");
    let gone = elsewhere.path().join("gone");
    f.repo
        .git(&["worktree", "add", "-q", wt.to_str().unwrap(), "main"]);
    f.repo.git(&[
        "worktree",
        "add",
        "-q",
        "--detach",
        detached.to_str().unwrap(),
        &f.c1,
    ]);
    f.repo
        .git(&["worktree", "add", "-q", "-b", "old", gone.to_str().unwrap()]);
    std::fs::remove_dir_all(&gone).unwrap();
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let got: Vec<(PathBuf, WorktreeHead, bool)> = r
        .worktrees()
        .unwrap()
        .into_iter()
        .map(|w| (canon(&w.path), w.head, w.prunable))
        .collect();
    // Linked worktrees come in path order; the deleted one is spelled with
    // its resolved parent.
    let base = canon(elsewhere.path());
    assert_eq!(
        got,
        [
            (
                canon(f.repo.root()),
                WorktreeHead::Branch("trunk".into()),
                false
            ),
            (
                base.join("det"),
                WorktreeHead::Detached(f.c1[..12].into()),
                false
            ),
            (base.join("gone"), WorktreeHead::Branch("old".into()), true),
            (base.join("wt"), WorktreeHead::Branch("main".into()), false),
        ]
    );
    assert_hardened(&rec.calls());
}

#[test]
fn a_worktree_recorded_on_a_network_path_refuses_the_list() {
    require_git!();
    let f = fixture();
    let record = f.repo.root().join(".git/worktrees/far");
    std::fs::create_dir_all(&record).unwrap();
    std::fs::write(record.join("gitdir"), "//server/share/far/.git\n").unwrap();
    std::fs::write(record.join("HEAD"), format!("{}\n", f.c1)).unwrap();
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    let before = rec.calls().len();
    assert!(matches!(r.worktrees(), Err(GitReadError::Failed(m)) if m.contains("network path")));
    assert_eq!(rec.calls().len(), before, "git never ran");
}

#[test]
fn switch_branch_checks_out_without_running_hooks() {
    require_git!();
    let f = fixture();
    let hooks = f.repo.root().join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let marker = f.repo.root().join("hook-ran");
    marker_script(&hooks, "post-checkout", &marker);
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    r.switch_branch("main").unwrap();
    assert_eq!(
        f.repo.git(&["symbolic-ref", "--short", "HEAD"]).trim(),
        "main"
    );
    assert!(
        f.repo.root().join("other.txt").exists(),
        "main's files are checked out"
    );
    assert!(!marker.exists(), "post-checkout must not run");
    assert_hardened(&rec.calls());
}

#[test]
fn switch_branch_reports_why_git_refused() {
    require_git!();
    let f = fixture();
    let elsewhere = tempfile::tempdir().unwrap();
    let wt = elsewhere.path().join("wt");
    f.repo
        .git(&["worktree", "add", "-q", wt.to_str().unwrap(), "main"]);
    f.repo.git(&["branch", "side", &f.c1]);
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    // Another worktree has `main`.
    let held = r.switch_branch("main").unwrap_err();
    assert!(held.to_string().contains("worktree"), "{held}");
    // A local change `side` would overwrite (c1's snapshot differs).
    f.repo.write(SNAP, b"{\"v\": 99}\n");
    let dirty = r.switch_branch("side").unwrap_err();
    assert!(dirty.to_string().contains("overwritten"), "{dirty}");
    assert_eq!(
        f.repo.git(&["symbolic-ref", "--short", "HEAD"]).trim(),
        "trunk"
    );
    // Not a branch name: refused before git runs.
    let before = rec.calls().len();
    assert!(matches!(
        r.switch_branch("a..b"),
        Err(GitReadError::InvalidRef(_))
    ));
    assert!(matches!(
        r.switch_branch("origin/nope"),
        Err(GitReadError::Failed(_))
    ));
    assert_eq!(rec.calls().len(), before + 1);
}

#[test]
fn a_name_that_is_both_a_branch_and_a_tag_is_ambiguous() {
    require_git!();
    let f = fixture();
    f.repo.git(&["tag", "main", &f.c1]);
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    assert!(matches!(
        r.resolve_commit("main"),
        Err(GitReadError::AmbiguousRef(_))
    ));
    // The full names still resolve.
    assert_eq!(r.resolve_commit("refs/tags/main").unwrap(), oid(&f.c1));
}

#[test]
fn default_branch_follows_the_ktd5_order() {
    require_git!();
    let f = fixture();
    let rec = Recorder::new();
    {
        let r = open(&rec, &f.repo);
        assert_eq!(
            r.default_branch().unwrap().map(|n| n.as_str().to_owned()),
            Some("refs/heads/main".to_owned())
        );
    }
    f.repo
        .git(&["update-ref", "refs/remotes/origin/develop", &f.c1]);
    f.repo
        .git(&["update-ref", "refs/remotes/origin/master", &f.c2]);
    {
        let r = open(&rec, &f.repo);
        assert_eq!(
            r.default_branch().unwrap().map(|n| n.as_str().to_owned()),
            Some("refs/remotes/origin/master".to_owned())
        );
    }
    f.repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/develop",
    ]);
    let r = open(&rec, &f.repo);
    assert_eq!(
        r.default_branch().unwrap().map(|n| n.as_str().to_owned()),
        Some("refs/remotes/origin/develop".to_owned())
    );
    assert_hardened(&rec.calls());
}

#[test]
fn no_default_branch_is_none() {
    require_git!();
    let repo = Repo::new();
    repo.commit_all("only trunk");
    let rec = Recorder::new();
    let r = open(&rec, &repo);
    assert_eq!(r.default_branch().unwrap(), None);
}

#[test]
fn sha256_repository_returns_64_character_ids() {
    require_git!();
    let tmp = tempfile::tempdir().unwrap();
    let made = std::process::Command::new("git")
        .args(["init", "-q", "--object-format=sha256"])
        .current_dir(tmp.path())
        .status()
        .is_ok_and(|s| s.success());
    if !made {
        eprintln!("SKIPPED: git cannot create a sha256 repository");
        return;
    }
    let repo = Repo { tmp };
    repo.write(SNAP, b"{}\n");
    let c = repo.commit_all("init");
    assert_eq!(c.len(), 64);
    let rec = Recorder::new();
    let r = open(&rec, &repo);
    let head = r.head().unwrap().commit.unwrap();
    assert_eq!(head.as_str(), c);
    assert_eq!(head.short(), &c[..12]);
    assert_eq!(r.resolve_commit(&c[..8]).unwrap(), head);
    assert_eq!(
        r.blob_at(&head, SNAP, MIB).unwrap(),
        BlobRead::Found(b"{}\n".to_vec())
    );
    let log = r.added_in(&["db"], &[SNAP], MAX_LOG_COMMITS).unwrap();
    assert_eq!(log.by_path[SNAP].oid, head);
}

// ---------------------------------------------------------------------------
// Refs refused before any git call

#[test]
fn hostile_typed_refs_are_refused_before_any_git_call() {
    require_git!();
    let f = fixture();
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    let before = rec.count();
    let long = "a".repeat(300);
    for input in [
        "-x",
        "--output=/tmp/x",
        "main:path",
        "HEAD@{1}",
        "master^{/add}",
        ":/text",
        "a\u{7}b",
        long.as_str(),
        "x~1~2",
        "x~99999",
        "",
    ] {
        assert!(
            matches!(r.resolve_commit(input), Err(GitReadError::InvalidRef(_))),
            "{input:?} was not refused"
        );
    }
    assert_eq!(rec.count(), before, "git ran for a refused ref");
}

// ---------------------------------------------------------------------------
// Hostile configuration: no repository-configured program ever runs.

/// A commit on `trunk` carrying an SSH signature header, so that signature
/// verification would run `gpg.ssh.program`.
fn add_signed_commit(repo: &Repo) {
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
    let parent = repo.git(&["rev-parse", "HEAD"]);
    let body = format!(
        "tree {tree}\nparent {parent}\nauthor T <t@e> 1700000000 +0000\n\
         committer T <t@e> 1700000000 +0000\n\
         gpgsig -----BEGIN SSH SIGNATURE-----\n U1NIU0lH\n -----END SSH SIGNATURE-----\n\n\
         signed\n"
    );
    let commit = git_stdin(
        repo.root(),
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        body.as_bytes(),
    );
    repo.git(&["update-ref", "refs/heads/trunk", &commit]);
}

/// Every reader operation, on a fixture with a signed tip.
fn exercise_every_operation(repo: &Repo) -> Vec<Vec<String>> {
    let rec = Recorder::new();
    let r = open(&rec, repo);
    let head = r.head().unwrap().commit.unwrap();
    let _ = r.refs(100).unwrap();
    let _ = r.default_branch().unwrap();
    let main = r.resolve_commit("main").unwrap();
    let _ = r.resolve_commit("trunk~1").unwrap();
    let _ = r.merge_base(&head, &main).unwrap();
    let _ = r.is_shallow().unwrap();
    assert!(matches!(
        r.blob_at(&head, SNAP, MIB).unwrap(),
        BlobRead::Found(_)
    ));
    assert!(matches!(
        r.list_dir(&head, "db", true).unwrap(),
        DirRead::Entries(_)
    ));
    let log = r
        .added_in(&["db/m"], &["db/m/1.sql", "db/m/2.sql"], MAX_LOG_COMMITS)
        .unwrap();
    assert_eq!(log.by_path.len(), 2);
    let calls = rec.calls();
    assert_hardened(&calls);
    calls
}

struct Hostile {
    fixture: Fixture,
    marker: PathBuf,
    script: String,
}

fn hostile() -> Hostile {
    let fixture = fixture();
    add_signed_commit(&fixture.repo);
    let marker = fixture.repo.tmp.path().join("marker");
    let script = marker_script(fixture.repo.tmp.path(), "marker.sh", &marker);
    Hostile {
        fixture,
        script: sh_path(&script),
        marker,
    }
}

impl Hostile {
    fn config(&self, key: &str, value: &str) {
        self.fixture.repo.git(&["config", key, value]);
    }

    fn assert_no_marker(&self, what: &str) {
        let calls = exercise_every_operation(&self.fixture.repo);
        assert!(
            !self.marker.exists(),
            "{what}: a repository-configured program ran; invocations: {calls:#?}"
        );
    }
}

fn signature_keys(h: &Hostile, set: &dyn Fn(&str, &str)) {
    let allowed = h.fixture.repo.tmp.path().join("allowed_signers");
    std::fs::write(&allowed, "x\n").unwrap();
    set("log.showSignature", "true");
    set("gpg.format", "ssh");
    set("gpg.program", &h.script);
    set("gpg.ssh.program", &h.script);
    set("gpg.ssh.allowedSignersFile", &sh_path(&allowed));
}

#[test]
fn signature_verification_programs_never_run() {
    require_git!();
    let h = hostile();
    signature_keys(&h, &|k, v| h.config(k, v));
    // The fixture really would run the program without the hardening.
    let plain = std::process::Command::new("git")
        .args(["log", "-1", "--format=%H"])
        .current_dir(h.fixture.repo.root())
        .output()
        .unwrap();
    assert!(plain.status.success());
    assert!(h.marker.exists(), "fixture: plain `git log` did not verify");
    std::fs::remove_file(&h.marker).unwrap();
    h.assert_no_marker("log.showSignature");
}

#[test]
fn signature_keys_from_an_include_never_run() {
    require_git!();
    let h = hostile();
    let allowed = h.fixture.repo.tmp.path().join("allowed_signers");
    std::fs::write(&allowed, "x\n").unwrap();
    let inc = h.fixture.repo.git_dir().join("sig.cfg");
    std::fs::write(
        &inc,
        format!(
            "[log]\n\tshowSignature = true\n[gpg]\n\tformat = ssh\n\tprogram = {s}\n\
             [gpg \"ssh\"]\n\tprogram = {s}\n\tallowedSignersFile = {a}\n",
            s = h.script,
            a = sh_path(&allowed)
        ),
    )
    .unwrap();
    h.config("include.path", "sig.cfg");
    assert_eq!(
        h.fixture.repo.git(&["config", "gpg.ssh.program"]),
        h.script,
        "fixture: the include is not read"
    );
    h.assert_no_marker("signature keys through include.path");
}

#[test]
fn fsmonitor_never_runs() {
    require_git!();
    let h = hostile();
    h.config("core.fsmonitor", &h.script);
    h.assert_no_marker("core.fsmonitor");
}

#[test]
fn textconv_never_runs() {
    require_git!();
    let h = hostile();
    let repo = &h.fixture.repo;
    repo.write(".gitattributes", b"*.sql diff=marker\n*.json diff=marker\n");
    repo.write("db/m/9.sql", b"x\n");
    repo.commit_all("attributes");
    h.config("diff.marker.textconv", &h.script);
    h.assert_no_marker("diff.<driver>.textconv");
}

#[test]
fn external_diff_never_runs() {
    require_git!();
    let h = hostile();
    h.config("diff.external", &h.script);
    h.assert_no_marker("diff.external");
}

#[test]
fn pagers_never_run() {
    require_git!();
    let h = hostile();
    h.config("core.pager", &h.script);
    h.config("pager.log", &h.script);
    h.config("pager.ls-tree", &h.script);
    h.assert_no_marker("core.pager / pager.log");
}

#[test]
fn post_index_change_hook_never_runs() {
    require_git!();
    let h = hostile();
    let hooks = h.fixture.repo.git_dir().join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = marker_script(&hooks, "post-index-change", &h.marker);
    assert!(hook.is_file());
    h.assert_no_marker("post-index-change hook");
}

#[test]
fn path_valued_config_is_never_opened() {
    require_git!();
    let f = fixture();
    // A missing order file would make every `log` exit 128; directories as
    // attributes / excludes files make git warn when it opens them.
    let dir = f.repo.tmp.path().join("a-directory");
    std::fs::create_dir_all(&dir).unwrap();
    f.repo.git(&[
        "config",
        "diff.orderFile",
        &sh_path(&f.repo.tmp.path().join("missing-order")),
    ]);
    f.repo
        .git(&["config", "core.attributesFile", &sh_path(&dir)]);
    f.repo.git(&["config", "core.excludesFile", &sh_path(&dir)]);
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    let head = oid(&f.c3);
    assert!(matches!(
        r.list_dir(&head, "db", true).unwrap(),
        DirRead::Entries(_)
    ));
    let log = r
        .added_in(&["db/m"], &["db/m/1.sql"], MAX_LOG_COMMITS)
        .unwrap();
    assert_eq!(log.by_path.len(), 1);
    for call in rec.full_calls() {
        assert!(
            !call.stderr.contains("a-directory") && !call.stderr.contains("missing-order"),
            "git opened a configured path: {call:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Integrity

#[test]
fn replace_refs_do_not_change_what_is_read() {
    require_git!();
    let f = fixture();
    let original = f.repo.git(&["rev-parse", &format!("{}:{SNAP}", f.c3)]);
    let forged = git_stdin(
        f.repo.root(),
        &["hash-object", "-w", "--stdin"],
        b"{\"forged\": true}\n",
    );
    f.repo.git(&["replace", &original, &forged]);
    // Plain git now shows the forged content.
    assert_eq!(
        f.repo
            .git(&["cat-file", "blob", &format!("{}:{SNAP}", f.c3)]),
        "{\"forged\": true}"
    );
    let rec = Recorder::new();
    let r = open(&rec, &f.repo);
    assert_eq!(
        r.blob_at(&oid(&f.c3), SNAP, MIB).unwrap(),
        BlobRead::Found(b"{\"v\": 3}\n".to_vec())
    );
}

// ---------------------------------------------------------------------------
// Network paths and discovery

#[test]
fn network_path_metadata_makes_the_reader_unavailable() {
    require_git!();
    let mut failures = Vec::new();
    for case in network_cases() {
        let repo = Repo::new();
        let Some((bound, project)) = (case.setup)(&repo) else {
            continue;
        };
        let rec = Recorder::new();
        let result = GitReader::open(&rec, &bound, &project).map(|_| ());
        let opened: Vec<_> = rec
            .calls()
            .into_iter()
            .filter(|a| !is_preflight_read(a))
            .collect();
        if result != Err(GitReadError::Unavailable(UnavailableReason::NetworkPath))
            || !opened.is_empty()
        {
            failures.push(format!(
                "{}: {result:?}, repository invocations {opened:?}",
                case.name
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn planted_repository_above_home_is_not_a_repo() {
    require_git!();
    let tmp = tempfile::tempdir().unwrap();
    git_at(tmp.path(), &["init", "-q"]);
    let project = tmp.path().join("home/me/proj");
    std::fs::create_dir_all(&project).unwrap();
    let rec = Recorder::new();
    let result = GitReader::open(&rec, &project, &project).map(|_| ());
    assert_eq!(
        result,
        Err(GitReadError::Unavailable(UnavailableReason::NotARepo))
    );
}

#[test]
fn embedded_bare_repository_is_never_used() {
    require_git!();
    let outer = Repo::new();
    outer.commit_all("outer");
    let bare = outer.root().join("vendor/evil");
    git_at(outer.root(), &["init", "-q", "--bare", "vendor/evil"]);
    let rec = Recorder::new();
    let result = GitReader::open(&rec, outer.root(), &bare).map(|_| ());
    assert!(
        matches!(
            result,
            Err(GitReadError::Unavailable(_)) | Err(GitReadError::Failed(_))
        ),
        "{result:?}"
    );
}

#[test]
fn repository_with_a_local_filter_driver_is_unavailable() {
    require_git!();
    let f = fixture();
    f.repo.git(&["config", "filter.x.clean", "cat"]);
    let rec = Recorder::new();
    let result = GitReader::open(&rec, f.repo.root(), f.repo.root()).map(|_| ());
    assert_eq!(
        result,
        Err(GitReadError::Unavailable(
            UnavailableReason::LocalFilterDriver
        ))
    );
}

// ---------------------------------------------------------------------------
// Partial clones (AE8)

/// A bare "remote" serving partial clones of the fixture, and its URL.
fn promisor(f: &Fixture, dir: &Path) -> String {
    git_at(
        dir,
        &[
            "clone",
            "-q",
            "--bare",
            &file_url(f.repo.root()),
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

/// File names and sizes under `dir`, recursively.
fn tree_snapshot(dir: &Path) -> BTreeMap<PathBuf, u64> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                out.insert(entry.path(), meta.len());
            }
        }
    }
    out
}

/// Covers AE8: a blobless partial clone whose base snapshot blob was never
/// fetched. No fetch is attempted (the configured upload-pack never runs),
/// no file in the repository changes, and the read says "not local".
#[test]
fn blobless_clone_reports_not_local_without_fetching() {
    require_git!();
    let f = fixture();
    let tmp = tempfile::tempdir().unwrap();
    let url = promisor(&f, tmp.path());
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
    let git_dir = clone.join(".git");
    let objects_before = tree_snapshot(&git_dir.join("objects"));
    let index_before = std::fs::read(git_dir.join("index")).ok();

    let rec = Recorder::new();
    let r = GitReader::open(&rec, &clone, &clone).unwrap();
    let head = r.head().unwrap().commit.unwrap();
    assert_eq!(r.blob_at(&head, SNAP, MIB).unwrap(), BlobRead::NotLocal);
    // `ls-tree -l` prints `BAD` sizes for missing blobs; names need none.
    assert_eq!(r.list_dir(&head, "db/m", false).unwrap(), DirRead::NotLocal);
    match r.list_names(&head, "db/m").unwrap() {
        DirRead::Entries(entries) => {
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, ["1.sql", "2.sql", "3.sql"]);
            assert!(entries.iter().all(|e| e.size.is_none()));
        }
        other => panic!("expected entries, got {other:?}"),
    }
    let snap = oid(&f.repo.git(&["rev-parse", &format!("{}:{SNAP}", f.c3)]));
    assert_eq!(
        r.read_blobs(&[snap], MIB, MIB).unwrap(),
        [BlobRead::NotLocal]
    );

    assert!(
        !marker.exists(),
        "a lazy fetch ran; invocations: {:#?}",
        rec.calls()
    );
    assert_eq!(tree_snapshot(&git_dir.join("objects")), objects_before);
    assert_eq!(std::fs::read(git_dir.join("index")).ok(), index_before);
    assert_hardened(&rec.calls());
}

#[test]
fn treeless_clone_list_dir_and_log_are_not_local() {
    require_git!();
    let f = fixture();
    let tmp = tempfile::tempdir().unwrap();
    let url = promisor(&f, tmp.path());
    git_at(
        tmp.path(),
        &[
            "clone",
            "-q",
            "--filter=tree:0",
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
    let r = GitReader::open(&rec, &clone, &clone).unwrap();
    let old = oid(&f.c1);
    assert_eq!(r.list_dir(&old, "db", false).unwrap(), DirRead::NotLocal);
    assert_eq!(r.blob_at(&old, SNAP, MIB).unwrap(), BlobRead::NotLocal);
    assert_eq!(
        r.added_in(&["db/m"], &["db/m/1.sql"], MAX_LOG_COMMITS),
        Err(GitReadError::NotLocal)
    );
    assert!(
        !marker.exists(),
        "a lazy fetch ran; invocations: {:#?}",
        rec.calls()
    );
    assert_hardened(&rec.calls());
}

// ---------------------------------------------------------------------------
// Limits

#[test]
fn oversized_blob_is_refused_without_transfer() {
    require_git!();
    let repo = Repo::new();
    repo.write(SNAP, &vec![b'x'; 2 * MIB as usize]);
    let head = repo.commit_all("big");
    let rec = Recorder::new();
    let r = open(&rec, &repo);
    let before = rec.count();
    assert_eq!(
        r.blob_at(&oid(&head), SNAP, MIB).unwrap(),
        BlobRead::TooLarge(2 * MIB)
    );
    let calls = rec.calls();
    let cat_files: Vec<&Vec<String>> = calls[before..]
        .iter()
        .filter(|a| a.iter().any(|x| x == "cat-file"))
        .collect();
    assert_eq!(cat_files.len(), 1, "{cat_files:?}");
    assert!(cat_files[0].iter().any(|a| a == "--batch-check"));
    assert!(!calls.iter().any(|a| a.iter().any(|x| x == "--batch")));
}

/// A reader over a temp folder whose git answers come from `handler`
/// (after the scripted open: no filter driver, the folder as top level).
fn scripted<'a>(
    dir: &'a Path,
    handler: &'a dyn Fn(&[String]) -> Result<GitOutput, GitRunError>,
) -> impl Fn(&GitInvocation<'_>) -> Result<GitOutput, GitRunError> + 'a {
    move |inv: &GitInvocation<'_>| {
        let sub = &inv.args[HARDENING_ARGS.len()..];
        if sub.first().map(String::as_str) == Some("config") {
            return reply(1, b"");
        }
        if sub.iter().any(|a| a == "--show-toplevel") {
            let d = dir.to_str().unwrap().replace('\\', "/");
            return reply(0, format!("{d}\n{d}/.git\n{d}/.git\n\n").as_bytes());
        }
        handler(sub)
    }
}

fn reply(code: i32, stdout: &[u8]) -> Result<GitOutput, GitRunError> {
    Ok(GitOutput {
        code: Some(code),
        stdout: stdout.to_vec(),
        stderr: String::new(),
        truncated: false,
    })
}

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccc";

/// Answers for `added_in`: not shallow, HEAD = C, and `log` from `log`.
fn log_handler(
    log: Vec<u8>,
    truncated: bool,
    args_seen: &Cell<bool>,
) -> impl Fn(&[String]) -> Result<GitOutput, GitRunError> + '_ {
    move |sub: &[String]| {
        if sub.iter().any(|a| a == "--is-shallow-repository") {
            return reply(0, b"false\n");
        }
        if sub.first().map(String::as_str) == Some("rev-parse") {
            return reply(0, format!("{C}\n").as_bytes());
        }
        assert_eq!(sub.first().map(String::as_str), Some("--literal-pathspecs"));
        assert!(
            !sub.iter()
                .any(|a| a == "-n" || a.starts_with("--max-count") || a.starts_with("-n")),
            "{sub:?}"
        );
        args_seen.set(true);
        Ok(GitOutput {
            code: Some(0),
            stdout: log.clone(),
            stderr: String::new(),
            truncated,
        })
    }
}

fn log_records() -> Vec<u8> {
    format!(
        "\0{A}\0\0Ann\x002026-01-01T00:00:00+00:00\0one\0\nm/1.sql\0m/2.sql\0\
         \0{B}\0{A}\0Bob\x002026-01-02T00:00:00+00:00\0two\0\nm/3.sql\0\
         \0{C}\0{B}\0Cy\x002026-01-03T00:00:00+00:00\0three\0\nm/1.sql\0m/4.sql\0"
    )
    .into_bytes()
}

#[test]
fn truncated_log_output_drops_the_incomplete_record() {
    let tmp = tempfile::tempdir().unwrap();
    let mut log = log_records();
    log.truncate(log.len() - 5); // cut inside the last record's paths
    let seen = Cell::new(false);
    let handler = log_handler(log, true, &seen);
    let runner = scripted(tmp.path(), &handler);
    let r = GitReader::open(&runner, tmp.path(), tmp.path()).unwrap();
    let files = ["m/1.sql", "m/2.sql", "m/3.sql", "m/4.sql"];
    let out = r.added_in(&["m"], &files, MAX_LOG_COMMITS).unwrap();
    assert!(seen.get());
    assert!(out.truncated);
    let by: BTreeMap<&str, &str> = out
        .by_path
        .iter()
        .map(|(p, c)| (p.as_str(), c.oid.as_str()))
        .collect();
    // m/1.sql keeps its oldest commit; m/4.sql (only in the cut record) is
    // absent rather than wrong.
    assert_eq!(
        by,
        BTreeMap::from([("m/1.sql", A), ("m/2.sql", A), ("m/3.sql", B)])
    );
}

#[test]
fn commit_cap_stops_the_parser() {
    let tmp = tempfile::tempdir().unwrap();
    let seen = Cell::new(false);
    let handler = log_handler(log_records(), false, &seen);
    let runner = scripted(tmp.path(), &handler);
    let r = GitReader::open(&runner, tmp.path(), tmp.path()).unwrap();
    let out = r
        .added_in(&["m"], &["m/1.sql", "m/3.sql", "m/4.sql"], 2)
        .unwrap();
    assert!(out.truncated);
    assert_eq!(out.by_path.len(), 2);
    assert_eq!(out.by_path["m/1.sql"].oid.as_str(), A);
    assert!(!out.by_path.contains_key("m/4.sql"));
}

#[test]
fn malformed_log_records_fail() {
    let tmp = tempfile::tempdir().unwrap();
    for bad in [
        format!("\0{A}\0\0Ann\0"),
        "\0not-hex\0\0Ann\x002026\0s\0\nm/1.sql\0".to_owned(),
        format!("\0{A}\0zz\0Ann\x002026\0s\0\nm/1.sql\0"),
    ] {
        let seen = Cell::new(false);
        let handler = log_handler(bad.clone().into_bytes(), false, &seen);
        let runner = scripted(tmp.path(), &handler);
        let r = GitReader::open(&runner, tmp.path(), tmp.path()).unwrap();
        assert!(
            matches!(
                r.added_in(&["m"], &["m/1.sql"], MAX_LOG_COMMITS),
                Err(GitReadError::Failed(_))
            ),
            "{bad:?}"
        );
    }
}

#[test]
fn batch_reads_check_type_and_size() {
    let tmp = tempfile::tempdir().unwrap();
    let a = oid(A);
    for (check, batch) in [
        (format!("{A} tree 3\n"), format!("{A} tree 3\nabc\n")),
        (format!("{A} blob 3\n"), format!("{A} blob 4\nabcd\n")),
        (format!("{A} blob 3\n"), format!("{A} tree 3\nabc\n")),
    ] {
        let handler = |sub: &[String]| {
            if sub.iter().any(|x| x == "--batch-check") {
                reply(0, check.as_bytes())
            } else {
                reply(0, batch.as_bytes())
            }
        };
        let runner = scripted(tmp.path(), &handler);
        let r = GitReader::open(&runner, tmp.path(), tmp.path()).unwrap();
        assert!(
            matches!(
                r.read_blobs(std::slice::from_ref(&a), MIB, MIB),
                Err(GitReadError::Failed(_))
            ),
            "{check:?} / {batch:?}"
        );
    }
}

#[test]
fn truncated_output_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let handler = |_: &[String]| {
        Ok(GitOutput {
            code: Some(0),
            stdout: b"refs/heads/x\0".to_vec(),
            stderr: String::new(),
            truncated: true,
        })
    };
    let runner = scripted(tmp.path(), &handler);
    let r = GitReader::open(&runner, tmp.path(), tmp.path()).unwrap();
    assert_eq!(r.refs(10), Err(GitReadError::Truncated));
}

/// Runs the real git until `slow` is set, then a slow program with `limits`.
fn switchable<'a>(
    slow: &'a Cell<bool>,
    limits: GitLimits,
) -> impl Fn(&GitInvocation<'_>) -> Result<GitOutput, GitRunError> + 'a {
    let real = ProcessGitRunner::new("git");
    let (program, args) = slow_program().unwrap();
    let sleeper = ProcessGitRunner::new(program);
    move |inv: &GitInvocation<'_>| {
        if slow.get() {
            sleeper.run(&GitInvocation {
                args: &args,
                limits,
                ..*inv
            })
        } else {
            real.run(inv)
        }
    }
}

#[test]
fn slow_git_times_out() {
    require_git!();
    if slow_program().is_none() {
        eprintln!("SKIPPED: no slow program available");
        return;
    }
    let repo = Repo::new();
    repo.commit_all("init");
    let slow = Cell::new(false);
    let limits = GitLimits {
        timeout: Duration::from_millis(300),
        max_output: MIB,
    };
    let runner = switchable(&slow, limits);
    let r = open(&runner, &repo);
    slow.set(true);
    assert_eq!(r.is_shallow(), Err(GitReadError::TimedOut));
}

#[test]
fn cancelled_reader_kills_git() {
    require_git!();
    if slow_program().is_none() {
        eprintln!("SKIPPED: no slow program available");
        return;
    }
    let repo = Repo::new();
    repo.commit_all("init");
    let slow = Cell::new(false);
    let limits = GitLimits {
        timeout: Duration::from_secs(60),
        max_output: MIB,
    };
    let runner = switchable(&slow, limits);
    let token = CancelToken::new();
    let r = open(&runner, &repo).with_cancel(token.clone());
    slow.set(true);
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        token.cancel();
    });
    let started = Instant::now();
    assert_eq!(r.is_shallow(), Err(GitReadError::Cancelled));
    canceller.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "the child was not killed: {:?}",
        started.elapsed()
    );
}
