//! Atomic writes (KTD7): skip-unchanged, crash safety, no symlink following,
//! Windows rename retry.

use std::ffi::OsString;
use std::io;
use std::path::Path;

use sh_model::atomic::{WriteHooks, write_atomic_with_hooks};
use sh_model::{WriteOutcome, write_atomic};

fn leftovers(dir: &Path, keep: &[&str]) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !keep.contains(&n.as_str()))
        .collect()
}

#[test]
fn writes_then_skips_unchanged_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f.toml");
    assert_eq!(
        write_atomic(&path, b"a\nb\n").unwrap(),
        WriteOutcome::Written
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"a\nb\n");
    assert_eq!(
        write_atomic(&path, b"a\nb\n").unwrap(),
        WriteOutcome::Unchanged
    );

    // Same content modulo CRLF / BOM on disk: untouched.
    std::fs::write(&path, b"\xEF\xBB\xBFa\r\nb\r\n").unwrap();
    assert_eq!(
        write_atomic(&path, b"a\nb\n").unwrap(),
        WriteOutcome::Unchanged
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"\xEF\xBB\xBFa\r\nb\r\n");

    assert_eq!(
        write_atomic(&path, b"a\nc\n").unwrap(),
        WriteOutcome::Written
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"a\nc\n");
    assert!(leftovers(dir.path(), &["f.toml"]).is_empty());
}

#[test]
fn injected_crash_after_temp_write_leaves_original_intact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.toml");
    std::fs::write(&path, b"original\n").unwrap();

    let mut saw_temp = false;
    let hooks = WriteHooks {
        after_temp_written: Some(Box::new(|temp: &Path| {
            saw_temp = std::fs::read(temp).unwrap() == b"replacement\n";
            Err(io::Error::other("simulated crash"))
        })),
        ..WriteHooks::default()
    };
    let err = write_atomic_with_hooks(&path, b"replacement\n", hooks).unwrap_err();
    assert_eq!(err.to_string(), "simulated crash");
    assert!(saw_temp, "temp file held the new bytes before the crash");
    assert_eq!(std::fs::read(&path).unwrap(), b"original\n");
}

#[test]
fn temp_name_collision_picks_another_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f.toml");
    std::fs::write(dir.path().join(".taken"), b"not mine\n").unwrap();
    let hooks = WriteHooks {
        temp_name: Some(OsString::from(".taken")),
        ..WriteHooks::default()
    };
    write_atomic_with_hooks(&path, b"new\n", hooks).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"new\n");
    assert_eq!(
        std::fs::read(dir.path().join(".taken")).unwrap(),
        b"not mine\n"
    );
}

/// Creates a file symlink, or returns `None` when the OS refuses (Windows
/// without Developer Mode / SeCreateSymbolicLinkPrivilege).
fn try_symlink(target: &Path, link: &Path) -> Option<()> {
    #[cfg(windows)]
    let r = std::os::windows::fs::symlink_file(target, link);
    #[cfg(unix)]
    let r = std::os::unix::fs::symlink(target, link);
    match r {
        Ok(()) => Some(()),
        Err(e) => {
            eprintln!(
                "SKIPPED symlink assertion: cannot create symlinks here ({e}); \
                 enable Developer Mode on Windows to run it"
            );
            None
        }
    }
}

#[test]
fn symlink_planted_at_temp_path_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("victim.txt");
    std::fs::write(&victim, b"precious\n").unwrap();
    let link = dir.path().join(".planted.tmp");
    if try_symlink(&victim, &link).is_none() {
        return;
    }
    let path = dir.path().join("schemahouse.toml");
    let hooks = WriteHooks {
        temp_name: Some(OsString::from(".planted.tmp")),
        ..WriteHooks::default()
    };
    write_atomic_with_hooks(&path, b"diagram\n", hooks).unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious\n");
    assert_eq!(std::fs::read(&path).unwrap(), b"diagram\n");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn dangling_symlink_planted_at_temp_path_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("would-be-created.txt");
    let link = dir.path().join(".planted.tmp");
    if try_symlink(&victim, &link).is_none() {
        return;
    }
    let path = dir.path().join("schemahouse.toml");
    let hooks = WriteHooks {
        temp_name: Some(OsString::from(".planted.tmp")),
        ..WriteHooks::default()
    };
    write_atomic_with_hooks(&path, b"diagram\n", hooks).unwrap();
    assert!(!victim.exists(), "write went through the dangling link");
    assert_eq!(std::fs::read(&path).unwrap(), b"diagram\n");
}

#[cfg(windows)]
#[test]
fn rename_blocked_by_open_handle_is_retried() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.toml");
    std::fs::write(&path, b"old\n").unwrap();
    // Like an editor: open without FILE_SHARE_DELETE so a rename over the
    // file fails until the handle is closed.
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(&path)
        .unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        drop(holder);
    });
    let outcome = write_atomic(&path, b"new\n").unwrap();
    release.join().unwrap();
    assert_eq!(outcome, WriteOutcome::Written);
    assert_eq!(std::fs::read(&path).unwrap(), b"new\n");
    assert!(leftovers(dir.path(), &["schemahouse.toml"]).is_empty());
}

#[cfg(windows)]
#[test]
fn rename_blocked_forever_fails_and_cleans_up() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schemahouse.toml");
    std::fs::write(&path, b"old\n").unwrap();
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    assert!(write_atomic(&path, b"new\n").is_err());
    drop(holder);
    assert_eq!(std::fs::read(&path).unwrap(), b"old\n");
    assert!(leftovers(dir.path(), &["schemahouse.toml"]).is_empty());
}
