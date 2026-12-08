use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveTime, TimeZone, Timelike};
use regex::Regex;
use std::path::Path;

/// Extract the capture timestamp from common camera and phone filename formats.
/// Date-only names are interpreted as noon, matching the original Go client.
pub fn parse_timestamp_from_filename(path: &Path) -> Option<chrono::DateTime<Local>> {
    let base = path.file_name()?.to_str()?;
    let patterns = [
        (\n            Regex::new(r"(\d{4})(\d{2})(\d{2})[_-](\d{2})(\d{2})(\d{2})\d*").ok()?,\n            false,\n        ),
        (\n            Regex::new(r"(\d{4})-(\d{1,2})-(\d{1,2})(?:[ _-](\d{2})(\d{2})(\d{2})\d*)?").ok()?,\n            false,\n        ),
        (\n            Regex::new(r"(?:^|[^0-9])(\d{4})(\d{2})(\d{2})(\d{2})(\d{2})(\d{2})(?:[^0-9]|$)")\n                .ok()?,\n            false,\n        ),
        (Regex::new(r"(?:^|[^0-9])(1\d{12})(?:[^0-9]|$)").ok()?, true),
    ];

    for (pattern, unix_millis) in patterns {
        let Some(captures) = pattern.captures(base) else {
            continue;
        };

        if unix_millis {
            let Ok(millis) = captures[1].parse::<i64>() else {
                continue;
            };
            let Some(timestamp) = DateTime::<chrono::Utc>::from_timestamp_millis(millis) else {
                continue;
            };
            let local = timestamp.with_timezone(&Local);
            let year = local.year();
            if valid_year(year) {
                return Some(local);
            }
            continue;
        }

        let parse_part = |index: usize| captures.get(index)?.as_str().parse::<u32>().ok();
        let (Some(year), Some(month), Some(day)) =
            (parse_part(1), parse_part(2), parse_part(3))
        else {
            continue;
        };
        let date = match NaiveDate::from_ymd_opt(year as i32, month, day) {
            Some(date) if valid_year(date.year()) => date,
            _ => continue,
        };
        let hour = parse_part(4).unwrap_or(12);
        let minute = parse_part(5).unwrap_or(0);
        let second = parse_part(6).unwrap_or(0);
        let Some(time) = NaiveTime::from_hms_opt(hour, minute, second) else {
            continue;
        };
        let naive = date.and_time(time);
        if let Some(local) = Local.from_local_datetime(&naive).earliest() {
            return Some(local);
        }
    }

    None
}

fn valid_year(year: i32) -> bool {
    (1990..=Local::now().year() + 1).contains(&year)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compact_camera_timestamp() {
        let parsed = parse_timestamp_from_filename(Path::new("IMG_20240102_030405.jpg")).unwrap();
        assert_eq!((parsed.year(), parsed.month(), parsed.day()), (2024, 1, 2));
        assert_eq!(
            (parsed.hour(), parsed.minute(), parsed.second()),
            (3, 4, 5)
        );
    }

    #[test]
    fn parses_date_only_at_noon() {
        let parsed = parse_timestamp_from_filename(Path::new("2024-1-2 holiday.jpg")).unwrap();
        assert_eq!((parsed.year(), parsed.month(), parsed.day()), (2024, 1, 2));
        assert_eq!(parsed.hour(), 12);
    }

    #[test]
    fn rejects_invalid_or_unrelated_names() {
        assert!(parse_timestamp_from_filename(Path::new("notes.txt")).is_none());
        assert!(parse_timestamp_from_filename(Path::new("20241340_bad.jpg")).is_none());
    }

    #[test]
    fn parses_unix_millisecond_timestamp() {
        let parsed = parse_timestamp_from_filename(Path::new("photo_1704164645000.jpg")).unwrap();
        assert_eq!(parsed.timestamp_millis(), 1_704_164_645_000);
    }
}
