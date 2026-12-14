//! `claude` (Claude Code) adapter.
//!
//! Flags confirmed against `claude --help` of Claude Code 2.1.332 (see
//! `docs/ai-adapter-verification.md`):
//! - `-p` (print/headless; the prompt is read from stdin because no prompt argument is given)
//! - `--output-format json` — one JSON envelope on stdout:
//!   `{"type":"result","subtype":"success","is_error":false,"result":"<text>",
//!     "structured_output":{...}, ...}`. With `--json-schema` the validated object is in
//!   `structured_output`; older builds put it as JSON text in `result`, which is the fallback.
//! - `--json-schema <compact schema>` — a compiled-in constant, never repo data.
//! - `--tools ""` — no built-in tools.
//! - `--strict-mcp-config` with no `--mcp-config` — no MCP servers at all.
//! - `--no-session-persistence`, `--disable-slash-commands`, `--safe-mode` (no CLAUDE.md,
//!   hooks, plugins, skills or MCP from user config), `--permission-mode dontAsk` (anything
//!   not pre-approved is denied rather than prompted).
//! - Never `--bare`: it cannot use subscription logins (KTD12).

use serde_json::Value;

use crate::cli::{
    ARRANGEMENT_SCHEMA, AiCli, AuthCheck, DDL_SCHEMA, OutputKind, ProviderId, VersionRange,
    parse_envelope, structured_or_text,
};

/// Claude Code versions whose tool-free / prompt-injection behavior passed the manual
/// verification in `docs/ai-adapter-verification.md`. EMPTY until the owner verifies:
/// every version is experimental (disabled by default).
///
/// Example entry after verification:
/// `VersionRange::new(Version::new(2, 1, 332), Version::new(2, 2, 0))`
pub const VERIFIED_VERSIONS: &[VersionRange] = &[];

macro_rules! claude_args {
    ($schema:expr) => {
        &[
            "-p",
            "--output-format",
            "json",
            "--json-schema",
            $schema,
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--disable-slash-commands",
            "--safe-mode",
            "--permission-mode",
            "dontAsk",
        ]
    };
}

/// Static argv for an arrangement call.
pub const ARRANGE_ARGS: &[&str] = claude_args!(ARRANGEMENT_SCHEMA);
/// Static argv for a DDL-export call.
pub const DDL_ARGS: &[&str] = claude_args!(DDL_SCHEMA);
/// Login status: `claude auth status --json` → `{"loggedIn": bool, ...}`. Only `loggedIn`
/// is read; the rest (account details) is discarded and never logged.
pub const AUTH_STATUS_ARGS: &[&str] = &["auth", "status", "--json"];

#[derive(Debug, Clone, Copy)]
pub struct ClaudeCli {
    verified: &'static [VersionRange],
}

impl Default for ClaudeCli {
    fn default() -> Self {
        ClaudeCli {
            verified: VERIFIED_VERSIONS,
        }
    }
}

impl ClaudeCli {
    pub fn new() -> Self {
        Self::default()
    }

    /// For tests: the same adapter with a different verified-version table.
    pub fn with_verified_versions(verified: &'static [VersionRange]) -> Self {
        ClaudeCli { verified }
    }
}

impl AiCli for ClaudeCli {
    fn id(&self) -> ProviderId {
        ProviderId::Claude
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
        AuthCheck::JsonBool {
            args: AUTH_STATUS_ARGS,
            field: "loggedIn",
        }
    }

    fn extract_output(&self, stdout: &str) -> Result<Value, String> {
        extract_claude_envelope(stdout)
    }
}

/// Unwrap Claude's `--output-format json` envelope.
pub fn extract_claude_envelope(stdout: &str) -> Result<Value, String> {
    let env = parse_envelope(stdout)?;
    if env.get("is_error").and_then(Value::as_bool) == Some(true) {
        let msg = env.get("result").and_then(Value::as_str).unwrap_or("");
        return Err(format!("CLI reported an error: {msg}"));
    }
    structured_or_text(&env, "result")
}
