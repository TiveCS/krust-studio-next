//! The update check: the newest published krust release on GitHub and the
//! version it carries.

use std::{fmt, sync::Arc, time::Duration};

use serde::Deserialize;
use ureq::tls::{Certificate, RootCerts, TlsConfig};

use crate::VERSION;

/// The GitHub API for the newest published krust release. Drafts and
/// pre-releases never count as the latest.
pub const RELEASES_URL: &str =
    "https://api.github.com/repos/TiveCS/krust-studio-next/releases/latest";

/// How long the check waits for GitHub, from connecting to the last byte.
const TIMEOUT: Duration = Duration::from_secs(10);

/// A release version, `major.minor.patch`. Versions compare by number, so
/// `0.10.0` is newer than `0.9.0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// Reads `1.2.3` or `v1.2.3`. Anything else, such as `v2.304`, a
    /// pre-release like `1.2.3-beta.1` or `nightly`, is `None`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.').map(|part| {
            // `u64::from_str` also takes a leading `+`.
            let digits = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
            digits.then(|| part.parse().ok()).flatten()
        });
        let version = Self {
            major: parts.next()??,
            minor: parts.next()??,
            patch: parts.next()??,
        };
        parts.next().is_none().then_some(version)
    }

    /// The version of this build, [`VERSION`].
    pub fn current() -> Self {
        Self::parse(VERSION).expect("the crate version is major.minor.patch")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// A published release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// The release's page on GitHub. Always an `https://` URL.
    pub page: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateError {
    /// The request failed: offline, TLS, a timeout, or an HTTP error such
    /// as 404 (no release yet) or 403 (rate limited).
    Request(String),
    /// The answer is not a release: not JSON, a missing field, a tag that
    /// is not a version, or a page that is not an `https://` URL.
    Response(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(message) => write!(f, "could not ask for the latest release: {message}"),
            Self::Response(message) => write!(f, "the latest release is unreadable: {message}"),
        }
    }
}

impl std::error::Error for UpdateError {}

/// The newest published release at `url`, a GitHub `releases/latest` API
/// URL such as [`RELEASES_URL`].
///
/// The request blocks, so it runs on the core runtime's blocking threads.
/// Await it from any executor.
pub async fn latest_release(url: &str) -> Result<Release, UpdateError> {
    let url = url.to_owned();
    let body = crate::RUNTIME
        .spawn_blocking(move || get(&url))
        .await
        .map_err(|error| UpdateError::Request(format!("the request task stopped: {error}")))??;
    parse_release(&body)
}

/// The body of a GET of `url`, or an error for any status but 2xx.
#[expect(
    deprecated,
    reason = "ring lacks post-quantum key exchange, but the workspace already builds it and aws-lc-rs needs CMake and NASM on Windows"
)]
fn get(url: &str) -> Result<String, UpdateError> {
    // The system's trusted roots, so a corporate CA is trusted too.
    let roots: Vec<_> = rustls_native_certs::load_native_certs()
        .certs
        .iter()
        .map(|cert| Certificate::from_der(cert.as_ref()).to_owned())
        .collect();
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::Specific(Arc::new(roots)))
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    // The proxy comes from `HTTPS_PROXY` and the like, or from the Windows
    // proxy setting.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(TIMEOUT))
        // GitHub rejects a request without a User-Agent.
        .user_agent(format!("krust/{VERSION}"))
        .build()
        .into();
    let failed = |error: ureq::Error| UpdateError::Request(error.to_string());
    agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(failed)?
        .into_body()
        .read_to_string()
        .map_err(failed)
}

/// The fields of GitHub's release JSON that the check reads.
#[derive(Deserialize)]
struct LatestRelease {
    tag_name: String,
    html_url: String,
}

fn parse_release(body: &str) -> Result<Release, UpdateError> {
    let release: LatestRelease = serde_json::from_str(body)
        .map_err(|error| UpdateError::Response(format!("not a GitHub release: {error}")))?;
    let version = Version::parse(&release.tag_name).ok_or_else(|| {
        UpdateError::Response(format!(
            "the tag {:?} is not a version like 1.2.3",
            release.tag_name
        ))
    })?;
    // The app opens the page in the browser, so it must be a web page.
    if !release.html_url.starts_with("https://") {
        return Err(UpdateError::Response(format!(
            "the release page {:?} is not an https URL",
            release.html_url
        )));
    }
    Ok(Release {
        version,
        page: release.html_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
        }
    }

    /// A `releases/latest` answer from the GitHub API, cut to one asset.
    const GITHUB_RELEASE: &str = r#"{
      "url": "https://api.github.com/repos/TiveCS/krust-studio-next/releases/190000001",
      "assets_url": "https://api.github.com/repos/TiveCS/krust-studio-next/releases/190000001/assets",
      "upload_url": "https://uploads.github.com/repos/TiveCS/krust-studio-next/releases/190000001/assets{?name,label}",
      "html_url": "https://github.com/TiveCS/krust-studio-next/releases/tag/v0.2.0",
      "id": 190000001,
      "author": {
        "login": "github-actions[bot]",
        "id": 41898282,
        "type": "Bot",
        "site_admin": false
      },
      "node_id": "RE_kwDOAbCdEf4LUwXh",
      "tag_name": "v0.2.0",
      "target_commitish": "main",
      "name": "krust 0.2.0",
      "draft": false,
      "immutable": false,
      "prerelease": false,
      "created_at": "2026-12-20T09:12:44Z",
      "updated_at": "2026-12-20T09:31:02Z",
      "published_at": "2026-12-20T09:31:02Z",
      "assets": [
        {
          "url": "https://api.github.com/repos/TiveCS/krust-studio-next/releases/assets/230000001",
          "id": 230000001,
          "name": "krust-0.2.0-x86_64-pc-windows-msvc.msi",
          "label": "",
          "content_type": "application/x-msi",
          "state": "uploaded",
          "size": 18874368,
          "download_count": 3,
          "browser_download_url": "https://github.com/TiveCS/krust-studio-next/releases/download/v0.2.0/krust-0.2.0-x86_64-pc-windows-msvc.msi"
        }
      ],
      "tarball_url": "https://api.github.com/repos/TiveCS/krust-studio-next/tarball/v0.2.0",
      "zipball_url": "https://api.github.com/repos/TiveCS/krust-studio-next/zipball/v0.2.0",
      "body": "Installers for Windows, macOS and Linux.\n\nFull changelog: v0.1.0...v0.2.0"
    }"#;

    #[test]
    fn reads_the_version_and_page_of_a_github_release() {
        assert_eq!(
            parse_release(GITHUB_RELEASE),
            Ok(Release {
                version: version(0, 2, 0),
                page: "https://github.com/TiveCS/krust-studio-next/releases/tag/v0.2.0".into(),
            })
        );
    }

    #[test]
    fn reads_tags_with_and_without_a_v() {
        assert_eq!(Version::parse("v1.2.3"), Some(version(1, 2, 3)));
        assert_eq!(Version::parse("1.2.3"), Some(version(1, 2, 3)));
        assert_eq!(Version::parse("v10.0.42"), Some(version(10, 0, 42)));
        assert_eq!(Version::parse("0.0.0"), Some(version(0, 0, 0)));
    }

    #[test]
    fn rejects_tags_that_are_not_major_minor_patch() {
        for tag in [
            "v2.304",
            "nightly",
            "1.2",
            "1.2.3.4",
            "1.2.3-beta.1",
            "v1.2.3+build",
            "1..3",
            "+1.2.3",
            "1.+2.3",
            "vv1.2.3",
            " 1.2.3",
            "v",
            "",
            "99999999999999999999.0.0",
        ] {
            assert_eq!(Version::parse(tag), None, "{tag:?}");
        }
    }

    #[test]
    fn orders_versions_by_number() {
        assert!(version(0, 10, 0) > version(0, 9, 0));
        assert!(version(1, 0, 0) > version(0, 99, 99));
        assert!(version(0, 2, 1) > version(0, 2, 0));
        assert!(version(2, 0, 0) > version(1, 10, 10));
        assert_eq!(
            Version::parse("v0.3.0").unwrap().cmp(&version(0, 3, 0)),
            std::cmp::Ordering::Equal
        );
    }

    #[test]
    fn shows_a_version_without_the_v() {
        assert_eq!(Version::parse("v1.20.3").unwrap().to_string(), "1.20.3");
    }

    #[test]
    fn the_running_version_is_major_minor_patch() {
        assert_eq!(Version::current().to_string(), VERSION);
    }

    #[test]
    fn a_tag_that_is_not_a_version_is_an_error() {
        let body = GITHUB_RELEASE.replace(r#""tag_name": "v0.2.0""#, r#""tag_name": "nightly""#);
        assert!(matches!(
            parse_release(&body),
            Err(UpdateError::Response(_))
        ));
    }

    #[test]
    fn a_release_without_a_tag_or_a_page_is_an_error() {
        let no_tag = r#"{"html_url": "https://github.com/o/r/releases/tag/v1.0.0"}"#;
        let no_page = r#"{"tag_name": "v1.0.0"}"#;
        let null_tag =
            r#"{"tag_name": null, "html_url": "https://github.com/o/r/releases/tag/v1.0.0"}"#;
        // What GitHub answers, with status 404, when a repo has no release.
        let not_found = r#"{"message": "Not Found", "documentation_url": "https://docs.github.com/rest/releases/releases#get-the-latest-release", "status": "404"}"#;
        for body in [no_tag, no_page, null_tag, not_found, "", "<html></html>"] {
            assert!(
                matches!(parse_release(body), Err(UpdateError::Response(_))),
                "{body:?}"
            );
        }
    }

    #[test]
    fn a_page_that_is_not_https_is_an_error() {
        for page in [
            "http://github.com/o/r/releases/tag/v1.0.0",
            "file:///C:/Windows/System32/calc.exe",
            "",
        ] {
            let body = GITHUB_RELEASE.replace(
                "https://github.com/TiveCS/krust-studio-next/releases/tag/v0.2.0",
                page,
            );
            assert!(
                matches!(parse_release(&body), Err(UpdateError::Response(_))),
                "{page:?}"
            );
        }
    }
}
