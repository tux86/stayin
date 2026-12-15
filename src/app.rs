//! What every entry point needs: the providers and the settings.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;

use crate::core::keeper::Keeper;
use crate::core::provider::Provider;
use crate::core::settings::{Settings, SettingsStore};
use crate::providers;

/// Set to run against built-in sample data, fully offline.
pub const DEMO_VARIABLE: &str = "STAYIN_DEMO";

pub fn demo_mode() -> bool {
    std::env::var_os(DEMO_VARIABLE).is_some_and(|value| !value.is_empty())
}

/// The demo's throwaway directory: one per process, so two demos never collide.
fn demo_dir() -> PathBuf {
    std::env::temp_dir().join(format!("stayin-demo-{}", std::process::id()))
}

/// Remove what the demo wrote. A no-op outside demo mode.
pub fn clean_up_demo() {
    if demo_mode() {
        let _ = std::fs::remove_dir_all(demo_dir());
    }
}

pub struct App {
    pub keeper: Keeper,
    pub store: SettingsStore,
}

impl App {
    pub fn new(providers: Vec<Arc<dyn Provider>>, store: SettingsStore) -> Self {
        Self {
            keeper: Keeper::new(providers),
            store,
        }
    }

    /// The real thing: every provider, pointed at this machine. In demo mode,
    /// a sample world in a throwaway directory instead — nothing real is read
    /// or written, settings included.
    pub fn from_env() -> std::io::Result<Self> {
        if !demo_mode() {
            return Ok(Self::new(providers::all(), SettingsStore::from_env()));
        }
        let dir = demo_dir();
        let provider = providers::aws::demo::provider(&dir.join("aws"), Utc::now())?;
        let store = SettingsStore::new(dir.join("config.toml"), None);
        store.save(&Settings {
            keep: providers::aws::demo::KEPT.map(String::from).to_vec(),
            ..Settings::default()
        })?;
        Ok(Self::new(vec![Arc::new(provider)], store))
    }
}
