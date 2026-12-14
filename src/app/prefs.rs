//! Local preferences (KTD9, KTD12, KTD17): stored in eframe storage in the
//! per-user data directory, never in the project folder.
//!
//! Everything lives under one storage key, [`PREFS_KEY`], as a RON value
//! (eframe's `set_value`). Missing or unreadable values fall back to
//! defaults field by field (`#[serde(default)]`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use sh_ai::{ConsentRecord, ProviderId};
use sh_project::TrustPrefs;

pub use super::theme::ColorTheme;

/// The eframe storage key holding [`Prefs`].
pub const PREFS_KEY: &str = "schemahouse.prefs.v1";

/// How many recent projects are remembered.
pub const MAX_RECENT: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePref {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePref {
    pub fn label(self) -> &'static str {
        match self {
            ThemePref::System => "System",
            ThemePref::Light => "Light",
            ThemePref::Dark => "Dark",
        }
    }

    /// The theme toggle cycles System → Light → Dark → System.
    pub fn next(self) -> Self {
        match self {
            ThemePref::System => ThemePref::Light,
            ThemePref::Light => ThemePref::Dark,
            ThemePref::Dark => ThemePref::System,
        }
    }

    pub fn to_egui(self) -> eframe::egui::ThemePreference {
        match self {
            ThemePref::System => eframe::egui::ThemePreference::System,
            ThemePref::Light => eframe::egui::ThemePreference::Light,
            ThemePref::Dark => eframe::egui::ThemePreference::Dark,
        }
    }
}

/// The renderer used at the next launch (KTD1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RendererPref {
    #[default]
    Wgpu,
    Glow,
}

impl RendererPref {
    pub fn label(self) -> &'static str {
        match self {
            RendererPref::Wgpu => "wgpu (default)",
            RendererPref::Glow => "OpenGL (glow)",
        }
    }
}

/// What the mouse wheel does on the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollBehavior {
    #[default]
    Pan,
    Zoom,
}

/// AI preferences (KTD12). Consents are per provider and project.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiPrefs {
    /// The developer's chosen provider (`None` = first verified one).
    pub default_provider: Option<ProviderId>,
    /// Providers the developer enabled although they are experimental.
    pub experimental_opt_in: Vec<ProviderId>,
    /// Consent records (exact field lists, see `sh_ai::ConsentRecord`).
    pub consents: Vec<ConsentRecord>,
    /// Last resolved absolute CLI paths, by provider id (shown in Settings).
    pub resolved_paths: std::collections::BTreeMap<String, PathBuf>,
}

impl AiPrefs {
    /// Turns the experimental opt-in for `provider` on or off (listed at
    /// most once; turning it on moves it to the end).
    pub fn set_experimental_opt_in(&mut self, provider: ProviderId, on: bool) {
        self.experimental_opt_in.retain(|x| *x != provider);
        if on {
            self.experimental_opt_in.push(provider);
        }
    }
}

/// Every local preference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Light, dark or follow the OS. Unknown values load as the default.
    #[serde(deserialize_with = "lenient_theme")]
    pub theme: ThemePref,
    /// The colour theme (R1). Unknown values load as Blueprint (R3).
    #[serde(deserialize_with = "lenient_color_theme")]
    pub color_theme: ColorTheme,
    pub renderer: RendererPref,
    pub scroll: ScrollBehavior,
    pub minimap: bool,
    /// Snap dragged tables to a 20-unit grid.
    pub snap_to_grid: bool,
    /// Draw finding markers on table headers (schema-lint R9). Per user,
    /// never committed.
    pub finding_markers: bool,
    pub sidebar_open: bool,
    /// Most recent first; folders or pasted-SQL documents.
    pub recent_projects: Vec<PathBuf>,
    /// Trusted folders and images, per-project auto-run, env values.
    pub trust: TrustPrefs,
    pub ai: AiPrefs,
    /// Allow `tcp://`/`ssh://` Docker endpoints (KTD4 opt-in).
    pub docker_allow_remote: bool,
    /// The developer accepted the SQL Server container EULA.
    pub accept_mssql_eula: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            theme: ThemePref::System,
            color_theme: ColorTheme::Blueprint,
            renderer: RendererPref::Wgpu,
            scroll: ScrollBehavior::Pan,
            minimap: true,
            snap_to_grid: false,
            finding_markers: true,
            sidebar_open: true,
            recent_projects: Vec::new(),
            trust: TrustPrefs::default(),
            ai: AiPrefs::default(),
            docker_allow_remote: false,
            accept_mssql_eula: false,
        }
    }
}

impl Prefs {
    /// Loads from eframe storage (defaults when absent or unreadable).
    pub fn load(storage: &dyn eframe::Storage) -> Prefs {
        eframe::get_value(storage, PREFS_KEY).unwrap_or_default()
    }

    /// Writes into eframe storage (eframe flushes it to disk).
    pub fn save(&self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, PREFS_KEY, self);
    }

    /// Moves `path` to the front of the recent list.
    pub fn add_recent(&mut self, path: &Path) {
        let path = display_path(path);
        self.recent_projects.retain(|p| p != &path);
        self.recent_projects.insert(0, path);
        self.recent_projects.truncate(MAX_RECENT);
    }

    pub fn remove_recent(&mut self, path: &Path) {
        self.recent_projects.retain(|p| p != path);
    }
}

/// What a stored enum value can be: a known variant or anything else, so
/// one value written by a newer build does not fail the whole [`Prefs`] (R3).
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ThemePrefRepr {
    System,
    Light,
    Dark,
    #[serde(other)]
    Unknown,
}

fn lenient_theme<'de, D: Deserializer<'de>>(d: D) -> Result<ThemePref, D::Error> {
    Ok(match ThemePrefRepr::deserialize(d)? {
        ThemePrefRepr::System | ThemePrefRepr::Unknown => ThemePref::System,
        ThemePrefRepr::Light => ThemePref::Light,
        ThemePrefRepr::Dark => ThemePref::Dark,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ColorThemeRepr {
    Blueprint,
    Graphite,
    Copper,
    #[serde(other)]
    Unknown,
}

fn lenient_color_theme<'de, D: Deserializer<'de>>(d: D) -> Result<ColorTheme, D::Error> {
    Ok(match ColorThemeRepr::deserialize(d)? {
        ColorThemeRepr::Blueprint | ColorThemeRepr::Unknown => ColorTheme::Blueprint,
        ColorThemeRepr::Graphite => ColorTheme::Graphite,
        ColorThemeRepr::Copper => ColorTheme::Copper,
    })
}

/// Settings `main` needs before eframe (and its storage) starts: a tiny
/// `key=value` file in the per-user data directory, mirrored from [`Prefs`]
/// whenever they are saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LaunchSettings {
    pub renderer: RendererPref,
    pub docker_allow_remote: bool,
}

/// File name of [`LaunchSettings`] inside the data directory.
pub const LAUNCH_FILE: &str = "launch.cfg";

impl LaunchSettings {
    pub fn from_prefs(p: &Prefs) -> Self {
        LaunchSettings {
            renderer: p.renderer,
            docker_allow_remote: p.docker_allow_remote,
        }
    }

    /// Reads `dir/launch.cfg`; defaults for anything missing or unknown.
    pub fn read(dir: &Path) -> Self {
        let mut s = LaunchSettings::default();
        let Ok(text) = std::fs::read_to_string(dir.join(LAUNCH_FILE)) else {
            return s;
        };
        for line in text.lines() {
            match line.trim().split_once('=') {
                Some(("renderer", "glow")) => s.renderer = RendererPref::Glow,
                Some(("renderer", "wgpu")) => s.renderer = RendererPref::Wgpu,
                Some(("docker_allow_remote", v)) => s.docker_allow_remote = v == "true",
                _ => {}
            }
        }
        s
    }

    pub fn to_text(self) -> String {
        format!(
            "renderer={}\ndocker_allow_remote={}\n",
            match self.renderer {
                RendererPref::Wgpu => "wgpu",
                RendererPref::Glow => "glow",
            },
            self.docker_allow_remote
        )
    }

    /// Writes `dir/launch.cfg` (skipped when unchanged).
    pub fn write(self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        sh_model::write_atomic(&dir.join(LAUNCH_FILE), self.to_text().as_bytes()).map(|_| ())
    }
}

/// Strips Windows' `\\?\` verbatim prefix for display and storage.
pub fn display_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// An in-memory `eframe::Storage` (tests and headless runs).
#[derive(Debug, Default, Clone)]
pub struct MemoryStorage {
    pub values: HashMap<String, String>,
}

impl eframe::Storage for MemoryStorage {
    fn get_string(&self, key: &str) -> Option<String> {
        self.values.get(key).cloned()
    }

    fn set_string(&mut self, key: &str, value: String) {
        self.values.insert(key.to_owned(), value);
    }

    fn remove_string(&mut self, key: &str) {
        self.values.remove(key);
    }

    fn flush(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_recent_dedup() {
        let mut p = Prefs {
            theme: ThemePref::Dark,
            renderer: RendererPref::Glow,
            ..Prefs::default()
        };
        p.add_recent(Path::new("a"));
        p.add_recent(Path::new("b"));
        p.add_recent(Path::new("a"));
        assert_eq!(
            p.recent_projects,
            vec![PathBuf::from("a"), PathBuf::from("b")]
        );
        let mut s = MemoryStorage::default();
        p.save(&mut s);
        assert_eq!(Prefs::load(&s), p);
    }

    #[test]
    fn garbage_falls_back_to_defaults() {
        let mut s = MemoryStorage::default();
        eframe::Storage::set_string(&mut s, PREFS_KEY, "not ron (".into());
        assert_eq!(Prefs::load(&s), Prefs::default());
    }

    /// Prefs with a trusted folder, a consent and a recent project, saved
    /// with `color_theme` set to `theme`; returns the stored RON text.
    fn saved_with(theme: ColorTheme) -> (Prefs, String) {
        let mut p = Prefs {
            color_theme: theme,
            ..Prefs::default()
        };
        p.trust.trusted_folders.insert("C:/work/proj".into());
        p.ai.consents.push(ConsentRecord::grant(
            ProviderId::Claude,
            "C:/work/proj",
            sh_ai::AiFeature::Arrange,
            Some(1),
        ));
        p.add_recent(Path::new("C:/work/proj"));
        let mut s = MemoryStorage::default();
        p.save(&mut s);
        let text = eframe::Storage::get_string(&s, PREFS_KEY).unwrap();
        (p, text)
    }

    fn load_text(text: String) -> Prefs {
        let mut s = MemoryStorage::default();
        eframe::Storage::set_string(&mut s, PREFS_KEY, text);
        Prefs::load(&s)
    }

    #[test]
    fn color_theme_round_trips() {
        let (p, text) = saved_with(ColorTheme::Copper);
        assert!(text.contains("color_theme:copper"), "{text}");
        assert_eq!(load_text(text), p);
    }

    #[test]
    fn unknown_color_theme_falls_back_and_keeps_the_rest() {
        let (p, text) = saved_with(ColorTheme::Graphite);
        let text = text.replace("color_theme:graphite", "color_theme:sepia");
        assert!(text.contains("color_theme:sepia"));
        let loaded = load_text(text);
        assert_eq!(loaded.color_theme, ColorTheme::Blueprint);
        assert_eq!(loaded.trust, p.trust);
        assert_eq!(loaded.ai.consents, p.ai.consents);
        assert_eq!(loaded.recent_projects, p.recent_projects);
    }

    #[test]
    fn missing_color_theme_loads_as_blueprint() {
        let (p, text) = saved_with(ColorTheme::Copper);
        let text = text.replace("color_theme:copper,", "");
        assert!(!text.contains("color_theme"));
        let loaded = load_text(text);
        assert_eq!(loaded.color_theme, ColorTheme::Blueprint);
        assert_eq!(loaded.trust, p.trust);
    }

    #[test]
    fn unknown_light_dark_mode_falls_back_and_keeps_the_rest() {
        let (p, text) = saved_with(ColorTheme::Copper);
        assert!(text.contains("theme:system"), "{text}");
        let loaded = load_text(text.replace("theme:system", "theme:sepia"));
        assert_eq!(loaded.theme, ThemePref::System);
        assert_eq!(loaded.color_theme, ColorTheme::Copper);
        assert_eq!(loaded.ai.consents, p.ai.consents);
    }

    #[test]
    fn launch_settings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(LaunchSettings::read(dir.path()), LaunchSettings::default());
        let s = LaunchSettings {
            renderer: RendererPref::Glow,
            docker_allow_remote: true,
        };
        s.write(dir.path()).unwrap();
        assert_eq!(LaunchSettings::read(dir.path()), s);
    }

    #[test]
    fn verbatim_prefix_is_stripped() {
        assert_eq!(
            display_path(Path::new(r"\\?\C:\x\y")),
            PathBuf::from(r"C:\x\y")
        );
    }
}
