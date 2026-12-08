use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

mod config;
mod media;
mod filename;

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
            config::save(&path, &settings)?;
            println!("Configuration ready: {}", path.display());
        }
        Some(Command::ConfigShow) => {
            let path = config::config_path()?;
            let settings = config::load(&path)?;
            print!("{}", toml::to_string_pretty(&settings)?);
        }
        None => {
            println!("Photon-rs foundation. Run 'photon --help' to see available commands.");
        }
    }

    Ok(())
}
