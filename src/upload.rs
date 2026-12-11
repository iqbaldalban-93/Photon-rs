use crate::config::Config;
use crate::fingerprint::FileFingerprint;
use crate::history::{HistoryStore, UploadRecord};
use crate::metadata;
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadProgress {
    pub phase: String,
    pub message: String,
    pub bytes_uploaded: u64,
    pub bytes_total: u64,
    pub attempt: u32,
}

pub type ProgressCallback = Arc<dyn Fn(UploadProgress) + Send + Sync>;

#[async_trait]
pub trait UploadApi: Send + Sync {
    async fn find_remote_media_by_hash(&self, sha1: &[u8]) -> Result<Option<String>>;
    async fn get_upload_token(&self, sha1_base64: &str, file_size: i64) -> Result<String>;
    async fn upload_file(
        &self,
        path: &Path,
        upload_token: &str,
        progress: Option<ProgressCallback>,
    ) -> Result<Vec<u8>>;
    async fn commit_upload(
        &self,
        finalize_token: &[u8],
        file_name: &str,
        sha1: &[u8],
        upload_timestamp: i64,
    ) -> Result<String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadOutcome {
    pub media_key: String,
    pub already_in_library: bool,
    pub uploaded: bool,
}

pub struct UploadPipeline {
    api: Arc<dyn UploadApi>,
    history: Arc<HistoryStore>,
}

impl UploadPipeline {
    pub fn new(api: Arc<dyn UploadApi>, history: Arc<HistoryStore>) -> Self {
        Self { api, history }
    }

    pub async fn upload(
        &self,
        path: &Path,
        account: &str,
        config: &Config,
        always_deduplicate: bool,
        cancellation: &CancellationToken,
        progress: Option<ProgressCallback>,
    ) -> Result<UploadOutcome> {
        ensure_not_cancelled(cancellation)?;
        if account.trim().is_empty() {
            bail!("an account must be selected before uploading");
        }

        emit(
            &progress,
            "hashing",
            "Calculating file fingerprint",
            0,
            0,
            0,
        );
        let (identity_path, identity_size, identity_mtime) = FileFingerprint::identity(path)?;
        let mut cached_record = self.history.lookup(
            account,
            &identity_path.to_string_lossy(),
            identity_size,
            identity_mtime,
        )?;
        let mut fingerprint = {
            let cached_sha1 = cached_record.as_ref().map(|record| record.sha1.as_slice());
            FileFingerprint::calculate_with_cached_sha1(path, cached_sha1)?
        };
        // If the file changed between the cache lookup and fingerprint creation,
        // discard both cached values and hash the current contents instead.
        if fingerprint.canonical_path != identity_path
            || fingerprint.size != identity_size
            || fingerprint.mtime != identity_mtime
        {
            cached_record = None;
            fingerprint = FileFingerprint::calculate(path)?;
        }
        if !fingerprint.still_matches(path)? {
            bail!("file changed while it was being fingerprinted; scan it again");
        }
        let file_size = u64::try_from(fingerprint.size).context("negative file size")?;
        let should_deduplicate = always_deduplicate || !config.force_upload;

        if should_deduplicate {
            if let Some(record) = cached_record.as_ref()
                && !record.media_key.is_empty()
                && !config.delete_from_host
            {
                emit(
                    &progress,
                    "completed",
                    "Already in upload history",
                    0,
                    file_size,
                    0,
                );
                return Ok(UploadOutcome {
                    media_key: record.media_key.clone(),
                    already_in_library: true,
                    uploaded: false,
                });
            }

            ensure_not_cancelled(cancellation)?;
            emit(
                &progress,
                "checking",
                "Checking Google Photos for an existing copy",
                0,
                file_size,
                0,
            );
            let remote = tokio::select! {
                _ = cancellation.cancelled() => bail!("upload cancelled"),
                result = self.api.find_remote_media_by_hash(&fingerprint.sha1) => match result {
                    Ok(remote) => remote,
                    Err(error) => {
                        emit(
                            &progress,
                            "checking",
                            &format!("Hash check warning: {error}; continuing with upload"),
                            0,
                            file_size,
                            0,
                        );
                        None
                    }
                },
            };
            if let Some(media_key) = remote.filter(|key| !key.is_empty()) {
                self.record(&fingerprint, account, &media_key, false)?;
                self.delete_local_if_requested(path, config)?;
                return Ok(UploadOutcome {
                    media_key,
                    already_in_library: true,
                    uploaded: false,
                });
            }
        }

        ensure_not_cancelled(cancellation)?;
        if !fingerprint.still_matches(path)? {
            bail!("file changed while it was being fingerprinted; scan it again");
        }

        let sha1_base64 = fingerprint.sha1_base64();
        let upload_token = tokio::select! {
            _ = cancellation.cancelled() => bail!("upload cancelled"),
            result = self.api.get_upload_token(&sha1_base64, fingerprint.size) => result?,
        };
        if upload_token.is_empty() {
            bail!("upload API returned an empty upload token");
        }

        emit(
            &progress,
            "uploading",
            "Uploading media bytes",
            0,
            fingerprint.size as u64,
            1,
        );
        let finalize_token = tokio::select! {
            _ = cancellation.cancelled() => bail!("upload cancelled"),
            result = self.api.upload_file(path, &upload_token, progress.clone()) => result?,
        };
        if finalize_token.is_empty() {
            bail!("upload API returned an empty finalize token");
        }

        ensure_not_cancelled(cancellation)?;
        emit(&progress, "finalizing", "Committing upload", 0, 0, 0);
        let file_name = path
            .file_name()
            .context("upload path has no filename")?
            .to_string_lossy();
        let upload_timestamp = metadata::resolve_upload_timestamp(path, fingerprint.mtime, config);
        let media_key = tokio::select! {
            _ = cancellation.cancelled() => bail!("upload cancelled"),
            result = self.api.commit_upload(
                &finalize_token,
                &file_name,
                &fingerprint.sha1,
                upload_timestamp,
            ) => result?,
        };
        if media_key.is_empty() {
            bail!("upload commit did not return a media key");
        }

        self.record(&fingerprint, account, &media_key, true)?;
        self.delete_local_if_requested(path, config)?;
        emit(
            &progress,
            "completed",
            "Upload complete",
            fingerprint.size as u64,
            fingerprint.size as u64,
            1,
        );

        Ok(UploadOutcome {
            media_key,
            already_in_library: false,
            uploaded: true,
        })
    }

    fn record(
        &self,
        fingerprint: &FileFingerprint,
        account: &str,
        media_key: &str,
        fresh: bool,
    ) -> Result<()> {
        let uploaded_at = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("system clock predates Unix epoch")?
                .as_secs(),
        )
        .context("upload timestamp is out of range")?;
        self.history.record(
            &UploadRecord {
                account: account.to_owned(),
                path: fingerprint.canonical_path.to_string_lossy().into_owned(),
                size: fingerprint.size,
                mtime: fingerprint.mtime,
                sha1: fingerprint.sha1.clone(),
                media_key: media_key.to_owned(),
                uploaded_at,
            },
            fresh,
        )
    }

    fn delete_local_if_requested(&self, path: &Path, config: &Config) -> Result<()> {
        if config.delete_from_host {
            trash::delete(path).with_context(|| {
                format!(
                    "uploaded media is in the library but moving the local copy to trash failed for {}",
                    path.display()
                )
            })?;
        }
        Ok(())
    }
}

fn ensure_not_cancelled(cancellation: &CancellationToken) -> Result<()> {
    if cancellation.is_cancelled() {
        bail!("upload cancelled");
    }
    Ok(())
}

fn emit(
    callback: &Option<ProgressCallback>,
    phase: &str,
    message: &str,
    bytes_uploaded: u64,
    bytes_total: u64,
    attempt: u32,
) {
    if let Some(callback) = callback {
        callback(UploadProgress {
            phase: phase.to_owned(),
            message: message.to_owned(),
            bytes_uploaded,
            bytes_total,
            attempt,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeApi {
        calls: Mutex<Vec<&'static str>>,
        remote_key: Mutex<Option<String>>,
        fail_commit: bool,
        fail_remote: bool,
        block_upload: bool,
    }

    #[async_trait]
    impl UploadApi for FakeApi {
        async fn find_remote_media_by_hash(&self, _sha1: &[u8]) -> Result<Option<String>> {
            self.calls.lock().unwrap().push("check");
            if self.fail_remote {
                bail!("simulated remote lookup failure");
            }
            Ok(self.remote_key.lock().unwrap().clone())
        }

        async fn get_upload_token(&self, _sha1_base64: &str, _file_size: i64) -> Result<String> {
            self.calls.lock().unwrap().push("token");
            Ok("upload-token".into())
        }

        async fn upload_file(
            &self,
            _path: &Path,
            _upload_token: &str,
            _progress: Option<ProgressCallback>,
        ) -> Result<Vec<u8>> {
            self.calls.lock().unwrap().push("upload");
            if self.block_upload {
                std::future::pending::<()>().await;
            }
            Ok(b"finalize-token".to_vec())
        }

        async fn commit_upload(
            &self,
            _finalize_token: &[u8],
            _file_name: &str,
            _sha1: &[u8],
            _upload_timestamp: i64,
        ) -> Result<String> {
            self.calls.lock().unwrap().push("commit");
            if self.fail_commit {
                bail!("simulated commit failure");
            }
            Ok("new-media-key".into())
        }
    }

    fn setup() -> (tempfile::TempDir, std::path::PathBuf, Arc<HistoryStore>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, b"test image bytes").unwrap();
        let history = Arc::new(HistoryStore::open(&dir.path().join("history.db")).unwrap());
        (dir, path, history)
    }

    #[tokio::test]
    async fn uploads_commits_then_records_history() {
        let (_dir, path, history) = setup();
        let api = Arc::new(FakeApi::default());
        let pipeline = UploadPipeline::new(api.clone(), history.clone());
        let result = pipeline
            .upload(
                &path,
                "one@example.com",
                &Config::default(),
                false,
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();

        assert!(result.uploaded);
        assert_eq!(result.media_key, "new-media-key");
        assert_eq!(history.count().unwrap(), 1);
        assert_eq!(
            api.calls.lock().unwrap().as_slice(),
            ["check", "token", "upload", "commit"]
        );
    }

    #[tokio::test]
    async fn history_hit_skips_network_when_local_delete_is_disabled() {
        let (_dir, path, history) = setup();
        let fingerprint = FileFingerprint::calculate(&path).unwrap();
        history
            .record(
                &UploadRecord {
                    account: "one@example.com".into(),
                    path: fingerprint.canonical_path.to_string_lossy().into_owned(),
                    size: fingerprint.size,
                    mtime: fingerprint.mtime,
                    sha1: fingerprint.sha1,
                    media_key: "saved-media-key".into(),
                    uploaded_at: 1_700_000_000,
                },
                true,
            )
            .unwrap();
        let api = Arc::new(FakeApi::default());
        let pipeline = UploadPipeline::new(api.clone(), history);
        let result = pipeline
            .upload(
                &path,
                "one@example.com",
                &Config::default(),
                false,
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();

        assert!(result.already_in_library);
        assert!(!result.uploaded);
        assert!(api.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn remote_duplicate_is_recorded_without_uploading_bytes() {
        let (_dir, path, history) = setup();
        let api = Arc::new(FakeApi::default());
        *api.remote_key.lock().unwrap() = Some("remote-media-key".into());
        let pipeline = UploadPipeline::new(api.clone(), history.clone());
        let result = pipeline
            .upload(
                &path,
                "one@example.com",
                &Config::default(),
                false,
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();

        assert!(result.already_in_library);
        assert_eq!(result.media_key, "remote-media-key");
        assert_eq!(api.calls.lock().unwrap().as_slice(), ["check"]);
        assert_eq!(history.count().unwrap(), 1);
    }

    #[tokio::test]
    async fn failed_commit_does_not_write_upload_history() {
        let (_dir, path, history) = setup();
        let api = Arc::new(FakeApi {
            fail_commit: true,
            ..FakeApi::default()
        });
        let pipeline = UploadPipeline::new(api, history.clone());
        assert!(
            pipeline
                .upload(
                    &path,
                    "one@example.com",
                    &Config::default(),
                    false,
                    &CancellationToken::new(),
                    None,
                )
                .await
                .is_err()
        );
        assert_eq!(history.count().unwrap(), 0);
    }

    #[tokio::test]
    async fn remote_lookup_failure_warns_and_continues_with_upload() {
        let (_dir, path, history) = setup();
        let api = Arc::new(FakeApi {
            fail_remote: true,
            ..FakeApi::default()
        });
        let pipeline = UploadPipeline::new(api.clone(), history.clone());
        let result = pipeline
            .upload(
                &path,
                "one@example.com",
                &Config::default(),
                false,
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();

        assert!(result.uploaded);
        assert_eq!(history.count().unwrap(), 1);
        assert_eq!(
            api.calls.lock().unwrap().as_slice(),
            ["check", "token", "upload", "commit"]
        );
    }

    #[tokio::test]
    async fn deletes_local_file_only_after_successful_commit() {
        let (_dir, path, history) = setup();
        let api = Arc::new(FakeApi::default());
        let pipeline = UploadPipeline::new(api, history.clone());
        let config = Config {
            delete_from_host: true,
            ..Config::default()
        };
        let result = pipeline
            .upload(
                &path,
                "one@example.com",
                &config,
                false,
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();

        assert!(result.uploaded);
        assert!(!path.exists());
        assert_eq!(history.count().unwrap(), 1);
    }

    #[tokio::test]
    async fn cancellation_before_start_does_not_contact_api() {
        let (_dir, path, history) = setup();
        let api = Arc::new(FakeApi::default());
        let pipeline = UploadPipeline::new(api.clone(), history);
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        assert!(
            pipeline
                .upload(
                    &path,
                    "one@example.com",
                    &Config::default(),
                    false,
                    &cancellation,
                    None,
                )
                .await
                .is_err()
        );
        assert!(api.calls.lock().unwrap().is_empty());
    }
    #[tokio::test]
    async fn cancellation_interrupts_an_active_media_upload() {
        let (_dir, path, history) = setup();
        let api = Arc::new(FakeApi {
            block_upload: true,
            ..FakeApi::default()
        });
        let pipeline = Arc::new(UploadPipeline::new(api.clone(), history));
        let cancellation = CancellationToken::new();
        let task_cancellation = cancellation.clone();
        let task = {
            let path = path.clone();
            tokio::spawn(async move {
                pipeline
                    .upload(
                        &path,
                        "one@example.com",
                        &Config::default(),
                        false,
                        &task_cancellation,
                        None,
                    )
                    .await
            })
        };

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if api.calls.lock().unwrap().contains(&"upload") {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("upload request should start");

        cancellation.cancel();
        let result = task.await.unwrap();
        assert!(result.is_err());
        assert_eq!(
            api.calls.lock().unwrap().as_slice(),
            ["check", "token", "upload"]
        );
    }
}
