pub mod command;
mod driver;
pub mod tree;

use std::{borrow::Cow, fmt};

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
    pub key: String,
    pub kind: KeyType,
    pub ttl: Ttl,
    pub total_len: u64,
    pub value: RedisValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanPage {
    pub keys: Vec<String>,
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
