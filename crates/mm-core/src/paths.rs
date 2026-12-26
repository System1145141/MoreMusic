//! On-disk locations. Everything lives under `%APPDATA%\\MoreMusic` on Windows.

use std::path::{Path, PathBuf};

/// Directory name (and product id) used everywhere.
pub const APP_ID: &str = "MoreMusic";

/// Root of the per-user data directory.
pub fn app_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("MOREMUSIC_HOME")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join(APP_ID);
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("moremusic");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config").join("moremusic");
    }
    PathBuf::from(".").join(".moremusic")
}

/// Resolved layout of every file MoreMusic owns.
#[derive(Debug, Clone)]
pub struct AppPaths {
    root: PathBuf,
}

impl Default for AppPaths {
    fn default() -> Self {
        Self::discover()
    }
}

impl AppPaths {
    /// Use the platform default root.
    pub fn discover() -> Self {
        Self { root: app_root() }
    }

    /// Use an explicit root (tests, `--config-dir`).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `config.toml`.
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    /// SQLite database.
    pub fn db_file(&self) -> PathBuf {
        self.root.join("library.db")
    }

    /// EQ settings (plugin-compatible JSON).
    pub fn eq_file(&self) -> PathBuf {
        self.root.join("eq.json")
    }

    /// Custom EQ presets (plugin-compatible JSON array).
    pub fn custom_presets_file(&self) -> PathBuf {
        self.root.join("eq-presets.json")
    }

    /// Sealed concept-version account (DPAPI-protected when available).
    pub fn account_file(&self) -> PathBuf {
        self.root.join("account.json")
    }

    /// Multi-account credential store (version 2, per-account sealed blobs).
    pub fn accounts_file(&self) -> PathBuf {
        self.root.join("accounts.json")
    }

    /// Stable device identity (GUID/MID/MAC/dev) used by the login endpoints.
    pub fn device_file(&self) -> PathBuf {
        self.root.join("device.json")
    }

    /// Player session (queue + position) for `--no-restore`-aware resume.
    pub fn session_file(&self) -> PathBuf {
        self.root.join("session.json")
    }

    /// Cached cover art.
    pub fn covers_dir(&self) -> PathBuf {
        self.root.join("covers")
    }

    /// Log directory.
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Scratch/cache directory (downloaded lyrics, spectrum captures).
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// Directory for exported backups.
    pub fn backup_dir(&self) -> PathBuf {
        self.root.join("backups")
    }

    /// Create every directory this app needs.
    pub fn ensure(&self) -> std::io::Result<()> {
        for dir in [
            self.root.clone(),
            self.covers_dir(),
            self.logs_dir(),
            self.cache_dir(),
            self.backup_dir(),
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_root_is_stable() {
        let p = AppPaths::at("C:/tmp/mm");
        assert!(p.config_file().ends_with("config.toml"));
        assert!(p.db_file().ends_with("library.db"));
        assert!(p.covers_dir().ends_with("covers"));
        assert!(p.account_file().ends_with("account.json"));
        assert!(p.device_file().ends_with("device.json"));
    }
}
