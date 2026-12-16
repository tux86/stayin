//! What every entry point needs: the providers and the settings.

use std::sync::Arc;

use jiff::Timestamp;

use crate::core::keeper::Keeper;
use crate::core::provider::Provider;
use crate::core::settings::{Settings, SettingsStore};
use crate::providers;

/// Set to run against built-in sample data, fully offline.
pub const DEMO_VARIABLE: &str = "STAYIN_DEMO";

pub fn demo_mode() -> bool {
    std::env::var_os(DEMO_VARIABLE).is_some_and(|value| !value.is_empty())
}

pub struct App {
    pub keeper: Keeper,
    pub store: SettingsStore,
    /// The demo's throwaway directory, removed when the app is dropped.
    _demo_dir: Option<tempfile::TempDir>,
}

impl App {
    pub fn new(providers: Vec<Arc<dyn Provider>>, store: SettingsStore) -> Self {
        Self {
            keeper: Keeper::new(providers),
            store,
            _demo_dir: None,
        }
    }

    /// The real thing: every provider, pointed at this machine. In demo mode,
    /// a sample world in a throwaway directory instead — nothing real is read
    /// or written, settings included.
    pub fn from_env() -> std::io::Result<Self> {
        if !demo_mode() {
            return Ok(Self::new(providers::all(), SettingsStore::from_env()));
        }
        // A fresh directory with a random name, created exclusively and
        // readable by its owner only. A predictable path under a shared temp
        // directory could be planted by someone else before stayin writes to it.
        let demo_dir = tempfile::Builder::new().prefix("stayin-demo-").tempdir()?;
        let provider =
            providers::aws::demo::provider(&demo_dir.path().join("aws"), Timestamp::now())?;
        let store = SettingsStore::new(demo_dir.path().join("config.toml"), None);
        store.save(&Settings {
            keep: providers::aws::demo::KEPT.map(String::from).to_vec(),
            ..Settings::default()
        })?;
        let mut app = Self::new(vec![Arc::new(provider)], store);
        app._demo_dir = Some(demo_dir);
        Ok(app)
    }
}
