//! Where the AWS shared config files live.
//!
//! Carried as a value rather than read from the environment at each use, so
//! every module that touches disk can be pointed at a sandbox in tests.

use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct AwsPaths {
    pub config: PathBuf,
    pub credentials: PathBuf,
    pub sso_cache: PathBuf,
}

impl AwsPaths {
    /// The locations the AWS CLI itself would use, honouring its overrides.
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default();
        let mut paths = Self::under(home.join(".aws"));
        if let Some(path) = std::env::var_os("AWS_CONFIG_FILE").filter(|v| !v.is_empty()) {
            paths.config = PathBuf::from(path);
        }
        if let Some(path) =
            std::env::var_os("AWS_SHARED_CREDENTIALS_FILE").filter(|v| !v.is_empty())
        {
            paths.credentials = PathBuf::from(path);
        }
        paths
    }

    /// Everything under one directory — `~/.aws`, or a sandbox.
    pub fn under(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            config: dir.join("config"),
            credentials: dir.join("credentials"),
            sso_cache: dir.join("sso").join("cache"),
        }
    }
}
