//! The [`AiCli`] adapter trait (KTD12) and the machinery shared by all adapters:
//! provider ids, verified version ranges, probing, the validated run-with-one-retry loop.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::discover::{DiscoveryContext, DiscoveryError, resolve_binary};
use crate::error::AiError;
use crate::process::{ProcessOutput, ProcessRequest, run_process};

/// Default per-call timeout (KTD12).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// Timeout for `--version` / login-status probes.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Default cap on captured stdout/stderr per call.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
/// Prefix of the per-call temp working directory.
pub const TEMP_DIR_PREFIX: &str = "schemahouse-ai-";

// ---------------------------------------------------------------------------------------
// Provider ids
// ---------------------------------------------------------------------------------------

/// The supported AI CLIs, in default-provider preference order (KTD12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderId {
    Claude,
    Codex,
    Agy,
    Gemini,
}

impl ProviderId {
    /// Preference order for the default provider: claude, codex, agy, gemini.
    pub const ALL: [ProviderId; 4] = [
        ProviderId::Claude,
        ProviderId::Codex,
        ProviderId::Agy,
        ProviderId::Gemini,
    ];

    /// Stable id used in preferences/consent records.
    pub const fn id(self) -> &'static str {
        match self {
            ProviderId::Claude => "claude",
            ProviderId::Codex => "codex",
            ProviderId::Agy => "agy",
            ProviderId::Gemini => "gemini",
        }
    }

    /// The executable name looked up on PATH (PATHEXT applies on Windows).
    pub const fn binary_name(self) -> &'static str {
        self.id()
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            ProviderId::Claude => "Claude Code",
            ProviderId::Codex => "OpenAI Codex CLI",
            ProviderId::Agy => "Antigravity CLI",
            ProviderId::Gemini => "Gemini CLI (legacy)",
        }
    }

    pub fn from_id(id: &str) -> Option<ProviderId> {
        ProviderId::ALL.into_iter().find(|p| p.id() == id)
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

// ---------------------------------------------------------------------------------------
// Versions
// ---------------------------------------------------------------------------------------

/// A `major.minor.patch` CLI version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    pub const fn new(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
        }
    }

    /// First `N.N.N` token in free-form `--version` output
    /// (`"2.1.332 (Claude Code)"`, `"codex-cli 0.46.0"`, `"agy v1.2.3"`).
    pub fn parse_from_output(text: &str) -> Option<Version> {
        text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .filter_map(|tok| {
                let mut parts = tok.split('.');
                let major = parts.next()?.parse().ok()?;
                let minor = parts.next()?.parse().ok()?;
                let patch = parts.next()?.parse().ok()?;
                Some(Version::new(major, minor, patch))
            })
            .next()
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// A half-open range `[min, max_exclusive)` of CLI versions that passed the manual
/// tool-free verification recorded in `docs/ai-adapter-verification.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionRange {
    pub min: Version,
    pub max_exclusive: Version,
}

impl VersionRange {
    pub const fn new(min: Version, max_exclusive: Version) -> VersionRange {
        VersionRange { min, max_exclusive }
    }

    pub fn contains(&self, v: Version) -> bool {
        self.min <= v && v < self.max_exclusive
    }
}

/// `true` iff `version` lies in one of `ranges`. An empty table verifies nothing.
pub fn is_version_verified(version: Version, ranges: &[VersionRange]) -> bool {
    ranges.iter().any(|r| r.contains(version))
}

// ---------------------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------------------

/// Login state reported by the CLI's own status command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthStatus {
    LoggedIn,
    LoggedOut,
    /// The CLI has no usable status command (agy, gemini) or the check failed;
    /// a run will surface `NotAuthenticated` if needed.
    Unknown,
}

/// Result of [`AiCli::probe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    /// Raw first line of `--version` output (trimmed), if the CLI answered.
    pub version_text: Option<String>,
    /// Parsed version, if one could be found.
    pub version: Option<Version>,
    pub authenticated: AuthStatus,
    /// `true` only for a detected version inside the adapter's compiled-in verified range.
    pub tool_free_verified: bool,
}

/// How an adapter checks login state.
#[derive(Debug, Clone, Copy)]
pub enum AuthCheck {
    /// No status command; always [`AuthStatus::Unknown`].
    None,
    /// Run `args`; stdout is JSON with a boolean `field`.
    JsonBool {
        args: &'static [&'static str],
        field: &'static str,
    },
    /// Run `args`; exit code 0 means logged in, non-zero means logged out.
    ExitCode { args: &'static [&'static str] },
}

// ---------------------------------------------------------------------------------------
// Run options / cancel
// ---------------------------------------------------------------------------------------

/// Cooperative cancel flag shared between the UI and a running call. Cancel kills the
/// child's whole process tree within one poll interval (20 ms).
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> CancelToken {
        CancelToken::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Per-call knobs. `Default` = 120 s timeout, 8 MiB output cap, inherited PATH.
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub timeout: Duration,
    pub max_output_bytes: usize,
    /// PATH given to the child (use [`DiscoveryContext::child_path`] so `.cmd` shims and
    /// `#!/usr/bin/env node` scripts find their interpreter). `None` = inherit.
    pub path_env: Option<OsString>,
}

impl Default for RunOptions {
    fn default() -> Self {
        RunOptions {
            timeout: DEFAULT_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            path_env: None,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Output kinds (compiled-in JSON Schemas)
// ---------------------------------------------------------------------------------------

/// Compact (single-line) arrangement output schema. Compiled in; also passed on argv to CLIs
/// with an inline `--json-schema` flag (it is a static constant, not repo data).
pub const ARRANGEMENT_SCHEMA: &str = include_str!("schemas/arrangement.schema.json");
/// Compact DDL-export output schema: `{ "ddl": string }`.
pub const DDL_SCHEMA: &str = include_str!("schemas/ddl.schema.json");

/// Which structured output a call asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputKind {
    Arrangement,
    Ddl,
}

impl OutputKind {
    pub const fn schema_text(self) -> &'static str {
        match self {
            OutputKind::Arrangement => ARRANGEMENT_SCHEMA,
            OutputKind::Ddl => DDL_SCHEMA,
        }
    }

    fn validator(self) -> &'static jsonschema::Validator {
        static ARRANGE: OnceLock<jsonschema::Validator> = OnceLock::new();
        static DDL: OnceLock<jsonschema::Validator> = OnceLock::new();
        let cell = match self {
            OutputKind::Arrangement => &ARRANGE,
            OutputKind::Ddl => &DDL,
        };
        cell.get_or_init(|| {
            let schema: Value = serde_json::from_str(self.schema_text())
                .expect("compiled-in schema is valid JSON (tested)");
            jsonschema::validator_for(&schema).expect("compiled-in schema compiles (tested)")
        })
    }

    /// Validate `value` against the compiled-in schema.
    pub fn validate(self, value: &Value) -> Result<(), String> {
        self.validator()
            .validate(value)
            .map_err(|e| format!("does not match the output schema: {e}"))
    }
}

// ---------------------------------------------------------------------------------------
// The adapter trait
// ---------------------------------------------------------------------------------------

/// One AI CLI adapter (KTD12). Adapters are stateless descriptors: every argument is a
/// static constant, all repo data goes on stdin, and the child runs in a fresh random
/// per-user temp directory.
///
/// Adapters implement the `required` methods; `resolve_binary`, `probe` and `run` are
/// provided and shared.
pub trait AiCli: Send + Sync {
    fn id(&self) -> ProviderId;

    /// Compiled-in version ranges whose tool-free behavior was verified.
    fn verified_versions(&self) -> &'static [VersionRange];

    /// Static argv for a call producing `kind`.
    fn args(&self, kind: OutputKind) -> &'static [&'static str];

    /// If the CLI only accepts the output schema as a file, its (static, relative) name;
    /// the schema text is written there inside the temp cwd before the call.
    fn schema_file_name(&self) -> Option<&'static str> {
        None
    }

    /// Static argv for the version probe.
    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }

    fn auth_check(&self) -> AuthCheck;

    /// Unwrap the CLI's stdout envelope into the structured JSON value (not yet validated).
    fn extract_output(&self, stdout: &str) -> Result<Value, String>;

    /// Resolve the CLI per KTD12 (absolute path, no relative PATH entries, never inside
    /// the project).
    fn resolve_binary(&self, ctx: &DiscoveryContext) -> Result<PathBuf, DiscoveryError> {
        resolve_binary(self.id().binary_name(), ctx)
    }

    /// Version, login state and tool-free status. Never sends repo data.
    fn probe(&self, binary: &Path, opts: &RunOptions) -> ProbeResult {
        let probe_opts = RunOptions {
            timeout: opts.timeout.min(PROBE_TIMEOUT),
            ..opts.clone()
        };
        let version_out =
            run_in_temp_dir(binary, self.version_args(), None, None, &probe_opts, None)
                .ok()
                .filter(|o| o.success);
        let version_text = version_out
            .as_ref()
            .and_then(|o| o.stdout.lines().find(|l| !l.trim().is_empty()))
            .map(|l| l.trim().chars().take(200).collect::<String>());
        let version = version_text.as_deref().and_then(Version::parse_from_output);
        let authenticated = match self.auth_check() {
            AuthCheck::None => AuthStatus::Unknown,
            AuthCheck::JsonBool { args, field } => {
                match run_in_temp_dir(binary, args, None, None, &probe_opts, None) {
                    Ok(o) => serde_json::from_str::<Value>(o.stdout.trim())
                        .ok()
                        .and_then(|v| v.get(field).and_then(Value::as_bool))
                        .map_or(AuthStatus::Unknown, |b| {
                            if b {
                                AuthStatus::LoggedIn
                            } else {
                                AuthStatus::LoggedOut
                            }
                        }),
                    Err(_) => AuthStatus::Unknown,
                }
            }
            AuthCheck::ExitCode { args } => {
                match run_in_temp_dir(binary, args, None, None, &probe_opts, None) {
                    Ok(o) if o.success => AuthStatus::LoggedIn,
                    Ok(_) => AuthStatus::LoggedOut,
                    Err(_) => AuthStatus::Unknown,
                }
            }
        };
        let tool_free_verified =
            version.is_some_and(|v| is_version_verified(v, self.verified_versions()));
        ProbeResult {
            version_text,
            version,
            authenticated,
            tool_free_verified,
        }
    }

    /// Run one structured-output call: `prompt` goes on stdin, the output is unwrapped,
    /// parsed and validated against `kind`'s schema. Invalid output is retried once, then
    /// [`AiError::InvalidOutput`] carries the raw stdout.
    fn run(
        &self,
        binary: &Path,
        prompt: &str,
        kind: OutputKind,
        opts: &RunOptions,
        cancel: &CancelToken,
    ) -> Result<Value, AiError> {
        let mut last: Option<(String, String)> = None;
        for _attempt in 0..2 {
            if cancel.is_cancelled() {
                return Err(AiError::Cancelled);
            }
            let schema_file = self
                .schema_file_name()
                .map(|name| (name, kind.schema_text()));
            let out = run_in_temp_dir(
                binary,
                self.args(kind),
                Some(prompt.as_bytes()),
                schema_file,
                opts,
                Some(cancel),
            )?;
            let parsed = if out.stdout_truncated {
                Err(format!("output exceeded {} bytes", opts.max_output_bytes))
            } else {
                self.extract_output(&out.stdout)
                    .and_then(|v| kind.validate(&v).map(|()| v))
            };
            match parsed {
                Ok(value) => return Ok(value),
                Err(reason) => {
                    // Only failure paths are scanned for auth messages, so a table named
                    // "authentication" in a successful answer cannot trip this.
                    if looks_unauthenticated(&out.stderr) || looks_unauthenticated(&out.stdout) {
                        return Err(AiError::not_authenticated(self.id()));
                    }
                    if !out.success {
                        return Err(AiError::CliFailed {
                            exit_code: out.exit_code,
                            stderr: if out.stderr.trim().is_empty() {
                                out.stdout
                            } else {
                                out.stderr
                            },
                        });
                    }
                    tracing::warn!(provider = %self.id(), %reason, "invalid AI output");
                    last = Some((out.stdout, reason));
                }
            }
        }
        let (raw, reason) = last.unwrap_or_default();
        Err(AiError::InvalidOutput { raw, reason })
    }
}

/// Phrases CLIs print when they are not logged in (matched case-insensitively, failure
/// paths only).
pub const AUTH_ERROR_PATTERNS: &[&str] = &[
    "not logged in",
    "please run /login",
    "run /login",
    "please log in",
    "login required",
    "authentication required",
    "authentication_error",
    "authentication failed",
    "not authenticated",
    "invalid api key",
    "unauthorized",
];

/// `true` if `text` contains one of [`AUTH_ERROR_PATTERNS`].
pub fn looks_unauthenticated(text: &str) -> bool {
    let lower = text.to_lowercase();
    AUTH_ERROR_PATTERNS.iter().any(|p| lower.contains(p))
}

/// Create a fresh random per-user temp dir, optionally write the schema file into it, run
/// the CLI there, and delete the dir afterwards.
fn run_in_temp_dir(
    binary: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    schema_file: Option<(&str, &str)>,
    opts: &RunOptions,
    cancel: Option<&CancelToken>,
) -> Result<ProcessOutput, AiError> {
    let dir = new_temp_cwd()?;
    if let Some((name, text)) = schema_file {
        std::fs::write(dir.path().join(name), text)
            .map_err(|e| AiError::Io(format!("could not write the output schema file: {e}")))?;
    }
    run_process(&ProcessRequest {
        program: binary,
        args,
        stdin,
        cwd: dir.path(),
        timeout: opts.timeout,
        cancel,
        max_output_bytes: opts.max_output_bytes,
        path_env: opts.path_env.as_ref(),
    })
}

/// A fresh, randomly named directory under the per-user temp dir (`std::env::temp_dir()`:
/// `%TEMP%` on Windows, `$TMPDIR` on macOS; created `0700` on Unix).
pub fn new_temp_cwd() -> Result<tempfile::TempDir, AiError> {
    tempfile::Builder::new()
        .prefix(TEMP_DIR_PREFIX)
        .rand_bytes(16)
        .tempdir_in(std::env::temp_dir())
        .map_err(|e| AiError::Io(format!("could not create a temp directory: {e}")))
}

// ---------------------------------------------------------------------------------------
// Envelope helpers shared by adapters
// ---------------------------------------------------------------------------------------

/// Parse model text that should be a JSON object: accepts plain JSON, or JSON wrapped in a
/// single Markdown code fence.
pub fn parse_json_text(text: &str) -> Result<Value, String> {
    let trimmed = text.trim();
    let body = strip_code_fence(trimmed).unwrap_or(trimmed);
    serde_json::from_str(body).map_err(|e| format!("not valid JSON: {e}"))
}

fn strip_code_fence(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("```")?;
    let rest = rest.split_once('\n')?.1; // drop the info string ("json")
    let body = rest.trim_end().strip_suffix("```")?;
    Some(body.trim())
}

/// Parse the whole stdout as one JSON value.
pub(crate) fn parse_envelope(stdout: &str) -> Result<Value, String> {
    serde_json::from_str(stdout.trim()).map_err(|e| format!("output is not a JSON envelope: {e}"))
}

/// The envelope's `structured_output` when the CLI returned one, else its `text_field`
/// string parsed as JSON text.
pub(crate) fn structured_or_text(env: &Value, text_field: &str) -> Result<Value, String> {
    if let Some(v) = env.get("structured_output").filter(|v| !v.is_null()) {
        return Ok(v.clone());
    }
    match env.get(text_field) {
        Some(Value::String(text)) => parse_json_text(text),
        _ => Err(format!(
            "envelope has neither structured_output nor {text_field}"
        )),
    }
}
