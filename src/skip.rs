use anyhow::{Context, Result};
use sha1::{Digest, Sha1};
use std::fs;
use std::path::{Path, PathBuf};

/// Cross-process requests to skip files that have not started uploading yet.
pub struct SkipController {
    directory: PathBuf,
}

impl SkipController {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    pub fn default_path() -> Result<PathBuf> {
        Ok(crate::config::config_path()?.with_file_name("upload-skip"))
    }

    pub fn request(&self, path: &Path) -> Result<()> {
        fs::create_dir_all(&self.directory).with_context(|| {
            format!("create upload skip directory {}", self.directory.display())
        })?;
        let marker = self.marker_path(path)?;
        fs::write(&marker, b"skip")
            .with_context(|| format!("write upload skip request for {}", path.display()))
    }

    /// Consume a pending request. Returns true only once for each request.
    pub fn take_requested(&self, path: &Path) -> Result<bool> {
        let marker = self.marker_path(path)?;
        match fs::remove_file(&marker) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error)
                .with_context(|| format!("consume upload skip request for {}", path.display())),
        }
    }

    fn marker_path(&self, path: &Path) -> Result<PathBuf> {
        let normalized = fs::canonicalize(path)
            .with_context(|| format!("resolve upload skip path {}", path.display()))?;
        let digest = Sha1::digest(normalized.to_string_lossy().as_bytes());
        Ok(self.directory.join(format!("{digest:x}.skip")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_request_is_consumed_once_for_exact_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("photo.jpg");
        fs::write(&file, b"photo").unwrap();
        let controller = SkipController::new(dir.path().join("skip"));
        controller.request(&file).unwrap();
        assert!(controller.take_requested(&file).unwrap());
        assert!(!controller.take_requested(&file).unwrap());
    }

    #[test]
    fn skip_request_does_not_match_another_file() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.jpg");
        let second = dir.path().join("second.jpg");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        let controller = SkipController::new(dir.path().join("skip"));
        controller.request(&first).unwrap();
        assert!(!controller.take_requested(&second).unwrap());
        assert!(controller.take_requested(&first).unwrap());
    }
}
