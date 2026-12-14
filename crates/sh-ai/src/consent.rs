//! Consent model (pure data; the app persists it in preferences).
//!
//! Consent is per provider × project × feature: the two features send different fields
//! (DDL export includes comments, arrangement does not), so consenting to one never covers
//! the other. A record also stores the field list it was granted for; if a future version
//! sends more fields, [`ConsentRecord::covers`] turns false and the dialog is shown again.

use serde::{Deserialize, Serialize};

use crate::cli::ProviderId;

/// The AI features that send data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiFeature {
    Arrange,
    DdlExport,
}

impl AiFeature {
    pub const fn label(self) -> &'static str {
        match self {
            AiFeature::Arrange => "AI arrange",
            AiFeature::DdlExport => "AI DDL export",
        }
    }
}

/// The developer's free-text extra instructions (R19, KTD7). Listed for both features
/// whether or not the box is filled, so consent covers the field, not each text; adding it
/// made every earlier consent lapse once.
pub const EXTRA_INSTRUCTIONS_FIELD: &str =
    "your extra instructions (free text, up to 1000 characters)";

/// Fields sent by the arrangement call (AE7 wording).
pub const ARRANGE_FIELDS: &[&str] = &[
    "table names",
    "schema names",
    "foreign-key pairs",
    EXTRA_INSTRUCTIONS_FIELD,
];

/// Fields sent by the DDL-export call.
pub const DDL_EXPORT_FIELDS: &[&str] = &[
    "the schema's generated DDL (tables, columns, types, defaults, constraints, indexes, views, and comments)",
    "source dialect",
    "target dialect",
    EXTRA_INSTRUCTIONS_FIELD,
];

/// Exactly what `feature` sends, for the consent dialog.
pub const fn fields_for(feature: AiFeature) -> &'static [&'static str] {
    match feature {
        AiFeature::Arrange => ARRANGE_FIELDS,
        AiFeature::DdlExport => DDL_EXPORT_FIELDS,
    }
}

/// A granted consent, as stored in preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsentRecord {
    pub provider: ProviderId,
    /// Chosen by the app (e.g. the canonical project root path).
    pub project_key: String,
    pub feature: AiFeature,
    /// The field list shown when consent was granted.
    pub fields: Vec<String>,
    /// Unix seconds, if the app records it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_at_unix: Option<u64>,
}

impl ConsentRecord {
    /// A record for the fields the current version sends.
    pub fn grant(
        provider: ProviderId,
        project_key: impl Into<String>,
        feature: AiFeature,
        granted_at_unix: Option<u64>,
    ) -> Self {
        ConsentRecord {
            provider,
            project_key: project_key.into(),
            feature,
            fields: fields_for(feature)
                .iter()
                .map(|f| (*f).to_owned())
                .collect(),
            granted_at_unix,
        }
    }

    /// True if this record covers sending `feature`'s current fields to `provider` for
    /// `project_key`.
    pub fn covers(&self, provider: ProviderId, project_key: &str, feature: AiFeature) -> bool {
        self.provider == provider
            && self.project_key == project_key
            && self.feature == feature
            && fields_for(feature)
                .iter()
                .all(|f| self.fields.iter().any(|g| g == f))
    }
}

/// True if any record covers the call.
pub fn has_consent(
    records: &[ConsentRecord],
    provider: ProviderId,
    project_key: &str,
    feature: AiFeature,
) -> bool {
    records
        .iter()
        .any(|r| r.covers(provider, project_key, feature))
}

/// Everything the consent dialog shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentRequest {
    pub provider: ProviderId,
    pub feature: AiFeature,
    pub fields: &'static [&'static str],
    /// Optional "show payload" text (see [`payload_preview`]).
    pub preview: String,
}

impl ConsentRequest {
    /// `prompt` is the exact stdin text (`ArrangementPayload::prompt()` /
    /// `DdlExportPayload::prompt()`). Build it from the same payload value that is then
    /// passed to `arrange` / `export_ddl`: the fence nonce is fixed per payload, so the
    /// preview equals the bytes sent, but a newly built payload has a new nonce.
    pub fn new(provider: ProviderId, feature: AiFeature, prompt: &str) -> Self {
        ConsentRequest {
            provider,
            feature,
            fields: fields_for(feature),
            preview: payload_preview(prompt, PREVIEW_MAX_CHARS),
        }
    }

    /// One-line heading, e.g. "AI arrange will send the following to claude (Claude Code):".
    pub fn heading(&self) -> String {
        format!(
            "{} will send the following to {} ({}):",
            self.feature.label(),
            self.provider.id(),
            self.provider.display_name()
        )
    }
}

/// Default preview cap, in characters.
pub const PREVIEW_MAX_CHARS: usize = 200_000;

/// The exact text that will be sent, truncated to `max_chars` with a trailing note.
pub fn payload_preview(prompt: &str, max_chars: usize) -> String {
    let total = prompt.chars().count();
    if total <= max_chars {
        return prompt.to_owned();
    }
    let mut out: String = prompt.chars().take(max_chars).collect();
    out.push_str(&format!(
        "\n… ({} more characters not shown; they are sent too)",
        total - max_chars
    ));
    out
}
