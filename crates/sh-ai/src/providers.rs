//! Provider discovery/status for Settings and the AI menu, and default-provider choice.
//!
//! An adapter is **Verified** (enabled by default) only when its detected version is inside
//! its compiled-in verified range. Every other found CLI is **Experimental**: disabled by
//! default, usable only after the developer opts in. While the verified tables are empty,
//! every found CLI is experimental.

use std::path::PathBuf;

use crate::agy::AgyCli;
use crate::claude::ClaudeCli;
use crate::cli::{AiCli, AuthStatus, ProbeResult, ProviderId, RunOptions};
use crate::codex::CodexCli;
use crate::discover::DiscoveryContext;
use crate::gemini::GeminiCli;

/// The production adapter for `provider` (compiled-in verified ranges).
pub fn adapter_for(provider: ProviderId) -> Box<dyn AiCli> {
    match provider {
        ProviderId::Claude => Box::new(ClaudeCli::new()),
        ProviderId::Codex => Box::new(CodexCli::new()),
        ProviderId::Agy => Box::new(AgyCli::new()),
        ProviderId::Gemini => Box::new(GeminiCli::new()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// Found, version verified tool-free: enabled by default.
    Verified,
    /// Found, but tool-free behavior not verified for this version: disabled by default.
    Experimental { reason: String },
    /// Not usable at all (not found, or only found inside the project).
    Unavailable { reason: String },
}

/// One row of the Settings provider table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderStatus {
    pub provider: ProviderId,
    /// Resolved absolute path (shown in Settings).
    pub binary: Option<PathBuf>,
    pub probe: Option<ProbeResult>,
    pub availability: Availability,
}

impl ProviderStatus {
    pub fn is_found(&self) -> bool {
        self.binary.is_some()
    }

    pub fn enabled_by_default(&self) -> bool {
        self.availability == Availability::Verified
    }

    /// Usable for a call: verified, or experimental and the developer opted in.
    pub fn is_usable(&self, experimental_opt_in: bool) -> bool {
        match self.availability {
            Availability::Verified => true,
            Availability::Experimental { .. } => experimental_opt_in,
            Availability::Unavailable { .. } => false,
        }
    }

    pub fn auth(&self) -> AuthStatus {
        self.probe
            .as_ref()
            .map_or(AuthStatus::Unknown, |p| p.authenticated)
    }
}

/// Resolve and probe one adapter (blocking; spawns `--version` and a login-status command,
/// never sends repo data).
pub fn provider_status(
    cli: &dyn AiCli,
    ctx: &DiscoveryContext,
    opts: &RunOptions,
) -> ProviderStatus {
    let provider = cli.id();
    let binary = match cli.resolve_binary(ctx) {
        Ok(b) => b,
        Err(e) => {
            return ProviderStatus {
                provider,
                binary: None,
                probe: None,
                availability: Availability::Unavailable {
                    reason: e.to_string(),
                },
            };
        }
    };
    let probe = cli.probe(&binary, opts);
    let availability = if probe.tool_free_verified {
        Availability::Verified
    } else {
        Availability::Experimental {
            reason: match probe.version {
                Some(v) => format!(
                    "{} {v} has not passed the tool-free verification \
                     (docs/ai-adapter-verification.md); experimental, disabled by default",
                    provider.id()
                ),
                None => format!(
                    "could not detect the {} version; experimental, disabled by default",
                    provider.id()
                ),
            },
        }
    };
    ProviderStatus {
        provider,
        binary: Some(binary),
        probe: Some(probe),
        availability,
    }
}

/// Status of all four providers, in preference order (claude, codex, agy, gemini).
///
/// Each probe runs its own CLI (often a slow-starting program) and nothing else, so the
/// four run side by side.
pub fn available_providers(ctx: &DiscoveryContext, opts: &RunOptions) -> Vec<ProviderStatus> {
    std::thread::scope(|scope| {
        let probes: Vec<_> = ProviderId::ALL
            .into_iter()
            .map(|p| scope.spawn(move || provider_status(adapter_for(p).as_ref(), ctx, opts)))
            .collect();
        probes
            .into_iter()
            .map(|probe| {
                probe
                    .join()
                    .unwrap_or_else(|e| std::panic::resume_unwind(e))
            })
            .collect()
    })
}

/// KTD12's initial default: the first VERIFIED provider in preference order.
pub fn default_provider(statuses: &[ProviderStatus]) -> Option<ProviderId> {
    statuses
        .iter()
        .find(|s| s.availability == Availability::Verified)
        .map(|s| s.provider)
}

/// The provider a call would use: `preferred` if usable, else the first usable in order.
/// `opted_in` lists experimental providers the developer explicitly enabled.
pub fn active_provider(
    statuses: &[ProviderStatus],
    preferred: Option<ProviderId>,
    opted_in: &[ProviderId],
) -> Option<ProviderId> {
    let usable = |s: &ProviderStatus| s.is_usable(opted_in.contains(&s.provider));
    preferred
        .and_then(|p| statuses.iter().find(|s| s.provider == p && usable(s)))
        .or_else(|| statuses.iter().find(|s| usable(s)))
        .map(|s| s.provider)
}

/// Enabled state of the AI menu entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiMenuState {
    pub active: Option<ProviderId>,
    pub enabled: bool,
    /// Why the entries are disabled (or a login hint when enabled but logged out).
    pub explanation: Option<String>,
}

pub const NONE_FOUND_EXPLANATION: &str = "No supported AI CLI was found. Install `claude`, `codex` or `agy` \
     (or the legacy `gemini`) and run it once in a terminal to log in.";

pub fn ai_menu_state(
    statuses: &[ProviderStatus],
    preferred: Option<ProviderId>,
    opted_in: &[ProviderId],
) -> AiMenuState {
    if let Some(active) = active_provider(statuses, preferred, opted_in) {
        let logged_out = statuses
            .iter()
            .any(|s| s.provider == active && s.auth() == AuthStatus::LoggedOut);
        return AiMenuState {
            active: Some(active),
            enabled: true,
            explanation: logged_out.then(|| crate::error::login_hint(active)),
        };
    }
    let found: Vec<&str> = statuses
        .iter()
        .filter(|s| s.is_found())
        .map(|s| s.provider.id())
        .collect();
    let explanation = if found.is_empty() {
        NONE_FOUND_EXPLANATION.to_owned()
    } else {
        format!(
            "Found {}, but no installed version has passed the tool-free verification. \
             Enable an experimental provider in Settings to use it.",
            found.join(", ")
        )
    };
    AiMenuState {
        active: None,
        enabled: false,
        explanation: Some(explanation),
    }
}
