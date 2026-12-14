//! sh-ai: AI features through locally installed AI CLIs (U15, KTD12).
//!
//! - [`AiCli`] adapters for `claude`, `codex`, `agy` and legacy `gemini`, each with static
//!   argv, a compiled-in verified-version table (EMPTY until the owner verifies, so every
//!   adapter is experimental), and an envelope parser.
//! - [`discover`]: absolute-only PATH resolution that refuses binaries in the project.
//! - [`prompts`]: payload builders and output validation (arrangement, DDL export, the
//!   non-schema-statement scan).
//! - [`instructions`]: the developer's validated [`ExtraInstructions`] (R19) and the
//!   per-prompt fence nonce.
//! - [`consent`]: pure-data consent records; [`providers`]: Settings/menu status.
//!
//! All calls are blocking; run them from `tokio::task::spawn_blocking` and cancel with
//! [`CancelToken`]. No egui dependency.

pub mod agy;
pub mod claude;
pub mod cli;
pub mod codex;
pub mod consent;
pub mod discover;
pub mod error;
pub mod gemini;
pub mod instructions;
mod process;
pub mod prompts;
pub mod providers;

use std::path::Path;

pub use agy::AgyCli;
pub use claude::ClaudeCli;
pub use cli::{
    AiCli, AuthCheck, AuthStatus, CancelToken, DEFAULT_TIMEOUT, OutputKind, ProbeResult,
    ProviderId, RunOptions, Version, VersionRange, is_version_verified, looks_unauthenticated,
};
pub use codex::CodexCli;
pub use consent::{
    AiFeature, ConsentRecord, ConsentRequest, fields_for, has_consent, payload_preview,
};
pub use discover::{DiscoveryContext, DiscoveryError, parse_login_shell_output, resolve_binary};
pub use error::{AiError, login_hint};
pub use gemini::GeminiCli;
pub use instructions::{ExtraInstructions, InstructionsError};
pub use prompts::{
    Arrangement, ArrangementError, ArrangementGroup, ArrangementPayload, DdlExportPayload,
    DdlExportResult, FkPair, FlaggedStatement, TableRef, flag_non_schema_statements,
    parse_arrangement, parse_ddl_output,
};
pub use providers::{
    AiMenuState, Availability, ProviderStatus, active_provider, adapter_for, ai_menu_state,
    available_providers, default_provider, provider_status,
};

/// Everything needed to make one call.
#[derive(Clone, Copy)]
pub struct AiCall<'a> {
    pub cli: &'a dyn AiCli,
    /// From [`AiCli::resolve_binary`] / [`ProviderStatus::binary`].
    pub binary: &'a Path,
    pub options: &'a RunOptions,
    pub cancel: &'a CancelToken,
}

/// Fails with [`AiError::ConsentRequired`] — before anything is spawned — unless a record
/// covers this provider, project and feature.
fn require_consent(
    call: &AiCall<'_>,
    consents: &[ConsentRecord],
    project_key: &str,
    feature: AiFeature,
) -> Result<(), AiError> {
    let provider = call.cli.id();
    if has_consent(consents, provider, project_key, feature) {
        Ok(())
    } else {
        Err(AiError::ConsentRequired { provider, feature })
    }
}

/// AI arrange: send `payload` (names + FK pairs only), validate, and return groupings for
/// the preview. Nothing is applied here; the caller previews and applies via sh-layout.
pub fn arrange(
    call: &AiCall<'_>,
    consents: &[ConsentRecord],
    project_key: &str,
    payload: &ArrangementPayload,
) -> Result<Arrangement, AiError> {
    require_consent(call, consents, project_key, AiFeature::Arrange)?;
    if !payload.is_fenced() {
        return Err(AiError::UnfencedPrompt);
    }
    let value = call.cli.run(
        call.binary,
        &payload.prompt(),
        OutputKind::Arrangement,
        call.options,
        call.cancel,
    )?;
    Ok(parse_arrangement(&value, payload)?)
}

/// AI DDL export: send the deterministic DDL + target dialect, return the converted text
/// with non-schema statements flagged. Never executed or saved here.
pub fn export_ddl(
    call: &AiCall<'_>,
    consents: &[ConsentRecord],
    project_key: &str,
    payload: &DdlExportPayload,
) -> Result<DdlExportResult, AiError> {
    require_consent(call, consents, project_key, AiFeature::DdlExport)?;
    if !payload.is_fenced() {
        return Err(AiError::UnfencedPrompt);
    }
    let value = call.cli.run(
        call.binary,
        &payload.prompt(),
        OutputKind::Ddl,
        call.options,
        call.cancel,
    )?;
    parse_ddl_output(&value, payload.target_dialect).map_err(|reason| AiError::InvalidOutput {
        raw: value.to_string(),
        reason,
    })
}
