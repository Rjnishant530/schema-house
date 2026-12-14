//! Child-process plumbing: spawn with static argv, feed stdin, capture output, enforce the
//! timeout, honor cancel, and kill the whole process tree.
//!
//! - Windows: `CREATE_NO_WINDOW`; tree kill via `%SystemRoot%\System32\taskkill.exe /T /F /PID`.
//! - Unix: the child leads its own process group (`process_group(0)`); tree kill sends
//!   `SIGKILL` to the group via `/bin/kill -KILL -- -<pgid>`.
//!
//! Synchronous by design: the app calls the AI functions from `tokio::task::spawn_blocking`
//! and cancels through [`CancelToken`].

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sh_model::process::{configure_platform, kill_tree};

use crate::cli::CancelToken;
use crate::error::AiError;

/// How often the wait loop checks exit / cancel / deadline.
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// After the child exits, how long to wait for its pipes to close (a surviving grandchild
/// can hold them open) before killing the tree and taking what was read.
const PIPE_GRACE: Duration = Duration::from_secs(3);

pub(crate) struct ProcessRequest<'a> {
    pub program: &'a Path,
    pub args: &'a [&'a str],
    /// `None` → stdin is the null device.
    pub stdin: Option<&'a [u8]>,
    pub cwd: &'a Path,
    pub timeout: Duration,
    pub cancel: Option<&'a CancelToken>,
    pub max_output_bytes: usize,
    /// Replaces the child's `PATH` when set (e.g. the filtered discovery PATH).
    pub path_env: Option<&'a OsString>,
}

#[derive(Debug)]
pub(crate) struct ProcessOutput {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
}

struct Capture {
    buf: Arc<Mutex<Vec<u8>>>,
    truncated: Arc<AtomicBool>,
    done: mpsc::Receiver<()>,
}

impl Capture {
    fn spawn(mut reader: impl Read + Send + 'static, cap: usize) -> Capture {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let truncated = Arc::new(AtomicBool::new(false));
        let (tx, done) = mpsc::channel();
        let (b, t) = (Arc::clone(&buf), Arc::clone(&truncated));
        thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut guard = b.lock().unwrap_or_else(|p| p.into_inner());
                        let room = cap.saturating_sub(guard.len());
                        guard.extend_from_slice(&chunk[..n.min(room)]);
                        if n > room {
                            t.store(true, Ordering::Relaxed);
                        }
                    }
                }
            }
            let _ = tx.send(());
        });
        Capture {
            buf,
            truncated,
            done,
        }
    }

    fn wait_until(&self, deadline: Instant) -> bool {
        let left = deadline.saturating_duration_since(Instant::now());
        self.done.recv_timeout(left).is_ok()
    }

    fn take(&self) -> (String, bool) {
        let guard = self.buf.lock().unwrap_or_else(|p| p.into_inner());
        (
            String::from_utf8_lossy(&guard).into_owned(),
            self.truncated.load(Ordering::Relaxed),
        )
    }
}

enum Outcome {
    Exited(std::process::ExitStatus),
    TimedOut,
    Cancelled,
}

pub(crate) fn run_process(req: &ProcessRequest<'_>) -> Result<ProcessOutput, AiError> {
    let mut cmd = Command::new(req.program);
    cmd.args(req.args)
        .current_dir(req.cwd)
        .stdin(if req.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("NO_COLOR", "1");
    if let Some(path) = req.path_env {
        cmd.env("PATH", path);
    }
    configure_platform(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| AiError::Io(format!("failed to start {}: {e}", req.program.display())))?;
    let pid = child.id();

    if let (Some(mut pipe), Some(data)) = (child.stdin.take(), req.stdin) {
        let data = data.to_vec();
        // Write on a thread so a child that never reads cannot deadlock us; a broken pipe
        // (child exited early) is not an error here, the exit status tells the story.
        thread::spawn(move || {
            let _ = pipe.write_all(&data);
            let _ = pipe.flush();
        });
    }
    let stdout = child
        .stdout
        .take()
        .map(|p| Capture::spawn(p, req.max_output_bytes));
    let stderr = child
        .stderr
        .take()
        .map(|p| Capture::spawn(p, req.max_output_bytes));

    let deadline = Instant::now() + req.timeout;
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Outcome::Exited(status),
            Ok(None) => {}
            Err(e) => {
                kill_tree(pid);
                let _ = child.kill();
                let _ = child.wait();
                return Err(AiError::Io(format!("waiting for the AI CLI failed: {e}")));
            }
        }
        if req.cancel.is_some_and(CancelToken::is_cancelled) {
            break Outcome::Cancelled;
        }
        let now = Instant::now();
        if now >= deadline {
            break Outcome::TimedOut;
        }
        thread::sleep(POLL_INTERVAL.min(deadline - now));
    };

    let status = match outcome {
        Outcome::Exited(status) => status,
        Outcome::TimedOut | Outcome::Cancelled => {
            kill_tree(pid);
            let _ = child.kill();
            let _ = child.wait();
            return Err(match outcome {
                Outcome::Cancelled => AiError::Cancelled,
                _ => AiError::Timeout { after: req.timeout },
            });
        }
    };

    // The child exited; wait briefly for the pipes to drain. If something it left behind
    // still holds them open, kill the tree and take what has been read so far.
    let grace = Instant::now() + PIPE_GRACE;
    let mut drained = true;
    for cap in [&stdout, &stderr].into_iter().flatten() {
        drained &= cap.wait_until(grace);
    }
    if !drained {
        kill_tree(pid);
    }
    let (stdout, stdout_truncated) = stdout.map(|c| c.take()).unwrap_or_default();
    let (stderr, _) = stderr.map(|c| c.take()).unwrap_or_default();
    Ok(ProcessOutput {
        success: status.success(),
        exit_code: status.code(),
        stdout,
        stderr,
        stdout_truncated,
    })
}
