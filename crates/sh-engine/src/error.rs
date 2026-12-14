//! Engine error classification and credential redaction.
//!
//! Every message that can reach the UI goes through [`redact`] (re-exported
//! from [`sh_model::redact`]) first, so a password inside a Docker error, a
//! database message or an environment dump never surfaces verbatim (R10,
//! Definition of Done).

use std::time::Duration;

pub use sh_model::redact::redact;

/// Classified failure of the Docker runtime layer.
///
/// The variants map onto the user-facing failure reasons of R11. Message
/// strings are redacted at construction time by the helpers in this crate.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    /// No Docker engine is installed (no endpoint, no Docker config).
    #[error("Docker was not found: {0}")]
    EngineMissing(String),
    /// Docker seems installed, but the engine does not answer.
    #[error("Docker is not running: {0}")]
    EngineNotRunning(String),
    /// The active endpoint is `tcp://` or `ssh://` and the remote opt-in is off.
    #[error(
        "the Docker endpoint {endpoint} is remote; enable remote engines in Settings to use it"
    )]
    RemoteNotAllowed { endpoint: String },
    /// The image is not present locally and pulling it failed for network reasons.
    #[error("image {image} is not available offline: {detail}")]
    ImageUnavailableOffline { image: String, detail: String },
    /// A repo-provided image override has not been confirmed by the developer.
    #[error("image override {image} for this repository needs your confirmation")]
    NeedsTrust { repo_id: String, image: String },
    /// A wall-clock limit elapsed (`what` names the step).
    #[error("{what} timed out after {}s", after.as_secs())]
    Timeout { what: String, after: Duration },
    /// The container ran out of its disk budget (tmpfs full or writable layer too large).
    #[error("disk limit exceeded: {detail}")]
    DiskLimitExceeded {
        limit_bytes: Option<u64>,
        used_bytes: Option<u64>,
        detail: String,
    },
    /// A command inside the container failed. `exit_code` is `None` when the
    /// engine reported no exit code, which counts as a failure (KTD5).
    #[error("command failed (exit code {}): {}", exit_code.map_or_else(|| "unknown".to_string(), |c| c.to_string()), summarize(stderr, stdout))]
    ExecFailed {
        exit_code: Option<i64>,
        stdout: String,
        stderr: String,
    },
    /// The image's license must be accepted in the app before it is pulled
    /// or started (SQL Server's EULA, KTD4).
    #[error(
        "the {product} license (EULA) has not been accepted; accept it in Settings to build with this dialect"
    )]
    EulaNotAccepted { product: String },
    /// The database container exited during start-up, before it became
    /// ready. `detail` is the full message (exit code and log tail, or
    /// Oracle's network-less explanation), already redacted.
    #[error("{detail}")]
    StartFailed { detail: String },
    /// Anything else (already redacted).
    #[error("{0}")]
    Other(String),
}

impl EngineError {
    /// Build [`EngineError::Other`] from any message, redacting it.
    pub fn other(msg: impl AsRef<str>) -> Self {
        EngineError::Other(redact(msg.as_ref()))
    }

    /// Build [`EngineError::StartFailed`] from any message, redacting it.
    pub fn start_failed(msg: impl AsRef<str>) -> Self {
        EngineError::StartFailed {
            detail: redact(msg.as_ref()),
        }
    }

    /// Short stable identifier, handy for UI mapping and logs.
    pub fn kind(&self) -> &'static str {
        match self {
            EngineError::EngineMissing(_) => "engine_missing",
            EngineError::EngineNotRunning(_) => "engine_not_running",
            EngineError::RemoteNotAllowed { .. } => "remote_not_allowed",
            EngineError::ImageUnavailableOffline { .. } => "image_unavailable_offline",
            EngineError::NeedsTrust { .. } => "needs_trust",
            EngineError::Timeout { .. } => "timeout",
            EngineError::DiskLimitExceeded { .. } => "disk_limit_exceeded",
            EngineError::ExecFailed { .. } => "exec_failed",
            EngineError::EulaNotAccepted { .. } => "eula_not_accepted",
            EngineError::StartFailed { .. } => "start_failed",
            EngineError::Other(_) => "other",
        }
    }
}

fn summarize(stderr: &str, stdout: &str) -> String {
    let text = if stderr.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    cap_with_ellipsis(text.trim().to_string(), 2000)
}

/// Cuts `text` to at most `max` bytes, on a char boundary, and appends `…` when it was
/// longer.
pub(crate) fn cap_with_ellipsis(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_constructor_redacts() {
        let e = EngineError::other("bad url postgres://u:secret@h/db");
        assert_eq!(e.to_string(), "bad url postgres://u:***@h/db");
        assert_eq!(e.kind(), "other");
    }

    #[test]
    fn start_failed_constructor_redacts_and_keeps_wording() {
        let e = EngineError::start_failed(
            "container exited with code 1 before becoming ready:\nPOSTGRES_PASSWORD=hunter2",
        );
        assert_eq!(
            e.to_string(),
            "container exited with code 1 before becoming ready:\nPOSTGRES_PASSWORD=***"
        );
        assert_eq!(e.kind(), "start_failed");
    }

    #[test]
    fn exec_failed_display_falls_back_to_stdout_and_unknown_code() {
        let e = EngineError::ExecFailed {
            exit_code: None,
            stdout: "ORA-00942: table or view does not exist".into(),
            stderr: String::new(),
        };
        assert_eq!(
            e.to_string(),
            "command failed (exit code unknown): ORA-00942: table or view does not exist"
        );
    }
}
