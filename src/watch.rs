use crate::{
    config::{Config, WatchedFolder},
    media,
};
use anyhow::{Context, Result, bail};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc;

const DEBOUNCE: Duration = Duration::from_secs(3);
const STABLE_CHECK: Duration = Duration::from_millis(500);
const FLUSH_DELAY: Duration = Duration::from_secs(1);
const RECENT_TTL: Duration = Duration::from_secs(600);

#[derive(Clone)]
struct PendingFile {
    folder: PathBuf,
    deadline: Instant,
    snapshot: Option<(u64, SystemTime)>,
}

struct BufferedBatch {
    album: String,
    files: Vec<PathBuf>,
    since: Instant,
}

pub async fn run(settings: Config) -> Result<()> {
    let folders = settings
        .watched_folders
        .iter()
        .filter(|folder| folder.enabled)
        .cloned()
        .collect::<Vec<_>>();
    if folders.is_empty() {
        bail!(
            "no enabled watched folders are configured; add watched_folders entries to Photon.toml"
        );
    }

    let (sender, mut receiver) = mpsc::unbounded_channel::<notify::Result<Event>>();
    let mut watcher = notify::recommended_watcher(move |event| {
        let _ = sender.send(event);
    })
    .context("could not create filesystem watcher")?;

    let mut roots = Vec::new();
    for folder in &folders {
        let root = std::fs::canonicalize(&folder.path)
            .with_context(|| format!("watched folder is not accessible: {}", folder.path))?;
        if !root.is_dir() {
            bail!("watched path is not a directory: {}", root.display());
        }
        watcher
            .watch(&root, RecursiveMode::Recursive)
            .with_context(|| format!("could not watch {}", root.display()))?;
        roots.push((root, folder.clone()));
    }

    let mut pending = HashMap::<PathBuf, PendingFile>::new();
    let mut batches = HashMap::<PathBuf, BufferedBatch>::new();
    let mut recent = HashMap::<PathBuf, Instant>::new();
    let now = Instant::now();

    // Match the Go watcher: scan existing media on startup, then watch new changes.
    for (root, folder) in &roots {
        let walker = walkdir::WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                entry.depth() == 0
                    || (!entry.file_name().to_string_lossy().starts_with('.')
                        && entry.file_name() != settings.exclude_pattern.as_str())
            });
        for entry in walker {
            let entry = entry
                .with_context(|| format!("could not scan watched folder {}", root.display()))?;
            if !entry.file_type().is_file() {
                continue;
            }
            let file = entry.into_path();
            if let Some((owner_root, _)) = owner(&file, &roots)
                && should_queue(&file, owner_root, &settings)
            {
                pending.insert(
                    file,
                    PendingFile {
                        folder: owner_root.clone(),
                        deadline: now + DEBOUNCE,
                        snapshot: None,
                    },
                );
            }
        }
        eprintln!("Watching {} (album: {})", root.display(), folder.album);
    }

    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                eprintln!("Stopping watched-folder monitor.");
                return Ok(());
            }
            event = receiver.recv() => {
                let Some(event) = event else {
                    bail!("filesystem watcher event channel closed");
                };
                match event {
                    Ok(event) => queue_event(event, &roots, &settings, &mut pending),
                    Err(error) => eprintln!("Watcher warning: {error}"),
                }
            }
            _ = ticker.tick() => {
                settle_pending(&mut pending, &mut batches, &mut recent, &roots, &settings);
                let due = batches
                    .iter()
                    .filter_map(|(root, batch)| {
                        (Instant::now().duration_since(batch.since) >= FLUSH_DELAY)
                            .then_some(root.clone())
                    })
                    .collect::<Vec<_>>();
                for root in due {
                    if let Some(batch) = batches.remove(&root) {
                        if !batch.files.is_empty() {
                            eprintln!(
                                "Uploading {} watched file(s) from {}",
                                batch.files.len(),
                                root.display()
                            );
                            if let Err(error) = crate::run_watched_upload(
                                batch.files,
                                settings.clone(),
                                batch.album,
                            )
                            .await
                            {
                                eprintln!("Watched upload batch failed: {error:#}");
                            }
                        }
                    }
                }
                recent.retain(|_, seen| Instant::now().duration_since(*seen) < RECENT_TTL);
            }
        }
    }
}

fn queue_event(
    event: Event,
    roots: &[(PathBuf, WatchedFolder)],
    settings: &Config,
    pending: &mut HashMap<PathBuf, PendingFile>,
) {
    if !matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_)) {
        return;
    }
    for path in event.paths {
        let Ok(path) = std::fs::canonicalize(&path) else {
            continue;
        };
        if path.is_dir() {
            continue;
        }
        if let Some((root, _)) = owner(&path, roots)
            && should_queue(&path, root, settings)
        {
            pending.insert(
                path,
                PendingFile {
                    folder: root.clone(),
                    deadline: Instant::now() + DEBOUNCE,
                    snapshot: None,
                },
            );
        }
    }
}

fn settle_pending(
    pending: &mut HashMap<PathBuf, PendingFile>,
    batches: &mut HashMap<PathBuf, BufferedBatch>,
    recent: &mut HashMap<PathBuf, Instant>,
    roots: &[(PathBuf, WatchedFolder)],
    settings: &Config,
) {
    let now = Instant::now();
    let due = pending
        .iter()
        .filter_map(|(path, item)| (item.deadline <= now).then_some(path.clone()))
        .collect::<Vec<_>>();

    for path in due {
        let Some(mut item) = pending.remove(&path) else {
            continue;
        };
        if recent
            .get(&path)
            .is_some_and(|seen| now.duration_since(*seen) < RECENT_TTL)
        {
            continue;
        }
        if !should_queue(&path, &item.folder, settings) {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if metadata.len() == 0 {
            continue;
        }
        let snapshot = (
            metadata.len(),
            metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        );
        match item.snapshot {
            None => {
                item.snapshot = Some(snapshot);
                item.deadline = now + STABLE_CHECK;
                pending.insert(path, item);
            }
            Some(previous) if previous == snapshot => {
                let Some((root, folder)) = owner(&path, roots) else {
                    continue;
                };
                let batch = batches
                    .entry(root.clone())
                    .or_insert_with(|| BufferedBatch {
                        album: folder.album.clone(),
                        files: Vec::new(),
                        since: now,
                    });
                if !batch.files.contains(&path) {
                    batch.files.push(path.clone());
                }
                recent.insert(path, now);
            }
            Some(_) => {
                item.snapshot = Some(snapshot);
                item.deadline = now + STABLE_CHECK;
                pending.insert(path, item);
            }
        }
    }
}

fn owner<'a>(
    path: &Path,
    roots: &'a [(PathBuf, WatchedFolder)],
) -> Option<(&'a PathBuf, &'a WatchedFolder)> {
    roots
        .iter()
        .filter(|(root, _)| path.starts_with(root))
        .max_by_key(|(root, _)| root.components().count())
        .map(|(root, folder)| (root, folder))
}

fn should_queue(path: &Path, root: &Path, settings: &Config) -> bool {
    if !path.starts_with(root)
        || (!settings.disable_unsupported_files_filter && !media::is_supported_media(path))
    {
        return false;
    }
    if path.components().any(|component| {
        let value = component.as_os_str().to_string_lossy();
        value.starts_with('.') || value.starts_with("~$")
    }) {
        return false;
    }
    if !settings.exclude_pattern.is_empty()
        && path.strip_prefix(root).ok().is_some_and(|relative| {
            relative
                .components()
                .any(|part| part.as_os_str() == settings.exclude_pattern.as_str())
        })
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(path: &Path, album: &str) -> (PathBuf, WatchedFolder) {
        (
            path.to_path_buf(),
            WatchedFolder {
                path: path.to_string_lossy().into_owned(),
                album: album.to_owned(),
                enabled: true,
            },
        )
    }

    #[test]
    fn chooses_most_specific_nested_watch_root() {
        let outer = PathBuf::from("/photos");
        let inner = PathBuf::from("/photos/private");
        let roots = vec![folder(&outer, "All"), folder(&inner, "Private")];
        let (root, config) = owner(Path::new("/photos/private/a.jpg"), &roots).unwrap();
        assert_eq!(root, &inner);
        assert_eq!(config.album, "Private");
    }

    #[test]
    fn filters_hidden_files_and_excluded_directories() {
        let root = PathBuf::from("/photos");
        let settings = Config {
            exclude_pattern: "cache".into(),
            ..Config::default()
        };
        assert!(!should_queue(&root.join(".hidden.jpg"), &root, &settings));
        assert!(!should_queue(
            &root.join("cache/photo.jpg"),
            &root,
            &settings
        ));
        assert!(should_queue(&root.join("trip/photo.jpg"), &root, &settings));
    }
}
