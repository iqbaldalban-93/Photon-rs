use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::Read;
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
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            let ext = ext.to_ascii_lowercase();
            IMAGE_EXTENSIONS.contains(&ext.as_str()) || VIDEO_EXTENSIONS.contains(&ext.as_str())
        })
        .unwrap_or(false);
    if !extension {
        return false;
    }
    matches_ambiguous_video_extension(path)
}

/// Photon checks the file signature for extensions that commonly collide with source files.
fn matches_ambiguous_video_extension(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "ts" => {
            let Some(bytes) = read_header(path) else {
                return true;
            };
            (!bytes.is_empty() && bytes[0] == 0x47 && (bytes.len() < 189 || bytes[188] == 0x47))
                || (bytes.len() >= 197 && bytes[4] == 0x47 && bytes[196] == 0x47)
        }
        "mod" | "tod" => {
            let Some(bytes) = read_header(path) else {\n                return true;\n            };
            bytes.len() >= 4 && bytes[0..3] == [0, 0, 1]
        }
        _ => true,
    }
}

fn read_header(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let mut bytes = [0u8; 197];
    let count = file.read(&mut bytes).ok()?;
    Some(bytes[..count].to_vec())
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
    fn ambiguous_video_extensions_require_video_signatures() {
        let dir = tempfile::tempdir().unwrap();
        let ts = dir.path().join("capture.ts");
        std::fs::write(&ts, vec![0x47; 197]).unwrap();
        assert!(is_supported_media(&ts));
        let source = dir.path().join("source.ts");
        std::fs::write(&source, b"const answer = 42;").unwrap();
        assert!(!is_supported_media(&source));
        let mod_file = dir.path().join("capture.mod");
        std::fs::write(&mod_file, [0, 0, 1, 0xBA]).unwrap();
        assert!(is_supported_media(&mod_file));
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
