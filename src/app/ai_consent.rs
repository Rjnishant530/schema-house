//! AI consent records (R18, R20, AE7, KTD7, KTD12): before the first AI use
//! per provider, project and feature, the Ask AI panel's consent card
//! (`ai_panel::view`) shows exactly which fields are sent, with the exact
//! prompt as a preview. Records are kept in local preferences.

use std::time::{SystemTime, UNIX_EPOCH};

use sh_ai::{AiFeature, ConsentRecord, ProviderId, has_consent};

use super::prefs::Prefs;

/// Whether `prefs` already hold a covering consent.
pub fn is_granted(
    prefs: &Prefs,
    provider: ProviderId,
    project_key: &str,
    feature: AiFeature,
) -> bool {
    has_consent(&prefs.ai.consents, provider, project_key, feature)
}

/// Stores a consent for the fields the current version sends.
pub fn grant(prefs: &mut Prefs, provider: ProviderId, project_key: &str, feature: AiFeature) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs());
    prefs.ai.consents.retain(|r| {
        !(r.provider == provider && r.project_key == project_key && r.feature == feature)
    });
    prefs
        .ai
        .consents
        .push(ConsentRecord::grant(provider, project_key, feature, now));
}
