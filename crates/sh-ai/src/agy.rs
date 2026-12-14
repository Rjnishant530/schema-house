//! `agy` (Antigravity CLI) adapter. NOT installed on the implementation machine; flags come
//! from the official headless docs (see `docs/ai-adapter-verification.md`).
//!
//! - `-p <static instruction>` — headless run. All repo data is on stdin; the docs do not
//!   say how stdin combines with `-p`, which is one of the owner's verification items.
//! - `--output-format json` — one-line envelope
//!   `{"status":"SUCCESS",...,"response":"<text>","structured_output":{...}}`.
//! - `--json-schema <compact schema>` — inline schema string (compiled-in constant).
//! - `--mode default` — per the plan; the reference lists `accept-edits|auto|plan`, and
//!   headless runs default to `auto` where available, so this flag MUST be confirmed during
//!   verification.
//! - `--disable-slash-commands`.
//! - No documented login-status command: auth is [`AuthStatus::Unknown`] until a run fails.
//!
//! [`AuthStatus::Unknown`]: crate::cli::AuthStatus::Unknown

use serde_json::Value;

use crate::cli::{
    ARRANGEMENT_SCHEMA, AiCli, AuthCheck, DDL_SCHEMA, OutputKind, ProviderId, VersionRange,
    parse_envelope, structured_or_text,
};

/// Verified Antigravity CLI versions — EMPTY until the owner verifies (all experimental).
pub const VERIFIED_VERSIONS: &[VersionRange] = &[];

/// Static instruction passed to `-p`; the actual task is on stdin.
pub const STDIN_INSTRUCTION: &str =
    "Follow the task given on standard input. Answer only with the requested JSON.";

macro_rules! agy_args {
    ($schema:expr) => {
        &[
            "-p",
            STDIN_INSTRUCTION,
            "--output-format",
            "json",
            "--json-schema",
            $schema,
            "--mode",
            "default",
            "--disable-slash-commands",
        ]
    };
}

pub const ARRANGE_ARGS: &[&str] = agy_args!(ARRANGEMENT_SCHEMA);
pub const DDL_ARGS: &[&str] = agy_args!(DDL_SCHEMA);

#[derive(Debug, Clone, Copy)]
pub struct AgyCli {
    verified: &'static [VersionRange],
}

impl Default for AgyCli {
    fn default() -> Self {
        AgyCli {
            verified: VERIFIED_VERSIONS,
        }
    }
}

impl AgyCli {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_verified_versions(verified: &'static [VersionRange]) -> Self {
        AgyCli { verified }
    }
}

impl AiCli for AgyCli {
    fn id(&self) -> ProviderId {
        ProviderId::Agy
    }
    fn verified_versions(&self) -> &'static [VersionRange] {
        self.verified
    }
    fn args(&self, kind: OutputKind) -> &'static [&'static str] {
        match kind {
            OutputKind::Arrangement => ARRANGE_ARGS,
            OutputKind::Ddl => DDL_ARGS,
        }
    }
    fn auth_check(&self) -> AuthCheck {
        AuthCheck::None
    }
    fn extract_output(&self, stdout: &str) -> Result<Value, String> {
        extract_agy_envelope(stdout)
    }
}

/// Unwrap agy's `--output-format json` envelope.
pub fn extract_agy_envelope(stdout: &str) -> Result<Value, String> {
    let env = parse_envelope(stdout)?;
    if let Some(status) = env.get("status").and_then(Value::as_str)
        && status != "SUCCESS"
    {
        let err = env.get("error").map(Value::to_string).unwrap_or_default();
        return Err(format!("CLI reported status {status}: {err}"));
    }
    structured_or_text(&env, "response")
}
