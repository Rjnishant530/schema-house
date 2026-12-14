//! Error type shared by every adapter and payload function.

use std::time::Duration;

use crate::cli::ProviderId;
use crate::consent::AiFeature;
use crate::prompts::ArrangementError;
use sh_model::{redact, truncate_chars};

/// Longest raw-output excerpt kept in error messages (`Display`), in characters.
/// The full raw output stays available in [`AiError::InvalidOutput::raw`].
const DISPLAY_EXCERPT_CHARS: usize = 200;

/// Everything that can go wrong while talking to an AI CLI.
///
/// No variant ever changes the diagram: callers only apply a result on `Ok`.
#[derive(Debug, thiserror::Error)]
pub enum AiError {
    /// The CLI binary could not be resolved (not installed, or only found inside the project).
    #[error("{provider} CLI not available: {reason}")]
    NotFound {
        provider: ProviderId,
        reason: String,
    },

    /// The CLI reported that it is not logged in.
    /// `message` is the user-facing hint: "Run `<cli>` once in a terminal to log in".
    #[error("{message}")]
    NotAuthenticated {
        provider: ProviderId,
        message: String,
    },

    /// The call exceeded its timeout; the whole process tree was killed.
    #[error("the AI CLI did not answer within {} s", after.as_secs())]
    Timeout { after: Duration },

    /// The caller cancelled; the whole process tree was killed.
    #[error("the AI request was cancelled")]
    Cancelled,

    /// The CLI answered twice (original + one retry) with output that is not valid JSON
    /// or does not match the compiled-in output schema. `raw` is the last raw stdout.
    #[error("the AI CLI returned invalid output ({reason}): {}", excerpt(raw))]
    InvalidOutput { raw: String, reason: String },

    /// The output was schema-valid JSON but the arrangement it describes is not acceptable
    /// (unknown table, oversized name, ...). Not retried.
    #[error("the AI arrangement was rejected: {0}")]
    InvalidArrangement(#[from] ArrangementError),

    /// The CLI exited unsuccessfully without usable output. The displayed
    /// excerpt is credential-redacted: a CLI's stderr may carry tokens.
    #[error("the AI CLI failed (exit code {}): {}", code_text(*exit_code), excerpt(&redact(stderr)))]
    CliFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    /// No consent record covers this provider × project × feature. Returned before anything
    /// is spawned; the app shows the consent dialog and, if declined, sends nothing.
    #[error("consent required before {} sends data to {provider}", feature.label())]
    ConsentRequired {
        provider: ProviderId,
        feature: AiFeature,
    },

    /// The payload's data or instructions contain its fence nonce (only possible when its
    /// public fields were edited after it was built). Returned before anything is spawned.
    #[error("the AI request was not sent: the prompt could not be fenced safely; try again")]
    UnfencedPrompt,

    /// Spawning the process, creating the temp directory, or piping failed.
    #[error("could not run the AI CLI: {0}")]
    Io(String),
}

impl AiError {
    pub(crate) fn not_authenticated(provider: ProviderId) -> Self {
        AiError::NotAuthenticated {
            provider,
            message: login_hint(provider),
        }
    }
}

/// The user-facing login hint for a provider: "Run `claude` once in a terminal to log in".
pub fn login_hint(provider: ProviderId) -> String {
    format!(
        "Run `{}` once in a terminal to log in",
        provider.binary_name()
    )
}

fn code_text(code: Option<i32>) -> String {
    code.map_or_else(|| "none".to_owned(), |c| c.to_string())
}

/// First line-ish excerpt of untrusted text, capped so error dialogs stay readable.
pub(crate) fn excerpt(text: &str) -> String {
    truncate_chars(text.trim(), DISPLAY_EXCERPT_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_failed_display_redacts_credentials() {
        let e = AiError::CliFailed {
            exit_code: Some(1),
            stderr: "  error: api_key=sk-live-123 rejected by https://u:hunter2@h/x\n".into(),
        };
        assert_eq!(
            e.to_string(),
            "the AI CLI failed (exit code 1): error: api_key=*** rejected by https://u:***@h/x"
        );
    }

    #[test]
    fn excerpt_trims_and_caps() {
        assert_eq!(excerpt("  hi \n"), "hi");
        let long = "x".repeat(DISPLAY_EXCERPT_CHARS + 5);
        let cut = excerpt(&long);
        assert_eq!(cut.chars().count(), DISPLAY_EXCERPT_CHARS + 1);
        assert!(cut.ends_with('…'));
    }
}
