use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use aws_sdk_s3::{
    Client,
    config::{
        BehaviorVersion, Builder, Credentials, Region, RequestChecksumCalculation,
        ResponseChecksumValidation, timeout::TimeoutConfig,
    },
    presigning::PresigningConfig,
    primitives::ByteStream,
    types::{
        BucketLocationConstraint, BucketVersioningStatus, CreateBucketConfiguration, Delete,
        ObjectIdentifier,
    },
};
use aws_smithy_http_client::{
    Builder as HttpBuilder,
    tls::{Provider, rustls_provider::CryptoMode},
};
use url::{Host, Url};

use super::{Bucket, Details, Object, Page, Result, S3Error};
use crate::model::{S3Config, Secret};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// S3 deletes at most this many objects in one call.
const DELETE_BATCH: usize = 1000;

/// An open S3 connection. Each call is its own HTTP request, so nothing
/// needs a reconnect.
pub struct S3Client {
    client: Client,
    /// Signs links with the endpoint as the user wrote it, also behind an
    /// SSH tunnel.
    signer: Client,
    region: String,
    /// The one bucket the key may see, when the connection names it.
    bucket: Option<String>,
}

impl S3Client {
    /// Opens the store of `config` and makes one call, so wrong keys fail
    /// here. With `tunnel`, requests go to that address, and the endpoint's
    /// host is still the one that TLS checks.
    pub async fn connect(
        config: &S3Config,
        secret: Option<&Secret>,
        tunnel: Option<SocketAddr>,
    ) -> Result<Self> {
        let endpoint = endpoint(config)?;
        let builder = || {
            Builder::new()
                .behavior_version(BehaviorVersion::latest())
                .region(Region::new(config.region.clone()))
                .force_path_style(config.path_style)
                .credentials_provider(Credentials::new(
                    &config.access_key_id,
                    secret.map(Secret::expose).unwrap_or_default(),
                    None,
                    None,
                    "krust",
                ))
                // Newer SDKs add checksums that some S3-compatible stores
                // refuse; send them only where S3 asks for one.
                .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
                .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
                .timeout_config(
                    TimeoutConfig::builder()
                        .connect_timeout(CONNECT_TIMEOUT)
                        .build(),
                )
        };
        let http = HttpBuilder::new().tls_provider(Provider::Rustls(CryptoMode::Ring));
        let (http, reached) = match tunnel {
            None => (http.build_https(), endpoint.clone()),
            Some(addr) => (
                http.build_with_resolver(tunnel::ToTunnel(addr.ip())),
                through(&endpoint, addr),
            ),
        };
        let at = |url: &Url| {
            let config = builder()
                .http_client(http.clone())
                .endpoint_url(url.as_str());
            Client::from_conf(config.build())
        };
        let client = at(&reached);
        let signer = at(&endpoint);
        let opened = Self {
            client,
            signer,
            region: config.region.clone(),
            bucket: config.bucket.clone(),
        };
        match &opened.bucket {
            Some(bucket) => {
                opened
                    .client
                    .list_objects_v2()
                    .bucket(bucket)
                    .max_keys(1)
                    .send()
                    .await?;
            }
            None => {
                opened.buckets().await?;
            }
        }
        Ok(opened)
    }

    pub(super) fn sdk(&self) -> &Client {
        &self.client
    }

    pub fn region(&self) -> &str {
        &self.region
    }

    /// The bucket the connection is limited to, if any.
    pub fn only_bucket(&self) -> Option<&str> {
        self.bucket.as_deref()
    }

    /// The buckets the key can see, by name.
    pub async fn buckets(&self) -> Result<Vec<Bucket>> {
        if let Some(name) = &self.bucket {
            return Ok(vec![Bucket { name: name.clone() }]);
        }
        let mut buckets = Vec::new();
        let mut pages = self.client.list_buckets().into_paginator().send();
        while let Some(page) = pages.next().await {
            buckets.extend(
                page?
                    .buckets()
                    .iter()
                    .filter_map(|bucket| bucket.name())
                    .map(|name| Bucket { name: name.into() }),
            );
        }
        buckets.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(buckets)
    }

    pub async fn create_bucket(&self, name: &str) -> Result<()> {
        // `us-east-1` is the one region that S3 refuses to be told. Stores
        // with regions of their own (`auto`) take none either.
        let location = (self.region != "us-east-1" && self.region.contains('-')).then(|| {
            CreateBucketConfiguration::builder()
                .location_constraint(BucketLocationConstraint::from(self.region.as_str()))
                .build()
        });
        self.client
            .create_bucket()
            .bucket(name)
            .set_create_bucket_configuration(location)
            .send()
            .await?;
        Ok(())
    }

    /// Deletes a bucket. S3 refuses while it holds an object.
    pub async fn delete_bucket(&self, name: &str) -> Result<()> {
        self.client.delete_bucket().bucket(name).send().await?;
        Ok(())
    }

    /// How many multipart uploads of `key` never ended. Their parts take
    /// up space and show in no listing.
    pub async fn unfinished_uploads(&self, bucket: &str, key: &str) -> Result<usize> {
        let answer = self
            .client
            .list_multipart_uploads()
            .bucket(bucket)
            .prefix(key)
            .send()
            .await?;
        Ok(answer.uploads().len())
    }

    /// Whether `bucket` keeps old versions of its objects. `None` when the
    /// store does not say, or the key may not ask.
    pub async fn versioning(&self, bucket: &str) -> Option<bool> {
        let answer = self
            .client
            .get_bucket_versioning()
            .bucket(bucket)
            .send()
            .await
            .ok()?;
        Some(answer.status() == Some(&BucketVersioningStatus::Enabled))
    }

    /// One page of what sits right under `folder`, with names that start
    /// with `starts_with`. `folder` is `""` or ends in `/`.
    pub async fn list(
        &self,
        bucket: &str,
        folder: &str,
        starts_with: &str,
        next: Option<&str>,
    ) -> Result<Page> {
        let page = self
            .client
            .list_objects_v2()
            .bucket(bucket)
            .prefix(format!("{folder}{starts_with}"))
            .delimiter("/")
            .set_continuation_token(next.map(str::to_owned))
            .send()
            .await?;
        Ok(Page {
            folders: page
                .common_prefixes()
                .iter()
                .filter_map(|prefix| prefix.prefix().map(str::to_owned))
                .collect(),
            // The empty object that marks a folder lists itself.
            objects: page
                .contents()
                .iter()
                .filter_map(object)
                .filter(|object| object.key != folder)
                .collect(),
            next: page
                .next_continuation_token()
                .filter(|_| page.is_truncated() == Some(true))
                .map(str::to_owned),
        })
    }

    /// Every object whose key starts with `prefix`, in all folders below.
    pub async fn list_all(&self, bucket: &str, prefix: &str) -> Result<Vec<Object>> {
        let mut objects = Vec::new();
        let mut pages = self
            .client
            .list_objects_v2()
            .bucket(bucket)
            .prefix(prefix)
            .into_paginator()
            .send();
        while let Some(page) = pages.next().await {
            objects.extend(page?.contents().iter().filter_map(object));
        }
        Ok(objects)
    }

    pub async fn details(&self, bucket: &str, key: &str) -> Result<Details> {
        let head = self
            .client
            .head_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await?;
        let headers = [
            ("Cache-Control", head.cache_control()),
            ("Content-Disposition", head.content_disposition()),
            ("Content-Encoding", head.content_encoding()),
            ("Content-Language", head.content_language()),
        ];
        Ok(Details {
            size: head.content_length().unwrap_or_default().max(0) as u64,
            content_type: head.content_type().map(str::to_owned),
            modified: head.last_modified().map(|at| at.secs()),
            storage_class: head.storage_class().map(|class| class.as_str().to_owned()),
            etag: head.e_tag().map(|etag| etag.trim_matches('"').to_owned()),
            version_id: head.version_id().map(str::to_owned),
            headers: headers
                .into_iter()
                .filter_map(|(name, value)| Some((name, value?.to_owned())))
                .collect(),
            metadata: head
                .metadata()
                .map(|metadata| {
                    metadata
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    pub async fn exists(&self, bucket: &str, key: &str) -> Result<bool> {
        match self.details(bucket, key).await {
            Ok(_) => Ok(true),
            Err(error) if matches!(error.code(), Some("NotFound" | "NoSuchKey")) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// The first `limit` bytes of an object, for a preview.
    pub async fn read_start(&self, bucket: &str, key: &str, limit: u64) -> Result<Vec<u8>> {
        let read = self
            .client
            .get_object()
            .bucket(bucket)
            .key(key)
            .range(format!("bytes=0-{}", limit.saturating_sub(1)))
            .send()
            .await;
        let object = match read {
            Ok(object) => object,
            Err(error) => {
                let error = S3Error::from(error);
                // An empty object has no first byte.
                return match error.code() {
                    Some("InvalidRange") => Ok(Vec::new()),
                    _ => Err(error),
                };
            }
        };
        let mut body = object.body;
        let mut bytes = Vec::new();
        // A store may ignore the range and send everything.
        while (bytes.len() as u64) < limit
            && let Some(chunk) = body
                .try_next()
                .await
                .map_err(|error| S3Error::Connection(error.to_string()))?
        {
            bytes.extend_from_slice(&chunk);
        }
        bytes.truncate(limit as usize);
        Ok(bytes)
    }

    /// Makes an empty folder: an empty object named `prefix`, which ends in
    /// `/`.
    pub async fn create_folder(&self, bucket: &str, prefix: &str) -> Result<()> {
        self.client
            .put_object()
            .bucket(bucket)
            .key(prefix)
            .body(ByteStream::from_static(b""))
            .send()
            .await?;
        Ok(())
    }

    /// Deletes `keys`. Stops at the first batch with a key that the store
    /// refuses.
    pub async fn delete(&self, bucket: &str, keys: &[String]) -> Result<()> {
        for batch in keys.chunks(DELETE_BATCH) {
            let build =
                |error: aws_sdk_s3::error::BuildError| S3Error::Connection(error.to_string());
            let objects = batch
                .iter()
                .map(|key| ObjectIdentifier::builder().key(key).build())
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(build)?;
            let delete = Delete::builder()
                .set_objects(Some(objects))
                .quiet(true)
                .build()
                .map_err(build)?;
            let answer = self
                .client
                .delete_objects()
                .bucket(bucket)
                .delete(delete)
                .send()
                .await?;
            if let Some(refused) = answer.errors().first() {
                return Err(S3Error::Service {
                    code: refused.code().unwrap_or("Error").to_owned(),
                    message: format!(
                        "{}: {}",
                        refused.key().unwrap_or_default(),
                        refused.message().unwrap_or("could not delete")
                    ),
                });
            }
        }
        Ok(())
    }

    /// A link that downloads `key` without the keys, until `expires` passes.
    pub async fn presigned_url(
        &self,
        bucket: &str,
        key: &str,
        expires: Duration,
    ) -> Result<String> {
        let config = PresigningConfig::expires_in(expires)
            .map_err(|error| S3Error::Connection(error.to_string()))?;
        Ok(self
            .signer
            .get_object()
            .bucket(bucket)
            .key(key)
            .presigned(config)
            .await?
            .uri()
            .to_owned())
    }
}

fn object(object: &aws_sdk_s3::types::Object) -> Option<Object> {
    Some(Object {
        key: object.key()?.to_owned(),
        size: object.size().unwrap_or_default().max(0) as u64,
        modified: object.last_modified().map(|at| at.secs()),
        storage_class: object
            .storage_class()
            .map(|class| class.as_str().to_owned()),
    })
}

/// `endpoint` with the port of the tunnel. A name keeps its host, which
/// [`tunnel::ToTunnel`] resolves; an address is never resolved, so the
/// tunnel's own takes its place.
fn through(endpoint: &Url, tunnel: SocketAddr) -> Url {
    let mut reached = endpoint.clone();
    // Neither fails on an `http` or `https` URL.
    let _ = reached.set_port(Some(tunnel.port()));
    if matches!(endpoint.host(), Some(Host::Ipv4(_) | Host::Ipv6(_))) {
        let _ = reached.set_ip_host(tunnel.ip());
    }
    reached
}

/// The endpoint that serves the connection's region. AWS has an address per
/// region, and `s3.amazonaws.com` serves only `us-east-1`.
fn endpoint(config: &S3Config) -> Result<Url> {
    let not_a_url = |why: &str| S3Error::Connection(format!("the endpoint is not a URL: {why}"));
    let mut url = Url::parse(&config.endpoint).map_err(|error| not_a_url(&error.to_string()))?;
    if url.host_str() == Some("s3.amazonaws.com") {
        url.set_host(Some(&format!("s3.{}.amazonaws.com", config.region)))
            .map_err(|error| not_a_url(&error.to_string()))?;
    }
    if url.host().is_none() || url.port_or_known_default().is_none() {
        return Err(not_a_url("it needs a host"));
    }
    Ok(url)
}

/// The host and port that the SSH tunnel of `config` goes to.
pub(crate) fn host_and_port(config: &S3Config) -> Result<(String, u16)> {
    let url = endpoint(config)?;
    let host = match url.host() {
        Some(Host::Domain(name)) => name.to_owned(),
        Some(Host::Ipv4(ip)) => IpAddr::V4(ip).to_string(),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip).to_string(),
        None => String::new(),
    };
    Ok((host, url.port_or_known_default().unwrap_or(443)))
}

mod tunnel {
    use std::net::IpAddr;

    use aws_smithy_runtime_api::client::dns::{DnsFuture, ResolveDns};

    /// Answers every name with the address of the SSH tunnel.
    #[derive(Clone, Debug)]
    pub struct ToTunnel(pub IpAddr);

    impl ResolveDns for ToTunnel {
        fn resolve_dns<'a>(&'a self, _: &'a str) -> DnsFuture<'a> {
            DnsFuture::ready(Ok(vec![self.0]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tunnel_changes_the_port_and_keeps_the_name() {
        let addr = SocketAddr::from(([127, 0, 0, 1], 40001));
        let to = |endpoint: &str| through(&Url::parse(endpoint).unwrap(), addr).to_string();
        assert_eq!(
            to("https://s3.example.com"),
            "https://s3.example.com:40001/"
        );
        assert_eq!(to("http://minio:9000"), "http://minio:40001/");
        assert_eq!(to("http://10.0.0.5:9000"), "http://127.0.0.1:40001/");
    }

    #[test]
    fn the_endpoint_names_the_tunnel_target() {
        let target = |endpoint: &str| {
            host_and_port(&S3Config {
                endpoint: endpoint.into(),
                region: "ap-southeast-1".into(),
                access_key_id: String::new(),
                bucket: None,
                path_style: false,
                ssh: None,
            })
            .ok()
        };
        assert_eq!(
            target("https://s3.example.com"),
            Some(("s3.example.com".into(), 443))
        );
        assert_eq!(target("http://minio:9000/"), Some(("minio".into(), 9000)));
        assert_eq!(target("minio"), None);
        // The form's example endpoint works in every AWS region.
        assert_eq!(
            target("https://s3.amazonaws.com"),
            Some(("s3.ap-southeast-1.amazonaws.com".into(), 443))
        );
    }
}
