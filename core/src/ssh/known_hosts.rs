use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
};

use hmac::{Hmac, KeyInit as _, Mac as _};
use russh::keys::{
    Algorithm, HashAlg, PublicKey,
    ssh_key::known_hosts::{HostPatterns, Marker},
};
use sha1::Sha1;

use super::SshError;

/// Overrides the `known_hosts` file path, so tests and custom setups stay
/// isolated from `~/.ssh/known_hosts`.
pub const KNOWN_HOSTS_ENV: &str = "KRUST_KNOWN_HOSTS";

/// Location of an OpenSSH `known_hosts` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHosts(PathBuf);

impl KnownHosts {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// `KRUST_KNOWN_HOSTS` when set and non-empty, otherwise `~/.ssh/known_hosts`.
    pub fn default_path() -> Option<Self> {
        match env::var_os(KNOWN_HOSTS_ENV) {
            Some(path) if !path.is_empty() => Some(Self(PathBuf::from(path))),
            _ => dirs::home_dir().map(|home| Self(home.join(".ssh").join("known_hosts"))),
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Appends `key` as a trusted entry to this `known_hosts` file, creating
    /// parent folders and the file when missing.
    pub fn trust(&self, key: &HostKey) -> Result<(), SshError> {
        let io_err = |reason: String| SshError::KnownHostsIo {
            path: self.0.clone(),
            reason,
        };
        if key.host.is_empty() || key.host.chars().any(char::is_whitespace) {
            return Err(io_err(
                "host name cannot be empty or contain whitespace".into(),
            ));
        }
        let parsed = PublicKey::from_openssh(&key.openssh_key)
            .map_err(|err| io_err(format!("invalid host public key: {err}")))?;
        let canonical = PublicKey::new(parsed.key_data().clone(), "")
            .to_openssh()
            .map_err(|err| io_err(format!("could not format host public key: {err}")))?;

        if let Some(parent) = self.0.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| io_err(err.to_string()))?;
        }

        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&self.0)
            .map_err(|err| io_err(err.to_string()))?;

        let len = file
            .metadata()
            .map_err(|err| io_err(err.to_string()))?
            .len();
        let mut needs_newline = false;
        if len > 0 {
            file.seek(SeekFrom::End(-1))
                .map_err(|err| io_err(err.to_string()))?;
            let mut last = [0u8; 1];
            file.read_exact(&mut last)
                .map_err(|err| io_err(err.to_string()))?;
            needs_newline = last[0] != b'\n';
        }
        file.seek(SeekFrom::End(0))
            .map_err(|err| io_err(err.to_string()))?;

        let host_entry = host_entry_name(&key.host, key.port);
        if needs_newline {
            file.write_all(b"\n")
                .map_err(|err| io_err(err.to_string()))?;
        }
        writeln!(file, "{host_entry} {canonical}").map_err(|err| io_err(err.to_string()))?;
        file.flush().map_err(|err| io_err(err.to_string()))?;
        Ok(())
    }
}

/// The public key presented by an SSH server during key exchange.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKey {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
    pub openssh_key: String,
}

impl HostKey {
    pub(super) fn from_public_key(
        host: &str,
        port: u16,
        pubkey: &PublicKey,
    ) -> Result<Self, SshError> {
        let bare = PublicKey::new(pubkey.key_data().clone(), "");
        let openssh_key = bare
            .to_openssh()
            .map_err(|err| SshError::Connect(format!("could not encode server host key: {err}")))?;
        Ok(Self {
            host: host.to_owned(),
            port,
            algorithm: pubkey.algorithm().to_string(),
            fingerprint: pubkey.fingerprint(HashAlg::Sha256).to_string(),
            openssh_key,
        })
    }
}

/// Result of checking a server's [`HostKey`] against a `known_hosts` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyCheck {
    Trusted,
    Unknown,
    Changed {
        line: usize,
        expected_fingerprint: String,
    },
    Revoked {
        line: usize,
    },
}

/// Checks `key` for `(host, port)` against the OpenSSH `known_hosts` file at `path`.
pub fn check_file(
    host: &str,
    port: u16,
    key: &HostKey,
    path: &Path,
) -> Result<HostKeyCheck, SshError> {
    let actual =
        PublicKey::from_openssh(&key.openssh_key).map_err(|err| SshError::KnownHostsIo {
            path: path.to_path_buf(),
            reason: format!("invalid host public key: {err}"),
        })?;
    let content = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(HostKeyCheck::Unknown),
        Err(err) => {
            return Err(SshError::KnownHostsIo {
                path: path.to_path_buf(),
                reason: err.to_string(),
            });
        }
    };

    let mut trusted = false;
    let mut first_mismatch: Option<(usize, String)> = None;

    for (index, raw_line) in content.lines().enumerate() {
        let line_no = index + 1;
        let Some((marker, recorded)) = parse_matching_entry(host, port, raw_line) else {
            continue;
        };
        let keys_equal = recorded.key_data() == actual.key_data();
        match marker {
            Some(Marker::CertAuthority) => continue,
            Some(Marker::Revoked) => {
                if keys_equal {
                    return Ok(HostKeyCheck::Revoked { line: line_no });
                }
            }
            None => {
                if keys_equal {
                    trusted = true;
                } else if first_mismatch.is_none() {
                    first_mismatch =
                        Some((line_no, recorded.fingerprint(HashAlg::Sha256).to_string()));
                }
            }
        }
    }

    if trusted {
        Ok(HostKeyCheck::Trusted)
    } else if let Some((line, expected_fingerprint)) = first_mismatch {
        Ok(HostKeyCheck::Changed {
            line,
            expected_fingerprint,
        })
    } else {
        Ok(HostKeyCheck::Unknown)
    }
}

pub(super) fn recorded_algorithms(host: &str, port: u16, path: &Path) -> Vec<Algorithm> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut algorithms = Vec::new();
    for raw_line in content.lines() {
        let Some((marker, key)) = parse_matching_entry(host, port, raw_line) else {
            continue;
        };
        if marker.is_some() {
            continue;
        }
        let alg = key.algorithm();
        if !algorithms.contains(&alg) {
            algorithms.push(alg);
        }
    }
    algorithms
}

fn parse_matching_entry(
    host: &str,
    port: u16,
    raw_line: &str,
) -> Option<(Option<Marker>, PublicKey)> {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let mut parts = trimmed.split_whitespace();
    let first = parts.next()?;
    let (marker, hosts_field) = if first.starts_with('@') {
        let marker: Marker = first.parse().ok()?;
        (Some(marker), parts.next()?)
    } else {
        (None, first)
    };
    if marker == Some(Marker::CertAuthority) {
        return None;
    }
    let patterns: HostPatterns = hosts_field.parse().ok()?;
    if !host_matches(host, port, &patterns) {
        return None;
    }
    let alg = parts.next()?;
    let b64 = parts.next()?;
    let key = PublicKey::from_openssh(&format!("{alg} {b64}")).ok()?;
    Some((marker, key))
}

fn host_entry_name(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    }
}

fn host_matches(host: &str, port: u16, patterns: &HostPatterns) -> bool {
    let target = host_entry_name(host, port);
    match patterns {
        HostPatterns::HashedName { salt, hash } => {
            if hmac_sha1_matches(salt, hash, &target) {
                return true;
            }
            if target.bytes().any(|b| b.is_ascii_uppercase()) {
                return hmac_sha1_matches(salt, hash, &target.to_ascii_lowercase());
            }
            false
        }
        HostPatterns::Patterns(list) => {
            let bracketed_22 = (port == 22).then(|| format!("[{host}]:22"));
            let mut matched = false;
            for entry in list {
                if let Some(negated) = entry.strip_prefix('!') {
                    if pattern_matches_target(negated, &target, bracketed_22.as_deref()) {
                        return false;
                    }
                } else if pattern_matches_target(entry, &target, bracketed_22.as_deref()) {
                    matched = true;
                }
            }
            matched
        }
    }
}

fn pattern_matches_target(pattern: &str, target: &str, alt: Option<&str>) -> bool {
    wildcard_match(pattern, target) || alt.is_some_and(|other| wildcard_match(pattern, other))
}

fn hmac_sha1_matches(salt: &[u8], expected: &[u8; 20], candidate: &str) -> bool {
    Hmac::<Sha1>::new_from_slice(salt)
        .map(|mac| {
            mac.chain_update(candidate.as_bytes())
                .verify_slice(expected)
                .is_ok()
        })
        .unwrap_or(false)
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0, 0);
    let (mut star_pi, mut star_ti) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use russh::keys::{PrivateKey, ssh_key::private::Ed25519Keypair};

    use super::*;

    fn test_host_key(host: &str, port: u16, seed: u8) -> HostKey {
        let private = PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
        HostKey::from_public_key(host, port, private.public_key()).unwrap()
    }

    #[test]
    fn missing_file_and_unlisted_host_return_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let key = test_host_key("bastion.example.com", 22, 1);

        assert_eq!(
            check_file("bastion.example.com", 22, &key, &path).unwrap(),
            HostKeyCheck::Unknown
        );

        let other = test_host_key("other.example.com", 22, 2);
        fs::write(&path, format!("other.example.com {}\n", other.openssh_key)).unwrap();
        assert_eq!(
            check_file("bastion.example.com", 22, &key, &path).unwrap(),
            HostKeyCheck::Unknown
        );
    }

    #[test]
    fn trusted_matches_plain_port22_non22_comma_hashed_crlf_and_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");

        let key_22 = test_host_key("bastion.example.com", 22, 1);
        let key_custom = test_host_key("127.0.0.1", 12222, 2);
        let key_comma = test_host_key("db.internal", 22, 3);
        let hashed_key = HostKey::from_public_key(
            "example.com",
            22,
            &PublicKey::from_openssh(
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILIG2T/B0l0gaqj3puu510tu9N1OkQ4znY3LYuEm5zCF",
            )
            .unwrap(),
        )
        .unwrap();

        let contents = format!(
            "# comment line\r\n\
             \r\n\
             @cert-authority *.example.com {}\r\n\
             bastion.example.com\t{}  trailing comment\r\n\
             [127.0.0.1]:12222 {}\r\n\
             10.0.0.5,db.internal {}\r\n\
             |1|O33ESRMWPVkMYIwJ1Uw+n877jTo=|nuuC5vEqXlEZ/8BXQR7m619W6Ak= {}\r\n",
            key_custom.openssh_key,
            key_22.openssh_key,
            key_custom.openssh_key,
            key_comma.openssh_key,
            hashed_key.openssh_key,
        );
        fs::write(&path, contents).unwrap();

        assert_eq!(
            check_file("bastion.example.com", 22, &key_22, &path).unwrap(),
            HostKeyCheck::Trusted
        );
        assert_eq!(
            check_file("127.0.0.1", 12222, &key_custom, &path).unwrap(),
            HostKeyCheck::Trusted
        );
        assert_eq!(
            check_file("127.0.0.1", 22, &key_custom, &path).unwrap(),
            HostKeyCheck::Unknown
        );
        assert_eq!(
            check_file("db.internal", 22, &key_comma, &path).unwrap(),
            HostKeyCheck::Trusted
        );
        assert_eq!(
            check_file("10.0.0.5", 22, &key_comma, &path).unwrap(),
            HostKeyCheck::Trusted
        );
        assert_eq!(
            check_file("example.com", 22, &hashed_key, &path).unwrap(),
            HostKeyCheck::Trusted
        );
    }

    #[test]
    fn changed_key_reports_line_and_expected_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let expected = test_host_key("127.0.0.1", 12222, 10);
        let actual = test_host_key("127.0.0.1", 12222, 11);

        let contents = format!(
            "# header\n\
             other.host {}\n\
             [127.0.0.1]:12222 {}\n",
            actual.openssh_key, expected.openssh_key
        );
        fs::write(&path, contents).unwrap();

        assert_eq!(
            check_file("127.0.0.1", 12222, &actual, &path).unwrap(),
            HostKeyCheck::Changed {
                line: 3,
                expected_fingerprint: expected.fingerprint,
            }
        );
    }

    #[test]
    fn revoked_key_is_rejected_even_if_also_listed_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let key = test_host_key("bastion.example.com", 22, 20);

        let contents = format!(
            "bastion.example.com {}\n\
             @revoked bastion.example.com {}\n",
            key.openssh_key, key.openssh_key
        );
        fs::write(&path, contents).unwrap();

        assert_eq!(
            check_file("bastion.example.com", 22, &key, &path).unwrap(),
            HostKeyCheck::Revoked { line: 2 }
        );
    }

    #[test]
    fn trust_persists_entry_and_handles_missing_trailing_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("known_hosts");
        let kh = KnownHosts::new(&path);

        let key1 = test_host_key("bastion.example.com", 22, 30);
        let key2 = test_host_key("127.0.0.1", 12222, 31);

        kh.trust(&key1).unwrap();
        assert_eq!(
            check_file("bastion.example.com", 22, &key1, kh.path()).unwrap(),
            HostKeyCheck::Trusted
        );

        let without_nl = fs::read_to_string(&path).unwrap().trim_end().to_owned();
        fs::write(&path, without_nl).unwrap();

        kh.trust(&key2).unwrap();
        assert_eq!(
            check_file("bastion.example.com", 22, &key1, kh.path()).unwrap(),
            HostKeyCheck::Trusted
        );
        assert_eq!(
            check_file("127.0.0.1", 12222, &key2, kh.path()).unwrap(),
            HostKeyCheck::Trusted
        );
    }

    #[test]
    fn recorded_algorithms_lists_only_matching_non_marker_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let key = test_host_key("127.0.0.1", 12222, 40);
        fs::write(&path, format!("[127.0.0.1]:12222 {}\n", key.openssh_key)).unwrap();

        assert_eq!(
            recorded_algorithms("127.0.0.1", 12222, &path),
            vec![Algorithm::Ed25519]
        );
        assert!(recorded_algorithms("127.0.0.1", 22, &path).is_empty());
    }
}
