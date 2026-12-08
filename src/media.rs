use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

const IMAGE_EXTENSIONS: &[&str] = &[
    "avif", "bmp", "gif", "heic", "heif", "ico", "jpg", "jpeg", "png", "tif", "tiff", "webp",
    "cr2", "cr3", "nef", "arw", "orf", "raf", "rw2", "pef", "sr2", "dng",
];

const VIDEO_EXTENSIONS: &[&str] = &[
    "3gp", "3g2", "asf", "avi", "divx", "m2t", "m2ts", "m4v", "mkv", "mmv", "mod", "mov", "mp4",
    "mpg", "mpeg", "mts", "tod", "wmv", "ts",
];

pub fn is_supported_media(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            let ext = ext.to_ascii_lowercase();
            IMAGE_EXTENSIONS.contains(&ext.as_str()) || VIDEO_EXTENSIONS.contains(&ext.as_str())
        })
        .unwrap_or(false)
}

/// Discover supported media. Non-recursive mode examines only direct children.
/// A single file path is accepted regardless of the recursive flag.
pub fn discover(path: &Path, recursive: bool) -> Result<Vec<PathBuf>> {
    if !path.exists() {
        bail!("path does not exist: {}", path.display());
    }

    if path.is_file() {
        return Ok(if is_supported_media(path) {
            vec![path.to_path_buf()]
        } else {
            Vec::new()
        });
    }

    let walker = WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| recursive || entry.depth() <= 1);

    let mut files = Vec::new();
    for entry in walker {
        let entry =
            entry.with_context(|| format!("failed to read directory under {}", path.display()))?;
        if entry.file_type().is_file() && is_supported_media(entry.path()) {
            files.push(entry.into_path());
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_matching_is_case_insensitive() {
        assert!(is_supported_media(Path::new("holiday.JPG")));
        assert!(is_supported_media(Path::new("clip.MP4")));
        assert!(!is_supported_media(Path::new("notes.txt")));
        assert!(!is_supported_media(Path::new("source.ts")));
    }

    #[test]
    fn discovers_direct_children_and_recursively() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("root.jpg"), b"").unwrap();
        std::fs::create_dir(dir.path().join("nested")).unwrap();
        std::fs::write(dir.path().join("nested").join("deep.png"), b"").unwrap();

        assert_eq!(discover(dir.path(), false).unwrap().len(), 1);
        assert_eq!(discover(dir.path(), true).unwrap().len(), 2);
    }
}
