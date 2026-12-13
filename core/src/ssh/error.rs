use std::{fmt, path::PathBuf};

use super::known_hosts::HostKey;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshError {
    UnknownHostKey(HostKey),
    HostKeyChanged {
        host: String,
        port: u16,
        line: usize,
        path: PathBuf,
        expected_fingerprint: String,
        actual_fingerprint: String,
    },
    HostKeyRevoked {
        host: String,
        port: u16,
        line: usize,
        path: PathBuf,
    },
    KnownHostsIo {
        path: PathBuf,
        reason: String,
    },
    KeyFile {
        path: PathBuf,
        reason: String,
    },
    PassphraseRequired {
        path: PathBuf,
    },
    AgentUnavailable(String),
    AuthFailed(String),
    Connect(String),
    Forward(String),
}

impl fmt::Display for SshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownHostKey(key) => write!(
                f,
                "unknown SSH host key for {}:{} ({} {})",
                key.host, key.port, key.algorithm, key.fingerprint
            ),
            Self::HostKeyChanged {
                host,
                port,
                line,
                path,
                expected_fingerprint,
                actual_fingerprint,
            } => write!(
                f,
                "SSH host key changed for {host}:{port}: expected {expected_fingerprint} ({}:{line}), got {actual_fingerprint}",
                path.display()
            ),
            Self::HostKeyRevoked {
                host,
                port,
                line,
                path,
            } => write!(
                f,
                "SSH host key for {host}:{port} is marked revoked ({}:{line})",
                path.display()
            ),
            Self::KnownHostsIo { path, reason } => {
                write!(f, "could not access {}: {reason}", path.display())
            }
            Self::KeyFile { path, reason } => {
                write!(f, "could not load SSH key {}: {reason}", path.display())
            }
            Self::PassphraseRequired { path } => {
                write!(
                    f,
                    "SSH key {} is encrypted and needs a passphrase",
                    path.display()
                )
            }
            Self::AgentUnavailable(reason) => write!(f, "SSH agent unavailable: {reason}"),
            Self::AuthFailed(reason) => write!(f, "SSH authentication failed: {reason}"),
            Self::Connect(reason) => write!(f, "SSH connection failed: {reason}"),
            Self::Forward(reason) => write!(f, "SSH tunnel forwarding failed: {reason}"),
        }
    }
}

impl std::error::Error for SshError {}
