use crate::{config::Config, exif, filename};
#[cfg(test)]
use chrono::Datelike;
use std::path::Path;

/// Resolve the timestamp sent with an upload: EXIF first, filename second,
/// then the filesystem modification time.
pub fn resolve_upload_timestamp(path: &Path, modified_unix: i64, config: &Config) -> i64 {
    if config.use_exif_date {
        if let Some(timestamp) = exif::capture_datetime(path) {
            return timestamp.timestamp();
        }
    }
    if config.set_date_from_filename {
        if let Some(timestamp) = filename::parse_timestamp_from_filename(path) {
            return timestamp.timestamp();
        }
    }
    modified_unix
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn filename_date_is_used_when_enabled_and_exif_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("IMG_20240102_030405.jpg");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"not an image").unwrap();
        let config = Config {
            use_exif_date: false,
            set_date_from_filename: true,
            ..Config::default()
        };

        let timestamp = resolve_upload_timestamp(&path, 123, &config);
        let expected = filename::parse_timestamp_from_filename(&path).unwrap();
        assert_eq!(timestamp, expected.timestamp());
        assert_eq!(expected.year(), 2024);
    }

    #[test]
    fn filesystem_time_is_used_when_metadata_options_are_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, b"not an image").unwrap();
        let config = Config {
            use_exif_date: false,
            set_date_from_filename: false,
            ..Config::default()
        };

        assert_eq!(
            resolve_upload_timestamp(&path, 1_700_000_000, &config),
            1_700_000_000
        );
    }
}
