//! Script upload and command execution inside a sandbox (KTD5).
//!
//! - Scripts arrive as files via `upload_to_container` (a one-file tar), with
//!   the UTF-8 BOM stripped (psql rejects it).
//! - Exec runs with no TTY, so stdout and stderr stay separate.
//! - The exit code is read by inspecting the exec after its output stream
//!   ends; a missing exit code counts as a failure.
//! - Every exec has a wall-clock timeout, and may watch the container's
//!   writable-layer size (SQL Server / Oracle, KTD4).
//!
//! On timeout or disk-limit abort the process keeps running inside the
//! container (Docker has no "kill exec" API); callers remove the container,
//! which the build does anyway when a step fails.

use std::time::Duration;

use bollard::Docker;
use bollard::container::LogOutput;
use bollard::exec::{CreateExecOptions, StartExecOptions, StartExecResults};
use bollard::query_parameters::{
    InspectContainerOptionsBuilder, LogsOptionsBuilder, UploadToContainerOptionsBuilder,
};
use futures_util::StreamExt;

use crate::error::{EngineError, redact};

/// Default directory scripts are uploaded to.
pub const SCRIPT_DIR: &str = "/tmp";

/// Default cap on captured output per stream.
pub const DEFAULT_MAX_OUTPUT: usize = 64 * 1024 * 1024;

/// Remove a leading UTF-8 byte-order mark.
pub use sh_model::strip_bom_bytes as strip_bom;

/// Build an uncompressed tar holding one regular file (`0644`), BOM stripped.
pub fn script_tar(file_name: &str, contents: &[u8]) -> Result<Vec<u8>, EngineError> {
    validate_file_name(file_name)?;
    let data = strip_bom(contents);
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    );
    header.set_entry_type(tar::EntryType::Regular);
    builder
        .append_data(&mut header, file_name, data)
        .map_err(|e| EngineError::other(format!("cannot build script archive: {e}")))?;
    builder
        .into_inner()
        .map_err(|e| EngineError::other(format!("cannot build script archive: {e}")))
}

fn validate_file_name(name: &str) -> Result<(), EngineError> {
    let ok = !name.is_empty()
        && name.len() <= 200
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(EngineError::other(format!(
            "invalid script file name {name:?} (use [A-Za-z0-9._-])"
        )))
    }
}

/// Upload `contents` as `<dir>/<file_name>` and return the in-container path.
pub async fn upload_file(
    docker: &Docker,
    container_id: &str,
    dir: &str,
    file_name: &str,
    contents: &[u8],
) -> Result<String, EngineError> {
    let tar = script_tar(file_name, contents)?;
    let options = UploadToContainerOptionsBuilder::new().path(dir).build();
    docker
        .upload_to_container(container_id, Some(options), bollard::body_full(tar.into()))
        .await
        .map_err(|e| EngineError::other(format!("upload to container failed: {e}")))?;
    Ok(format!("{}/{}", dir.trim_end_matches('/'), file_name))
}

/// Poll the writable layer during an exec and abort above `limit_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskWatch {
    pub limit_bytes: u64,
    pub interval: Duration,
}

/// A command to run inside the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecRequest {
    pub cmd: Vec<String>,
    pub env: Vec<(String, String)>,
    pub user: Option<String>,
    pub working_dir: Option<String>,
    pub timeout: Duration,
    pub disk_watch: Option<DiskWatch>,
    /// Cap per stream; output beyond it is dropped and `truncated` is set.
    pub max_output_bytes: usize,
}

impl ExecRequest {
    pub fn new<I, S>(cmd: I, timeout: Duration) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        ExecRequest {
            cmd: cmd.into_iter().map(Into::into).collect(),
            env: Vec::new(),
            user: None,
            working_dir: None,
            timeout,
            disk_watch: None,
            max_output_bytes: DEFAULT_MAX_OUTPUT,
        }
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }

    pub fn disk_watch(mut self, watch: DiskWatch) -> Self {
        self.disk_watch = Some(watch);
        self
    }
}

/// Raw result of an exec. Not redacted: drivers parse stdout (JSON) and
/// classify stderr. Use [`ExecOutput::into_result`] to surface failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    /// `None` when the engine reported no exit code (a failure).
    pub exit_code: Option<i64>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

impl ExecOutput {
    pub fn success(&self) -> bool {
        self.exit_code == Some(0)
    }

    /// `Ok(self)` on exit code 0; otherwise a redacted [`EngineError::ExecFailed`],
    /// or [`EngineError::DiskLimitExceeded`] when the output shows the disk
    /// (tmpfs) ran full.
    pub fn into_result(self) -> Result<ExecOutput, EngineError> {
        if self.success() {
            return Ok(self);
        }
        if looks_like_disk_full(&self.stderr) || looks_like_disk_full(&self.stdout) {
            let detail = if self.stderr.trim().is_empty() {
                &self.stdout
            } else {
                &self.stderr
            };
            return Err(EngineError::DiskLimitExceeded {
                limit_bytes: None,
                used_bytes: None,
                detail: redact(last_lines(detail, 5).trim()),
            });
        }
        Err(EngineError::ExecFailed {
            exit_code: self.exit_code,
            stdout: redact(&self.stdout),
            stderr: redact(&self.stderr),
        })
    }
}

fn last_lines(s: &str, n: usize) -> &str {
    let trimmed = s.trim_end();
    let mut idx = trimmed.len();
    for _ in 0..n {
        match trimmed[..idx].rfind('\n') {
            Some(i) => idx = i,
            None => return trimmed,
        }
    }
    &trimmed[idx + 1..]
}

/// Heuristic for "the disk budget is exhausted" across engines.
pub fn looks_like_disk_full(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("no space left on device")
        || t.contains("disk full")
        || (t.contains("the table") && t.contains("is full"))
        || t.contains("errno: 28")
        || t.contains("os errno 28")
        || t.contains("not_enough_space")
}

/// Bytes used by the container's writable layer (`SizeRw`), via
/// `inspect?size=true`. Slow on large layers; poll sparingly.
pub async fn writable_layer_size(docker: &Docker, container_id: &str) -> Result<u64, EngineError> {
    let info = docker
        .inspect_container(
            container_id,
            Some(InspectContainerOptionsBuilder::new().size(true).build()),
        )
        .await
        .map_err(|e| EngineError::other(format!("container inspect failed: {e}")))?;
    Ok(info.size_rw.unwrap_or(0).max(0) as u64)
}

fn push_capped(buf: &mut Vec<u8>, bytes: &[u8], cap: usize, truncated: &mut bool) {
    let room = cap.saturating_sub(buf.len());
    if bytes.len() > room {
        *truncated = true;
    }
    buf.extend_from_slice(&bytes[..bytes.len().min(room)]);
}

/// Run a command and collect its output. Returns `Ok` with the raw output
/// regardless of exit code; fails only on timeout, disk limit or engine errors.
pub async fn run_exec(
    docker: &Docker,
    container_id: &str,
    req: &ExecRequest,
) -> Result<ExecOutput, EngineError> {
    if req.cmd.is_empty() {
        return Err(EngineError::other("empty exec command"));
    }
    let what = format!("command `{}`", req.cmd.first().map_or("", String::as_str));
    match tokio::time::timeout(req.timeout, run_exec_inner(docker, container_id, req)).await {
        Ok(result) => result,
        Err(_) => Err(EngineError::Timeout {
            what,
            after: req.timeout,
        }),
    }
}

async fn run_exec_inner(
    docker: &Docker,
    container_id: &str,
    req: &ExecRequest,
) -> Result<ExecOutput, EngineError> {
    let env: Vec<String> = req.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let created = docker
        .create_exec(
            container_id,
            CreateExecOptions::<String> {
                cmd: Some(req.cmd.clone()),
                env: (!env.is_empty()).then_some(env),
                user: req.user.clone(),
                working_dir: req.working_dir.clone(),
                attach_stdin: Some(false),
                attach_stdout: Some(true),
                attach_stderr: Some(true),
                tty: Some(false),
                privileged: Some(false),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| EngineError::other(format!("exec create failed: {e}")))?;

    let started = docker
        .start_exec(
            &created.id,
            Some(StartExecOptions {
                detach: false,
                tty: false,
                output_capacity: Some(1024 * 1024),
            }),
        )
        .await
        .map_err(|e| EngineError::other(format!("exec start failed: {e}")))?;
    let StartExecResults::Attached { mut output, .. } = started else {
        return Err(EngineError::other("exec unexpectedly detached"));
    };

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut truncated = false;
    let mut ticker = req.disk_watch.map(|w| {
        let mut t = tokio::time::interval(w.interval);
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        t
    });

    loop {
        tokio::select! {
            item = output.next() => match item {
                Some(Ok(LogOutput::StdOut { message })) => {
                    push_capped(&mut stdout, &message, req.max_output_bytes, &mut truncated)
                }
                Some(Ok(LogOutput::StdErr { message })) => {
                    push_capped(&mut stderr, &message, req.max_output_bytes, &mut truncated)
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    return Err(EngineError::other(format!("exec output stream failed: {e}")));
                }
                None => break,
            },
            _ = async {
                match ticker.as_mut() {
                    Some(t) => { t.tick().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {
                if let Some(watch) = req.disk_watch {
                    let used = writable_layer_size(docker, container_id).await?;
                    if used > watch.limit_bytes {
                        return Err(EngineError::DiskLimitExceeded {
                            limit_bytes: Some(watch.limit_bytes),
                            used_bytes: Some(used),
                            detail: format!(
                                "container writable layer is {used} bytes, limit {}",
                                watch.limit_bytes
                            ),
                        });
                    }
                }
            }
        }
    }

    // The stream has ended; the exit code may lag a moment behind.
    let mut exit_code = None;
    for attempt in 0..20 {
        let info = docker
            .inspect_exec(&created.id)
            .await
            .map_err(|e| EngineError::other(format!("exec inspect failed: {e}")))?;
        if info.running != Some(true) {
            exit_code = info.exit_code;
            break;
        }
        if attempt < 19 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    Ok(ExecOutput {
        exit_code,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        truncated,
    })
}

/// How to decide a container is ready: a command run inside the container
/// that must exit 0 (e.g. `pg_isready -h 127.0.0.1`). Probe over TCP
/// loopback, not the Unix socket (KTD4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadinessProbe {
    pub cmd: Vec<String>,
    pub env: Vec<(String, String)>,
    pub user: Option<String>,
    /// Overall budget.
    pub timeout: Duration,
    /// Pause between attempts.
    pub interval: Duration,
    /// Budget of one attempt.
    pub attempt_timeout: Duration,
}

impl ReadinessProbe {
    pub fn new<I, S>(cmd: I, timeout: Duration) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        ReadinessProbe {
            cmd: cmd.into_iter().map(Into::into).collect(),
            env: Vec::new(),
            user: None,
            timeout,
            interval: Duration::from_millis(500),
            attempt_timeout: Duration::from_secs(10),
        }
    }
}

/// Outcome of a successful readiness wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadyReport {
    pub attempts: u32,
    pub elapsed: Duration,
}

/// Run `probe` until it exits 0. Fails fast if the container stops, and
/// returns [`EngineError::Timeout`] when the budget runs out.
pub async fn wait_ready(
    docker: &Docker,
    container_id: &str,
    probe: &ReadinessProbe,
) -> Result<ReadyReport, EngineError> {
    let start = tokio::time::Instant::now();
    let deadline = start + probe.timeout;
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        if let Some(exit) = container_exit(docker, container_id).await? {
            let logs = logs_tail(docker, container_id, 20)
                .await
                .unwrap_or_default();
            return Err(EngineError::start_failed(format!(
                "container exited with code {exit} before becoming ready{}{}",
                if logs.is_empty() { "" } else { ":\n" },
                logs
            )));
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let req = ExecRequest {
            cmd: probe.cmd.clone(),
            env: probe.env.clone(),
            user: probe.user.clone(),
            working_dir: None,
            timeout: probe.attempt_timeout.min(remaining),
            disk_watch: None,
            max_output_bytes: 64 * 1024,
        };
        match run_exec(docker, container_id, &req).await {
            Ok(out) if out.success() => {
                return Ok(ReadyReport {
                    attempts,
                    elapsed: start.elapsed(),
                });
            }
            Ok(_) | Err(EngineError::Timeout { .. }) => {}
            // The exec can fail transiently while the entrypoint restarts the
            // server; keep probing, the deadline bounds us.
            Err(EngineError::Other(_)) => {}
            Err(e) => return Err(e),
        }
        if tokio::time::Instant::now() + probe.interval >= deadline {
            break;
        }
        tokio::time::sleep(probe.interval).await;
    }
    Err(EngineError::Timeout {
        what: "database readiness".to_string(),
        after: probe.timeout,
    })
}

/// `Some(exit_code)` if the container is no longer running.
pub async fn container_exit(
    docker: &Docker,
    container_id: &str,
) -> Result<Option<i64>, EngineError> {
    let info = docker
        .inspect_container(container_id, None)
        .await
        .map_err(|e| EngineError::other(format!("container inspect failed: {e}")))?;
    let state = info.state.unwrap_or_default();
    if state.running == Some(true) {
        Ok(None)
    } else {
        Ok(Some(state.exit_code.unwrap_or(-1)))
    }
}

/// Last `lines` lines of the container's logs (redacted), for diagnostics.
pub async fn logs_tail(
    docker: &Docker,
    container_id: &str,
    lines: usize,
) -> Result<String, EngineError> {
    let options = LogsOptionsBuilder::new()
        .stdout(true)
        .stderr(true)
        .tail(&lines.to_string())
        .build();
    let mut stream = docker.logs(container_id, Some(options));
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(chunk) => out.extend_from_slice(&chunk.into_bytes()),
            Err(e) => return Err(EngineError::other(format!("reading logs failed: {e}"))),
        }
    }
    Ok(redact(String::from_utf8_lossy(&out).trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_only_leading_bom() {
        assert_eq!(strip_bom(b"\xEF\xBB\xBFselect 1;"), b"select 1;");
        assert_eq!(strip_bom(b"select 1;"), b"select 1;");
        assert_eq!(strip_bom(b"a\xEF\xBB\xBF"), b"a\xEF\xBB\xBF");
        assert_eq!(strip_bom(b""), b"");
    }

    #[test]
    fn script_tar_has_one_bom_free_file() {
        let tar = script_tar("0001_init.sql", b"\xEF\xBB\xBFcreate table t(id int);").unwrap();
        let mut archive = tar::Archive::new(&tar[..]);
        let mut entries = archive.entries().unwrap();
        let mut entry = entries.next().unwrap().unwrap();
        assert_eq!(entry.path().unwrap().to_str(), Some("0001_init.sql"));
        assert_eq!(entry.header().mode().unwrap(), 0o644);
        let mut body = String::new();
        std::io::Read::read_to_string(&mut entry, &mut body).unwrap();
        assert_eq!(body, "create table t(id int);");
        drop(entry);
        assert!(entries.next().is_none());
    }

    #[test]
    fn script_names_are_validated() {
        assert!(script_tar("../etc/passwd", b"").is_err());
        assert!(script_tar("a/b.sql", b"").is_err());
        assert!(script_tar("..", b"").is_err());
        assert!(script_tar("", b"").is_err());
        assert!(script_tar("ok-1.sql", b"").is_ok());
    }

    #[test]
    fn exit_code_zero_is_success_and_missing_is_failure() {
        let ok = ExecOutput {
            exit_code: Some(0),
            stdout: "x".into(),
            stderr: String::new(),
            truncated: false,
        };
        assert!(ok.clone().into_result().is_ok());
        let missing = ExecOutput {
            exit_code: None,
            ..ok.clone()
        };
        assert!(matches!(
            missing.into_result(),
            Err(EngineError::ExecFailed {
                exit_code: None,
                ..
            })
        ));
    }

    #[test]
    fn failures_are_redacted_and_disk_full_is_classified() {
        let failed = ExecOutput {
            exit_code: Some(3),
            stdout: String::new(),
            stderr: "psql: error: connection to postgres://u:secret@h/db failed".into(),
            truncated: false,
        };
        match failed.into_result() {
            Err(EngineError::ExecFailed {
                exit_code, stderr, ..
            }) => {
                assert_eq!(exit_code, Some(3));
                assert!(!stderr.contains("secret"));
            }
            other => panic!("{other:?}"),
        }
        let full = ExecOutput {
            exit_code: Some(3),
            stdout: String::new(),
            stderr: "ERROR:  could not extend file \"base/5/16384\": No space left on device"
                .into(),
            truncated: false,
        };
        assert!(matches!(
            full.into_result(),
            Err(EngineError::DiskLimitExceeded { .. })
        ));
    }

    #[test]
    fn output_is_capped() {
        let mut buf = Vec::new();
        let mut t = false;
        push_capped(&mut buf, b"hello", 3, &mut t);
        assert_eq!(buf, b"hel");
        assert!(t);
    }

    #[test]
    fn last_lines_picks_tail() {
        assert_eq!(last_lines("a\nb\nc\n", 2), "b\nc");
        assert_eq!(last_lines("a", 3), "a");
    }
}
