use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

mod config;
mod media;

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
        None => {
            println!("Photon-rs foundation. Run 'photon --help' to see available commands.");
        }
    }

    Ok(())
}
