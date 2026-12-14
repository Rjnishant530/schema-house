//! KTD17 path rules: canonical folders, repo-root bounds, the `$HOME`
//! ceiling, upward searches and sidecar redirection.

mod common;

use std::path::Path;

use common::*;
use sh_sources::paths::{MAX_PROJECT_FILE_BYTES, find_repo_root};
use sh_sources::{AdapterError, SidecarLocation, SourceFolder};

/// `tmp/home/repo/{.git, .env, db/migrations/001_a.sql}`.
fn repo_layout(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let home = tmp.join("home");
    let repo = home.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    write(&repo, ".env", "DATABASE_URL=postgres://u:secret@h/db\n");
    write(
        &repo,
        "db/migrations/001_a.sql",
        "CREATE TABLE a (id INT);\n",
    );
    (home, repo)
}

fn canon(p: &Path) -> std::path::PathBuf {
    std::fs::canonicalize(p).unwrap()
}

#[test]
fn repo_root_is_found_and_bounds_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, repo) = repo_layout(tmp.path());
    let folder = open(&repo.join("db/migrations"), &home);
    assert_eq!(folder.repo_root(), Some(canon(&repo).as_path()));
    assert_eq!(folder.bound(), canon(&repo));
    assert_eq!(folder.dir(), canon(&repo.join("db/migrations")));
}

#[test]
fn git_file_marks_a_repo_root_too() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let wt = home.join("worktree");
    write(&wt, ".git", "gitdir: ../main/.git/worktrees/wt\n");
    std::fs::create_dir_all(wt.join("sql")).unwrap();
    assert_eq!(
        find_repo_root(&canon(&wt.join("sql")), Some(&canon(&home))),
        Some(canon(&wt))
    );
}

#[test]
fn repo_search_never_goes_above_home() {
    let tmp = tempfile::tempdir().unwrap();
    // A .git above $HOME must not be found.
    std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
    let home = tmp.path().join("home");
    let proj = home.join("proj/db");
    std::fs::create_dir_all(&proj).unwrap();
    let folder = open(&proj, &home);
    assert_eq!(folder.repo_root(), None);
    assert_eq!(folder.bound(), canon(&proj), "no repo: bound is the folder");
    // Without a home ceiling the outer .git is found.
    assert_eq!(find_repo_root(&canon(&proj), None), Some(canon(tmp.path())));
}

#[test]
fn upward_search_stops_at_the_repo_root() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, repo) = repo_layout(tmp.path());
    write(&home, ".env", "DATABASE_URL=mysql://above-the-repo\n");
    write(&repo, "db/.env.local", "x\n");
    let folder = open(&repo.join("db/migrations"), &home);
    let dirs = folder.upward_dirs();
    assert_eq!(
        dirs,
        [
            canon(&repo.join("db/migrations")),
            canon(&repo.join("db")),
            canon(&repo)
        ]
    );
    let found = folder.find_upward(|name| name.starts_with(".env"));
    let names: Vec<_> = found
        .iter()
        .map(|p| p.strip_prefix(canon(&repo)).unwrap().to_path_buf())
        .collect();
    assert_eq!(
        names,
        [
            Path::new("db").join(".env.local"),
            Path::new(".env").to_path_buf()
        ],
        "nearest first; nothing above the repo root"
    );
    // Found files are readable through the bounded, capped reader.
    let text = folder
        .read_repo_file(&found[1], MAX_PROJECT_FILE_BYTES)
        .unwrap();
    assert!(text.starts_with("DATABASE_URL="));
}

#[test]
fn upward_search_without_repo_stays_in_the_opened_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let proj = home.join("proj");
    write(&proj, ".env", "x\n");
    write(
        &proj,
        "db/migrations/001_a.sql",
        "CREATE TABLE a (id INT);\n",
    );
    // Opened directly: only the folder itself.
    let direct = open(&proj.join("db/migrations"), &home);
    assert_eq!(direct.upward_dirs(), [canon(&proj.join("db/migrations"))]);
    assert!(direct.find_upward(|n| n == ".env").is_empty());
    // Reached from the opened project folder: up to that folder.
    let outer = open(&proj, &home);
    let inner = SourceFolder::open_within(&proj.join("db/migrations"), &outer).unwrap();
    assert_eq!(inner.upward_dirs().last(), Some(&canon(&proj)));
    assert_eq!(inner.find_upward(|n| n == ".env").len(), 1);
}

#[test]
fn upward_search_never_goes_above_home_even_inside_a_repo() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
    let home = tmp.path().join("home");
    let proj = home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    write(tmp.path(), ".env", "x\n");
    write(&home, ".env", "x\n");
    let outer = SourceFolder::open_with_home(&home, Some(&home)).unwrap();
    let inner = SourceFolder::open_within(&proj, &outer).unwrap();
    let dirs = inner.upward_dirs();
    assert_eq!(dirs.last(), Some(&canon(&home)));
    assert_eq!(inner.find_upward(|n| n == ".env").len(), 1);
}

#[test]
fn sidecar_parent_must_stay_inside_the_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, repo) = repo_layout(tmp.path());
    let folder = open(&repo.join("db/migrations"), &home);
    assert_eq!(
        folder.sidecar_dir(SidecarLocation::Parent).unwrap(),
        canon(&repo.join("db"))
    );
    assert_eq!(
        folder.sidecar_dir(SidecarLocation::Folder).unwrap(),
        canon(&repo.join("db/migrations"))
    );
    // The repo root itself has no parent inside the repo.
    let root = open(&repo, &home);
    let err = root.sidecar_dir(SidecarLocation::Parent).unwrap_err();
    assert!(matches!(err, AdapterError::OutsideFolder { .. }), "{err:?}");
    // No repo: the parent is outside the bound.
    let lone = tmp.path().join("home/lone/migrations");
    std::fs::create_dir_all(&lone).unwrap();
    let err = open(&lone, &home)
        .sidecar_dir(SidecarLocation::Parent)
        .unwrap_err();
    assert!(matches!(err, AdapterError::OutsideFolder { .. }), "{err:?}");
}

#[test]
fn derived_paths_cannot_escape_with_dotdot() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, repo) = repo_layout(tmp.path());
    write(&home, "secret.sql", "x\n");
    let folder = open(&repo.join("db/migrations"), &home);
    let inside = folder
        .resolve_in_repo(&folder.dir().join("../../.env"))
        .unwrap();
    assert_eq!(inside, canon(&repo.join(".env")));
    let escape = folder.dir().join("../../../secret.sql");
    let err = folder.resolve_in_repo(&escape).unwrap_err();
    assert!(matches!(err, AdapterError::OutsideFolder { .. }), "{err:?}");
    // Migration files must be inside the folder itself, not just the repo.
    let err = folder
        .read_migration_file(&folder.dir().join("../../.env"))
        .unwrap_err();
    assert!(matches!(err, AdapterError::OutsideFolder { .. }), "{err:?}");
}

#[test]
fn open_within_refuses_folders_outside_the_bound() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, repo) = repo_layout(tmp.path());
    let other = home.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let outer = open(&repo, &home);
    let err = SourceFolder::open_within(&other, &outer).unwrap_err();
    assert!(matches!(err, AdapterError::OutsideFolder { .. }), "{err:?}");
}

#[test]
fn opening_a_file_or_missing_path_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let file = write(tmp.path(), "x.sql", "x\n");
    let err = SourceFolder::open_with_home(&file, None).unwrap_err();
    assert!(matches!(err, AdapterError::NotAFolder { .. }), "{err:?}");
    let err = SourceFolder::open_with_home(&tmp.path().join("missing"), None).unwrap_err();
    assert!(matches!(err, AdapterError::Io { .. }), "{err:?}");
}

#[test]
fn project_file_reads_are_capped() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, repo) = repo_layout(tmp.path());
    let folder = open(&repo, &home);
    let err = folder.read_repo_file(&repo.join(".env"), 4).unwrap_err();
    assert!(
        matches!(err, AdapterError::FileTooLarge { limit: 4, .. }),
        "{err:?}"
    );
    assert!(!format!("{err} {err:?}").contains("secret"));
}

#[test]
fn symlinked_env_outside_the_repo_is_not_found() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, repo) = repo_layout(tmp.path());
    let outside = write(&home, "outside.env", "DATABASE_URL=mysql://x\n");
    if try_symlink_file(&outside, &repo.join("db/.env")).is_none() {
        return;
    }
    let folder = open(&repo.join("db/migrations"), &home);
    let found = folder.find_upward(|n| n == ".env");
    assert_eq!(found, [canon(&repo).join(".env")]);
}

#[test]
fn entries_report_links_without_following_them() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "b.sql", "x\n");
    write(&dir, "a/inner.sql", "x\n");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let linked = try_dir_link(&outside, &dir.join("c")).is_some();
    let folder = open(&dir, tmp.path());
    let entries = folder.entries().unwrap();
    let kinds: Vec<(&str, sh_sources::paths::EntryKind)> =
        entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    use sh_sources::paths::EntryKind::*;
    let mut expected = vec![("a", Dir), ("b.sql", File)];
    if linked {
        expected.push(("c", Symlink));
    }
    assert_eq!(kinds, expected);
}

#[test]
fn child_entries_list_one_subfolder_sorted_with_links_as_links() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "20240102_b/migration.sql", "x\n");
    write(&dir, "20240102_b/a.txt", "x\n");
    write(&dir, "20240102_b/nested/deeper.sql", "x\n");
    let outside = tmp.path().join("target_dir");
    write(&outside, "evil.sql", "DROP TABLE x;\n");
    let linked = try_dir_link(&outside, &dir.join("20240102_b").join("z_link")).is_some();
    let folder = open(&dir, tmp.path());
    let child = folder.dir().join("20240102_b");
    let entries = folder.child_entries(&child).unwrap();
    use sh_sources::paths::EntryKind::*;
    let kinds: Vec<(&str, sh_sources::paths::EntryKind)> =
        entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    let mut expected = vec![("a.txt", File), ("migration.sql", File), ("nested", Dir)];
    if linked {
        expected.push(("z_link", Symlink));
    }
    assert_eq!(kinds, expected);
    // Paths are as seen inside the folder, never resolved.
    assert_eq!(entries[1].path, child.join("migration.sql"));
    assert_eq!(folder.read_migration_file(&entries[1].path).unwrap(), "x\n");
    if linked {
        // A junction inside a migration subfolder that leaves the opened
        // folder is refused, named by its own path.
        let link = child.join("z_link");
        let err = folder.child_entries(&link).unwrap_err();
        assert_eq!(error_tag(&err), "OutsideFolder(z_link)");
        assert!(!format!("{err} {err:?}").contains("target_dir"), "{err}");
        let err = folder
            .read_migration_file(&link.join("evil.sql"))
            .unwrap_err();
        assert!(matches!(err, AdapterError::OutsideFolder { .. }), "{err:?}");
    }
}

#[test]
fn child_entries_refuse_a_linked_subfolder_and_a_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "001_a.sql", "x\n");
    let outside = tmp.path().join("elsewhere");
    write(&outside, "migration.sql", "x\n");
    let folder_linked = try_dir_link(&outside, &dir.join("20240101_init")).is_some();
    let folder = open(&dir, tmp.path());
    let err = folder
        .child_entries(&folder.dir().join("001_a.sql"))
        .unwrap_err();
    assert_eq!(error_tag(&err), "NotAFolder(001_a.sql)");
    if folder_linked {
        let err = folder
            .child_entries(&folder.dir().join("20240101_init"))
            .unwrap_err();
        assert_eq!(error_tag(&err), "OutsideFolder(20240101_init)");
    }
}

#[test]
fn a_file_symlink_in_a_subfolder_pointing_outside_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("m");
    write(&dir, "20240101_init/keep.sql", "x\n");
    let outside = write(tmp.path(), "secret.sql", "SELECT 'hunter2';\n");
    let link = dir.join("20240101_init/migration.sql");
    if try_symlink_file(&outside, &link).is_none() {
        return;
    }
    let folder = open(&dir, tmp.path());
    let err = folder
        .read_migration_file(&folder.dir().join("20240101_init/migration.sql"))
        .unwrap_err();
    assert_eq!(error_tag(&err), "OutsideFolder(migration.sql)");
    assert!(!format!("{err} {err:?}").contains("secret"));
}
