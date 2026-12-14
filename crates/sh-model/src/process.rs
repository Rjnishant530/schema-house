//! Child-process helpers shared by the crates that run external programs: git status in
//! `sh-project` and the AI CLIs in `sh-ai`.
//!
//! - Windows: children get `CREATE_NO_WINDOW`; the tree is killed with
//!   `%SystemRoot%\System32\taskkill.exe /T /F /PID`.
//! - Unix: each child leads its own process group (`process_group(0)`), so [`kill_tree`]
//!   can `SIGKILL` the whole group via `/bin/kill -KILL -- -<pgid>`. That only works for a
//!   child spawned from a command prepared with [`configure_platform`].

use std::process::{Command, Stdio};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Prepare `cmd` before spawning: no console window on Windows; on Unix the child leads a
/// new process group, so [`kill_tree`] can signal the whole tree at once.
#[cfg(windows)]
pub fn configure_platform(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Prepare `cmd` before spawning: no console window on Windows; on Unix the child leads a
/// new process group, so [`kill_tree`] can signal the whole tree at once.
#[cfg(unix)]
pub fn configure_platform(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(not(any(windows, unix)))]
pub fn configure_platform(_cmd: &mut Command) {}

/// Kill the process tree rooted at `pid` (the Git for Windows `cmd\git.exe` launcher, for
/// example, runs the real git as a child). Best effort; errors are ignored because the
/// tree may already be gone.
#[cfg(windows)]
pub fn kill_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let taskkill = std::path::Path::new(&system_root)
        .join("System32")
        .join("taskkill.exe");
    let pid = pid.to_string();
    let _ = Command::new(taskkill)
        .args(["/T", "/F", "/PID", pid.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

/// Kill the process tree rooted at `pid`. Best effort; errors are ignored because the
/// tree may already be gone.
#[cfg(unix)]
pub fn kill_tree(pid: u32) {
    // The child was spawned with process_group(0), so its pgid equals its pid.
    let group = format!("-{pid}");
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", group.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(any(windows, unix)))]
pub fn kill_tree(_pid: u32) {}
