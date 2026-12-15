//! Settings that persist between runs: which sessions to keep alive, and how.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Bounds for the refresh lead. Role credentials commonly live an hour, so a
/// lead beyond that would mark every session permanently due.
pub const LEAD_MINUTES_MIN: u32 = 1;
pub const LEAD_MINUTES_MAX: u32 = 45;
const LEAD_MINUTES_DEFAULT: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Sessions kept alive automatically, as `provider:name`.
    pub keep: Vec<String>,
    /// Send a desktop notification when a kept session needs a login.
    pub notifications: bool,
    /// Renew credentials this many minutes before they expire.
    pub lead_minutes: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            keep: Vec::new(),
            notifications: true,
            lead_minutes: LEAD_MINUTES_DEFAULT,
        }
    }
}

impl Settings {
    /// Whatever was read, made valid: a hand-edited file cannot put the
    /// scheduler into a tight loop or list a session twice.
    fn normalized(mut self) -> Self {
        self.lead_minutes = self.lead_minutes.clamp(LEAD_MINUTES_MIN, LEAD_MINUTES_MAX);
        let mut seen = std::collections::HashSet::new();
        self.keep
            .retain(|key| !key.is_empty() && seen.insert(key.clone()));
        self
    }

    pub fn keeps(&self, key: &str) -> bool {
        self.keep.iter().any(|kept| kept == key)
    }

    /// Returns whether the session is kept after the call.
    pub fn toggle_keep(&mut self, key: &str) -> bool {
        let kept = !self.keeps(key);
        self.set_keep(key, kept);
        kept
    }

    pub fn set_keep(&mut self, key: &str, keep: bool) {
        self.keep.retain(|kept| kept != key);
        if keep {
            self.keep.push(key.to_string());
        }
    }

    pub fn adjust_lead(&mut self, delta: i64) {
        let next = i64::from(self.lead_minutes) + delta;
        self.lead_minutes =
            next.clamp(i64::from(LEAD_MINUTES_MIN), i64::from(LEAD_MINUTES_MAX)) as u32;
    }
}

/// Where settings live and where to import them from on first run.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    path: PathBuf,
    /// awssesh's settings file, read once when stayin has none of its own.
    legacy: Option<PathBuf>,
}

impl SettingsStore {
    pub fn new(path: PathBuf, legacy: Option<PathBuf>) -> Self {
        Self { path, legacy }
    }

    /// `$XDG_CONFIG_HOME/stayin/config.toml`, falling back to `~/.config`.
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default();
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        Self::new(
            config.join("stayin").join("config.toml"),
            Some(home.join(".aws").join("credentials-manager.json")),
        )
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Never fails: an unreadable or malformed file is the defaults, so a typo
    /// in a config file cannot lock anyone out of their sessions.
    pub fn load(&self) -> Settings {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => toml::from_str::<Settings>(&text)
                .unwrap_or_default()
                .normalized(),
            Err(_) => self
                .legacy
                .as_deref()
                .and_then(import_awssesh)
                .unwrap_or_default(),
        }
    }

    pub fn save(&self, settings: &Settings) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(&settings.clone().normalized())
            .map_err(std::io::Error::other)?;
        std::fs::write(&self.path, text)
    }
}

/// awssesh kept its settings as JSON beside the AWS config. Its "favourite
/// profiles" are what stayin calls kept sessions.
fn import_awssesh(path: &Path) -> Option<Settings> {
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let defaults = Settings::default();
    Some(
        Settings {
            keep: json
                .get("favoriteProfiles")
                .and_then(|v| v.as_array())
                .map(|names| {
                    names
                        .iter()
                        .filter_map(|n| n.as_str())
                        .map(|n| format!("aws:{n}"))
                        .collect()
                })
                .unwrap_or_default(),
            notifications: json
                .get("notifications")
                .and_then(|v| v.as_bool())
                .unwrap_or(defaults.notifications),
            lead_minutes: json
                .get("refreshLeadMinutes")
                .and_then(|v| v.as_f64())
                .map(|n| n.round().clamp(0.0, 1000.0) as u32)
                .unwrap_or(defaults.lead_minutes),
        }
        .normalized(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(dir: &Path) -> SettingsStore {
        SettingsStore::new(
            dir.join("stayin").join("config.toml"),
            Some(dir.join("credentials-manager.json")),
        )
    }

    #[test]
    fn a_fresh_machine_gets_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(store(dir.path()).load(), Settings::default());
    }

    #[test]
    fn settings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let mut settings = Settings::default();
        assert!(settings.toggle_keep("aws:prod"));
        settings.notifications = false;
        settings.adjust_lead(5);
        store.save(&settings).unwrap();
        assert_eq!(store.load(), settings);
        assert_eq!(store.load().lead_minutes, 10);
    }

    #[test]
    fn a_hand_edited_file_is_made_valid() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        std::fs::write(
            store.path(),
            "keep = [\"aws:a\", \"aws:a\", \"\"]\nlead_minutes = 500\n",
        )
        .unwrap();
        let loaded = store.load();
        assert_eq!(loaded.keep, ["aws:a"]);
        assert_eq!(loaded.lead_minutes, LEAD_MINUTES_MAX);
        assert!(loaded.notifications);

        std::fs::write(store.path(), "this is = = not toml").unwrap();
        assert_eq!(store.load(), Settings::default());
    }

    #[test]
    fn awssesh_settings_are_imported_until_stayin_has_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        std::fs::write(
            dir.path().join("credentials-manager.json"),
            r#"{"notifications": false, "refreshLeadMinutes": 10, "favoriteProfiles": ["prod", "dev", 7]}"#,
        )
        .unwrap();
        let imported = store.load();
        assert_eq!(imported.keep, ["aws:prod", "aws:dev"]);
        assert!(!imported.notifications);
        assert_eq!(imported.lead_minutes, 10);

        store.save(&Settings::default()).unwrap();
        assert_eq!(store.load(), Settings::default());
    }

    #[test]
    fn keeping_toggles_and_the_lead_stays_in_bounds() {
        let mut settings = Settings::default();
        assert!(settings.toggle_keep("aws:a"));
        assert!(!settings.toggle_keep("aws:a"));
        assert!(settings.keep.is_empty());
        settings.adjust_lead(-100);
        assert_eq!(settings.lead_minutes, LEAD_MINUTES_MIN);
        settings.adjust_lead(1000);
        assert_eq!(settings.lead_minutes, LEAD_MINUTES_MAX);
    }
}
