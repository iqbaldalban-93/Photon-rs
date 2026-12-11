use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::UNIX_EPOCH;
use tokio_util::sync::CancellationToken;

pub mod account_sync;
pub mod albums;
pub mod auth;
pub mod concurrency;
mod config;
mod exif;
mod filename;
pub mod fingerprint;
pub mod google_photos;
pub mod history;
mod media;
mod metadata;
pub mod pause;
pub mod photos_protocol;
pub mod protox;
pub mod resume;
pub mod skip;
pub mod upload;
mod watch;

fn update_watched_folder(
    path: &Path,
    update: impl FnOnce(&mut config::WatchedFolder),
) -> Result<()> {
    let config_file = config::config_path()?;
    let mut settings = config::load(&config_file)?;
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let folder = settings
        .watched_folders
        .iter_mut()
        .find(|folder| {
            std::fs::canonicalize(&folder.path).map_or_else(
                |_| Path::new(&folder.path) == target,
                |existing| existing == target,
            )
        })
        .with_context(|| format!("watched folder was not found: {}", target.display()))?;
    update(folder);
    config::save(&config_file, &settings)
}

#[derive(Debug, Parser)]
#[command(
    name = "photon",
    version,
    about = "Rust rewrite of the Photon Google Photos client"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Find supported photos and videos on disk (no upload is performed).
    Scan {
        /// File or directory to inspect.
        path: PathBuf,
        /// Recursively inspect subdirectories.
        #[arg(short, long)]
        recursive: bool,
    },
    /// Print the path where Photon will store its user configuration.
    ConfigPath,
    /// Create the configuration file with defaults if it does not exist.
    ConfigInit,
    /// Print the loaded configuration as TOML.
    ConfigShow,
    /// List configured account emails without displaying credentials.
    Accounts,
    /// Select a configured account for subsequent operations.
    SelectAccount { email: String },
    /// Parse a capture date from a media filename.
    DateFromFilename { path: PathBuf },
    /// Read an EXIF capture date from a JPEG or TIFF image.
    ExifDate { path: PathBuf },
    /// Resolve the upload timestamp using configured EXIF/filename preferences.
    ResolveDate { path: PathBuf },
    /// List configured watched folders.
    WatchList,
    /// Add a folder to the watched-folder configuration.
    WatchAdd {
        path: PathBuf,
        #[arg(long, default_value = "")]
        album: String,
    },
    /// Remove a folder from the watched-folder configuration.
    WatchRemove { path: PathBuf },
    /// Enable monitoring for a configured folder.
    WatchEnable { path: PathBuf },
    /// Disable monitoring for a configured folder.
    WatchDisable { path: PathBuf },
    /// Change the destination album for a configured folder.
    WatchSetAlbum { path: PathBuf, album: String },
    /// Monitor configured folders and upload new media as it becomes stable.
    Watch,
    /// Upload a media file or directory to the selected Google Photos account.
    Upload {
        /// File or directory to upload.
        path: PathBuf,
        /// Recursively inspect subdirectories.
        #[arg(short, long)]
        recursive: bool,
        /// Check Google Photos for duplicates even when force_upload is enabled.
        #[arg(long)]
        always_deduplicate: bool,
    },
    /// Upload multiple paths as separate batches, one after another.
    UploadQueue {
        /// Files or directories to process in order.
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Recursively inspect subdirectories.
        #[arg(short, long)]
        recursive: bool,
        /// Check Google Photos for duplicates even when force_upload is enabled.
        #[arg(long)]
        always_deduplicate: bool,
    },
    /// Remove an exact file path from future batches in the saved upload queue.
    QueueRemove {
        /// Exact path as shown by the saved queue.
        path: PathBuf,
    },
    /// Pause workers before they start the next file (in-flight uploads finish).
    UploadPause,
    /// Allow paused upload workers to continue.
    UploadUnpause,
    /// Skip a file if its upload has not started yet.
    UploadSkip { path: PathBuf },
    /// Resume the last interrupted or incomplete upload batch.
    Resume,
    /// Create an album, optionally attaching media keys.
    CreateAlbum {
        name: String,
        #[arg(value_name = "MEDIA_KEY")]
        media_keys: Vec<String>,
    },
    /// Rename an existing album.
    RenameAlbum { album_key: String, new_name: String },
    /// Delete an existing album.
    DeleteAlbum { album_key: String },
    /// Add media keys to an album.
    AddToAlbum {
        album_key: String,
        #[arg(required = true, value_name = "MEDIA_KEY")]
        media_keys: Vec<String>,
    },
    /// Remove media keys from an album.
    RemoveFromAlbum {
        album_key: String,
        #[arg(required = true, value_name = "MEDIA_KEY")]
        media_keys: Vec<String>,
    },
    /// List albums from the selected Google Photos account.
    ListAlbums,
    /// Print the number of upload-history records stored locally.
    HistoryCount,
    /// Calculate a file's SHA-1 fingerprint and upload hash.
    Fingerprint { path: PathBuf },
}

#[derive(Clone)]
struct UploadTaskContext {
    pipeline: Arc<upload::UploadPipeline>,
    account: String,
    config: config::Config,
    always_deduplicate: bool,
    cancellation: CancellationToken,
    pause: Arc<pause::PauseController>,
    skip: Arc<skip::SkipController>,
    progress: Option<upload::ProgressCallback>,
    aggregate: AggregateProgress,
    concurrency: Arc<concurrency::AdaptiveConcurrency>,
    resume: Arc<resume::ResumeTracker>,
}

#[derive(Clone)]
struct AggregateProgress {
    state: Arc<std::sync::Mutex<AggregateProgressState>>,
}

struct AggregateProgressState {
    sizes: std::collections::HashMap<PathBuf, u64>,
    transferred: std::collections::HashMap<PathBuf, u64>,
    completed: std::collections::HashSet<PathBuf>,
    total_bytes: u64,
    samples: std::collections::VecDeque<(std::time::Instant, u64)>,
    last_emit: std::time::Instant,
}

impl AggregateProgress {
    fn new(files: &[PathBuf]) -> Self {
        let sizes = files
            .iter()
            .filter_map(|path| {
                std::fs::metadata(path)
                    .ok()
                    .map(|metadata| (path.clone(), metadata.len()))
            })
            .collect::<std::collections::HashMap<_, _>>();
        let total_bytes = sizes.values().copied().sum();
        Self {
            state: Arc::new(std::sync::Mutex::new(AggregateProgressState {
                sizes,
                transferred: std::collections::HashMap::new(),
                completed: std::collections::HashSet::new(),
                total_bytes,
                samples: std::collections::VecDeque::new(),
                last_emit: std::time::Instant::now() - std::time::Duration::from_secs(1),
            })),
        }
    }

    fn update(&self, path: &std::path::Path, event: &upload::UploadProgress) {
        if event.bytes_total == 0 {
            return;
        }
        let mut state = self.state.lock().expect("progress mutex poisoned");
        state.transferred.insert(
            path.to_path_buf(),
            event.bytes_uploaded.min(event.bytes_total),
        );
        Self::emit_if_due(&mut state);
    }

    fn complete(&self, path: &std::path::Path, uploaded: bool) {
        let mut state = self.state.lock().expect("progress mutex poisoned");
        if !uploaded {
            if let Some(size) = state.sizes.get(path).copied() {
                state.total_bytes = state.total_bytes.saturating_sub(size);
            }
            state.transferred.remove(path);
        } else if let Some(size) = state.sizes.get(path).copied() {
            state.transferred.insert(path.to_path_buf(), size);
        }
        state.completed.insert(path.to_path_buf());
        Self::emit_if_due(&mut state);
    }

    fn skip(&self, path: &std::path::Path) {
        self.complete(path, false);
    }

    fn emit_if_due(state: &mut AggregateProgressState) {
        let now = std::time::Instant::now();
        if now.duration_since(state.last_emit) < std::time::Duration::from_millis(500) {
            return;
        }
        state.last_emit = now;
        let transferred = state.transferred.values().copied().sum::<u64>();
        state.samples.push_back((now, transferred));
        while state.samples.len() > 2
            && now.duration_since(state.samples[1].0) > std::time::Duration::from_secs(5)
        {
            state.samples.pop_front();
        }
        let speed = state
            .samples
            .front()
            .and_then(|(start, first)| {
                let elapsed = now.duration_since(*start).as_secs_f64();
                (elapsed >= 1.0).then(|| transferred.saturating_sub(*first) as f64 / elapsed)
            })
            .unwrap_or(0.0);
        let remaining = state.total_bytes.saturating_sub(transferred);
        let eta = if speed > 0.0 {
            let seconds = (remaining as f64 / speed).ceil() as u64;
            format!("{}m {:02}s", seconds / 60, seconds % 60)
        } else {
            "calculating".to_owned()
        };
        let percent = if state.total_bytes == 0 {
            100.0
        } else {
            (transferred as f64 / state.total_bytes as f64 * 100.0).min(100.0)
        };
        eprintln!(
            "Progress: {}/{} files, {:.1}% ({}/{}), {:.2} MiB/s, ETA {}",
            state.completed.len(),
            state.sizes.len(),
            percent,
            format_bytes(transferred),
            format_bytes(state.total_bytes),
            speed / 1_048_576.0,
            eta
        );
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MiB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn report_limit_change(change: Option<(usize, usize)>) {
    if let Some((limit, max)) = change {
        eprintln!("Upload concurrency adjusted: {limit}/{max}");
    }
}

fn spawn_upload_task(
    tasks: &mut tokio::task::JoinSet<(PathBuf, Result<Option<upload::UploadOutcome>>)>,
    context: UploadTaskContext,
    file: PathBuf,
) {
    tasks.spawn(async move {
        if let Err(error) = context
            .pause
            .wait_until_unpaused(&context.cancellation)
            .await
        {
            return (file, Err(error));
        }
        if !context.concurrency.acquire(&context.cancellation).await {
            return (
                file,
                Err(anyhow::anyhow!(
                    "upload cancelled while waiting for a concurrency slot"
                )),
            );
        }

        match context.skip.take_requested(&file) {
            Ok(true) => {
                context.resume.mark_completed(&file);
                context.aggregate.skip(&file);
                context.concurrency.release();
                return (file, Ok(None));
            }
            Ok(false) => {}
            Err(error) => {
                context.concurrency.release();
                return (file, Err(error));
            }
        }

        let last_retry_attempt = Arc::new(AtomicU32::new(1));
        let retry_tracker = last_retry_attempt.clone();
        let concurrency = context.concurrency.clone();
        let original_progress = context.progress.clone();
        let aggregate = context.aggregate.clone();
        let progress_path = file.clone();
        let progress: upload::ProgressCallback = Arc::new(move |event| {
            aggregate.update(&progress_path, &event);
            if event.attempt > 1
                && retry_tracker.fetch_max(event.attempt, Ordering::Relaxed) < event.attempt
            {
                report_limit_change(concurrency.report_retry());
            }
            if let Some(callback) = &original_progress {
                callback(event);
            }
        });

        let result = context
            .pipeline
            .upload(
                &file,
                &context.account,
                &context.config,
                context.always_deduplicate,
                &context.cancellation,
                Some(progress),
            )
            .await
            .map(Some);

        if let Ok(Some(outcome)) = &result {
            context.resume.mark_completed(&file);
            context.aggregate.complete(&file, outcome.uploaded);
            report_limit_change(context.concurrency.report_success());
        }
        context.concurrency.release();
        (file, result)
    });
}

async fn run_upload_batch(
    files: Vec<PathBuf>,
    context: UploadTaskContext,
    workers: usize,
) -> (usize, usize, Vec<(PathBuf, String)>, usize, usize) {
    let mut pending = files.into_iter();
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..workers.clamp(1, 32) {
        if let Some(file) = pending.next() {
            spawn_upload_task(&mut tasks, context.clone(), file);
        }
    }

    let mut uploaded = 0usize;
    let mut duplicates = 0usize;
    let mut failures = Vec::new();
    let mut user_skipped = 0usize;
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok((file, Ok(Some(outcome)))) => {
                if outcome.uploaded {
                    uploaded += 1;
                } else if outcome.already_in_library {
                    duplicates += 1;
                }
                println!("Completed {} ({})", file.display(), outcome.media_key);
            }
            Ok((file, Ok(None))) => {
                user_skipped += 1;
                println!("Skipped by user: {}", file.display());
            }
            Ok((file, Err(error))) => failures.push((file, format!("{error:#}"))),
            Err(error) => failures.push((PathBuf::new(), format!("upload worker failed: {error}"))),
        }
        if !context.cancellation.is_cancelled() {
            if let Some(file) = pending.next() {
                spawn_upload_task(&mut tasks, context.clone(), file);
            }
        }
    }
    let not_started = pending.count();
    (uploaded, duplicates, failures, not_started, user_skipped)
}

pub(crate) async fn run_watched_upload(
    files: Vec<PathBuf>,
    settings: config::Config,
    album: String,
) -> Result<()> {
    execute_upload(files, settings, true, album).await
}

async fn execute_upload(
    files: Vec<PathBuf>,
    settings: config::Config,
    always_deduplicate: bool,
    album: String,
) -> Result<()> {
    execute_upload_with_queue(files, settings, always_deduplicate, album, Vec::new()).await
}

async fn execute_upload_with_queue(
    files: Vec<PathBuf>,
    settings: config::Config,
    always_deduplicate: bool,
    album: String,
    queued_batches: Vec<resume::ResumeQueueBatch>,
) -> Result<()> {
    let account = settings.selected.clone();
    let client = google_photos::GooglePhotosClient::from_config(&settings, "en_US")?;
    let api: Arc<dyn upload::UploadApi> = Arc::new(client);
    let store = Arc::new(history::HistoryStore::open(
        &history::default_history_path()?,
    )?);
    if settings.credentials.len() == 1 && !account.is_empty() {
        store.import_legacy_uploads(&account)?;
    }
    let pipeline = Arc::new(upload::UploadPipeline::new(api, store));
    let tracker = Arc::new(resume::ResumeTracker::start_with_queue(
        resume::default_path()?,
        files.clone(),
        album,
        queued_batches,
    )?);
    println!("Found {} supported media file(s).", files.len());
    let cancellation = CancellationToken::new();
    let signal_cancellation = cancellation.clone();
    let signal_task = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("Cancellation requested; stopping after active uploads.");
            signal_cancellation.cancel();
        }
    });
    let progress: upload::ProgressCallback = Arc::new(|event| {
        eprintln!("[{}] {}", event.phase, event.message);
    });
    let workers = usize::from(settings.upload_threads).clamp(1, 32);
    let concurrency = concurrency::AdaptiveConcurrency::new(workers);
    eprintln!("Upload concurrency: {workers}/{workers}");
    let aggregate = AggregateProgress::new(&files);
    let context = UploadTaskContext {
        pipeline,
        account,
        config: settings.clone(),
        always_deduplicate,
        cancellation: cancellation.clone(),
        pause: Arc::new(pause::PauseController::new(
            pause::PauseController::default_path()?,
        )),
        skip: Arc::new(skip::SkipController::new(
            skip::SkipController::default_path()?,
        )),
        progress: Some(progress),
        aggregate,
        concurrency,
        resume: tracker.clone(),
    };
    let (mut uploaded, mut duplicates, failures, not_started, mut user_skipped) =
        run_upload_batch(files, context.clone(), workers).await;
    let mut failures = failures;

    if settings.auto_retry_failed && !failures.is_empty() && !cancellation.is_cancelled() {
        let failed_paths = failures
            .iter()
            .filter_map(|(path, _)| (!path.as_os_str().is_empty()).then_some(path.clone()))
            .collect::<Vec<_>>();
        if !failed_paths.is_empty() {
            eprintln!(
                "Retrying {} failed upload(s) in 10 seconds.",
                failed_paths.len()
            );
            let retry_delay = tokio::time::sleep(std::time::Duration::from_secs(10));
            tokio::pin!(retry_delay);
            tokio::select! {
                _ = cancellation.cancelled() => {}
                _ = &mut retry_delay => {
                    let (retry_uploaded, retry_duplicates, retry_failures, _, retry_skipped) =
                        run_upload_batch(failed_paths, context.clone(), workers).await;
                    uploaded += retry_uploaded;
                    duplicates += retry_duplicates;
                    user_skipped += retry_skipped;
                    failures = retry_failures;
                }
            }
        }
    }

    signal_task.abort();
    tracker
        .finish(!failures.is_empty() || cancellation.is_cancelled())
        .await?;
    println!(
        "Complete: {uploaded} uploaded, {duplicates} already in library, {user_skipped} skipped by user, {not_started} not started."
    );
    if !failures.is_empty() {
        let details = failures
            .iter()
            .map(|(path, error)| {
                if path.as_os_str().is_empty() {
                    error.clone()
                } else {
                    format!("{}: {error}", path.display())
                }
            })
            .collect::<Vec<_>>();
        anyhow::bail!(
            "{} upload(s) failed; remaining files saved for 'photon resume':\\n{}",
            failures.len(),
            details.join("\\n")
        );
    }
    if cancellation.is_cancelled() {
        anyhow::bail!("upload cancelled; remaining files saved for 'photon resume'");
    }
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Scan { path, recursive }) => {
            let files = media::discover(&path, recursive)?;
            println!("Found {} supported media file(s):", files.len());
            for file in files {
                println!("{}", file.display());
            }
        }
        Some(Command::ConfigPath) => {
            let path = config::config_path()?;
            println!("{}", path.display());
        }
        Some(Command::ConfigInit) => {
            let path = config::config_path()?;
            let settings = config::load(&path)?;
            if !path.exists() {
                config::save(&path, &settings)?;
            }
            println!("Configuration ready: {}", path.display());
        }
        Some(Command::ConfigShow) => {
            let path = config::config_path()?;
            let mut settings = config::load(&path)?;
            settings.redact_credentials();
            print!("{}", toml::to_string_pretty(&settings)?);
        }
        Some(Command::Accounts) => {
            let settings = config::load(&config::config_path()?)?;
            let accounts = settings.account_emails();
            if accounts.is_empty() {
                println!("No stored accounts. Import credentials before selecting an account.");
            } else {
                for email in accounts {
                    let marker = if email.eq_ignore_ascii_case(&settings.selected) {
                        "*"
                    } else {
                        " "
                    };
                    println!("{marker} {email}");
                }
            }
        }
        Some(Command::SelectAccount { email }) => {
            let path = config::config_path()?;
            let mut settings = config::load(&path)?;
            settings.select_account(&email)?;
            config::save(&path, &settings)?;
            println!("Selected account: {}", settings.selected);
        }
        Some(Command::DateFromFilename { path }) => {
            match filename::parse_timestamp_from_filename(&path) {
                Some(timestamp) => println!("{}", timestamp.to_rfc3339()),
                None => anyhow::bail!("no valid capture date found in {}", path.display()),
            }
        }
        Some(Command::ExifDate { path }) => match exif::capture_datetime(&path) {
            Some(timestamp) => println!("{}", timestamp.to_rfc3339()),
            None => anyhow::bail!("no EXIF capture date found in {}", path.display()),
        },
        Some(Command::ResolveDate { path }) => {
            let modified = std::fs::metadata(&path)?.modified()?;
            let modified_unix = modified
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs() as i64)
                .unwrap_or(0);
            let config = config::load(&config::config_path()?)?;
            let timestamp = metadata::resolve_upload_timestamp(&path, modified_unix, &config);
            println!("{timestamp}");
        }
        Some(Command::WatchList) => {
            let settings = config::load(&config::config_path()?)?;
            if settings.watched_folders.is_empty() {
                println!("No watched folders configured.");
            }
            for folder in settings.watched_folders {
                println!(
                    "{}\t{}\t{}",
                    if folder.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    folder.path,
                    folder.album
                );
            }
        }
        Some(Command::WatchAdd { path, album }) => {
            let config_file = config::config_path()?;
            let mut settings = config::load(&config_file)?;
            let path = std::fs::canonicalize(&path)
                .with_context(|| format!("watched folder is not accessible: {}", path.display()))?;
            if !path.is_dir() {
                anyhow::bail!("watched path is not a directory: {}", path.display());
            }
            if settings.watched_folders.iter().any(|folder| {
                std::fs::canonicalize(&folder.path).is_ok_and(|existing| existing == path)
            }) {
                anyhow::bail!("folder is already configured for watching");
            }
            settings.watched_folders.push(config::WatchedFolder {
                path: path.to_string_lossy().into_owned(),
                album: album.trim().to_owned(),
                enabled: true,
            });
            config::save(&config_file, &settings)?;
            println!("Added watched folder: {}", path.display());
        }
        Some(Command::WatchRemove { path }) => {
            let config_file = config::config_path()?;
            let mut settings = config::load(&config_file)?;
            let target = std::fs::canonicalize(&path).unwrap_or(path);
            let before = settings.watched_folders.len();
            settings.watched_folders.retain(|folder| {
                std::fs::canonicalize(&folder.path).map_or_else(
                    |_| Path::new(&folder.path) != target.as_path(),
                    |existing| existing != target,
                )
            });
            if settings.watched_folders.len() == before {
                anyhow::bail!("watched folder was not found: {}", target.display());
            }
            config::save(&config_file, &settings)?;
            println!("Removed watched folder: {}", target.display());
        }
        Some(Command::WatchEnable { path }) => {
            update_watched_folder(&path, |folder| folder.enabled = true)?;
            println!("Enabled watched folder: {}", path.display());
        }
        Some(Command::WatchDisable { path }) => {
            update_watched_folder(&path, |folder| folder.enabled = false)?;
            println!("Disabled watched folder: {}", path.display());
        }
        Some(Command::WatchSetAlbum { path, album }) => {
            let album = album.trim().to_owned();
            update_watched_folder(&path, |folder| folder.album = album)?;
            println!("Updated watched folder album: {}", path.display());
        }
        Some(Command::Watch) => {
            let settings = config::load(&config::config_path()?)?;
            watch::run(settings).await?;
        }
        Some(Command::Upload {
            path,
            recursive,
            always_deduplicate,
        }) => {
            let settings = config::load(&config::config_path()?)?;
            let files = media::discover(&path, recursive || settings.recursive)?;
            execute_upload(files, settings, always_deduplicate, String::new()).await?;
        }
        Some(Command::UploadQueue {
            paths,
            recursive,
            always_deduplicate,
        }) => {
            let settings = config::load(&config::config_path()?)?;
            let batches = paths
                .iter()
                .map(|path| {
                    let files = media::discover(path, recursive || settings.recursive)?;
                    Ok(resume::ResumeQueueBatch {
                        total: files.len(),
                        paths: files,
                        album: String::new(),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            for (index, batch) in batches.iter().enumerate() {
                println!(
                    "Starting queued batch {}/{} ({} file(s))",
                    index + 1,
                    batches.len(),
                    batch.paths.len()
                );
                let remaining = batches[index + 1..].to_vec();
                execute_upload_with_queue(
                    batch.paths.clone(),
                    settings.clone(),
                    always_deduplicate,
                    batch.album.clone(),
                    remaining,
                )
                .await
                .with_context(|| format!("queued batch {}/{} failed", index + 1, batches.len()))?;
            }
        }
        Some(Command::QueueRemove { path }) => {
            let resume_path = resume::default_path()?;
            if resume::remove_queued_path(&resume_path, &path)? {
                println!("Removed {} from pending queued batches.", path.display());
            } else {
                anyhow::bail!(
                    "{} was not found in any pending future batch; active batch files are not changed",
                    path.display()
                );
            }
        }
        Some(Command::UploadPause) => {
            let controller = pause::PauseController::new(pause::PauseController::default_path()?);
            controller.pause()?;
            println!("Uploads paused before the next file. In-flight uploads will finish.");
        }
        Some(Command::UploadUnpause) => {
            let controller = pause::PauseController::new(pause::PauseController::default_path()?);
            controller.unpause()?;
            println!("Upload queue unpaused.");
        }
        Some(Command::UploadSkip { path }) => {
            let controller = skip::SkipController::new(skip::SkipController::default_path()?);
            controller.request(&path)?;
            println!(
                "Skip requested for {} (only if upload has not started).",
                path.display()
            );
        }
        Some(Command::Resume) => {
            pause::PauseController::new(pause::PauseController::default_path()?).unpause()?;
            let batch = resume::peek(&resume::default_path()?)?
                .context("no resumable upload batch found")?;
            let settings = config::load(&config::config_path()?)?;
            if !batch.paths.is_empty() {
                println!(
                    "Resuming {} of {} original file(s).",
                    batch.paths.len(),
                    batch.total
                );
                execute_upload_with_queue(
                    batch.paths,
                    settings.clone(),
                    false,
                    batch.album,
                    batch.queued_batches.clone(),
                )
                .await?;
            }
            let mut queued = batch.queued_batches;
            while !queued.is_empty() {
                let next = queued.remove(0);
                println!(
                    "Resuming queued batch ({} file(s)); {} batch(es) remain.",
                    next.paths.len(),
                    queued.len()
                );
                execute_upload_with_queue(
                    next.paths,
                    settings.clone(),
                    false,
                    next.album,
                    queued.clone(),
                )
                .await?;
            }
        }
        Some(Command::CreateAlbum { name, media_keys }) => {
            let settings = config::load(&config::config_path()?)?;
            let client = google_photos::GooglePhotosClient::from_config(&settings, "en_US")?;
            if media_keys.is_empty() {
                let key = client.create_album(&name, &[]).await?;
                println!("Created album {name}: {key}");
            } else {
                let batches = albums::plan_album_batches(media_keys.len(), &name);
                let mut current_album_key = String::new();
                for batch in batches {
                    let keys = &media_keys[batch.start..batch.end];
                    if batch.is_first_of_album {
                        current_album_key = client.create_album(&batch.name, keys).await?;
                        println!("Created album {}: {}", batch.name, current_album_key);
                    } else {
                        client.add_media_to_album(&current_album_key, keys).await?;
                    }
                }
            }
        }
        Some(Command::RenameAlbum {
            album_key,
            new_name,
        }) => {
            let settings = config::load(&config::config_path()?)?;
            let client = google_photos::GooglePhotosClient::from_config(&settings, "en_US")?;
            client.rename_album(&album_key, &new_name).await?;
            println!("Renamed album {album_key} to {new_name}");
        }
        Some(Command::DeleteAlbum { album_key }) => {
            let settings = config::load(&config::config_path()?)?;
            let client = google_photos::GooglePhotosClient::from_config(&settings, "en_US")?;
            client.delete_album(&album_key).await?;
            println!("Deleted album {album_key}");
        }
        Some(Command::AddToAlbum {
            album_key,
            media_keys,
        }) => {
            let settings = config::load(&config::config_path()?)?;
            let client = google_photos::GooglePhotosClient::from_config(&settings, "en_US")?;
            for keys in media_keys.chunks(albums::ALBUM_BATCH_SIZE) {
                client.add_media_to_album(&album_key, keys).await?;
            }
            println!("Added {} item(s) to album {album_key}", media_keys.len());
        }
        Some(Command::RemoveFromAlbum {
            album_key,
            media_keys,
        }) => {
            let settings = config::load(&config::config_path()?)?;
            let client = google_photos::GooglePhotosClient::from_config(&settings, "en_US")?;
            for keys in media_keys.chunks(albums::ALBUM_BATCH_SIZE) {
                client.remove_media_from_album(&album_key, keys).await?;
            }
            println!(
                "Removed {} item(s) from album {album_key}",
                media_keys.len()
            );
        }
        Some(Command::ListAlbums) => {
            let settings = config::load(&config::config_path()?)?;
            let client = google_photos::GooglePhotosClient::from_config(&settings, "en_US")?;
            let albums = client.list_albums().await?;
            println!("Found {} album(s):", albums.len());
            for album in albums {
                println!("{}\t{}\t{}", album.key, album.item_count, album.name);
            }
        }
        Some(Command::HistoryCount) => {
            let settings = config::load(&config::config_path()?)?;
            let store = history::HistoryStore::open(&history::default_history_path()?)?;
            if settings.credentials.len() == 1 && !settings.selected.is_empty() {
                store.import_legacy_uploads(&settings.selected)?;
            }
            println!("{}", store.count()?);
        }
        Some(Command::Fingerprint { path }) => {
            let fingerprint = fingerprint::FileFingerprint::calculate(&path)?;
            println!("path={}", fingerprint.canonical_path.display());
            println!("size={}", fingerprint.size);
            println!("mtime={}", fingerprint.mtime);
            println!("sha1={}", fingerprint.sha1_base64());
        }
        None => {
            println!("Photon-rs foundation. Run 'photon --help' to see available commands.");
        }
    }

    Ok(())
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn aggregate_progress_tracks_transfer_and_completed_files() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.jpg");
        let second = dir.path().join("second.jpg");
        std::fs::write(&first, vec![0_u8; 100]).unwrap();
        std::fs::write(&second, vec![0_u8; 200]).unwrap();
        let progress = AggregateProgress::new(&[first.clone(), second.clone()]);

        progress.update(
            &first,
            &upload::UploadProgress {
                phase: "uploading".into(),
                message: "Uploading".into(),
                bytes_uploaded: 40,
                bytes_total: 100,
                attempt: 1,
            },
        );
        {
            let state = progress.state.lock().unwrap();
            assert_eq!(state.total_bytes, 300);
            assert_eq!(state.transferred.get(&first), Some(&40));
        }

        progress.complete(&first, true);
        progress.skip(&second);
        let state = progress.state.lock().unwrap();
        assert_eq!(state.total_bytes, 100);
        assert_eq!(state.transferred.get(&first), Some(&100));
        assert_eq!(state.completed.len(), 2);
    }

    #[test]
    fn byte_format_uses_readable_units() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(2 * 1_048_576), "2.0 MiB");
    }

    #[test]
    fn parses_account_management_commands() {
        assert!(matches!(
            Cli::try_parse_from(["photon", "accounts"]).unwrap().command,
            Some(Command::Accounts)
        ));
        assert!(matches!(
            Cli::try_parse_from(["photon", "select-account", "user@example.com"])
                .unwrap()
                .command,
            Some(Command::SelectAccount { email }) if email == "user@example.com"
        ));
    }

    #[test]
    fn parses_watched_folder_management_commands() {
        assert!(matches!(
            Cli::try_parse_from(["photon", "watch-list"])
                .unwrap()
                .command,
            Some(Command::WatchList)
        ));
        assert!(matches!(
            Cli::try_parse_from(["photon", "watch-add", "./photos", "--album", "Trips"])
                .unwrap()
                .command,
            Some(Command::WatchAdd { path, album })
                if path.as_path() == std::path::Path::new("./photos") && album == "Trips"
        ));
        assert!(matches!(
            Cli::try_parse_from(["photon", "watch-remove", "./photos"])
                .unwrap()
                .command,
            Some(Command::WatchRemove { path }) if path.as_path() == Path::new("./photos")
        ));
        assert!(matches!(
            Cli::try_parse_from(["photon", "watch-enable", "./photos"])
                .unwrap()
                .command,
            Some(Command::WatchEnable { path }) if path.as_path() == Path::new("./photos")
        ));
        assert!(matches!(
            Cli::try_parse_from(["photon", "watch-disable", "./photos"])
                .unwrap()
                .command,
            Some(Command::WatchDisable { path }) if path.as_path() == Path::new("./photos")
        ));
        assert!(matches!(
            Cli::try_parse_from(["photon", "watch-set-album", "./photos", "Trips"])
                .unwrap()
                .command,
            Some(Command::WatchSetAlbum { path, album })
                if path.as_path() == Path::new("./photos") && album == "Trips"
        ));
    }

    #[test]
    fn parses_watch_command() {
        assert!(matches!(
            Cli::try_parse_from(["photon", "watch"]).unwrap().command,
            Some(Command::Watch)
        ));
    }

    #[test]
    fn parses_upload_options() {
        let cli = Cli::try_parse_from([
            "photon",
            "upload",
            "./photos",
            "--recursive",
            "--always-deduplicate",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Upload {
                recursive: true,
                always_deduplicate: true,
                ..
            })
        ));
    }

    #[test]
    fn parses_sequential_upload_queue() {
        let cli = Cli::try_parse_from([
            "photon",
            "upload-queue",
            "./first",
            "./second",
            "--recursive",
            "--always-deduplicate",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::UploadQueue {
                paths,
                recursive: true,
                always_deduplicate: true,
            }) if paths == [PathBuf::from("./first"), PathBuf::from("./second")]
        ));
    }

    #[test]
    fn parses_upload_pause_commands() {
        assert!(matches!(
            Cli::try_parse_from(["photon", "upload-pause"])
                .unwrap()
                .command,
            Some(Command::UploadPause)
        ));
        assert!(matches!(
            Cli::try_parse_from(["photon", "upload-unpause"])
                .unwrap()
                .command,
            Some(Command::UploadUnpause)
        ));
        assert!(matches!(
            Cli::try_parse_from(["photon", "upload-skip", "./photos/one.jpg"])
                .unwrap()
                .command,
            Some(Command::UploadSkip { path }) if path == std::path::Path::new("./photos/one.jpg")
        ));
    }

    #[test]
    fn parses_resume_command() {
        let cli = Cli::try_parse_from(["photon", "resume"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Resume)));
    }

    #[test]
    fn parses_queue_remove_command() {
        let cli = Cli::try_parse_from(["photon", "queue-remove", "./photos/remove.jpg"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::QueueRemove { path }) if path == std::path::Path::new("./photos/remove.jpg")
        ));
    }

    #[test]
    fn parses_album_management_commands() {
        let create =
            Cli::try_parse_from(["photon", "create-album", "Holiday", "media-one"]).unwrap();
        assert!(matches!(
            create.command,
            Some(Command::CreateAlbum { name, media_keys })
                if name == "Holiday" && media_keys == ["media-one"]
        ));

        let add = Cli::try_parse_from([
            "photon",
            "add-to-album",
            "album-key",
            "media-one",
            "media-two",
        ])
        .unwrap();
        assert!(matches!(
            add.command,
            Some(Command::AddToAlbum { album_key, media_keys })
                if album_key == "album-key" && media_keys == ["media-one", "media-two"]
        ));

        let remove =
            Cli::try_parse_from(["photon", "remove-from-album", "album-key", "media-one"]).unwrap();
        assert!(matches!(
            remove.command,
            Some(Command::RemoveFromAlbum { album_key, media_keys })
                if album_key == "album-key" && media_keys == ["media-one"]
        ));
    }
}
