//! Uploads and downloads. A transfer streams between a file and the store,
//! so no object is ever held in memory whole.

use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use aws_sdk_s3::{
    primitives::{ByteStream, Length},
    types::{CompletedMultipartUpload, CompletedPart},
};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use tokio::{fs::File, io::AsyncWriteExt as _, sync::watch};

use super::{Result, S3Client, S3Error, paths};

/// A larger file goes up in parts.
const MULTIPART_FROM: u64 = 16 * MIB;
/// The size of a part, unless the file needs bigger ones.
const PART: u64 = 8 * MIB;
/// S3 takes at most this many parts.
const MAX_PARTS: u64 = 10_000;
/// Parts of one file on their way at once.
const PARTS_AT_ONCE: usize = 4;
const MIB: u64 = 1024 * 1024;

/// How far a transfer is, and its stop switch. Shared by the view and the
/// task that runs it.
#[derive(Debug)]
pub struct Transfer {
    done: AtomicU64,
    stop: watch::Sender<bool>,
}

impl Default for Transfer {
    fn default() -> Self {
        Self {
            done: AtomicU64::new(0),
            stop: watch::Sender::new(false),
        }
    }
}

impl Transfer {
    /// Bytes moved so far.
    pub fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    /// Stops the transfer. What it left behind is cleaned up.
    pub fn cancel(&self) {
        self.stop.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.stop.borrow()
    }

    fn add(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    async fn cancelled(&self) {
        let mut stop = self.stop.subscribe();
        // The sender lives in `self`, so this ends only on a cancel.
        let _ = stop.wait_for(|stopped| *stopped).await;
    }

    /// Runs `work` until it ends or the user cancels.
    async fn run<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            biased;
            () = self.cancelled() => Err(S3Error::Cancelled),
            result = work => result,
        }
    }
}

/// A file to upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upload {
    pub path: PathBuf,
    pub key: String,
    pub size: u64,
}

/// An object to download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    pub key: String,
    pub path: PathBuf,
    pub size: u64,
}

fn file_error(what: &str, path: &Path, error: impl std::fmt::Display) -> S3Error {
    S3Error::File(format!("could not {what} {}: {error}", path.display()))
}

/// The part size for a file of `size` bytes, so it fits in [`MAX_PARTS`].
fn part_size(size: u64) -> u64 {
    PART.max(size.div_ceil(MAX_PARTS))
}

impl S3Client {
    /// What uploading `picks`, files and folders, into the folder `prefix`
    /// means: the files, and which of their keys the bucket already has.
    pub async fn plan_upload(
        &self,
        bucket: &str,
        prefix: &str,
        picks: Vec<PathBuf>,
    ) -> Result<(Vec<Upload>, BTreeSet<String>)> {
        let below = prefix.to_owned();
        let (uploads, folders) = tokio::task::spawn_blocking(move || {
            let mut uploads = Vec::new();
            let mut folders = Vec::new();
            for pick in picks {
                let read = |error| file_error("read", &pick, error);
                if pick.is_dir()
                    && let Some(name) = pick.file_name()
                {
                    folders.push(format!("{below}{}/", name.to_string_lossy()));
                }
                for (path, key) in paths::files_under(&pick, &below).map_err(read)? {
                    let size = std::fs::metadata(&path).map_err(read)?.len();
                    uploads.push(Upload { path, key, size });
                }
            }
            Ok::<_, S3Error>((uploads, folders))
        })
        .await
        .map_err(|error| S3Error::File(error.to_string()))??;
        let mut taken = BTreeSet::new();
        for folder in &folders {
            let there = self.list_all(bucket, folder).await?;
            taken.extend(there.into_iter().map(|object| object.key));
        }
        // A file picked by itself is one question; a folder's are answered.
        let single: Vec<String> = uploads
            .iter()
            .filter(|upload| !folders.iter().any(|folder| upload.key.starts_with(folder)))
            .map(|upload| upload.key.clone())
            .collect();
        let found: Vec<Option<String>> =
            stream::iter(single)
                .map(|key| async move {
                    Ok::<_, S3Error>(self.exists(bucket, &key).await?.then_some(key))
                })
                .buffer_unordered(8)
                .try_collect()
                .await?;
        taken.extend(found.into_iter().flatten());
        taken.retain(|key| uploads.iter().any(|upload| &upload.key == key));
        Ok((uploads, taken))
    }

    /// The first numbered copy of `key` that neither the bucket nor
    /// `planned` has.
    pub async fn free_key(
        &self,
        bucket: &str,
        key: &str,
        planned: &BTreeSet<String>,
    ) -> Result<String> {
        let mut n = 1;
        loop {
            let copy = paths::numbered(key, n);
            if !planned.contains(&copy) && !self.exists(bucket, &copy).await? {
                return Ok(copy);
            }
            n += 1;
        }
    }

    /// Where each object of `picks`, keys and folder prefixes, goes under
    /// `folder`. A name that is taken there gets a number, so a download
    /// never writes over a file.
    pub async fn plan_download(
        &self,
        bucket: &str,
        picks: &[String],
        folder: &Path,
    ) -> Result<Vec<Download>> {
        let mut downloads = Vec::new();
        // In lower case: Windows and macOS see `A.txt` and `a.txt` as one.
        let mut planned = HashSet::new();
        for pick in picks {
            if !pick.ends_with('/') {
                let size = self.details(bucket, pick).await?.size;
                let name = paths::file_name(paths::name(pick));
                downloads.push(Download {
                    key: pick.clone(),
                    path: free_path(&folder.join(name), &mut planned),
                    size,
                });
                continue;
            }
            let name = paths::file_name(paths::name(pick).trim_end_matches('/'));
            let root = free_path(&folder.join(name), &mut planned);
            for object in self.list_all(bucket, pick).await? {
                // An empty object that ends in `/` only marks a folder.
                if object.key.ends_with('/') {
                    continue;
                }
                if let Some(below) = paths::local_path(pick, &object.key) {
                    downloads.push(Download {
                        path: free_path(&root.join(below), &mut planned),
                        key: object.key,
                        size: object.size,
                    });
                }
            }
        }
        Ok(downloads)
    }

    /// Uploads the file at `path` as `key`, replacing an object that is
    /// there. The object appears whole or not at all.
    pub async fn upload(
        &self,
        bucket: &str,
        key: &str,
        path: &Path,
        transfer: &Transfer,
    ) -> Result<()> {
        let size = tokio::fs::metadata(path)
            .await
            .map_err(|error| file_error("read", path, error))?
            .len();
        let content_type = mime_guess::from_path(key)
            .first_raw()
            .unwrap_or("application/octet-stream");
        if size > MULTIPART_FROM {
            return self
                .upload_parts(bucket, key, path, size, content_type, transfer)
                .await;
        }
        let body = ByteStream::from_path(path)
            .await
            .map_err(|error| file_error("read", path, error))?;
        let put = self
            .sdk()
            .put_object()
            .bucket(bucket)
            .key(key)
            .content_type(content_type)
            .body(body);
        transfer
            .run(async { Ok(put.send().await.map(|_| ())?) })
            .await?;
        transfer.add(size);
        Ok(())
    }

    async fn upload_parts(
        &self,
        bucket: &str,
        key: &str,
        path: &Path,
        size: u64,
        content_type: &str,
        transfer: &Transfer,
    ) -> Result<()> {
        let created = self
            .sdk()
            .create_multipart_upload()
            .bucket(bucket)
            .key(key)
            .content_type(content_type)
            .send()
            .await?;
        let Some(id) = created.upload_id() else {
            return Err(S3Error::Connection("the store gave no upload id".into()));
        };
        let sent = transfer
            .run(async {
                let part_size = part_size(size);
                let mut parts: Vec<CompletedPart> = stream::iter(0..size.div_ceil(part_size))
                    .map(|index| async move {
                        let offset = index * part_size;
                        let length = part_size.min(size - offset);
                        let body = ByteStream::read_from()
                            .path(path)
                            .offset(offset)
                            .length(Length::Exact(length))
                            .build()
                            .await
                            .map_err(|error| file_error("read", path, error))?;
                        let number = index as i32 + 1;
                        let part = self
                            .sdk()
                            .upload_part()
                            .bucket(bucket)
                            .key(key)
                            .upload_id(id)
                            .part_number(number)
                            .body(body)
                            .send()
                            .await?;
                        transfer.add(length);
                        Ok::<_, S3Error>(
                            CompletedPart::builder()
                                .part_number(number)
                                .set_e_tag(part.e_tag().map(str::to_owned))
                                .build(),
                        )
                    })
                    .buffer_unordered(PARTS_AT_ONCE)
                    .try_collect()
                    .await?;
                parts.sort_by_key(CompletedPart::part_number);
                self.sdk()
                    .complete_multipart_upload()
                    .bucket(bucket)
                    .key(key)
                    .upload_id(id)
                    .multipart_upload(
                        CompletedMultipartUpload::builder()
                            .set_parts(Some(parts))
                            .build(),
                    )
                    .send()
                    .await?;
                Ok(())
            })
            .await;
        if sent.is_err() {
            // Parts left behind cost storage and show in no listing.
            let _ = self
                .sdk()
                .abort_multipart_upload()
                .bucket(bucket)
                .key(key)
                .upload_id(id)
                .send()
                .await;
        }
        sent
    }

    /// Downloads `key` to `path`, replacing a file that is there. The bytes
    /// go to a file beside it first, so a transfer that fails or stops
    /// leaves `path` as it was.
    pub async fn download(
        &self,
        bucket: &str,
        key: &str,
        path: &Path,
        transfer: &Transfer,
    ) -> Result<()> {
        if let Some(folder) = path.parent() {
            tokio::fs::create_dir_all(folder)
                .await
                .map_err(|error| file_error("create", folder, error))?;
        }
        let (partial, mut file) = partial_file(path).await?;
        let read = transfer
            .run(async {
                let object = self
                    .sdk()
                    .get_object()
                    .bucket(bucket)
                    .key(key)
                    .send()
                    .await?;
                let expected = object.content_length();
                let mut body = object.body;
                let mut read = 0;
                while let Some(bytes) = body.try_next().await.map_err(|error| {
                    S3Error::Connection(format!("the download broke off: {error}"))
                })? {
                    file.write_all(&bytes)
                        .await
                        .map_err(|error| file_error("write", &partial, error))?;
                    read += bytes.len() as u64;
                    transfer.add(bytes.len() as u64);
                }
                if expected.is_some_and(|expected| expected as u64 != read) {
                    return Err(S3Error::Connection(
                        "the download broke off before the end".into(),
                    ));
                }
                file.sync_all()
                    .await
                    .map_err(|error| file_error("write", &partial, error))
            })
            .await;
        drop(file);
        let kept = match read {
            Ok(()) => tokio::fs::rename(&partial, path)
                .await
                .map_err(|error| file_error("write", path, error)),
            Err(error) => Err(error),
        };
        if kept.is_err() {
            let _ = tokio::fs::remove_file(&partial).await;
        }
        kept
    }
}

/// `path`, or its first numbered copy that is neither on disk nor planned.
fn free_path(path: &Path, planned: &mut HashSet<String>) -> PathBuf {
    let mut free = path.to_owned();
    let mut n = 0;
    while free.exists() || !planned.insert(free.to_string_lossy().to_lowercase()) {
        n += 1;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        free = path.with_file_name(paths::numbered(&name, n));
    }
    free
}

/// A new file beside `path` for the bytes of a download.
async fn partial_file(path: &Path) -> Result<(PathBuf, File)> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    for n in 0..100 {
        let partial = path.with_file_name(format!(".{name}.{n}.krust-part"));
        match File::create_new(&partial).await {
            Ok(file) => return Ok((partial, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(file_error("write", path, error)),
        }
    }
    Err(S3Error::File(format!(
        "could not write {}: too many partial downloads beside it",
        path.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_grow_so_that_a_huge_file_fits_the_part_limit() {
        assert_eq!(part_size(20 * MIB), PART);
        let huge = 5 * 1024 * 1024 * MIB;
        assert!(huge.div_ceil(part_size(huge)) <= MAX_PARTS);
    }
}
