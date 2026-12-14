//! `codex` (OpenAI Codex CLI) adapter. NOT installed on the implementation machine; flags
//! come from the official non-interactive docs (see `docs/ai-adapter-verification.md`).
//!
//! - `exec` — non-interactive run; the trailing `-` reads the prompt from stdin.
//! - `--sandbox read-only` — still allows commands that READ files, so this adapter must
//!   pass the tool-free check explicitly before it may be enabled (KTD12).
//! - `--ephemeral` — no session rollout files.
//! - `--skip-git-repo-check` — the temp cwd is not a git repo.
//! - `--ignore-user-config` — no user config (and therefore no user MCP servers).
//! - `--color never`.
//! - `--output-schema schema.json` — the CLI takes a schema FILE only, so the compiled-in
//!   schema text is written to `schema.json` inside the fresh temp cwd; the argument itself
//!   is a static relative name.
//! - stdout carries only the final agent message (progress goes to stderr); that message is
//!   the JSON object.

use serde_json::Value;

use crate::cli::{AiCli, AuthCheck, OutputKind, ProviderId, VersionRange, parse_json_text};

/// Verified Codex CLI versions — EMPTY until the owner verifies (all experimental).
pub const VERIFIED_VERSIONS: &[VersionRange] = &[];

/// Name of the schema file written into the temp cwd.
pub const SCHEMA_FILE_NAME: &str = "schema.json";

/// Static argv (same for both output kinds; the schema file content differs).
pub const EXEC_ARGS: &[&str] = &[
    "exec",
    "--sandbox",
    "read-only",
    "--ephemeral",
    "--skip-git-repo-check",
    "--ignore-user-config",
    "--color",
    "never",
    "--output-schema",
    SCHEMA_FILE_NAME,
    "-",
];
/// `codex login status` exits 0 when logged in.
pub const AUTH_STATUS_ARGS: &[&str] = &["login", "status"];

#[derive(Debug, Clone, Copy)]
pub struct CodexCli {
    verified: &'static [VersionRange],
}

impl Default for CodexCli {
    fn default() -> Self {
        CodexCli {
            verified: VERIFIED_VERSIONS,
        }
    }
}

impl CodexCli {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_verified_versions(verified: &'static [VersionRange]) -> Self {
        CodexCli { verified }
    }
}

impl AiCli for CodexCli {
    fn id(&self) -> ProviderId {
        ProviderId::Codex
    }
    fn verified_versions(&self) -> &'static [VersionRange] {
        self.verified
    }
    fn args(&self, _kind: OutputKind) -> &'static [&'static str] {
        EXEC_ARGS
    }
    fn schema_file_name(&self) -> Option<&'static str> {
        Some(SCHEMA_FILE_NAME)
    }
    fn auth_check(&self) -> AuthCheck {
        AuthCheck::ExitCode {
            args: AUTH_STATUS_ARGS,
        }
    }
    fn extract_output(&self, stdout: &str) -> Result<Value, String> {
        parse_json_text(stdout)
    }
}
