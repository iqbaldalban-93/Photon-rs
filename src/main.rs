use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use tokio_util::sync::CancellationToken;

pub mod albums;
pub mod auth;
mod config;
mod exif;
mod filename;
pub mod fingerprint;
pub mod google_photos;
pub mod history;
mod media;
mod metadata;
pub mod photos_protocol;
pub mod protox;
pub mod upload;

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
    /// Parse a capture date from a media filename.
    DateFromFilename { path: PathBuf },
    /// Read an EXIF capture date from a JPEG or TIFF image.
    ExifDate { path: PathBuf },
    /// Resolve the upload timestamp using configured EXIF/filename preferences.
    ResolveDate { path: PathBuf },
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
    /// List albums from the selected Google Photos account.
    ListAlbums,
    /// Print the number of upload-history records stored locally.
    HistoryCount,
    /// Calculate a file's SHA-1 fingerprint and upload hash.
    Fingerprint { path: PathBuf },
}

#[tokio::main]
async fn spawn_upload_task(
    tasks: &mut tokio::task::JoinSet<(PathBuf, Result<upload::UploadOutcome>)>,
    pipeline: Arc<upload::UploadPipeline>,
    file: PathBuf,
    account: String,
    config: config::Config,
    always_deduplicate: bool,
    cancellation: CancellationToken,
    progress: Option<upload::ProgressCallback>,
) {
    tasks.spawn(async move {
        let result = pipeline
            .upload(
                &file,
                &account,
                &config,
                always_deduplicate,
                &cancellation,
                progress,
            )
            .await;
        (file, result)
    });
}

fn main() -> Result<()> {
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
        Some(Command::Upload {
            path,
            recursive,
            always_deduplicate,
        }) => {
            let settings = config::load(&config::config_path()?)?;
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
            let files = media::discover(&path, recursive || settings.recursive)?;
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
            let mut pending = files.into_iter();
            let mut tasks = tokio::task::JoinSet::new();
            let workers = usize::from(settings.upload_threads).clamp(1, 32);
            for _ in 0..workers {
                if let Some(file) = pending.next() {
                    spawn_upload_task(
                        &mut tasks,
                        pipeline.clone(),
                        file,
                        account.clone(),
                        settings.clone(),
                        always_deduplicate,
                        cancellation.clone(),
                        Some(progress.clone()),
                    );
                }
            }
            let mut uploaded = 0usize;
            let mut duplicates = 0usize;
            let mut failures = Vec::new();
            while let Some(joined) = tasks.join_next().await {
                match joined {
                    Ok((file, Ok(outcome))) => {
                        if outcome.uploaded {
                            uploaded += 1;
                        } else if outcome.already_in_library {
                            duplicates += 1;
                        }
                        println!("Completed {} ({})", file.display(), outcome.media_key);
                    }
                    Ok((file, Err(error))) => {
                        if cancellation.is_cancelled() {
                            eprintln!("Cancelled {}: {error}", file.display());
                        } else {
                            failures.push(format!("{}: {error:#}", file.display()));
                        }
                    }
                    Err(error) => failures.push(format!("upload worker failed: {error}")),
                }
                if !cancellation.is_cancelled() {
                    if let Some(file) = pending.next() {
                        spawn_upload_task(
                            &mut tasks,
                            pipeline.clone(),
                            file,
                            account.clone(),
                            settings.clone(),
                            always_deduplicate,
                            cancellation.clone(),
                            Some(progress.clone()),
                        );
                    }
                }
            }
            let skipped = pending.count();
            signal_task.abort();
            println!(
                "Complete: {uploaded} uploaded, {duplicates} already in library, {skipped} not started."
            );
            if !failures.is_empty() {
                anyhow::bail!(
                    "{} upload(s) failed:\n{}",
                    failures.len(),
                    failures.join("\n")
                );
            }
            if cancellation.is_cancelled() {
                anyhow::bail!("upload cancelled");
            }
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
