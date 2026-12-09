//! Minimal Protocol Buffers wire codec used by Photon’s private Google Photos API.
//!
//! This intentionally supports the wire types used by the API (0, 1, 2, and 5)
//! without introducing generated-code or runtime dependencies.

use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub number: u32,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Varint(u64),
    Fixed64(u64),
    Bytes(Vec<u8>),
    Fixed32(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Message {
    fields: BTreeMap<u32, Vec<Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    Truncated,
    InvalidFieldNumber,
    UnsupportedWireType(u8),
    LengthOverflow,
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "truncated Protocol Buffers message"),
            Self::InvalidFieldNumber => write!(f, "invalid Protocol Buffers field number"),
            Self::UnsupportedWireType(wire) => {
                write!(f, "unsupported Protocol Buffers wire type {wire}")
            }
            Self::LengthOverflow => write!(f, "Protocol Buffers field length overflow"),
        }
    }
}

impl std::error::Error for ProtoError {}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Builder {
    fields: Vec<(u32, Value)>,
}

impl Builder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn varint(&mut self, number: u32, value: u64) -> &mut Self {
        self.fields.push((number, Value::Varint(value)));
        self
    }

    pub fn int(&mut self, number: u32, value: i64) -> &mut Self {
        self.varint(number, value as u64)
    }

    pub fn boolean(&mut self, number: u32, value: bool) -> &mut Self {
        self.varint(number, u64::from(value))
    }

    pub fn bytes(&mut self, number: u32, value: impl AsRef<[u8]>) -> &mut Self {
        self.fields
            .push((number, Value::Bytes(value.as_ref().to_vec())));
        self
    }

    pub fn string(&mut self, number: u32, value: &str) -> &mut Self {
        self.bytes(number, value.as_bytes())
    }

    pub fn message(&mut self, number: u32, build: impl FnOnce(&mut Builder)) -> &mut Self {
        let mut nested = Builder::new();
        build(&mut nested);
        self.bytes(number, nested.finish())
    }

    pub fn finish(&self) -> Vec<u8> {
        let mut fields = self.fields.clone();
        fields.sort_by_key(|(number, _)| *number);
        let mut out = Vec::new();
        for (number, value) in fields {
            let wire = match &value {
                Value::Varint(_) => 0,
                Value::Fixed64(_) => 1,
                Value::Bytes(_) => 2,
                Value::Fixed32(_) => 5,
            };
            encode_varint(&mut out, (u64::from(number) << 3) | wire);
            match value {
                Value::Varint(value) => encode_varint(&mut out, value),
                Value::Fixed64(value) => out.extend_from_slice(&value.to_le_bytes()),
                Value::Bytes(value) => {
                    encode_varint(&mut out, value.len() as u64);
                    out.extend_from_slice(&value);
                }
                Value::Fixed32(value) => out.extend_from_slice(&value.to_le_bytes()),
            }
        }
        out
    }
}

impl Message {
    pub fn parse(mut input: &[u8]) -> Result<Self, ProtoError> {
        let mut message = Self::default();
        while !input.is_empty() {
            let tag = take_varint(&mut input)?;
            let number = u32::try_from(tag >> 3).map_err(|_| ProtoError::InvalidFieldNumber)?;
            if number == 0 {
                return Err(ProtoError::InvalidFieldNumber);
            }
            let wire = (tag & 7) as u8;
            let value = match wire {
                0 => Value::Varint(take_varint(&mut input)?),
                1 => {
                    if input.len() < 8 {
                        return Err(ProtoError::Truncated);
                    }
                    let (head, tail) = input.split_at(8);
                    input = tail;
                    Value::Fixed64(u64::from_le_bytes(head.try_into().expect("length checked")))
                }
                2 => {
                    let length = usize::try_from(take_varint(&mut input)?)
                        .map_err(|_| ProtoError::LengthOverflow)?;
                    if length > input.len() {
                        return Err(ProtoError::Truncated);
                    }
                    let (head, tail) = input.split_at(length);
                    input = tail;
                    Value::Bytes(head.to_vec())
                }
                5 => {
                    if input.len() < 4 {
                        return Err(ProtoError::Truncated);
                    }
                    let (head, tail) = input.split_at(4);
                    input = tail;
                    Value::Fixed32(u32::from_le_bytes(head.try_into().expect("length checked")))
                }
                other => return Err(ProtoError::UnsupportedWireType(other)),
            };
            message.fields.entry(number).or_default().push(value);
        }
        Ok(message)
    }

    pub fn first(&self, number: u32) -> Option<&Value> {
        self.fields.get(&number)?.first()
    }

    pub fn varint(&self, number: u32) -> Option<u64> {
        match self.first(number)? {
            Value::Varint(value) => Some(*value),
            _ => None,
        }
    }

    pub fn bytes(&self, number: u32) -> Option<&[u8]> {
        match self.first(number)? {
            Value::Bytes(value) => Some(value),
            _ => None,
        }
    }

    pub fn string(&self, number: u32) -> Option<&str> {
        std::str::from_utf8(self.bytes(number)?).ok()
    }

    /// Parse the first length-delimited occurrence, ignoring occurrences with
    /// another wire type. This matches the tolerant field scan used by the Go port.
    pub fn nested(&self, number: u32) -> Result<Option<Self>, ProtoError> {
        self.repeated(number)
            .find_map(|value| match value {
                Value::Bytes(bytes) => Some(bytes.as_slice()),
                _ => None,
            })
            .map(Self::parse)
            .transpose()
    }

    pub fn repeated(&self, number: u32) -> impl Iterator<Item = &Value> {
        self.fields.get(&number).into_iter().flatten()
    }
}

pub(crate) fn encode_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn take_varint(input: &mut &[u8]) -> Result<u64, ProtoError> {
    let mut value = 0_u64;
    for shift in (0..=63).step_by(7) {
        let byte = *input.first().ok_or(ProtoError::Truncated)?;
        *input = &input[1..];
        if shift == 63 && byte > 1 {
            return Err(ProtoError::Truncated);
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
    }
    Err(ProtoError::Truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_google_photos_upload_token_request() {
        let mut builder = Builder::new();
        builder
            .int(1, 2)
            .int(2, 2)
            .int(3, 1)
            .int(4, 3)
            .int(7, 123_456);
        let encoded = builder.finish();
        let parsed = Message::parse(&encoded).unwrap();
        assert_eq!(parsed.varint(1), Some(2));
        assert_eq!(parsed.varint(4), Some(3));
        assert_eq!(parsed.varint(7), Some(123_456));
    }

    #[test]
    fn supports_nested_and_repeated_fields() {
        let mut builder = Builder::new();
        builder.message(1, |nested| {
            nested.bytes(1, [1, 2, 3]);
        });
        builder.message(1, |nested| {
            nested.string(2, "second");
        });
        let parsed = Message::parse(&builder.finish()).unwrap();
        assert_eq!(parsed.repeated(1).count(), 2);
        assert_eq!(
            parsed.nested(1).unwrap().unwrap().bytes(1),
            Some(&[1, 2, 3][..])
        );
    }

    #[test]
    fn nested_skips_same_number_fields_with_non_message_wire_types() {
        let mut builder = Builder::new();
        builder.varint(1, 7);
        builder.message(1, |nested| {
            nested.string(2, "valid");
        });
        let parsed = Message::parse(&builder.finish()).unwrap();
        assert_eq!(
            parsed.nested(1).unwrap().unwrap().string(2),
            Some("valid")
        );
    }

    #[test]
    fn supports_all_standard_wire_types_used_by_google_protobuf() {
        let mut raw = vec![0x09];
        raw.extend_from_slice(&42_u64.to_le_bytes());
        raw.extend_from_slice(&[0x15, 7, 0, 0, 0]);
        let parsed = Message::parse(&raw).unwrap();
        assert_eq!(parsed.first(1), Some(&Value::Fixed64(42)));
        assert_eq!(parsed.first(2), Some(&Value::Fixed32(7)));
    }

    #[test]
    fn rejects_truncated_and_invalid_messages() {
        assert_eq!(
            Message::parse(&[0x0a, 0x05, 1]).unwrap_err(),
            ProtoError::Truncated
        );
        assert_eq!(
            Message::parse(&[0x00]).unwrap_err(),
            ProtoError::InvalidFieldNumber
        );
        assert_eq!(
            Message::parse(&[0x0e]).unwrap_err(),
            ProtoError::UnsupportedWireType(6)
        );
    }

    #[test]
    fn negative_int64_uses_protobuf_twos_complement_varint() {
        let mut builder = Builder::new();
        builder.int(1, -1);
        let parsed = Message::parse(&builder.finish()).unwrap();
        assert_eq!(parsed.varint(1), Some(u64::MAX));
    }
}
