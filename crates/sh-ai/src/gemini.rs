//! `gemini` (Gemini CLI) adapter — legacy fallback (Google is moving users to Antigravity
//! CLI). NOT installed on the implementation machine; flags come from the official headless
//! docs (see `docs/ai-adapter-verification.md`).
//!
//! - `-p <static instruction>` — "appended to stdin input", so the repo data on stdin comes
//!   first and the static instruction last.
//! - `--output-format json` — envelope `{"response":"<text>","stats":{...},"error":{...}?}`.
//! - No JSON-schema flag: the schema is embedded in the prompt text (as for every adapter)
//!   and validated locally.
//! - `--approval-mode default` — tools needing approval cannot run headless; read-only tools
//!   may still run, which is why this adapter stays experimental until verified.
//! - No login-status command: auth is unknown until a run fails.

use serde_json::Value;

use crate::cli::{
    AiCli, AuthCheck, OutputKind, ProviderId, VersionRange, parse_envelope, parse_json_text,
};

/// Verified Gemini CLI versions — EMPTY until the owner verifies (all experimental).
pub const VERIFIED_VERSIONS: &[VersionRange] = &[];

pub const STDIN_INSTRUCTION: &str =
    "Follow the task given above. Answer only with the requested JSON.";

pub const RUN_ARGS: &[&str] = &[
    "-p",
    STDIN_INSTRUCTION,
    "--output-format",
    "json",
    "--approval-mode",
    "default",
];

#[derive(Debug, Clone, Copy)]
pub struct GeminiCli {
    verified: &'static [VersionRange],
}

impl Default for GeminiCli {
    fn default() -> Self {
        GeminiCli {
            verified: VERIFIED_VERSIONS,
        }
    }
}

impl GeminiCli {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_verified_versions(verified: &'static [VersionRange]) -> Self {
        GeminiCli { verified }
    }
}

impl AiCli for GeminiCli {
    fn id(&self) -> ProviderId {
        ProviderId::Gemini
    }
    fn verified_versions(&self) -> &'static [VersionRange] {
        self.verified
    }
    fn args(&self, _kind: OutputKind) -> &'static [&'static str] {
        RUN_ARGS
    }
    fn auth_check(&self) -> AuthCheck {
        AuthCheck::None
    }
    fn extract_output(&self, stdout: &str) -> Result<Value, String> {
        extract_gemini_envelope(stdout)
    }
}

/// Unwrap Gemini CLI's `--output-format json` envelope.
pub fn extract_gemini_envelope(stdout: &str) -> Result<Value, String> {
    let env = parse_envelope(stdout)?;
    if let Some(err) = env.get("error").filter(|e| !e.is_null()) {
        return Err(format!("CLI reported an error: {err}"));
    }
    match env.get("response") {
        Some(Value::String(text)) => parse_json_text(text),
        _ => Err("envelope has no response".to_owned()),
    }
}
