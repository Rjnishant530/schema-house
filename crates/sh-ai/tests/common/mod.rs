//! Fake AI CLIs for tests: a generated `.cmd` (Windows) or `/bin/sh` script (Unix) in its
//! own temp directory. The fake ignores its argv (adapters pass static constants), and:
//! - `--version` prints `version.txt`; `auth …` / `login …` print `auth.txt` and exit with
//!   the configured auth exit code;
//! - any other call appends to `calls.txt`, writes its cwd to `cwd.txt` and the cwd listing
//!   to `cwd_list.txt`, copies stdin to `stdin.txt`, optionally starts a grandchild and
//!   sleeps, then prints `stderr.txt` to stderr and `response.txt` (or `second.txt` from the
//!   second call on) to stdout, and exits with the configured code.
//!
//! All recorded files live next to the script, never in the child's cwd.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

pub struct FakeCli {
    pub dir: tempfile::TempDir,
    pub path: PathBuf,
}

#[derive(Default, Clone)]
pub struct FakeSpec {
    pub version: Option<String>,
    pub auth_output: Option<String>,
    pub auth_exit: i32,
    pub response: Option<String>,
    pub second_response: Option<String>,
    pub stderr: Option<String>,
    pub exit_code: i32,
    /// Start a grandchild that writes `grandchild.txt` after ~3 s, then sleep ~30 s.
    pub hang_with_grandchild: bool,
}

impl FakeSpec {
    pub fn responding(response: impl Into<String>) -> Self {
        FakeSpec {
            version: Some("2.1.332 (Claude Code)".into()),
            response: Some(response.into()),
            ..FakeSpec::default()
        }
    }
}

impl FakeCli {
    /// Create a fake named `name` (`claude` → `claude.cmd` on Windows).
    pub fn new(name: &str, spec: &FakeSpec) -> FakeCli {
        let dir = tempfile::Builder::new()
            .prefix("sh-ai-fake-")
            .tempdir()
            .expect("fake dir");
        let path = Self::create_in(dir.path(), name, spec);
        FakeCli { dir, path }
    }

    /// Write the fake (and its data files) into an existing directory.
    pub fn create_in(dir: &Path, name: &str, spec: &FakeSpec) -> PathBuf {
        let write = |file: &str, text: &Option<String>| {
            if let Some(t) = text {
                fs::write(dir.join(file), t).expect("write fake data");
            }
        };
        write("version.txt", &spec.version);
        write("auth.txt", &spec.auth_output);
        write("response.txt", &spec.response);
        write("second.txt", &spec.second_response);
        write("stderr.txt", &spec.stderr);
        script(dir, name, spec)
    }

    pub fn read(&self, file: &str) -> Option<String> {
        fs::read_to_string(self.dir.path().join(file)).ok()
    }

    pub fn calls(&self) -> usize {
        self.read("calls.txt").map_or(0, |s| s.lines().count())
    }

    pub fn path_var(&self) -> std::ffi::OsString {
        self.dir.path().as_os_str().to_owned()
    }
}

#[cfg(windows)]
fn script(dir: &Path, name: &str, spec: &FakeSpec) -> PathBuf {
    let mut s = String::from("@echo off\r\n");
    s += "if \"%~1\"==\"--version\" goto version\r\n";
    s += "if \"%~1\"==\"auth\" goto auth\r\n";
    s += "if \"%~1\"==\"login\" goto auth\r\n";
    s += "echo x>>\"%~dp0calls.txt\"\r\n";
    s += "cd > \"%~dp0cwd.txt\"\r\n";
    s += "dir /b /a > \"%~dp0cwd_list.txt\" 2>nul\r\n";
    s += "findstr \"^\" > \"%~dp0stdin.txt\"\r\n";
    if spec.hang_with_grandchild {
        fs::write(
            dir.join("grandchild.cmd"),
            "@echo off\r\nping -n 4 127.0.0.1 >nul\r\necho x> \"%~dp0grandchild.txt\"\r\n",
        )
        .unwrap();
        s += "start \"\" /b \"%~dp0grandchild.cmd\"\r\n";
        s += "ping -n 31 127.0.0.1 >nul\r\n";
    }
    s += "if exist \"%~dp0stderr.txt\" type \"%~dp0stderr.txt\" 1>&2\r\n";
    s += "if not exist \"%~dp0second.txt\" goto first\r\n";
    s += "if not exist \"%~dp0called_once\" goto first\r\n";
    s += "type \"%~dp0second.txt\"\r\n";
    s += &format!("exit /b {}\r\n", spec.exit_code);
    s += ":first\r\n";
    s += "echo.> \"%~dp0called_once\"\r\n";
    s += "if exist \"%~dp0response.txt\" type \"%~dp0response.txt\"\r\n";
    s += &format!("exit /b {}\r\n", spec.exit_code);
    s += ":version\r\n";
    s += "if exist \"%~dp0version.txt\" type \"%~dp0version.txt\"\r\n";
    s += "exit /b 0\r\n";
    s += ":auth\r\n";
    s += "if exist \"%~dp0auth.txt\" type \"%~dp0auth.txt\"\r\n";
    s += &format!("exit /b {}\r\n", spec.auth_exit);
    let path = dir.join(format!("{name}.cmd"));
    fs::write(&path, s).expect("write fake script");
    path
}

#[cfg(unix)]
fn script(dir: &Path, name: &str, spec: &FakeSpec) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let mut s = String::from("#!/bin/sh\n");
    s += "d=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n";
    s += &format!(
        "case \"$1\" in\n  --version) [ -f \"$d/version.txt\" ] && cat \"$d/version.txt\"; exit 0;;\n  auth|login) [ -f \"$d/auth.txt\" ] && cat \"$d/auth.txt\"; exit {};;\nesac\n",
        spec.auth_exit
    );
    s += "echo x >> \"$d/calls.txt\"\n";
    s += "pwd > \"$d/cwd.txt\"\n";
    s += "ls -A > \"$d/cwd_list.txt\"\n";
    s += "cat > \"$d/stdin.txt\"\n";
    if spec.hang_with_grandchild {
        s += "( sleep 3; echo x > \"$d/grandchild.txt\" ) &\n";
        s += "sleep 30\n";
    }
    s += "[ -f \"$d/stderr.txt\" ] && cat \"$d/stderr.txt\" >&2\n";
    s += "if [ -f \"$d/second.txt\" ] && [ -f \"$d/called_once\" ]; then cat \"$d/second.txt\"; else touch \"$d/called_once\"; [ -f \"$d/response.txt\" ] && cat \"$d/response.txt\"; fi\n";
    s += &format!("exit {}\n", spec.exit_code);
    let path = dir.join(name);
    fs::write(&path, s).expect("write fake script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A Claude `--output-format json` envelope around a structured output value.
pub fn claude_envelope(structured: &serde_json::Value) -> String {
    serde_json::json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": "",
        "structured_output": structured,
    })
    .to_string()
}

/// Run `f` with the process cwd set to `dir` (serialized: cwd is process-global).
pub fn with_cwd<R>(dir: &Path, f: impl FnOnce() -> R) -> R {
    use std::sync::Mutex;
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let prev = std::env::current_dir().expect("cwd");
    std::env::set_current_dir(dir).expect("set cwd");
    let out = f();
    std::env::set_current_dir(prev).expect("restore cwd");
    out
}
