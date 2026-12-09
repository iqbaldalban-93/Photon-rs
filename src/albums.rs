
pub const ALBUM_BATCH_SIZE: usize = 500;
pub const ALBUM_LIMIT: usize = 20_000;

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

#[cfg(test)]
mod tests {
    use super::*;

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
