//! SSH tunnels, host-key verification (`known_hosts`), and authentication.
//!
//! All `russh` types stay internal to this module so the rest of `krust-core`
//! and `app` depend only on domain shapes.

mod auth;
mod error;
mod known_hosts;
mod tunnel;

pub use error::SshError;
pub use known_hosts::{HostKey, HostKeyCheck, KNOWN_HOSTS_ENV, KnownHosts, check_file};
pub use tunnel::Tunnel;
