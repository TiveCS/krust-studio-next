use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use russh::{
    MethodKind,
    client::{AuthResult, Handle, Handler, KeyboardInteractiveAuthResponse},
    keys::{
        Error as KeyError, PrivateKey, PrivateKeyWithHashAlg,
        agent::{
            AgentIdentity,
            client::{AgentClient, AgentStream},
        },
        decode_secret_key, ssh_key,
    },
};

use super::SshError;
use crate::model::{Secret, SshAuth};

const MAX_KBD_INTERACTIVE_ROUNDS: usize = 5;

#[cfg(windows)]
const DEFAULT_WINDOWS_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

#[cfg(windows)]
const WINDOWS_AGENT_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

pub(super) async fn authenticate<H: Handler>(
    handle: &mut Handle<H>,
    user: &str,
    auth: &SshAuth,
    secret: Option<&Secret>,
) -> Result<(), SshError> {
    match auth {
        SshAuth::Password => authenticate_password(handle, user, secret).await,
        SshAuth::KeyFile { path } => authenticate_key_file(handle, user, path, secret).await,
        SshAuth::Agent => authenticate_agent(handle, user).await,
    }
}

async fn authenticate_password<H: Handler>(
    handle: &mut Handle<H>,
    user: &str,
    secret: Option<&Secret>,
) -> Result<(), SshError> {
    let Some(password) = secret.map(Secret::expose) else {
        return Err(SshError::AuthFailed("SSH password is required".into()));
    };
    let result = handle
        .authenticate_password(user, password)
        .await
        .map_err(|err| SshError::AuthFailed(err.to_string()))?;
    match result {
        AuthResult::Success => Ok(()),
        AuthResult::Failure {
            remaining_methods, ..
        } => {
            if remaining_methods.contains(&MethodKind::KeyboardInteractive) {
                authenticate_keyboard_interactive(handle, user, password).await
            } else {
                Err(SshError::AuthFailed(format!(
                    "password rejected for user {user}"
                )))
            }
        }
    }
}

async fn authenticate_keyboard_interactive<H: Handler>(
    handle: &mut Handle<H>,
    user: &str,
    password: &str,
) -> Result<(), SshError> {
    let mut response = handle
        .authenticate_keyboard_interactive_start(user, None)
        .await
        .map_err(|err| SshError::AuthFailed(err.to_string()))?;

    for _ in 0..MAX_KBD_INTERACTIVE_ROUNDS {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(()),
            KeyboardInteractiveAuthResponse::Failure { .. } => {
                return Err(SshError::AuthFailed(format!(
                    "password rejected for user {user}"
                )));
            }
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                let answers = match prompts.len() {
                    0 => Vec::new(),
                    1 => vec![password.to_owned()],
                    _ => {
                        return Err(SshError::AuthFailed(
                            "the server requested multi-prompt interactive authentication, which krust does not support".into(),
                        ));
                    }
                };
                response = handle
                    .authenticate_keyboard_interactive_respond(answers)
                    .await
                    .map_err(|err| SshError::AuthFailed(err.to_string()))?;
            }
        }
    }
    Err(SshError::AuthFailed(
        "interactive authentication did not finish".into(),
    ))
}

async fn authenticate_key_file<H: Handler>(
    handle: &mut Handle<H>,
    user: &str,
    path: &Path,
    secret: Option<&Secret>,
) -> Result<(), SshError> {
    let key = load_private_key(path, secret)?;
    let hash_alg = if key.algorithm().is_rsa() {
        handle
            .best_supported_rsa_hash()
            .await
            .ok()
            .flatten()
            .flatten()
    } else {
        None
    };
    let result = handle
        .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg))
        .await
        .map_err(|err| SshError::AuthFailed(err.to_string()))?;
    if result.success() {
        Ok(())
    } else {
        Err(SshError::AuthFailed(format!(
            "private key rejected for user {user}"
        )))
    }
}

pub(crate) fn expand_tilde(path: &Path) -> PathBuf {
    let Some(home) = dirs::home_dir() else {
        return path.to_path_buf();
    };
    if path == Path::new("~") {
        return home;
    }
    if let Ok(rest) = path.strip_prefix("~") {
        return home.join(rest);
    }
    if let Some(raw) = path.to_str()
        && let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
    {
        return home.join(rest);
    }
    path.to_path_buf()
}

pub(crate) fn load_private_key(
    path: &Path,
    passphrase: Option<&Secret>,
) -> Result<PrivateKey, SshError> {
    let expanded = expand_tilde(path);
    let contents = fs::read_to_string(&expanded).map_err(|err| SshError::KeyFile {
        path: expanded.clone(),
        reason: err.to_string(),
    })?;
    let pass = passphrase.map(Secret::expose).filter(|s| !s.is_empty());
    decode_secret_key(&contents, pass)
        .map_err(|err| classify_key_error(&expanded, &contents, pass, err))
}

fn classify_key_error(
    path: &Path,
    contents: &str,
    passphrase: Option<&str>,
    err: KeyError,
) -> SshError {
    if passphrase.is_none() {
        let encrypted = matches!(
            err,
            KeyError::KeyIsEncrypted | KeyError::SshKey(ssh_key::Error::Encrypted)
        ) || contents.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----");
        if encrypted {
            return SshError::PassphraseRequired {
                path: path.to_path_buf(),
            };
        }
    }
    let reason = if passphrase.is_some()
        && matches!(
            err,
            KeyError::SshKey(
                ssh_key::Error::Crypto | ssh_key::Error::Encrypted | ssh_key::Error::FormatEncoding
            ) | KeyError::Pad(_)
                | KeyError::Unpad(_)
                | KeyError::Pkcs8(_)
                | KeyError::KeyIsCorrupt
        ) {
        "could not unlock the key (check the passphrase)".to_owned()
    } else {
        err.to_string()
    };
    SshError::KeyFile {
        path: path.to_path_buf(),
        reason,
    }
}

async fn authenticate_agent<H: Handler>(
    handle: &mut Handle<H>,
    user: &str,
) -> Result<(), SshError> {
    let mut agent = connect_agent().await?;
    if let Some(binding) = handle.agent_session_binding() {
        // Older agents and Pageant do not implement session-bind@openssh.com;
        // continue with standard agent signing if binding is declined.
        let _ = agent.bind_session(binding, false).await;
    }
    let identities = agent
        .request_identities()
        .await
        .map_err(|err| SshError::AgentUnavailable(err.to_string()))?;
    if identities.is_empty() {
        return Err(SshError::AgentUnavailable(
            "the SSH agent has no keys loaded".into(),
        ));
    }

    let mut rsa_hash_cache: Option<Option<ssh_key::HashAlg>> = None;
    for identity in identities {
        let is_rsa = identity.public_key().algorithm().is_rsa();
        let hash_alg = if is_rsa {
            match rsa_hash_cache {
                Some(cached) => cached,
                None => {
                    let computed = handle
                        .best_supported_rsa_hash()
                        .await
                        .ok()
                        .flatten()
                        .flatten();
                    rsa_hash_cache = Some(computed);
                    computed
                }
            }
        } else {
            None
        };

        let result = match identity {
            AgentIdentity::PublicKey { key, .. } => {
                handle
                    .authenticate_publickey_with(user, key, hash_alg, &mut agent)
                    .await
            }
            AgentIdentity::Certificate { certificate, .. } => {
                handle
                    .authenticate_certificate_with(user, certificate, hash_alg, &mut agent)
                    .await
            }
        };

        if let Ok(AuthResult::Success) = result {
            return Ok(());
        }
    }

    Err(SshError::AuthFailed(format!(
        "no key in the SSH agent was accepted for user {user}"
    )))
}

#[cfg(unix)]
async fn connect_agent() -> Result<AgentClient<Box<dyn AgentStream + Send + Unpin>>, SshError> {
    let client = AgentClient::connect_env()
        .await
        .map_err(|err| SshError::AgentUnavailable(err.to_string()))?;
    Ok(client.dynamic())
}

#[cfg(windows)]
async fn connect_agent() -> Result<AgentClient<Box<dyn AgentStream + Send + Unpin>>, SshError> {
    if let Some(sock) = std::env::var_os("SSH_AUTH_SOCK")
        && !sock.is_empty()
    {
        let client = tokio::time::timeout(
            WINDOWS_AGENT_CONNECT_TIMEOUT,
            AgentClient::connect_named_pipe(&sock),
        )
        .await
        .map_err(|_| {
            SshError::AgentUnavailable(format!(
                "timed out connecting to SSH_AUTH_SOCK ({})",
                Path::new(&sock).display()
            ))
        })?
        .map_err(|err| SshError::AgentUnavailable(err.to_string()))?;
        return Ok(client.dynamic());
    }

    if let Ok(Ok(client)) = tokio::time::timeout(
        WINDOWS_AGENT_CONNECT_TIMEOUT,
        AgentClient::connect_named_pipe(DEFAULT_WINDOWS_AGENT_PIPE),
    )
    .await
    {
        return Ok(client.dynamic());
    }

    if let Ok(client) = AgentClient::connect_pageant().await {
        return Ok(client.dynamic());
    }

    Err(SshError::AgentUnavailable(
        "could not connect to OpenSSH Agent or Pageant".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENCRYPTED_ED25519_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
b3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0AAAAGAAAABD1phlku5\n\
A2G7Q9iP+DcOc9AAAAEAAAAAEAAAAzAAAAC3NzaC1lZDI1NTE5AAAAIHeLC1lWiCYrXsf/\n\
85O/pkbUFZ6OGIt49PX3nw8iRoXEAAAAkKRF0st5ZI7xxo9g6A4m4l6NarkQre3mycqNXQ\n\
dP3jryYgvsCIBAA5jMWSjrmnOTXhidqcOy4xYCrAttzSnZ/cUadfBenL+DQq6neffw7j8r\n\
0tbCxVGp6yCQlKrgSZf6c0Hy7dNEIU2bJFGxLe6/kWChcUAt/5Ll5rI7DVQPJdLgehLzvv\n\
sJWR7W+cGvJ/vLsw==\n\
-----END OPENSSH PRIVATE KEY-----\n";

    #[test]
    fn missing_key_file_returns_key_file_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no_such_key");
        let err = load_private_key(&missing, None).unwrap_err();
        assert!(matches!(err, SshError::KeyFile { path, .. } if path == missing));
    }

    #[test]
    fn encrypted_key_without_passphrase_returns_passphrase_required() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id_ed25519");
        fs::write(&path, ENCRYPTED_ED25519_KEY).unwrap();

        assert_eq!(
            load_private_key(&path, None).unwrap_err(),
            SshError::PassphraseRequired { path: path.clone() }
        );
        assert_eq!(
            load_private_key(&path, Some(&Secret::new(""))).unwrap_err(),
            SshError::PassphraseRequired { path: path.clone() }
        );

        let wrong = load_private_key(&path, Some(&Secret::new("wrong"))).unwrap_err();
        assert!(matches!(wrong, SshError::KeyFile { .. }), "{wrong:?}");

        let ok = load_private_key(&path, Some(&Secret::new("test"))).unwrap();
        assert_eq!(ok.algorithm(), ssh_key::Algorithm::Ed25519);
    }

    #[test]
    fn expand_tilde_resolves_home_prefix() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        assert_eq!(expand_tilde(Path::new("~")), home);
        assert_eq!(
            expand_tilde(Path::new("~/.ssh/id_ed25519")),
            home.join(".ssh").join("id_ed25519")
        );
        assert_eq!(
            expand_tilde(Path::new(r"~\.ssh\id_ed25519")),
            home.join(".ssh").join("id_ed25519")
        );
    }
}
