pub mod command;
mod driver;
pub mod tree;

use std::{
    borrow::Cow,
    fmt::{self, Write as _},
};

pub use command::{format_value, tokenize};
pub use driver::{RedisDb, RedisDriver};
pub use tree::{KeyTree, KeyTreeRow};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RedisError {
    Server(String),
    Connection(String),
    InvalidInput(String),
}

impl fmt::Display for RedisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Server(message) | Self::Connection(message) | Self::InvalidInput(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for RedisError {}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum KeyType {
    String,
    Hash,
    List,
    Set,
    ZSet,
    Stream,
    Other(String),
}

impl KeyType {
    pub fn parse(raw: &str) -> Self {
        match raw.to_ascii_lowercase().as_str() {
            "string" => Self::String,
            "hash" => Self::Hash,
            "list" => Self::List,
            "set" => Self::Set,
            "zset" => Self::ZSet,
            "stream" => Self::Stream,
            _ => Self::Other(raw.to_owned()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::String => "String",
            Self::Hash => "Hash",
            Self::List => "List",
            Self::Set => "Set",
            Self::ZSet => "Sorted set",
            Self::Stream => "Stream",
            Self::Other(kind) => kind.as_str(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ttl {
    NoExpiry,
    Seconds(u64),
    Missing,
}

impl Ttl {
    pub(crate) fn from_raw(raw: i64) -> Self {
        match raw {
            ..=-2 => Self::Missing,
            -1 => Self::NoExpiry,
            secs => Self::Seconds(secs as u64),
        }
    }
}

/// A Redis string exactly as stored. Most are UTF-8 text. The rest, such as
/// compressed or serialized data, must stay bytes: turning them into text
/// replaces the bytes that are not UTF-8, and writing that text back would
/// lose the original.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RedisBytes(Vec<u8>);

/// How many bytes a binary value's hex preview shows.
const HEX_PREVIEW: usize = 64;

impl RedisBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The value as text, or `None` when it is not UTF-8.
    pub fn as_text(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }

    pub fn is_text(&self) -> bool {
        self.as_text().is_some()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Text as it is; anything else as "Binary · N bytes · " and a hex
    /// preview of its first bytes.
    pub fn display(&self) -> Cow<'_, str> {
        match self.as_text() {
            Some(text) => Cow::Borrowed(text),
            None => {
                let mut out = format!("Binary · {} bytes · ", self.0.len());
                for (index, byte) in self.0.iter().take(HEX_PREVIEW).enumerate() {
                    if index > 0 {
                        out.push(' ');
                    }
                    out.push_str(&format!("{byte:02x}"));
                }
                if self.0.len() > HEX_PREVIEW {
                    out.push_str(" …");
                }
                Cow::Owned(out)
            }
        }
    }
}

impl AsRef<[u8]> for RedisBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<&str> for RedisBytes {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

impl From<String> for RedisBytes {
    fn from(text: String) -> Self {
        Self(text.into_bytes())
    }
}

impl From<Vec<u8>> for RedisBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

/// A Redis key name stored as its exact bytes. Commands always send the raw
/// bytes; [`RedisKey::display`] formats UTF-8 as text and escapes `\` as `\\`
/// and non-printable or non-UTF-8 bytes as `\xNN`, so distinct keys always
/// have distinct display strings.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RedisKey(RedisBytes);

impl RedisKey {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(RedisBytes::new(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }

    pub fn as_text(&self) -> Option<&str> {
        self.0.as_text()
    }

    pub fn is_text(&self) -> bool {
        self.0.is_text()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn display(&self) -> Cow<'_, str> {
        escape_key_bytes(self.as_bytes())
    }
}

impl fmt::Display for RedisKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display())
    }
}

impl AsRef<[u8]> for RedisKey {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl From<&str> for RedisKey {
    fn from(text: &str) -> Self {
        Self(RedisBytes::from(text))
    }
}

impl From<String> for RedisKey {
    fn from(text: String) -> Self {
        Self(RedisBytes::from(text))
    }
}

impl From<Vec<u8>> for RedisKey {
    fn from(bytes: Vec<u8>) -> Self {
        Self::new(bytes)
    }
}

impl From<&[u8]> for RedisKey {
    fn from(bytes: &[u8]) -> Self {
        Self::new(bytes.to_vec())
    }
}

impl From<RedisBytes> for RedisKey {
    fn from(bytes: RedisBytes) -> Self {
        Self(bytes)
    }
}

pub(crate) fn escape_key_bytes(bytes: &[u8]) -> Cow<'_, str> {
    if let Ok(text) = std::str::from_utf8(bytes)
        && !text.chars().any(|ch| ch == '\\' || ch.is_control())
    {
        return Cow::Borrowed(text);
    }

    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            if ch == '\\' {
                out.push_str("\\\\");
            } else if ch.is_control() {
                let mut buf = [0u8; 4];
                for &byte in ch.encode_utf8(&mut buf).as_bytes() {
                    let _ = write!(out, "\\x{byte:02x}");
                }
            } else {
                out.push(ch);
            }
        }
        for &byte in chunk.invalid() {
            let _ = write!(out, "\\x{byte:02x}");
        }
    }
    Cow::Owned(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamEntry {
    pub id: String,
    pub fields: Vec<(RedisBytes, RedisBytes)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RedisValue {
    String(RedisBytes),
    Hash(Vec<(RedisBytes, RedisBytes)>),
    List(Vec<RedisBytes>),
    Set(Vec<RedisBytes>),
    ZSet(Vec<(RedisBytes, f64)>),
    Stream(Vec<StreamEntry>),
    Unsupported(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyDetails {
    pub key: RedisKey,
    pub kind: KeyType,
    pub ttl: Ttl,
    pub total_len: u64,
    pub value: RedisValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanPage {
    pub keys: Vec<RedisKey>,
    pub next_cursor: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandReply {
    pub text: String,
    pub is_error: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_that_are_not_utf8_stay_bytes_and_display_as_hex() {
        let text = RedisBytes::from("héllo");
        assert_eq!(text.as_text(), Some("héllo"));
        assert_eq!(text.display(), "héllo");

        let gzip = RedisBytes::new(vec![0x1f, 0x8b, 0x08, 0x00, 0xff]);
        assert_eq!(gzip.as_text(), None);
        assert_eq!(gzip.as_bytes(), &[0x1f, 0x8b, 0x08, 0x00, 0xff]);
        assert_eq!(gzip.display(), "Binary · 5 bytes · 1f 8b 08 00 ff");

        let long = RedisBytes::new(vec![0xff; 100]);
        assert!(long.display().ends_with(" …"));
        assert_eq!(long.display().matches("ff").count(), HEX_PREVIEW);
    }

    #[test]
    fn key_escape_preserves_utf8_escapes_bytes_and_backslashes_and_is_injective() {
        let plain = RedisKey::from("user:1:héllo");
        assert_eq!(plain.as_text(), Some("user:1:héllo"));
        assert_eq!(plain.display(), "user:1:héllo");
        assert!(matches!(plain.display(), Cow::Borrowed(_)));

        let binary = RedisKey::new(vec![0xff, 0xfe, b':', b'b', b'l', b'o', b'b']);
        assert_eq!(binary.as_text(), None);
        assert_eq!(binary.display(), r"\xff\xfe:blob");
        assert_eq!(binary.to_string(), r"\xff\xfe:blob");

        let literal_escape = RedisKey::from(r"\xff\xfe:blob");
        assert_eq!(literal_escape.display(), r"\\xff\\xfe:blob");
        assert_ne!(binary.display(), literal_escape.display());

        let backslash = RedisKey::from(r"a\b");
        assert_eq!(backslash.display(), r"a\\b");

        let control = RedisKey::new(vec![b'a', 0x00, b'\n', 0x7f, b'b']);
        assert_eq!(control.display(), r"a\x00\x0a\x7fb");
        assert_ne!(
            control.display(),
            RedisKey::from(r"a\x00\x0a\x7fb").display()
        );

        let mixed = RedisKey::new(b"caf\xc3\xa9:\xff".to_vec());
        assert_eq!(mixed.display(), "café:\\xff");

        let samples: Vec<Vec<u8>> = vec![
            vec![],
            vec![0x00],
            vec![0x0a],
            vec![0x5c],
            vec![0x5c, 0x5c],
            vec![0x7f],
            vec![0x80],
            vec![0xc2, 0x85],
            vec![0xc3, 0x28],
            vec![0xc3, 0xa9],
            vec![0xe2, 0x80],
            vec![0xff],
            vec![0xff, 0xfe],
            b"\\xff".to_vec(),
            b"\\xff\\xfe".to_vec(),
            b"\\\\xff".to_vec(),
            b"\\x00".to_vec(),
            b"\\x7f".to_vec(),
            b"\\xc2\\x85".to_vec(),
            b"a\\b".to_vec(),
            b"a\\\\b".to_vec(),
            b"\xff:blob".to_vec(),
            b"\\xff:blob".to_vec(),
            b"caf\xc3\xa9:\xff".to_vec(),
            b"caf\xc3\xa9:\\xff".to_vec(),
        ];
        let mut seen = std::collections::HashSet::new();
        for sample in &samples {
            let escaped = RedisKey::new(sample.clone()).display().into_owned();
            assert!(
                seen.insert(escaped.clone()),
                "collision for {sample:?} -> {escaped:?}"
            );
            assert_eq!(
                unescape_key(&escaped),
                *sample,
                "escaped form {escaped:?} did not round-trip to {sample:?}"
            );
        }

        for byte in 0u8..=u8::MAX {
            let single = vec![byte];
            let escaped = RedisKey::new(single.clone()).display().into_owned();
            assert_eq!(unescape_key(&escaped), single);
        }
    }

    fn unescape_key(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next().expect("incomplete escape") {
                    '\\' => out.push(b'\\'),
                    'x' => {
                        let hi = chars.next().expect("high hex").to_digit(16).unwrap() as u8;
                        let lo = chars.next().expect("low hex").to_digit(16).unwrap() as u8;
                        out.push((hi << 4) | lo);
                    }
                    other => panic!("unexpected escape \\{other}"),
                }
            } else {
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
        }
        out
    }

    #[test]
    fn key_type_parses_and_uses_plain_labels() {
        assert_eq!(KeyType::parse("string"), KeyType::String);
        assert_eq!(KeyType::String.label(), "String");
        assert_eq!(KeyType::parse("hash").label(), "Hash");
        assert_eq!(KeyType::parse("list").label(), "List");
        assert_eq!(KeyType::parse("set").label(), "Set");
        assert_eq!(KeyType::parse("zset").label(), "Sorted set");
        assert_eq!(KeyType::parse("stream").label(), "Stream");
        assert_eq!(
            KeyType::parse("ReJSON-RL"),
            KeyType::Other("ReJSON-RL".into())
        );
        assert_eq!(KeyType::Other("ReJSON-RL".into()).label(), "ReJSON-RL");
    }

    #[test]
    fn ttl_maps_redis_sentinels() {
        assert_eq!(Ttl::from_raw(-2), Ttl::Missing);
        assert_eq!(Ttl::from_raw(-1), Ttl::NoExpiry);
        assert_eq!(Ttl::from_raw(0), Ttl::Seconds(0));
        assert_eq!(Ttl::from_raw(120), Ttl::Seconds(120));
    }
}
