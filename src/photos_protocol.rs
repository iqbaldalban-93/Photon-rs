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

pub const CREATE_ALBUM_ENDPOINT: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/8386163679468898444";
pub const ADD_MEDIA_TO_ALBUM_ENDPOINT: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/484917746253879292";
pub const DELETE_ALBUM_ENDPOINT: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/11165707358190966680";
pub const RENAME_ALBUM_ENDPOINT: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/16466587394238175348";

pub fn delete_album_request(album_key: &str) -> Vec<u8> {
    let mut request = Builder::new();
    request.string(1, album_key);
    request.finish()
}

pub fn rename_album_request(album_key: &str, new_name: &str) -> Vec<u8> {
    let mut request = Builder::new();
    request.string(1, album_key);
    request.string(2, new_name);
    request.int(3, 1);
    request.finish()
}

/// Build the private Photos API request that creates an album with initial media.
pub fn create_album_request(album_name: &str, media_keys: &[String], timestamp: i64) -> Vec<u8> {
    let mut request = Builder::new();
    request.string(1, album_name);
    request.int(2, timestamp);
    request.int(3, 1);
    for key in media_keys {
        request.message(4, |item| {
            item.message(1, |media| {
                media.string(1, key);
            });
        });
    }
    request.message(6, |_| {});
    request.message(7, |field| {
        field.int(1, 3);
    });
    request.message(8, |device| {
        device.string(3, DEFAULT_MODEL);
        device.string(4, DEFAULT_MAKE);
        device.int(5, ANDROID_API_VERSION);
    });
    request.finish()
}

/// Build the private Photos API request that adds or removes media from an album.
pub fn album_media_request(
    album_key: &str,
    media_keys: &[String],
    timestamp: i64,
    remove: bool,
) -> Vec<u8> {
    let mut request = Builder::new();
    for key in media_keys {
        request.string(1, key);
    }
    request.string(2, album_key);
    request.message(5, |action| {
        action.int(1, if remove { 1 } else { 2 });
    });
    request.message(6, |device| {
        device.string(3, DEFAULT_MODEL);
        device.string(4, DEFAULT_MAKE);
        device.int(5, ANDROID_API_VERSION);
    });
    request.int(7, timestamp);
    request.finish()
}

pub fn parse_create_album_response(response: &[u8]) -> Result<String, ProtoError> {
    let message = Message::parse(response)?;
    let Some(album) = message.nested(1)? else {
        return Ok(String::new());
    };
    Ok(album.string(1).unwrap_or_default().to_owned())
}

/// Endpoint returning the Google Photos library state, including album metadata.
pub const LIBRARY_STATE_ENDPOINT: &str =
    "https://photosdata-pa.googleapis.com/6439526531001121323/18047484249733410717";

fn lb(field: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    crate::protox::encode_varint(&mut out, (u64::from(field) << 3) | 2);
    crate::protox::encode_varint(&mut out, data.len() as u64);
    out.extend_from_slice(data);
    out
}
fn lv(field: u32, value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    crate::protox::encode_varint(&mut out, u64::from(field) << 3);
    crate::protox::encode_varint(&mut out, value);
    out
}
fn lm(field: u32, parts: Vec<Vec<u8>>) -> Vec<u8> {
    lb(field, &parts.into_iter().flatten().collect::<Vec<_>>())
}
macro_rules! b {
    ($f:expr) => {
        lb($f, &[])
    };
    ($f:expr,$v:expr) => {
        lb($f, $v)
    };
}
macro_rules! v {
    ($f:expr,$v:expr) => {
        lv($f, $v)
    };
}
macro_rules! m { ($f:expr; $($x:expr),* $(,)?) => { lm($f, vec![$($x),*]) }; }
macro_rules! cat { ($($x:expr),* $(,)?) => { vec![$($x),*].into_iter().flatten().collect::<Vec<u8>>() }; }

/// Port of backend.buildLibraryStateRequest from the original Go application.
pub fn library_state_request() -> Vec<u8> {
    let entities = m!(1; b!(1),b!(3),b!(4),m!(5;b!(1),b!(2),b!(3),b!(4),b!(5),b!(7)),b!(6),m!(7;b!(2)),b!(15),b!(16),b!(17),b!(19),b!(20),m!(21;m!(5;b!(3)),b!(6)),b!(25),m!(30;b!(2)),b!(31),b!(32),m!(33;b!(1)),b!(34),b!(36),b!(37),b!(38),b!(39),b!(40),b!(41));
    let ranges = m!(5;
        m!(2;m!(2;m!(3;b!(2)),m!(4;b!(2),b!(4))),m!(4;m!(2;v!(2,1))),m!(5;b!(2)),v!(6,1)),
        m!(3;m!(2;b!(3),b!(4)),m!(3;b!(2),m!(3;v!(2,1),b!(3))),b!(4),m!(5;m!(2;v!(2,1))),b!(7)),
        m!(4;m!(2;b!(2))),
        m!(5;m!(1;m!(2;b!(3),b!(4)),m!(3;b!(2),m!(3;v!(2,1),b!(3)))),v!(3,1)));
    let person_record_a = m!(1;m!(5;b!(1)),b!(6),b!(7));
    let person_record_b = m!(1;m!(5;b!(1)),b!(6),b!(7));
    let person_branch = m!(1;
        person_record_a,b!(2),m!(3;person_record_b,b!(2))
    );
    let people_details = m!(1;m!(3;m!(1;person_branch)));
    let people_related = m!(4;m!(1;b!(2)));
    let people_entry = m!(4;people_details,people_related);
    let people = m!(9;b!(2),m!(3;b!(1),b!(2)),people_entry);
    let library = m!(1;entities,ranges,b!(8),people,m!(11;b!(2),b!(3),m!(4;m!(2;v!(1,1),v!(2,2)))),b!(12),m!(14;b!(2),b!(3),m!(4;m!(2;v!(1,1),v!(2,2)))),m!(15;b!(1),b!(4)),m!(17;b!(1),b!(4)),m!(19;b!(2),b!(3),m!(4;m!(2;v!(1,1),v!(2,2)))),m!(21;b!(1)),b!(22),b!(23),b!(24));
    let media_nested_one = m!(1;m!(1;));
    let media_nested_two = m!(2;media_nested_one);
    let media_path = m!(2;media_nested_two,b!(3));
    let media_filter_a = m!(4;m!(1;b!(1)),b!(3));
    let media_filter_b = m!(5;m!(1;b!(1)),b!(3));
    let media_filters = m!(3;media_filter_a,media_filter_b);
    let media_inner = m!(1;b!(1),media_path,media_filters);
    let media_outer = m!(1;media_inner,b!(2));
    let media_declaration = m!(14;media_outer);
    let media = m!(2;
        m!(1;b!(2),b!(3),b!(4),b!(5),m!(6;b!(1),b!(2),b!(3),b!(4),b!(5),b!(7)),b!(7),b!(8),b!(10),b!(12),m!(13;b!(2),b!(3)),m!(15;b!(1)),b!(18)),
        m!(4;b!(1)),b!(9),m!(11;m!(1;b!(1),b!(4),b!(5),b!(6),b!(9))),
        media_declaration,
        b!(17),m!(18;b!(1),m!(2;b!(1))),m!(20;m!(2;b!(1),b!(2))),b!(22),b!(23),b!(24));
    let album = m!(3;b!(2),
        m!(3;b!(2),b!(3),b!(7),b!(8),m!(14;b!(1)),b!(16),m!(17;b!(2)),b!(18),b!(19),b!(20),b!(21),b!(22),b!(23),m!(27;b!(1),m!(2;b!(1))),b!(29),b!(30),b!(31),b!(32),b!(34),b!(37),b!(38),b!(39),b!(41),m!(43;b!(1)),m!(45;m!(1;b!(1))),m!(46;b!(1),b!(2),b!(3)),b!(47)),
        m!(4;b!(2),m!(3;b!(1)),b!(4),m!(5;b!(1))),b!(7),b!(12),b!(13),
        m!(14;b!(1),m!(2;b!(1),m!(2;b!(1)),b!(3),m!(4;b!(1))),m!(3;b!(1),m!(2;b!(1)),b!(3),b!(4))),
        b!(15),m!(16;b!(1)),b!(18),m!(19;m!(4;b!(2)),m!(6;b!(2),b!(3)),m!(7;b!(2),b!(3)),b!(8),b!(9)),b!(20),b!(22),b!(24),b!(25),b!(26));
    let sync = m!(9;m!(1;m!(2;b!(1),b!(2))),m!(2;m!(3;v!(2,1))),m!(3;b!(2)),b!(4),m!(7;b!(1)),m!(8;v!(1,2),b!(2,&[1,2,3,5,6,7])),b!(9),m!(11;b!(1)));
    let library_flags = cat!(
        v!(4, 2),
        v!(4, 1),
        v!(4, 6),
        v!(4, 8),
        v!(4, 10),
        v!(4, 15),
        v!(4, 18),
        v!(4, 13),
        v!(4, 17),
        v!(4, 19),
        v!(4, 14),
        v!(4, 20)
    );
    let library_extension = m!(1;
        m!(1;library_flags,v!(5,6),v!(6,2),v!(7,1),v!(8,2),
            v!(11,3),v!(12,1),v!(13,3),v!(15,1),v!(16,1),v!(17,1),v!(18,2))
    );
    let library_extension = b!(169945741, &library_extension);
    let printing_flags = cat!(
        v!(4, 2),
        v!(4, 1),
        v!(4, 6),
        v!(4, 8),
        v!(4, 10),
        v!(4, 15),
        v!(4, 18),
        v!(4, 13),
        v!(4, 17),
        v!(4, 19),
        v!(4, 14),
        v!(4, 20)
    );
    let printing_payload = m!(1;
        printing_flags,v!(5,6),v!(6,2),v!(7,1),v!(8,2),
        v!(11,3),v!(12,1),v!(13,3),v!(15,1),v!(16,1),v!(17,1),v!(18,2)
    );
    let printing_options = m!(2; printing_payload);
    let printing_type = m!(3;
        b!(1,b"type.googleapis.com/photos.printing.client.PrintingPromotionSyncOptions"),
        printing_options
    );
    let printing_extension = m!(20;v!(1,1),b!(2,b""),printing_type);
    let feature21 = m!(21;
        m!(2;m!(2;b!(4)),b!(4),b!(5)),
        m!(3;m!(2;v!(1,1)),m!(4;b!(2))),
        m!(5;b!(1)),
        m!(6;b!(1),m!(2;b!(1))),
        m!(7;v!(1,2),
            b!(2,b"\x01\x07\x08\x09\x0a\x0d\x0e\x0f\x11\x13\x14\x16\x17-./01:\x06\x18267;>?@A89<GBED"),
            b!(3,b"\x01")),
        m!(8;
            m!(3;m!(1;m!(1;m!(2;v!(1,1)),m!(4;b!(2)))),b!(3)),
            m!(4;b!(1)),
            m!(5;m!(1;m!(2;v!(1,1)),m!(4;b!(2))))
        ),
        m!(9;b!(1)),
        m!(10;m!(1;b!(1)),b!(3),b!(5),m!(6;b!(1)),b!(7),b!(9),b!(10)),
        b!(11),b!(12),b!(13),b!(14),m!(16;b!(1))
    );
    let empty_nested = m!(1;);
    let nested_once = m!(1;empty_nested.clone());
    let nested_twice = m!(1;nested_once.clone());
    let nested_thrice = m!(1;nested_twice.clone());
    let features = cat!(
        library,
        media,
        album,
        b!(6, b""),
        v!(7, 2),
        sync,
        v!(11, 1),
        v!(11, 2),
        v!(11, 6),
        m!(12;m!(2;b!(1),b!(2)),m!(3;b!(1)),b!(4)),
        b!(13),
        m!(15;m!(3;v!(1,1))),
        m!(18;library_extension),
        m!(19;
            m!(1;b!(1),b!(2)),
            m!(2;cat!(v!(1,1),v!(1,2),v!(1,4),v!(1,6),v!(1,5),v!(1,7))),
            m!(3;b!(1),b!(2)),m!(5;b!(1),b!(2)),m!(6;b!(1)),
            m!(7;b!(1),b!(2)),m!(8;b!(1))
        ),
        printing_extension,
        feature21,
        m!(22;v!(1,1),b!(2,b"107818234414673686888")),
        m!(25;nested_thrice,b!(2)),
        b!(26)
    );
    let top1 = lm(1, vec![features]);
    let top2 = m!(2;nested_twice,b!(2));
    [top1, top2].concat()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_state_request_has_expected_top_level_declarations() {
        let request = library_state_request();
        let parsed = Message::parse(&request).unwrap();
        let state = parsed.nested(1).unwrap().unwrap();
        assert!(state.nested(1).unwrap().is_some());
        assert!(state.nested(2).unwrap().is_some());
        assert!(state.nested(3).unwrap().is_some());
        assert_eq!(state.varint(7), Some(2));
        assert_eq!(state.repeated(11).count(), 3);
        let continuation = parsed.nested(2).unwrap().unwrap();
        assert!(continuation.nested(1).unwrap().is_some());
    }

    #[test]
    fn delete_and_rename_album_requests_match_go_layout() {
        let delete = Message::parse(&delete_album_request("album-key")).unwrap();
        assert_eq!(delete.string(1), Some("album-key"));

        let rename = Message::parse(&rename_album_request("album-key", "New name")).unwrap();
        assert_eq!(rename.string(1), Some("album-key"));
        assert_eq!(rename.string(2), Some("New name"));
        assert_eq!(rename.varint(3), Some(1));
    }

    #[test]
    fn create_album_request_matches_go_field_layout() {
        let keys = vec!["media-one".to_owned(), "media-two".to_owned()];
        let request =
            Message::parse(&create_album_request("Holiday", &keys, 1_700_000_000)).unwrap();
        assert_eq!(request.string(1), Some("Holiday"));
        assert_eq!(request.varint(2), Some(1_700_000_000));
        assert_eq!(request.varint(3), Some(1));
        let items: Vec<_> = request.repeated(4).collect();
        assert_eq!(items.len(), 2);
        for (item, expected) in items.iter().zip(keys.iter()) {
            let Value::Bytes(bytes) = item else {
                panic!("album item must be a message");
            };
            let wrapper = Message::parse(bytes).unwrap();
            assert_eq!(
                wrapper.nested(1).unwrap().unwrap().string(1),
                Some(expected.as_str())
            );
        }
        assert!(request.nested(6).unwrap().is_some());
        assert_eq!(request.nested(7).unwrap().unwrap().varint(1), Some(3));
        let device = request.nested(8).unwrap().unwrap();
        assert_eq!(device.string(3), Some(DEFAULT_MODEL));
        assert_eq!(device.string(4), Some(DEFAULT_MAKE));
        assert_eq!(device.varint(5), Some(ANDROID_API_VERSION as u64));
    }

    #[test]
    fn add_and_remove_album_requests_match_go_field_layout() {
        let keys = vec!["media-one".to_owned(), "media-two".to_owned()];
        for (remove, action) in [(false, 2), (true, 1)] {
            let request =
                Message::parse(&album_media_request("album-key", &keys, 123, remove)).unwrap();
            assert_eq!(request.string(2), Some("album-key"));
            assert_eq!(request.repeated(1).count(), 2);
            assert_eq!(request.nested(5).unwrap().unwrap().varint(1), Some(action));
            assert_eq!(request.varint(7), Some(123));
        }
    }

    #[test]
    fn parses_create_album_key() {
        let mut response = Builder::new();
        response.message(1, |album| {
            album.string(1, "AF1Qip-album");
        });
        assert_eq!(
            parse_create_album_response(&response.finish()).unwrap(),
            "AF1Qip-album"
        );
        assert_eq!(parse_create_album_response(&[]).unwrap(), "");
    }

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
