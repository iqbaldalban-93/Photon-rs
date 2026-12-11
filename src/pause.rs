//! Cross-process pause gate for the CLI upload worker pool.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct PauseController {
    path: PathBuf,
}

impl PauseController {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn default_path() -> Result<PathBuf> {
        Ok(crate::config::config_path()?.with_file_name("upload.pause"))
    }

    pub fn pause(&self) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("pause marker has no parent directory")?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create pause marker directory {}", parent.display()))?;
        std::fs::write(&self.path, b"paused")
            .with_context(|| format!("write pause marker {}", self.path.display()))
    }

    pub fn unpause(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("remove pause marker {}", self.path.display()))
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.path.exists()
    }

    /// Wait before starting the next file. In-flight HTTP uploads are not interrupted.
    pub async fn wait_until_unpaused(&self, cancellation: &CancellationToken) -> Result<()> {
        while self.is_paused() {
            tokio::select! {
                _ = cancellation.cancelled() => anyhow::bail!("upload cancelled while paused"),
                _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {}
            }
        }
        if cancellation.is_cancelled() {
            anyhow::bail!("upload cancelled");
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pause_marker_blocks_until_unpaused() {
        let dir = tempfile::tempdir().unwrap();
        let controller = PauseController::new(dir.path().join("upload.pause"));
        let cancellation = CancellationToken::new();
        controller.pause().unwrap();
        assert!(controller.is_paused());

        let waiting = {
            let controller = controller.clone();
            let cancellation = cancellation.clone();
            tokio::spawn(async move { controller.wait_until_unpaused(&cancellation).await })
        };
        tokio::task::yield_now().await;
        controller.unpause().unwrap();
        waiting.await.unwrap().unwrap();
        assert!(!controller.is_paused());
    }

    #[tokio::test]
    async fn cancellation_interrupts_pause_wait() {
        let dir = tempfile::tempdir().unwrap();
        let controller = PauseController::new(dir.path().join("upload.pause"));
        let cancellation = CancellationToken::new();
        controller.pause().unwrap();
        let waiting = {
            let controller = controller.clone();
            let cancellation = cancellation.clone();
            tokio::spawn(async move { controller.wait_until_unpaused(&cancellation).await })
        };
        cancellation.cancel();
        assert!(waiting.await.unwrap().is_err());
    }
}
