use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha1::{Digest, Sha1};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFingerprint {
    pub canonical_path: PathBuf,
    pub size: i64,
    pub mtime: i64,
    pub sha1: Vec<u8>,
}

impl FileFingerprint {
    /// Return the stable history key without reading the file contents.
    pub fn identity(path: &Path) -> Result<(PathBuf, i64, i64)> {
        let metadata =
            fs::metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;
        if !metadata.is_file() {
            bail!("not a regular file: {}", path.display());
        }
        let size = i64::try_from(metadata.len()).context("file is too large to fingerprint")?;
        let modified = metadata
            .modified()
            .with_context(|| format!("failed to read modification time for {}", path.display()))?;
        let mtime = i64::try_from(
            modified
                .duration_since(UNIX_EPOCH)
                .context("file modification time predates Unix epoch")?
                .as_secs(),
        )
        .context("file modification time is out of range")?;

        let mut canonical_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if cfg!(any(target_os = "windows", target_os = "macos")) {
            canonical_path = PathBuf::from(canonical_path.to_string_lossy().to_lowercase());
        }
        Ok((canonical_path, size, mtime))
    }

    pub fn calculate(path: &Path) -> Result<Self> {
        Self::calculate_with_cached_sha1(path, None)
    }

    /// Reuse a previously verified SHA-1 for an unchanged file identity.
    /// Invalid or absent cache values fall back to hashing the file.
    pub fn calculate_with_cached_sha1(path: &Path, cached_sha1: Option<&[u8]>) -> Result<Self> {
        let (canonical_path, size, mtime) = Self::identity(path)?;
        let sha1 = if let Some(cached) = cached_sha1.filter(|value| value.len() == 20) {
            cached.to_vec()
        } else {
            let mut file =
                File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
            let mut hasher = Sha1::new();
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let count = file
                    .read(&mut buffer)
                    .with_context(|| format!("failed to read {}", path.display()))?;
                if count == 0 {
                    break;
                }
                hasher.update(&buffer[..count]);
            }
            hasher.finalize().to_vec()
        };

        Ok(Self {
            canonical_path,
            size,
            mtime,
            sha1,
        })
    }

    pub fn sha1_base64(&self) -> String {
        STANDARD.encode(&self.sha1)
    }

    /// Detect a file that changed after it was scanned or hashed.
    pub fn still_matches(&self, path: &Path) -> Result<bool> {
        let (canonical_path, size, mtime) = Self::identity(path)?;
        Ok(canonical_path == self.canonical_path && size == self.size && mtime == self.mtime)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn calculates_sha1_and_base64_for_file_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        let mut file = File::create(&path).unwrap();
        file.write_all(b"abc").unwrap();

        let fingerprint = FileFingerprint::calculate(&path).unwrap();
        assert_eq!(
            fingerprint.sha1,
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
                0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d
            ]
        );
        assert_eq!(fingerprint.sha1_base64(), "qZk+NkcGgWq6PiVxeFDCbJzQ2J0=");
        assert_eq!(fingerprint.size, 3);
    }

    #[test]
    fn reuses_only_a_sha1_sized_cached_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        fs::write(&path, b"abc").unwrap();
        let expected = FileFingerprint::calculate(&path).unwrap();
        let cached =
            FileFingerprint::calculate_with_cached_sha1(&path, Some(&expected.sha1)).unwrap();
        assert_eq!(cached, expected);

        let cached_digest = [0x5a; 20];
        let reused =
            FileFingerprint::calculate_with_cached_sha1(&path, Some(&cached_digest)).unwrap();
        assert_eq!(reused.sha1, cached_digest);

        let invalid = FileFingerprint::calculate_with_cached_sha1(&path, Some(&[1, 2, 3])).unwrap();
        assert_eq!(invalid, expected);
    }

    #[test]
    fn detects_changes_after_fingerprinting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        fs::write(&path, b"abc").unwrap();
        let fingerprint = FileFingerprint::calculate(&path).unwrap();
        assert!(fingerprint.still_matches(&path).unwrap());

        fs::write(&path, b"changed contents").unwrap();
        assert!(!fingerprint.still_matches(&path).unwrap());
    }

    #[test]
    fn rejects_directories() {
        let dir = tempfile::tempdir().unwrap();
        assert!(FileFingerprint::calculate(dir.path()).is_err());
    }
}
