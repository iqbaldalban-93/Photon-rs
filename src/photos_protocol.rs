//! Wire payloads for the Google Photos upload endpoints.
//!
//! Endpoint URLs and authentication are kept in a separate HTTP client layer.

use crate::protox::{Builder, Message, ProtoError, Value};

pub const DEFAULT_MODEL: &str = "Pixel XL";
pub const DEFAULT_MAKE: &str = "Google";
pub const ANDROID_API_VERSION: i64 = 28;
pub const COMMIT_TIMESTAMP_FIELD: i64 = 46_000_000;

pub fn upload_token_request(file_size: i64) -> Vec<u8> {
    let mut request = Builder::new();
    request
        .int(1, 2)
        .int(2, 2)
        .int(3, 1)
        .int(4, 3)
        .int(7, file_size);
    request.finish()
}

pub fn hash_check_request(sha1: &[u8]) -> Vec<u8> {
    let mut request = Builder::new();
    request.message(1, |outer| {
        outer.message(1, |inner| {
            inner.bytes(1, sha1);
        });
        outer.message(2, |_| {});
    });
    request.finish()
}

pub fn commit_request(
    finalize_token: &[u8],
    file_name: &str,
    sha1: &[u8],
    upload_timestamp: i64,
    model: &str,
    quality: i64,
) -> Vec<u8> {
    let mut request = Builder::new();
    request.message(1, |media| {
        media.bytes(1, finalize_token);
        media.string(2, file_name);
        media.bytes(3, sha1);
        media.message(4, |timestamp| {
            timestamp.int(1, upload_timestamp);
            timestamp.int(2, COMMIT_TIMESTAMP_FIELD);
        });
        media.int(7, quality);
        media.int(10, 1);
    });
    request.message(2, |device| {
        device.string(3, model);
        device.string(4, DEFAULT_MAKE);
        device.int(5, ANDROID_API_VERSION);
    });
    request.bytes(3, [1, 3]);
    request.finish()
}

pub fn parse_hash_check_response(response: &[u8]) -> Result<Option<String>, ProtoError> {
    let message = Message::parse(response)?;
    let Some(outer) = message.nested(1)? else {
        return Ok(None);
    };
    let Some(matches) = outer.nested(2)? else {
        return Ok(None);
    };
    let Some(media) = matches.nested(2)? else {
        return Ok(None);
    };
    Ok(media
        .string(1)
        .filter(|key| !key.is_empty())
        .map(str::to_owned))
}

pub fn parse_commit_response(response: &[u8]) -> Result<String, ProtoError> {
    let message = Message::parse(response)?;
    for item in message.repeated(1) {
        let Value::Bytes(item_bytes) = item else {
            continue;
        };
        let item = Message::parse(item_bytes)?;
        let Some(result) = item.nested(3)? else {
            continue;
        };
        if let Some(key) = result.string(1).filter(|key| !key.is_empty()) {
            return Ok(key.to_owned());
        }
    }
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_token_request_matches_go_field_layout() {
        let parsed = Message::parse(&upload_token_request(1234)).unwrap();
        assert_eq!(parsed.varint(1), Some(2));
        assert_eq!(parsed.varint(2), Some(2));
        assert_eq!(parsed.varint(3), Some(1));
        assert_eq!(parsed.varint(4), Some(3));
        assert_eq!(parsed.varint(7), Some(1234));
    }

    #[test]
    fn hash_check_request_contains_sha1_in_nested_field_one() {
        let sha1 = [9_u8; 20];
        let request = Message::parse(&hash_check_request(&sha1)).unwrap();
        let outer = request.nested(1).unwrap().unwrap();
        let hash = outer.nested(1).unwrap().unwrap();
        assert_eq!(hash.bytes(1), Some(&sha1[..]));
        assert!(outer.nested(2).unwrap().is_some());
    }

    #[test]
    fn commit_request_contains_media_and_device_metadata() {
        let request = Message::parse(&commit_request(
            b"finalize",
            "photo.jpg",
            &[1, 2, 3],
            1_700_000_000,
            DEFAULT_MODEL,
            3,
        ))
        .unwrap();
        let media = request.nested(1).unwrap().unwrap();
        assert_eq!(media.bytes(1), Some(&b"finalize"[..]));
        assert_eq!(media.string(2), Some("photo.jpg"));
        assert_eq!(media.bytes(3), Some(&[1, 2, 3][..]));
        let timestamp = media.nested(4).unwrap().unwrap();
        assert_eq!(timestamp.varint(1), Some(1_700_000_000));
        assert_eq!(timestamp.varint(2), Some(COMMIT_TIMESTAMP_FIELD as u64));
        assert_eq!(media.varint(7), Some(3));
        assert_eq!(media.varint(10), Some(1));
        let device = request.nested(2).unwrap().unwrap();
        assert_eq!(device.string(3), Some(DEFAULT_MODEL));
        assert_eq!(device.string(4), Some(DEFAULT_MAKE));
        assert_eq!(device.varint(5), Some(ANDROID_API_VERSION as u64));
        assert_eq!(request.bytes(3), Some(&[1, 3][..]));
    }

    #[test]
    fn parses_hash_and_commit_responses() {
        let mut hash = Builder::new();
        hash.message(1, |outer| {
            outer.message(2, |matches| {
                matches.message(2, |media| {
                    media.string(1, "media-key");
                });
            });
        });
        assert_eq!(
            parse_hash_check_response(&hash.finish()).unwrap(),
            Some("media-key".into())
        );

        let mut commit = Builder::new();
        commit.message(1, |item| {
            item.message(3, |result| {
                result.string(1, "committed-key");
            });
        });
        assert_eq!(
            parse_commit_response(&commit.finish()).unwrap(),
            "committed-key"
        );
    }
}
