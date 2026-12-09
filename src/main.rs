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
    progress: Option<upload::ProgressCallback>,
}

fn spawn_upload_task(
    tasks: &mut tokio::task::JoinSet<(PathBuf, Result<upload::UploadOutcome>)>,
    context: UploadTaskContext,
    file: PathBuf,
) {
    tasks.spawn(async move {
        let result = context
            .pipeline
            .upload(
                &file,
                &context.account,
                &context.config,
                context.always_deduplicate,
                &context.cancellation,
                context.progress,
            )
            .await;
        (file, result)
    });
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
            let context = UploadTaskContext {
                pipeline,
                account,
                config: settings.clone(),
                always_deduplicate,
                cancellation: cancellation.clone(),
                progress: Some(progress.clone()),
            };
            let mut pending = files.into_iter();
            let mut tasks = tokio::task::JoinSet::new();
            let workers = usize::from(settings.upload_threads).clamp(1, 32);
            for _ in 0..workers {
                if let Some(file) = pending.next() {
                    spawn_upload_task(&mut tasks, context.clone(), file);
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
                        spawn_upload_task(&mut tasks, context.clone(), file);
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

        let remove = Cli::try_parse_from(["photon", "remove-from-album", "album-key", "media-one"])
            .unwrap();
        assert!(matches!(
            remove.command,
            Some(Command::RemoveFromAlbum { album_key, media_keys })
                if album_key == "album-key" && media_keys == ["media-one"]
        ));
    }
}
