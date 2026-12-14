//! Flag-backed local preferences (KTD5). Running `build` is the deliberate
//! act that trusts the folder; a repo image override is trusted only when
//! it equals `--allow-image` exactly. Placeholder values come from
//! `SCHEMAHOUSE_VALUE_<name>` environment variables and are never printed.

use std::collections::BTreeMap;

use sh_project::{LocalPrefs, ProjectKey};

/// The prefix of the environment variables that hold placeholder values.
pub const VALUE_PREFIX: &str = "SCHEMAHOUSE_VALUE_";

#[derive(Debug, Clone, Default)]
pub struct CliPrefs {
    allow_image: Option<String>,
    values: BTreeMap<String, String>,
}

impl CliPrefs {
    pub fn new(allow_image: Option<String>, values: BTreeMap<String, String>) -> Self {
        CliPrefs {
            allow_image,
            values,
        }
    }

    /// Placeholder values from `vars` (`SCHEMAHOUSE_VALUE_<name>=<value>`).
    pub fn values_from(
        vars: impl IntoIterator<Item = (String, String)>,
    ) -> BTreeMap<String, String> {
        vars.into_iter()
            .filter_map(|(k, v)| {
                let name = k.strip_prefix(VALUE_PREFIX)?;
                (!name.is_empty()).then(|| (name.to_string(), v))
            })
            .collect()
    }
}

impl LocalPrefs for CliPrefs {
    fn is_folder_trusted(&self, _: &ProjectKey) -> bool {
        true
    }

    fn is_image_trusted(&self, _: &ProjectKey, image: &str) -> bool {
        self.allow_image.as_deref() == Some(image)
    }

    fn auto_run(&self, _: &ProjectKey) -> bool {
        false
    }

    fn env_value(&self, _: &ProjectKey, name: &str) -> Option<String> {
        self.values.get(name).cloned()
    }

    fn env_values(&self, _: &ProjectKey) -> BTreeMap<String, String> {
        self.values.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> ProjectKey {
        ProjectKey {
            folder: "f".into(),
            repo: "r".into(),
        }
    }

    #[test]
    fn only_the_exact_allowed_image_is_trusted() {
        let prefs = CliPrefs::new(Some("someone/custom-postgres".into()), BTreeMap::new());
        assert!(prefs.is_folder_trusted(&key()));
        assert!(prefs.is_image_trusted(&key(), "someone/custom-postgres"));
        assert!(!prefs.is_image_trusted(&key(), "someone/custom-postgres:latest"));
        assert!(!CliPrefs::default().is_image_trusted(&key(), "someone/custom-postgres"));
    }

    #[test]
    fn values_come_from_prefixed_variables_only() {
        let values = CliPrefs::values_from([
            ("SCHEMAHOUSE_VALUE_app_prefix".to_string(), "x_".to_string()),
            ("SCHEMAHOUSE_VALUE_".to_string(), "empty name".to_string()),
            (
                "DATABASE_URL".to_string(),
                "postgres://u:p@h/db".to_string(),
            ),
        ]);
        assert_eq!(values.len(), 1);
        let prefs = CliPrefs::new(None, values);
        assert_eq!(prefs.env_value(&key(), "app_prefix").as_deref(), Some("x_"));
        assert_eq!(prefs.env_value(&key(), "DATABASE_URL"), None);
    }
}
