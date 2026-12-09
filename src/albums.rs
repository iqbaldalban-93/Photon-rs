use crate::protox::{Message, ProtoError, Value};

pub const ALBUM_BATCH_SIZE: usize = 500;
pub const ALBUM_LIMIT: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumInfo {
    pub key: String,
    pub name: String,
    pub item_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumBatch {
    pub name: String,
    pub start: usize,
    pub end: usize,
    pub is_first_of_album: bool,
}

/// Plan API batches without copying media keys. Every album holds at most 20,000 items.
pub fn plan_album_batches(media_count: usize, base_name: &str) -> Vec<AlbumBatch> {
    if media_count == 0 {
        return Vec::new();
    }
    let split = media_count > ALBUM_LIMIT;
    let mut batches = Vec::new();
    let mut album_index = 0;
    let mut album_start = 0;

    while album_start < media_count {
        album_index += 1;
        let album_end = (album_start + ALBUM_LIMIT).min(media_count);
        let name = if split {
            format!("{base_name} ({album_index})")
        } else {
            base_name.to_owned()
        };
        let mut start = album_start;
        while start < album_end {
            let end = (start + ALBUM_BATCH_SIZE).min(album_end);
            batches.push(AlbumBatch {
                name: name.clone(),
                start,
                end,
                is_first_of_album: start == album_start,
            });
            start = end;
        }
        album_start = album_end;
    }
    batches
}

/// Parse album metadata from the Google Photos library-state response.
pub fn parse_library_state_albums(data: &[u8]) -> Result<Vec<AlbumInfo>, ProtoError> {
    let state = Message::parse(data)?
        .nested(1)?
        .ok_or(ProtoError::Truncated)?;
    let mut albums = Vec::new();
    for value in state.repeated(3) {
        let Value::Bytes(entry_bytes) = value else {
            continue;
        };
        let entry = Message::parse(entry_bytes)?;
        // Match the Go parser's last-value-wins behavior for duplicate scalar fields.
        let key = entry
            .repeated(1)
            .filter_map(|value| match value {
                Value::Bytes(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
                _ => None,
            })
            .last()
            .unwrap_or_default();
        if key.is_empty() {
            continue;
        }
        let mut info = AlbumInfo {
            key,
            name: String::new(),
            item_count: 0,
        };
        for value in entry.repeated(2) {
            let Value::Bytes(metadata_bytes) = value else {
                continue;
            };
            let metadata = Message::parse(metadata_bytes)?;
            for value in metadata.repeated(5) {
                if let Value::Bytes(name) = value {
                    info.name = String::from_utf8_lossy(name).into_owned();
                }
            }
            for value in metadata.repeated(7) {
                if let Value::Varint(count) = value {
                    info.item_count = *count as i64;
                }
            }
        }
        albums.push(info);
    }
    Ok(albums)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protox::Builder;

    #[test]
    fn parses_album_metadata_from_library_state() {
        let mut response = Builder::new();
        response.message(1, |state| {
            state.message(3, |album| {
                album.string(1, "AF1Qip-album");
                album.message(2, |metadata| {
                    metadata.string(5, "Holiday");
                    metadata.int(7, 42);
                });
            });
            state.message(3, |album| {
                album.string(1, "AF1Qip-empty-name");
            });
            state.message(3, |album| {
                album.string(2, "missing-key");
            });
        });
        assert_eq!(
            parse_library_state_albums(&response.finish()).unwrap(),
            vec![
                AlbumInfo {
                    key: "AF1Qip-album".into(),
                    name: "Holiday".into(),
                    item_count: 42,
                },
                AlbumInfo {
                    key: "AF1Qip-empty-name".into(),
                    name: String::new(),
                    item_count: 0,
                },
            ]
        );
    }

    #[test]
    fn duplicate_scalar_fields_use_the_last_value_like_go_parser() {
        let mut response = Builder::new();
        response.message(1, |state| {
            state.message(3, |album| {
                album.string(1, "old-key");
                album.string(1, "new-key");
                album.message(2, |metadata| {
                    metadata.string(5, "Old name");
                    metadata.string(5, "New name");
                    metadata.int(7, 2);
                    metadata.int(7, 9);
                });
            });
        });
        assert_eq!(
            parse_library_state_albums(&response.finish()).unwrap(),
            vec![AlbumInfo {
                key: "new-key".into(),
                name: "New name".into(),
                item_count: 9,
            }]
        );
    }

    #[test]
    fn rejects_library_state_without_state_field() {
        assert_eq!(
            parse_library_state_albums(&[]).unwrap_err(),
            ProtoError::Truncated
        );
    }

    #[test]
    fn empty_input_produces_no_batches() {
        assert!(plan_album_batches(0, "Holiday").is_empty());
    }

    #[test]
    fn batches_are_capped_at_500_items() {
        let batches = plan_album_batches(501, "Holiday");
        assert_eq!((batches[0].start, batches[0].end), (0, 500));
        assert_eq!((batches[1].start, batches[1].end), (500, 501));
        assert!(batches[0].is_first_of_album);
        assert!(!batches[1].is_first_of_album);
        assert_eq!(batches[0].name, "Holiday");
    }

    #[test]
    fn albums_split_at_20000_items() {
        let batches = plan_album_batches(20_001, "Holiday");
        assert_eq!(batches.len(), 41);
        assert_eq!(batches[39].end - batches[39].start, 500);
        assert_eq!(batches[40].start, 20_000);
        assert_eq!(batches[40].end, 20_001);
        assert_eq!(batches[0].name, "Holiday (1)");
        assert_eq!(batches[40].name, "Holiday (2)");
        assert!(batches[40].is_first_of_album);
    }

    #[test]
    fn exact_album_limit_does_not_add_suffix() {
        let batches = plan_album_batches(ALBUM_LIMIT, "Holiday");
        assert_eq!(batches.len(), 40);
        assert!(batches.iter().all(|batch| batch.name == "Holiday"));
        assert_eq!(batches.last().unwrap().end, ALBUM_LIMIT);
    }

    #[test]
    fn multiple_album_split_preserves_contiguous_ranges() {
        let count = 40_501;
        let batches = plan_album_batches(count, "Archive");
        assert_eq!(batches.first().unwrap().start, 0);
        assert_eq!(batches.last().unwrap().end, count);
        for pair in batches.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        assert_eq!(batches.iter().filter(|b| b.is_first_of_album).count(), 3);
        assert_eq!(batches.last().unwrap().name, "Archive (3)");
    }
}
