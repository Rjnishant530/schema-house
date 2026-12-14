//! Local trust decisions (R10, KTD17): which folders may run migrations,
//! which repo-provided image overrides were confirmed, per-project
//! "Always run" and throwaway values for environment placeholders.
//!
//! None of this is ever written into the repo. The app persists
//! [`TrustPrefs`] in its own preferences (eframe storage); the library only
//! reads it through [`LocalPrefs`].

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sh_engine::{ImageTrust, TrustStore};

/// Identity of an opened project in local preferences.
///
/// `folder` is the canonical opened migrations folder (folder trust,
/// auto-run, env values); `repo` is the canonical repo root, or the folder
/// itself without a repo (image trust is per repo, as in `sh_engine`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProjectKey {
    pub folder: String,
    pub repo: String,
}

/// Read access to the developer's local trust decisions.
pub trait LocalPrefs {
    /// "Run migrations from this folder?" was confirmed for `key.folder`.
    fn is_folder_trusted(&self, key: &ProjectKey) -> bool;
    /// The image override `image` was confirmed for `key.repo`.
    fn is_image_trusted(&self, key: &ProjectKey, image: &str) -> bool;
    /// "Always run for this project" is on. Only meaningful for a trusted
    /// folder: [`TrustPrefs`] never reports it for an untrusted one.
    fn auto_run(&self, key: &ProjectKey) -> bool;
    /// A throwaway value for an environment placeholder `name`.
    fn env_value(&self, key: &ProjectKey, name: &str) -> Option<String>;
    /// Every throwaway placeholder value stored for `key.folder` (KTD7,
    /// A7: keyed per migrations folder).
    fn env_values(&self, key: &ProjectKey) -> BTreeMap<String, String>;
}

/// Why a preference change was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    /// AE8: "Always run" needs the folder to be trusted first.
    #[error("trust this folder before choosing \"Always run\"")]
    FolderNotTrusted,
}

/// Serializable local preferences for trust. Never stored in the repo.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrustPrefs {
    /// Canonical folders whose migrations may run.
    pub trusted_folders: BTreeSet<String>,
    /// Confirmed image overrides, keyed by (repo, image reference).
    pub images: ImageTrust,
    /// Folders with "Always run for this project".
    pub auto_run: BTreeSet<String>,
    /// Throwaway placeholder values per folder (name -> value).
    pub env_values: BTreeMap<String, BTreeMap<String, String>>,
}

impl TrustPrefs {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records "Run migrations from this folder?" = yes.
    pub fn trust_folder(&mut self, key: &ProjectKey) {
        self.trusted_folders.insert(key.folder.clone());
    }

    /// Forgets folder trust (and with it "Always run").
    pub fn revoke_folder(&mut self, key: &ProjectKey) {
        self.trusted_folders.remove(&key.folder);
        self.auto_run.remove(&key.folder);
    }

    /// Records the developer's confirmation of a repo-provided image.
    pub fn trust_image(&mut self, key: &ProjectKey, image: &str) {
        self.images.trust(&key.repo, image);
    }

    pub fn revoke_image(&mut self, key: &ProjectKey, image: &str) {
        self.images.revoke(&key.repo, image);
    }

    /// Turns "Always run for this project" on or off. Turning it on is
    /// refused until the folder is trusted (AE8).
    pub fn set_auto_run(&mut self, key: &ProjectKey, on: bool) -> Result<(), TrustError> {
        if !on {
            self.auto_run.remove(&key.folder);
            return Ok(());
        }
        if !self.trusted_folders.contains(&key.folder) {
            return Err(TrustError::FolderNotTrusted);
        }
        self.auto_run.insert(key.folder.clone());
        Ok(())
    }

    /// Stores a throwaway value for an environment placeholder.
    pub fn set_env_value(&mut self, key: &ProjectKey, name: &str, value: &str) {
        self.env_values
            .entry(key.folder.clone())
            .or_default()
            .insert(name.to_string(), value.to_string());
    }

    pub fn clear_env_values(&mut self, key: &ProjectKey) {
        self.env_values.remove(&key.folder);
    }
}

impl LocalPrefs for TrustPrefs {
    fn is_folder_trusted(&self, key: &ProjectKey) -> bool {
        self.trusted_folders.contains(&key.folder)
    }

    fn is_image_trusted(&self, key: &ProjectKey, image: &str) -> bool {
        self.images.is_trusted(&key.repo, image)
    }

    fn auto_run(&self, key: &ProjectKey) -> bool {
        self.is_folder_trusted(key) && self.auto_run.contains(&key.folder)
    }

    fn env_value(&self, key: &ProjectKey, name: &str) -> Option<String> {
        self.env_values.get(&key.folder)?.get(name).cloned()
    }

    fn env_values(&self, key: &ProjectKey) -> BTreeMap<String, String> {
        self.env_values
            .get(&key.folder)
            .cloned()
            .unwrap_or_default()
    }
}

impl TrustStore for TrustPrefs {
    fn is_trusted(&self, repo_id: &str, image: &str) -> bool {
        self.images.is_trusted(repo_id, image)
    }
}

/// Adapts [`LocalPrefs`] to `sh_engine`'s [`TrustStore`] for one project.
pub(crate) struct PrefsTrust<'a> {
    pub prefs: &'a dyn LocalPrefs,
    pub key: &'a ProjectKey,
}

impl TrustStore for PrefsTrust<'_> {
    fn is_trusted(&self, _repo_id: &str, image: &str) -> bool {
        self.prefs.is_image_trusted(self.key, image)
    }
}
