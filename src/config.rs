use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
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

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SavedAlbum {
    pub account: String,
    pub name: String,
    pub key: String,
}

impl Config {
    /// Replace stored account secrets with the redacted account summary used by the Go app.
    pub fn redact_credentials(&mut self) {
        self.credentials = self
            .credentials
            .iter()
            .filter_map(|credential| {
                let values: std::collections::HashMap<String, String> =
                    url::form_urlencoded::parse(credential.as_bytes())
                        .map(|(key, value)| (key.into_owned(), value.into_owned()))
                        .collect();
                let email = values.get("Email")?;
                let mut redacted = url::form_urlencoded::Serializer::new(String::new());
                redacted.append_pair("Email", email);
                for key in [
                    "token_binding_alias",
                    "assertion_jwt",
                    "check_tb_upgrade_eligible",
                ] {
                    if values.get(key).is_some_and(|value| !value.is_empty()) {
                        redacted.append_pair(key, "1");
                    }
                }
                Some(redacted.finish())
            })
            .collect();
    }

    /// Return account emails without exposing stored credential secrets.
    pub fn account_emails(&self) -> Vec<String> {
        self.credentials
            .iter()
            .filter_map(|credential| {
                url::form_urlencoded::parse(credential.as_bytes())
                    .find(|(key, _)| key == "Email")
                    .map(|(_, value)| value.into_owned())
            })
            .collect()
    }

    /// Select a configured account by email, matching case-insensitively.
    pub fn select_account(&mut self, email: &str) -> Result<()> {
        let email = email.trim();
        if email.is_empty() {
            anyhow::bail!("account email cannot be empty");
        }
        let selected = self
            .account_emails()
            .into_iter()
            .find(|account| account.eq_ignore_ascii_case(email))
            .with_context(|| format!("no stored credentials found for account {email}"))?;
        self.selected = selected;
        Ok(())
    }

    /// Return the serialized credential matching the selected account email.
    pub fn selected_credential(&self) -> Option<&str> {
        self.credentials.iter().find_map(|credential| {
            let email = url::form_urlencoded::parse(credential.as_bytes())
                .find(|(key, _)| key == "Email")
                .map(|(_, value)| value.into_owned())?;
            email
                .eq_ignore_ascii_case(&self.selected)
                .then_some(credential.as_str())
        })
    }

    /// Clamp persisted concurrency and network-port settings to supported ranges.
    pub fn validate(&mut self) {
        self.upload_threads = self.upload_threads.clamp(1, MAX_UPLOAD_THREADS);
        self.sync_threads = self.sync_threads.clamp(1, MAX_SYNC_THREADS);
        if self.library_web_port == 0 {
            self.library_web_port = Config::default().library_web_port;
        }
    }
}

const PORTABLE_DATA_DIR: &str = "data";
const PORTABLE_DATA_FILES: &[&str] = &[
    "history.db",
    "history.db-wal",
    "history.db-shm",
    "library-web.config",
    "resume_batch.json",
    "library-data",
];

fn migrate_portable_data(executable_dir: &Path) -> Result<()> {
    let data_dir = executable_dir.join(PORTABLE_DATA_DIR);
    let portable_config = data_dir.join("Photon.config");
    let portable_toml = data_dir.join("Photon.toml");
    let old_config = executable_dir.join("Photon.config");

    if !portable_config.exists() && !portable_toml.exists() && old_config.exists() {
        fs::create_dir_all(&data_dir).with_context(|| {
            format!(
                "failed to create portable data directory {}",
                data_dir.display()
            )
        })?;
        migrate_if_missing(&old_config, &portable_config)?;
        if portable_config.exists() {
            for name in PORTABLE_DATA_FILES {
                migrate_if_missing(&executable_dir.join(name), &data_dir.join(name))?;
            }
        }
    }
    Ok(())
}

pub fn config_path() -> Result<PathBuf> {
    if let Some(path) = portable_config_path_from_executable()? {
        return Ok(path);
    }
    let dirs = directories::ProjectDirs::from("com", "DalBan", "Photon")
        .context("could not determine the user config directory")?;
    migrate_legacy_config_dir(dirs.config_dir())?;
    Ok(dirs.config_dir().join("Photon.toml"))
}

fn migrate_legacy_config_dir(config_dir: &Path) -> Result<()> {
    let Some(parent) = config_dir.parent() else {
        return Ok(());
    };
    let legacy_dir = parent.join("gotohp");
    if legacy_dir.exists() {
        if !config_dir.exists() {
            fs::rename(&legacy_dir, config_dir).with_context(|| {
                format!(
                    "failed to migrate legacy config directory {} to {}",
                    legacy_dir.display(),
                    config_dir.display()
                )
            })?;
        } else {
            for entry in fs::read_dir(&legacy_dir).with_context(|| {
                format!(
                    "failed to read legacy config directory {}",
                    legacy_dir.display()
                )
            })? {
                let entry = entry?;
                migrate_if_missing(&entry.path(), &config_dir.join(entry.file_name()))?;
            }
            let _ = fs::remove_dir(&legacy_dir);
        }
    }
    migrate_if_missing(
        &config_dir.join("gotohp.config"),
        &config_dir.join("Photon.config"),
    )?;
    Ok(())
}

fn portable_config_path_from_executable() -> Result<Option<PathBuf>> {
    let Ok(executable) = std::env::current_exe() else {
        return Ok(None);
    };
    let Some(executable_dir) = executable.parent() else {
        return Ok(None);
    };
    migrate_if_missing(
        &executable_dir.join("gotohp.config"),
        &executable_dir.join("Photon.config"),
    )?;
    migrate_portable_data(executable_dir)?;
    let data_dir = executable_dir.join(PORTABLE_DATA_DIR);
    if data_dir.join("Photon.config").exists() || data_dir.join("Photon.toml").exists() {
        Ok(Some(data_dir.join("Photon.toml")))
    } else {
        Ok(None)
    }
}

fn migrate_if_missing(source: &Path, destination: &Path) -> Result<()> {
    if !source.exists() || destination.exists() {
        return Ok(());
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("failed to create migration directory {}", parent.display())
        })?;
    }
    match fs::rename(source, destination) {
        Ok(()) => Ok(()),
        Err(_) if destination.exists() => Ok(()),
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to migrate {} to {}",
                source.display(),
                destination.display()
            )
        }),
    }
}

pub fn load(path: &Path) -> Result<Config> {
    if !path.exists() {
        let legacy_path = path.with_file_name("Photon.config");
        if !legacy_path.exists() {
            return Ok(Config::default());
        }
        let input = fs::read_to_string(&legacy_path)
            .with_context(|| format!("failed to read legacy config {}", legacy_path.display()))?;
        let mut config: Config = serde_yaml::from_str(&input)
            .with_context(|| format!("invalid legacy config {}", legacy_path.display()))?;
        config.validate();
        save(path, &config)?;
        return Ok(config);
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
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .with_context(|| format!("failed to open temporary config {}", temporary.display()))?;
    file.write_all(contents.as_bytes())
        .with_context(|| format!("failed to write temporary config {}", temporary.display()))?;
    file.sync_all()
        .with_context(|| format!("failed to sync temporary config {}", temporary.display()))?;
    drop(file);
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
    fn migrates_legacy_config_file_even_without_legacy_directory() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("Photon");
        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("gotohp.config"), "recursive: true\n").unwrap();
        migrate_legacy_config_dir(&current).unwrap();
        assert!(current.join("Photon.config").exists());
        assert!(!current.join("gotohp.config").exists());
    }

    #[test]
    fn migrates_legacy_config_directory_and_preserves_existing_destination_files() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("gotohp");
        let current = dir.path().join("Photon");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("gotohp.config"), "recursive: true\n").unwrap();
        fs::write(old.join("history.db"), b"old history").unwrap();
        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("history.db"), b"current history").unwrap();
        migrate_legacy_config_dir(&current).unwrap();
        assert!(current.join("Photon.config").exists());
        assert_eq!(
            fs::read(current.join("history.db")).unwrap(),
            b"current history"
        );
        assert_eq!(fs::read(old.join("history.db")).unwrap(), b"old history");
    }

    #[test]
    fn migrates_portable_go_data_files_without_overwriting_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let executable_dir = dir.path().join("app");
        let data_dir = executable_dir.join("data");
        fs::create_dir_all(&executable_dir).unwrap();
        fs::write(executable_dir.join("Photon.config"), "recursive: true\\n").unwrap();
        fs::write(executable_dir.join("history.db"), b"legacy history").unwrap();
        fs::write(executable_dir.join("resume_batch.json"), b"legacy resume").unwrap();
        fs::create_dir_all(executable_dir.join("library-data")).unwrap();
        fs::write(executable_dir.join("library-data/index.db"), b"index").unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("history.db"), b"newer history").unwrap();

        migrate_portable_data(&executable_dir).unwrap();

        assert!(data_dir.join("Photon.config").exists());
        assert_eq!(
            fs::read(data_dir.join("history.db")).unwrap(),
            b"newer history"
        );
        assert_eq!(
            fs::read(data_dir.join("resume_batch.json")).unwrap(),
            b"legacy resume"
        );
        assert!(data_dir.join("library-data/index.db").exists());
        assert!(!executable_dir.join("Photon.config").exists());
        assert!(!executable_dir.join("resume_batch.json").exists());
    }

    #[test]
    fn does_not_migrate_portable_files_without_legacy_config() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("history.db"), b"history").unwrap();
        migrate_portable_data(dir.path()).unwrap();
        assert!(dir.path().join("history.db").exists());
        assert!(!dir.path().join("data").exists());
    }

    #[test]
    fn redaction_never_exposes_account_tokens() {
        let mut config = Config {
            credentials: vec![
                "Email=user%40example.com&Token=very-secret&androidId=device-secret&app=photos&token_binding_alias=private-alias".into(),
            ],
            ..Config::default()
        };
        config.redact_credentials();
        assert_eq!(
            config.credentials,
            vec!["Email=user%40example.com&token_binding_alias=1"]
        );
        assert!(!config.credentials[0].contains("very-secret"));
        assert!(!config.credentials[0].contains("device-secret"));
    }

    #[cfg(unix)]
    #[test]
    fn config_file_is_written_with_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Photon.toml");
        save(&path, &Config::default()).unwrap();
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn account_listing_never_exposes_credential_tokens() {
        let config = Config {
            credentials: vec![
                "Email=one%40example.com&Token=secret-one".into(),
                "Email=two%40example.com&Token=secret-two".into(),
            ],
            ..Config::default()
        };
        assert_eq!(
            config.account_emails(),
            vec!["one@example.com", "two@example.com"]
        );
    }

    #[test]
    fn selecting_account_is_case_insensitive_and_rejects_unknown_emails() {
        let mut config = Config {
            credentials: vec![
                "Email=one%40example.com&Token=secret-one".into(),
                "Email=two%40example.com&Token=secret-two".into(),
            ],
            ..Config::default()
        };
        config.select_account("TWO@example.com").unwrap();
        assert_eq!(config.selected, "two@example.com");
        assert!(config.select_account("missing@example.com").is_err());
        assert_eq!(config.selected, "two@example.com");
    }

    #[test]
    fn selected_credential_matches_email_case_insensitively() {
        let config = Config {
            selected: "USER@example.com".into(),
            credentials: vec![
                "Email=other%40example.com&Token=one".into(),
                "Email=user%40example.com&Token=two".into(),
            ],
            ..Config::default()
        };
        assert_eq!(
            config.selected_credential(),
            Some("Email=user%40example.com&Token=two")
        );
    }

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
        let config = Config {
            selected: "person@example.com".into(),
            recursive: true,
            ..Config::default()
        };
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
    fn migrates_legacy_go_yaml_config_without_deleting_source() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("Photon.config");
        let current = dir.path().join("Photon.toml");
        fs::write(
            &legacy,
            "recursive: true\nupload_threads: 7\nnotify_on_complete: false\n",
        )
        .unwrap();

        let config = load(&current).unwrap();
        assert!(config.recursive);
        assert_eq!(config.upload_threads, 7);
        assert!(!config.notify_on_complete);
        assert!(legacy.exists());
        assert!(current.exists());
        assert_eq!(load(&current).unwrap(), config);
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
