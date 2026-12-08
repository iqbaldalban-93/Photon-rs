use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const MAX_UPLOAD_THREADS: u8 = 32;
const MAX_SYNC_THREADS: u8 = 8;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub credentials: Vec<String>,
    pub selected: String,
    pub proxy: String,
    pub use_quota: bool,
    pub saver: bool,
    pub recursive: bool,
    pub force_upload: bool,
    pub upload_threads: u8,
    pub delete_from_host: bool,
    pub disable_unsupported_files_filter: bool,
    pub set_date_from_filename: bool,
    pub exclude_pattern: String,
    pub close_to_tray: bool,
    pub notify_on_complete: bool,
    pub auto_retry_failed: bool,
    pub use_exif_date: bool,
    pub watched_folders: Vec<WatchedFolder>,
    pub saved_albums: Vec<SavedAlbum>,
    pub sync_source: String,
    pub sync_targets: Vec<String>,
    pub sync_threads: u8,
    pub library_web_enabled: bool,
    pub library_web_port: u16,
    pub library_web_lan: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            credentials: Vec::new(),
            selected: String::new(),
            proxy: String::new(),
            use_quota: false,
            saver: false,
            recursive: false,
            force_upload: false,
            upload_threads: 3,
            delete_from_host: false,
            disable_unsupported_files_filter: false,
            set_date_from_filename: false,
            exclude_pattern: String::new(),
            close_to_tray: false,
            notify_on_complete: true,
            auto_retry_failed: true,
            use_exif_date: true,
            watched_folders: Vec::new(),
            saved_albums: Vec::new(),
            sync_source: String::new(),
            sync_targets: Vec::new(),
            sync_threads: 2,
            library_web_enabled: false,
            library_web_port: 8080,
            library_web_lan: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WatchedFolder {
    pub path: String,
    pub album: String,
    pub enabled: bool,
}

impl Default for WatchedFolder {
    fn default() -> Self {
        Self {
            path: String::new(),
            album: String::new(),
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SavedAlbum {
    pub account: String,
    pub name: String,
    pub key: String,
}

e anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const MAX_UPLOAD_THREADS: u8 = 32;
const MAX_SYNC_THREADS: u8 = 8;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub credentials: Vec<String>,
    pub selected: String,
    pub proxy: String,
    pub use_quota: bool,
    pub saver: bool,
    pub recursive: bool,
    pub force_upload: bool,
    pub upload_threads: u8,
    pub delete_from_host: bool,
    pub disable_unsupported_files_filter: bool,
    pub set_date_from_filename: bool,
    pub exclude_pattern: String,
    pub close_to_tray: bool,
    pub notify_on_complete: bool,
    pub auto_retry_failed: bool,
    pub use_exif_date: bool,
    pub watched_folders: Vec<WatchedFolder>,
    pub saved_albums: Vec<SavedAlbum>,
    pub sync_source: String,
    pub sync_targets: Vec<String>,
    pub sync_threads: u8,
    pub library_web_enabled: bool,
    pub library_web_port: u16,
    pub library_web_lan: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            credentials: Vec::new(),
            selected: String::new(),
            proxy: String::new(),
            use_quota: false,
            saver: false,
            recursive: false,
            force_upload: false,
            upload_threads: 3,
            delete_from_host: false,
            disable_unsupported_files_filter: false,
            set_date_from_filename: false,
            exclude_pattern: String::new(),
            close_to_tray: false,
            notify_on_complete: true,
            auto_retry_failed: true,
            use_exif_date: true,
            watched_folders: Vec::new(),
            saved_albums: Vec::new(),
            sync_source: String::new(),
            sync_targets: Vec::new(),
            sync_threads: 2,
            library_web_enabled: false,
            library_web_port: 8080,
            library_web_lan: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WatchedFolder {
    pub path: String,
    pub album: String,
    pub enabled: bool,
}

impl Default for WatchedFolder {
    fn default() -> Self {
        Self {
            path: String::new(),
            album: String::new(),
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SavedAlbum {
    pub account: String,
    pub name: String,
    pub key: String,
}

impl Default for SavedAlbum {
    fn default() -> Self {
        Self {
            account: String::new(),
            name: String::new(),
            key: String::new(),
        }
    }
}

impl Config {
    /// Clamp persisted concurrency and network-port settings to supported ranges.
    pub fn validate(&mut self) {
        self.upload_threads = self.upload_threads.clamp(1, MAX_UPLOAD_THREADS);
        self.sync_threads = self.sync_threads.clamp(1, MAX_SYNC_THREADS);
        if self.library_web_port == 0 {
            self.library_web_port = Config::default().library_web_port;
        }
    }
}

pub fn config_path() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("com", "DalBan", "Photon")
        .context("could not determine the user config directory")?;
    Ok(dirs.config_dir().join("Photon.toml"))
}

pub fn load(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let input = fs::read_to_string(path)
        .with_context(|| format!("failed to read config {}", path.display()))?;
    let mut config: Config =
        toml::from_str(&input).with_context(|| format!("invalid config {}", path.display()))?;
    config.validate();
    Ok(config)
}

/// Persist configuration with a same-directory temporary file and atomic rename.
pub fn save(path: &Path, config: &Config) -> Result<()> {
    let mut validated = config.clone();
    validated.validate();
    let contents = toml::to_string_pretty(&validated).context("failed to serialize config")?;
    let parent = path
        .parent()
        .context("config path has no parent directory")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create config directory {}", parent.display()))?;
    let file_name = path
        .file_name()
        .context("config path has no filename")?
        .to_string_lossy();
    let temporary = parent.join(format!(".{file_name}.tmp"));
    fs::write(&temporary, contents)
        .with_context(|| format!("failed to write temporary config {}", temporary.display()))?;
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("failed to replace config {}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_photon_upload_settings() {
        let config = Config::default();
        assert_eq!(config.upload_threads, 3);
        assert_eq!(config.sync_threads, 2);
        assert!(config.notify_on_complete);
        assert!(config.auto_retry_failed);
        assert!(config.use_exif_date);
    }

    #[test]
    fn missing_file_returns_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let config = load(&dir.path().join("missing.toml")).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("Photon.toml");
        let mut config = Config::default();
        config.selected = "person@example.com".into();
        config.recursive = true;
        config.watched_folders.push(WatchedFolder {
            path: "/photos".into(),
            album: "Trips".into(),
            enabled: true,
        });
        save(&path, &config).unwrap();
        assert_eq!(load(&path).unwrap(), config);
    }

    #[test]
    fn validation_clamps_unsafe_values() {
        let mut config = Config {
            upload_threads: 255,
            sync_threads: 0,
            library_web_port: 0,
            ..Config::default()
        };
        config.validate();
        assert_eq!(config.upload_threads, MAX_UPLOAD_THREADS);
        assert_eq!(config.sync_threads, 1);
        assert_eq!(config.library_web_port, Config::default().library_web_port);
    }

    #[test]
    fn older_partial_config_uses_defaults_for_new_fields() {
        let config: Config = toml::from_str("recursive = true\nupload_threads = 5\n").unwrap();
        assert!(config.recursive);
        assert_eq!(config.upload_threads, 5);
        assert!(config.use_exif_date);
        assert!(config.notify_on_complete);
    }
}
