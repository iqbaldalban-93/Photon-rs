use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResumeQueueBatch {
    pub paths: Vec<PathBuf>,
    pub album: String,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResumeBatch {
    pub paths: Vec<PathBuf>,
    pub album: String,
    pub total: usize,
    pub saved_at: i64,
    #[serde(default)]
    pub queued_batches: Vec<ResumeQueueBatch>,
}

struct TrackerState {
    path: PathBuf,
    all_paths: Vec<PathBuf>,
    album: String,
    queued_batches: Vec<ResumeQueueBatch>,
    completed: HashSet<PathBuf>,
    dirty: bool,
}

/// Tracks completed files and periodically persists the remaining upload batch.
pub struct ResumeTracker {
    state: Arc<Mutex<TrackerState>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl ResumeTracker {
    pub fn start(path: PathBuf, paths: Vec<PathBuf>, album: String) -> Result<Self> {
        Self::start_with_queue(path, paths, album, Vec::new())
    }

    pub fn start_with_queue(
        path: PathBuf,
        paths: Vec<PathBuf>,
        album: String,
        queued_batches: Vec<ResumeQueueBatch>,
    ) -> Result<Self> {
        let state = Arc::new(Mutex::new(TrackerState {
            path,
            all_paths: paths,
            album,
            queued_batches,
            completed: HashSet::new(),
            dirty: true,
        }));
        persist_state(&state)?;

        let background_state = state.clone();
        let task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(3));
            loop {
                interval.tick().await;
                let _ = persist_state(&background_state);
            }
        });

        Ok(Self {
            state,
            task: Mutex::new(Some(task)),
        })
    }

    pub fn mark_completed(&self, path: &Path) {
        let mut state = self.state.lock().expect("resume tracker lock poisoned");
        if state.all_paths.iter().any(|candidate| candidate == path)
            && state.completed.insert(path.to_path_buf())
        {
            state.dirty = true;
        }
    }

    /// Stop periodic writes and either preserve the remaining files or clear the batch.
    pub async fn finish(&self, keep_remaining: bool) -> Result<()> {
        let task = self
            .task
            .lock()
            .map_err(|_| anyhow::anyhow!("resume task lock poisoned"))?
            .take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        persist_state(&self.state)?;
        if !keep_remaining {
            let (path, has_queued_batches) = {
                let state = self
                    .state
                    .lock()
                    .map_err(|_| anyhow::anyhow!("resume tracker lock poisoned"))?;
                (state.path.clone(), !state.queued_batches.is_empty())
            };
            if !has_queued_batches {
                clear(&path)?;
            }
        }
        Ok(())
    }
}

fn persist_state(state: &Arc<Mutex<TrackerState>>) -> Result<()> {
    let (path, batch) = {
        let mut state = state
            .lock()
            .map_err(|_| anyhow::anyhow!("resume tracker lock poisoned"))?;
        if !state.dirty {
            return Ok(());
        }
        let remaining = state
            .all_paths
            .iter()
            .filter(|path| !state.completed.contains(*path))
            .cloned()
            .collect::<Vec<_>>();
        state.dirty = false;
        let saved_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        (
            state.path.clone(),
            ResumeBatch {
                total: state.all_paths.len(),
                paths: remaining,
                album: state.album.clone(),
                saved_at,
                queued_batches: state.queued_batches.clone(),
            },
        )
    };

    let result = if batch.paths.is_empty() && batch.queued_batches.is_empty() {
        clear(&path)
    } else {
        save(&path, &batch)
    };
    if result.is_err() {
        if let Ok(mut state) = state.lock() {
            state.dirty = true;
        }
    }
    result
}

pub fn save(path: &Path, batch: &ResumeBatch) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .context("resume path has no parent directory")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("create resume directory {}", parent.display()))?;
    let contents = serde_json::to_vec(batch).context("serialize resumable upload batch")?;
    let file_name = path
        .file_name()
        .context("resume path has no filename")?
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
        .with_context(|| format!("open temporary resume file {}", temporary.display()))?;
    file.write_all(&contents)
        .with_context(|| format!("write temporary resume file {}", temporary.display()))?;
    file.sync_all().context("sync temporary resume file")?;
    drop(file);

    #[cfg(windows)]
    if path.exists() {
        fs::remove_file(path).with_context(|| format!("replace resume file {}", path.display()))?;
    }
    fs::rename(&temporary, path)
        .with_context(|| format!("replace resume file {}", path.display()))?;
    Ok(())
}

pub fn peek(path: &Path) -> Result<Option<ResumeBatch>> {
    if !path.exists() {
        return Ok(None);
    }
    let contents = fs::read(path)
        .with_context(|| format!("read resumable upload batch {}", path.display()))?;
    let batch: ResumeBatch =
        serde_json::from_slice(&contents).context("parse resumable upload batch")?;
    if batch.paths.is_empty() && batch.queued_batches.is_empty() {
        return Ok(None);
    }
    Ok(Some(batch))
}

/// Remove one exact path from pending future queue batches. Active files are untouched.
pub fn remove_queued_path(path: &Path, target: &Path) -> Result<bool> {
    let Some(mut batch) = peek(path)? else {
        return Ok(false);
    };
    let mut removed = false;
    for queued in &mut batch.queued_batches {
        let before = queued.paths.len();
        queued.paths.retain(|candidate| candidate != target);
        let count = before - queued.paths.len();
        if count > 0 {
            queued.total = queued.total.saturating_sub(count);
            removed = true;
        }
    }
    batch
        .queued_batches
        .retain(|queued| !queued.paths.is_empty());
    if removed {
        if batch.paths.is_empty() && batch.queued_batches.is_empty() {
            clear(path)?;
        } else {
            save(path, &batch)?;
        }
    }
    Ok(removed)
}

pub fn clear(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove resume file {}", path.display())),
    }
}

pub fn default_path() -> Result<PathBuf> {
    Ok(crate::config::config_path()?.with_file_name("resume_batch.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_reads_go_compatible_resume_batch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resume_batch.json");
        let batch = ResumeBatch {
            paths: vec![PathBuf::from("/photos/one.jpg")],
            album: "Holiday".into(),
            total: 2,
            saved_at: 1_700_000_000,
            queued_batches: Vec::new(),
        };
        save(&path, &batch).unwrap();
        assert_eq!(peek(&path).unwrap(), Some(batch));
    }

    #[test]
    fn reads_legacy_resume_json_without_queue_field() {
        let json = r#"{"paths":["/photos/old.jpg"],"album":"","total":1,"savedAt":1700000000}"#;
        let batch: ResumeBatch = serde_json::from_str(json).unwrap();
        assert!(batch.queued_batches.is_empty());
        assert_eq!(batch.paths, vec![PathBuf::from("/photos/old.jpg")]);
    }

    #[tokio::test]
    async fn completed_batch_keeps_future_batches_resumable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resume_batch.json");
        let current = PathBuf::from("/photos/current.jpg");
        let future = ResumeQueueBatch {
            paths: vec![PathBuf::from("/photos/future.jpg")],
            album: String::new(),
            total: 1,
        };
        let tracker = ResumeTracker::start_with_queue(
            path.clone(),
            vec![current.clone()],
            String::new(),
            vec![future.clone()],
        )
        .unwrap();
        tracker.mark_completed(&current);
        tracker.finish(false).await.unwrap();

        let saved = peek(&path).unwrap().unwrap();
        assert!(saved.paths.is_empty());
        assert_eq!(saved.queued_batches, vec![future.clone()]);

        let next = ResumeTracker::start_with_queue(
            path.clone(),
            future.paths.clone(),
            future.album,
            Vec::new(),
        )
        .unwrap();
        next.mark_completed(Path::new("/photos/future.jpg"));
        next.finish(false).await.unwrap();
        assert!(peek(&path).unwrap().is_none());
    }

    #[tokio::test]
    async fn tracker_persists_only_incomplete_files_and_clears_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resume_batch.json");
        let first = PathBuf::from("/photos/one.jpg");
        let second = PathBuf::from("/photos/two.jpg");
        let tracker = ResumeTracker::start(
            path.clone(),
            vec![first.clone(), second.clone()],
            String::new(),
        )
        .unwrap();

        tracker.mark_completed(&first);
        tracker.finish(true).await.unwrap();

        let saved = peek(&path).unwrap().unwrap();
        assert_eq!(saved.paths, vec![second]);
        assert_eq!(saved.total, 2);

        let completed = ResumeTracker::start(path.clone(), saved.paths, saved.album).unwrap();
        completed.mark_completed(Path::new("/photos/two.jpg"));
        completed.finish(false).await.unwrap();
        assert!(peek(&path).unwrap().is_none());
    }

    #[test]
    fn missing_resume_file_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(peek(&dir.path().join("missing.json")).unwrap().is_none());
    }

    #[test]
    fn removes_only_matching_paths_from_future_queue() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resume_batch.json");
        let active = PathBuf::from("/photos/active.jpg");
        let remove = PathBuf::from("/photos/remove.jpg");
        let keep = PathBuf::from("/photos/keep.jpg");
        let batch = ResumeBatch {
            paths: vec![active.clone()],
            album: String::new(),
            total: 2,
            saved_at: 1,
            queued_batches: vec![ResumeQueueBatch {
                paths: vec![remove.clone(), keep.clone()],
                album: "Later".into(),
                total: 2,
            }],
        };
        save(&path, &batch).unwrap();

        assert!(remove_queued_path(&path, &remove).unwrap());
        let saved = peek(&path).unwrap().unwrap();
        assert_eq!(saved.paths, vec![active]);
        assert_eq!(saved.queued_batches[0].paths, vec![keep]);
        assert_eq!(saved.queued_batches[0].total, 1);
        assert!(!remove_queued_path(&path, &remove).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn resume_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resume_batch.json");
        save(
            &path,
            &ResumeBatch {
                paths: vec![PathBuf::from("/photos/one.jpg")],
                album: String::new(),
                total: 1,
                saved_at: 1,
                queued_batches: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
