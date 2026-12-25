//! S3-compatible object storage: buckets, folders (key prefixes), objects,
//! presigned URLs and file transfers. See "P9: S3 browser" in
//! `docs/plan.md`.

mod client;
mod error;
pub mod paths;
mod transfer;

pub(crate) use self::client::host_and_port;
use std::collections::BTreeMap;

pub use self::{
    client::S3Client,
    error::{Result, S3Error},
    transfer::{Download, Transfer, Upload},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bucket {
    pub name: String,
}

/// An object in a listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub key: String,
    pub size: u64,
    /// Seconds since the Unix epoch.
    pub modified: Option<i64>,
    /// The storage class as the store names it, such as `STANDARD`.
    pub storage_class: Option<String>,
}

/// One page of a folder: the folders right under it, then its objects, each
/// in key order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// Whole prefixes, each with its `/` at the end.
    pub folders: Vec<String>,
    pub objects: Vec<Object>,
    /// Reads the next page. `None` on the last page.
    pub next: Option<String>,
}

/// What `HeadObject` says about an object.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Details {
    pub size: u64,
    pub content_type: Option<String>,
    pub modified: Option<i64>,
    pub storage_class: Option<String>,
    pub etag: Option<String>,
    pub version_id: Option<String>,
    /// Headers that S3 stores with the object, such as `Cache-Control`.
    pub headers: Vec<(&'static str, String)>,
    /// The user metadata, without the `x-amz-meta-` prefix.
    pub metadata: BTreeMap<String, String>,
}

/// `2026-12-11 09:14:02`, in UTC.
pub fn timestamp(seconds: i64) -> String {
    match time::OffsetDateTime::from_unix_timestamp(seconds) {
        Ok(at) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            at.year(),
            u8::from(at.month()),
            at.day(),
            at.hour(),
            at.minute(),
            at.second()
        ),
        Err(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn timestamps_print_in_utc() {
        assert_eq!(super::timestamp(0), "1970-01-01 00:00:00");
        assert_eq!(super::timestamp(1_796_980_442), "2026-12-11 09:14:02");
        assert_eq!(super::timestamp(i64::MAX), "");
    }
}
