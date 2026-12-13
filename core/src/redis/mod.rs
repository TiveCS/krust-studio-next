//! Redis driver, `:`-delimited key tree, and command console helpers.

pub mod command;
mod driver;
pub mod tree;

use std::fmt;

pub use command::{format_value, tokenize};
pub use driver::RedisDriver;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamEntry {
    pub id: String,
    pub fields: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RedisValue {
    String(String),
    Hash(Vec<(String, String)>),
    List(Vec<String>),
    Set(Vec<String>),
    ZSet(Vec<(String, f64)>),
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
