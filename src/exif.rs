#[cfg(test)]
use chrono::Timelike;
use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDateTime, TimeZone};
use exif::{In, Reader, Tag};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

/// Read the best available EXIF capture timestamp from a JPEG or TIFF image.
/// DateTimeOriginal is preferred, followed by DateTimeDigitized and DateTime.
pub fn capture_datetime(path: &Path) -> Option<DateTime<Local>> {
    let file = File::open(path).ok()?;
    let exif = Reader::new()
        .read_from_container(&mut BufReader::new(file))
        .ok()?;

    let candidates = [
        (Tag::DateTimeOriginal, Some(Tag::OffsetTimeOriginal)),
        (Tag::DateTimeDigitized, Some(Tag::OffsetTimeDigitized)),
        (Tag::DateTime, None),
    ];

    for (date_tag, offset_tag) in candidates {
        let Some(field) = exif.get_field(date_tag, In::PRIMARY) else {
            continue;
        };
        let Some(raw) = ascii_value(&field.value) else {
            continue;
        };
        let Ok(raw) = std::str::from_utf8(raw) else {
            continue;
        };
        let value = raw.trim_end_matches('\0').trim();
        let Ok(naive) = NaiveDateTime::parse_from_str(value, "%Y:%m:%d %H:%M:%S") else {
            continue;
        };
        let year = naive.year();
        if !(1900..=Local::now().year() + 2).contains(&year) {
            continue;
        }

        if let Some(offset_tag) = offset_tag {
            if let Some(offset_field) = exif.get_field(offset_tag, In::PRIMARY) {
                if let Some(offset_raw) = ascii_value(&offset_field.value) {
                    if let Ok(offset_raw) = std::str::from_utf8(offset_raw) {
                        if let Some(offset) =
                            parse_utc_offset(offset_raw.trim_end_matches('\0').trim())
                        {
                            if let Some(timestamp) = offset.from_local_datetime(&naive).single() {
                                return Some(timestamp.with_timezone(&Local));
                            }
                        }
                    }
                }
            }
        }

        if let Some(timestamp) = Local.from_local_datetime(&naive).earliest() {
            return Some(timestamp);
        }
    }

    None
}

fn ascii_value(value: &exif::Value) -> Option<&[u8]> {
    match value {
        exif::Value::Ascii(values) => values.first().map(Vec::as_slice),
        _ => None,
    }
}

fn parse_utc_offset(value: &str) -> Option<FixedOffset> {
    let bytes = value.as_bytes();
    if bytes.len() != 6 || !matches!(bytes[0], b'+' | b'-') || bytes[3] != b':' {
        return None;
    }
    let hours = value[1..3].parse::<i32>().ok()?;
    let minutes = value[4..6].parse::<i32>().ok()?;
    if hours > 14 || minutes > 59 {
        return None;
    }
    let mut seconds = hours * 3600 + minutes * 60;
    if bytes[0] == b'-' {
        seconds = -seconds;
    }
    FixedOffset::east_opt(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_datetime_original_from_tiff_exif() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.tiff");
        let mut bytes = vec![
            b'I', b'I', 42, 0, 8, 0, 0, 0, // TIFF header
            1, 0, // IFD0 entries
            0x69, 0x87, 4, 0, 1, 0, 0, 0, 26, 0, 0, 0, // Exif IFD pointer
            0, 0, 0, 0, // next IFD
            1, 0, // EXIF IFD entries
            0x03, 0x90, 2, 0, 20, 0, 0, 0, 44, 0, 0, 0, // DateTimeOriginal
            0, 0, 0, 0, // next IFD
        ];
        bytes.extend_from_slice(b"2024:01:02 03:04:05\0");
        assert_eq!(bytes.len(), 64);
        let mut file = File::create(&path).unwrap();
        file.write_all(&bytes).unwrap();

        let parsed = capture_datetime(&path).unwrap();
        assert_eq!((parsed.year(), parsed.month(), parsed.day()), (2024, 1, 2));
        assert_eq!((parsed.hour(), parsed.minute(), parsed.second()), (3, 4, 5));
    }

    #[test]
    fn returns_none_for_non_exif_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"not an image").unwrap();
        assert!(capture_datetime(&path).is_none());
    }

    #[test]
    fn parses_valid_timezone_offsets() {
        assert_eq!(
            parse_utc_offset("+07:00").unwrap().local_minus_utc(),
            25_200
        );
        assert_eq!(
            parse_utc_offset("-05:30").unwrap().local_minus_utc(),
            -19_800
        );
        assert!(parse_utc_offset("+15:00").is_none());
        assert!(parse_utc_offset("UTC").is_none());
    }
}
