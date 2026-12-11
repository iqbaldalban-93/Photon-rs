//! Transport-independent account-to-account synchronization engine.
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use futures_util::{stream, StreamExt};
use sha1::{Digest, Sha1};
use std::{collections::HashSet, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}}, time::{SystemTime, UNIX_EPOCH}};
use tokio::{fs, io::AsyncReadExt, sync::{Notify, Semaphore}};
use tokio_util::sync::CancellationToken;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const MAX_FAILURES: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncItem {
    pub media_key: String,
    pub file_name: String,
    pub media_type: String,
    pub timestamp_ms: i64,
    pub size: i64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome { Uploaded, AlreadyExists }
#[derive(Debug, Clone)]
pub struct SyncRecord {
    pub source: String, pub target: String, pub media_key: String, pub file_name: String,
    pub sha1: Vec<u8>, pub target_media_key: String, pub outcome: SyncOutcome, pub completed_at: i64,
}

#[async_trait]
pub trait SyncSource: Send + Sync {
    fn account(&self) -> &str;
    async fn list_items(&self, cancel: CancellationToken) -> Result<Vec<SyncItem>>;
    async fn download(&self, item: &SyncItem, destination: &Path, cancel: CancellationToken) -> Result<String>;
}
#[async_trait]
pub trait SyncTarget: Send + Sync {
    fn account(&self) -> &str;
    async fn find_by_sha1(&self, sha1: &[u8], cancel: CancellationToken) -> Result<Option<String>>;
    async fn upload(&self, file: &Path, name: &str, sha1: &[u8], timestamp: i64, cancel: CancellationToken) -> Result<String>;
}
pub trait SyncHistory: Send + Sync {
    fn is_complete(&self, source: &str, target: &str, media_key: &str) -> Result<bool>;
    fn record(&self, record: &SyncRecord) -> Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncPhase { Idle, Listing, Syncing, Paused, Completed, Cancelled, Failed }
#[derive(Debug, Clone, Default)]
pub struct SyncCounts {
    pub listed: usize, pub total: usize, pub finished: usize, pub copied: usize,
    pub already_exists: usize, pub skipped: usize, pub failed: usize,
}
#[derive(Debug, Clone)]
pub struct SyncFailure { pub media_key: String, pub file_name: String, pub error: String }
#[derive(Debug, Clone)]
pub struct SyncStatus {
    pub phase: SyncPhase, pub source: String, pub targets: Vec<String>,
    pub counts: SyncCounts, pub failures: Vec<SyncFailure>, pub error: Option<String>,
}

#[derive(Default)]
pub struct SyncPause { paused: AtomicBool, changed: Notify }
impl SyncPause {
    pub fn pause(&self) { self.paused.store(true, Ordering::Release); }
    pub fn resume(&self) { self.paused.store(false, Ordering::Release); self.changed.notify_waiters(); }
    pub fn is_paused(&self) -> bool { self.paused.load(Ordering::Acquire) }
    async fn wait(&self, cancel: &CancellationToken) -> Result<()> {
        loop {
            if cancel.is_cancelled() { return Err(anyhow!("synchronization cancelled")); }
            if !self.is_paused() { return Ok(()); }
            let notified = self.changed.notified();
            if !self.is_paused() { continue; }
            tokio::select! { _ = notified => {}, _ = cancel.cancelled() => return Err(anyhow!("synchronization cancelled")) }
        }
    }
}

pub struct SyncConfig {
    pub source: Arc<dyn SyncSource>, pub targets: Vec<Arc<dyn SyncTarget>>,
    pub history: Arc<dyn SyncHistory>, pub temp_dir: PathBuf, pub workers: usize,
}
pub struct AccountSyncEngine {
    config: SyncConfig, pause: Arc<SyncPause>, cancel: CancellationToken,
    status: Arc<Mutex<SyncStatus>>,
}
impl AccountSyncEngine {
    pub fn new(config: SyncConfig) -> Result<Self> {
        if config.targets.is_empty() { return Err(anyhow!("no target accounts configured")); }
        if config.temp_dir.as_os_str().is_empty() { return Err(anyhow!("no temporary directory configured")); }
        let mut seen = HashSet::from([config.source.account().to_lowercase()]);
        for target in &config.targets {
            if !seen.insert(target.account().to_lowercase()) {
                return Err(anyhow!("target account {} is duplicated or is also the source", target.account()));
            }
        }
        let status = SyncStatus {
            phase: SyncPhase::Idle, source: config.source.account().to_owned(),
            targets: config.targets.iter().map(|t| t.account().to_owned()).collect(),
            counts: SyncCounts::default(), failures: Vec::new(), error: None,
        };
        Ok(Self { config, pause: Arc::new(SyncPause::default()), cancel: CancellationToken::new(), status: Arc::new(Mutex::new(status)) })
    }
    pub fn pause(&self) { self.pause.pause(); self.update(|s| s.phase = SyncPhase::Paused); }
    pub fn resume(&self) { self.pause.resume(); self.update(|s| if s.phase == SyncPhase::Paused { s.phase = SyncPhase::Syncing; }); }
    pub fn cancel(&self) { self.cancel.cancel(); self.pause.resume(); }
    pub fn status(&self) -> SyncStatus { self.status.lock().expect("sync status lock poisoned").clone() }
    fn update(&self, f: impl FnOnce(&mut SyncStatus)) { f(&mut self.status.lock().expect("sync status lock poisoned")); }
    fn cancelled(&self) -> bool { self.cancel.is_cancelled() }

    pub async fn run(&self) -> Result<SyncStatus> {
        self.update(|s| s.phase = SyncPhase::Listing);
        let items = match self.config.source.list_items(self.cancel.child_token()).await {
            Ok(items) => items,
            Err(err) => { self.update(|s| { s.phase = SyncPhase::Failed; s.error = Some(err.to_string()); }); return Err(err); }
        };
        let source = self.config.source.account().to_owned();
        let mut pending = Vec::new();
        for item in items {
            self.pause.wait(&self.cancel).await?;
            let mut targets = Vec::new();
            for target in &self.config.targets {
                if !self.config.history.is_complete(&source, target.account(), &item.media_key)? {
                    targets.push(Arc::clone(target));
                }
            }
            self.update(|s| {
                s.counts.listed += 1;
                if targets.is_empty() { s.counts.skipped += 1; } else { s.counts.total += 1; }
            });
            if !targets.is_empty() { pending.push((item, targets)); }
        }
        self.update(|s| s.phase = SyncPhase::Syncing);
        let limit = self.config.workers.clamp(1, 32);
        let semaphore = Arc::new(Semaphore::new(limit));
        let mut jobs = stream::iter(pending.into_iter().map(|(item, targets)| {
            let semaphore = Arc::clone(&semaphore);
            async move {
                let _permit = semaphore.acquire_owned().await.map_err(|e| anyhow!(e))?;
                self.process_item(item, targets).await
            }
        })).buffer_unordered(limit);
        while let Some(result) = jobs.next().await {
            if let Err(err) = result {
                self.update(|s| {
                    s.counts.failed += 1;
                    if s.failures.len() < MAX_FAILURES {
                        s.failures.push(SyncFailure { media_key: String::new(), file_name: String::new(), error: err.to_string() });
                    }
                });
            }
        }
        if self.cancelled() {
            self.update(|s| s.phase = SyncPhase::Cancelled);
            return Err(anyhow!("synchronization cancelled"));
        }
        self.update(|s| {
            if s.counts.failed == 0 { s.phase = SyncPhase::Completed; }
            else { s.phase = SyncPhase::Failed; s.error = Some("one or more media items failed to synchronize".into()); }
        });
        Ok(self.status())
    }

    async fn process_item(&self, item: SyncItem, targets: Vec<Arc<dyn SyncTarget>>) -> Result<()> {
        self.pause.wait(&self.cancel).await?;
        let dir = self.config.temp_dir.join(format!("photon-sync-{}-{}", std::process::id(), TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).await.context("create sync temp directory")?;
        let result = self.process_item_in_dir(&item, targets, &dir).await;
        let _ = fs::remove_dir_all(&dir).await;
        result
    }
    async fn process_item_in_dir(&self, item: &SyncItem, targets: Vec<Arc<dyn SyncTarget>>, dir: &Path) -> Result<()> {
        let path = dir.join(safe_file_name(&item.file_name));
        let downloaded_name = self.config.source.download(item, &path, self.cancel.child_token()).await?;
        let name = if downloaded_name.trim().is_empty() { item.file_name.clone() } else { safe_file_name(&downloaded_name) };
        let mut file = fs::File::open(&path).await?;
        let mut hash = Sha1::new();
        let mut buffer = vec![0_u8; 1024 * 1024];
        loop {
            if self.cancelled() { return Err(anyhow!("synchronization cancelled")); }
            let n = file.read(&mut buffer).await?;
            if n == 0 { break; }
            hash.update(&buffer[..n]);
        }
        let digest = hash.finalize().to_vec();
        let timestamp = if item.timestamp_ms > 0 { item.timestamp_ms / 1000 } else { 0 };
        for target in targets {
            self.pause.wait(&self.cancel).await?;
            let account = target.account().to_owned();
            // A failed remote lookup must not be interpreted as "not found".
            let existing = target.find_by_sha1(&digest, self.cancel.child_token()).await
                .with_context(|| format!("duplicate lookup on {account}"))?;
            let (outcome, target_key) = match existing {
                Some(key) => (SyncOutcome::AlreadyExists, key),
                None => {
                    let key = target.upload(&path, &name, &digest, timestamp, self.cancel.child_token()).await
                        .with_context(|| format!("upload to {account}"))?;
                    (SyncOutcome::Uploaded, key)
                }
            };
            let record = SyncRecord {
                source: self.config.source.account().to_owned(), target: account,
                media_key: item.media_key.clone(), file_name: name.clone(), sha1: digest.clone(),
                target_media_key: target_key, outcome: outcome.clone(),
                completed_at: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64,
            };
            self.config.history.record(&record)?;
            self.update(|s| match outcome {
                SyncOutcome::Uploaded => s.counts.copied += 1,
                SyncOutcome::AlreadyExists => s.counts.already_exists += 1,
            });
        }
        self.update(|s| s.counts.finished += 1);
        Ok(())
    }
}
fn safe_file_name(name: &str) -> String {
    let base = name.replace('\\', "/");
    let base = base.rsplit('/').next().unwrap_or("media");
    let clean: String = base.chars().map(|c| if c.is_ascii_alphanumeric() || " ._-".contains(c) { c } else { '_' }).collect();
    let clean = clean.trim_matches([' ', '.']);
    if clean.is_empty() { "media.bin".into() } else { clean.chars().take(120).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filename_sanitization_prevents_path_traversal() {
        assert_eq!(safe_file_name("../unsafe/name?.jpg"), "name_.jpg");
        assert_eq!(safe_file_name(".."), "media.bin");
    }
    #[test]
    fn pause_gate_can_be_resumed() {
        let gate = SyncPause::default();
        gate.pause();
        assert!(gate.is_paused());
        gate.resume();
        assert!(!gate.is_paused());
    }
}
