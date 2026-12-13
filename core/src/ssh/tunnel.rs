use std::{
    borrow::Cow,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use russh::{
    Disconnect, Preferred,
    client::{self, Config},
    keys::{Algorithm, PublicKeyOrCertificate},
};
use tokio::{net::TcpListener, sync::watch, task::JoinSet};

use super::{
    HostKey, HostKeyCheck, KnownHosts, SshError, auth,
    known_hosts::{check_file, recorded_algorithms},
};
use crate::model::{Secret, SshTunnel};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);

/// An open SSH local port-forwarding tunnel.
///
/// Dropping `Tunnel` signals the accept loop to stop, closes the local port,
/// aborts active forwarding tasks, and disconnects the SSH session.
pub struct Tunnel {
    local_addr: SocketAddr,
    shutdown: Option<watch::Sender<bool>>,
}

impl Tunnel {
    /// Connects to the SSH server described by `config`, verifies its host key
    /// against `known_hosts` before sending any credentials, authenticates,
    /// and binds a local loopback port that forwards to `(target_host, target_port)`.
    pub async fn open(
        config: &SshTunnel,
        secret: Option<&Secret>,
        target_host: &str,
        target_port: u16,
        known_hosts: &KnownHosts,
    ) -> Result<Self, SshError> {
        let ssh_config = client_config(&config.host, config.port, known_hosts);
        let host_key_error = Arc::new(Mutex::new(None));
        let handler = ClientHandler {
            host: config.host.clone(),
            port: config.port,
            known_hosts: known_hosts.clone(),
            host_key_error: Arc::clone(&host_key_error),
        };

        let mut handle = match tokio::time::timeout(
            CONNECT_TIMEOUT,
            client::connect(
                Arc::new(ssh_config),
                (config.host.as_str(), config.port),
                handler,
            ),
        )
        .await
        {
            Ok(Ok(handle)) => handle,
            Ok(Err(err)) => {
                if let Some(host_err) = host_key_error.lock().expect("lock host key error").take() {
                    return Err(host_err);
                }
                return Err(SshError::Connect(format!(
                    "could not reach {}:{}: {err}",
                    config.host, config.port
                )));
            }
            Err(_) => {
                return Err(SshError::Connect(format!(
                    "{}:{} did not answer within {} s",
                    config.host,
                    config.port,
                    CONNECT_TIMEOUT.as_secs()
                )));
            }
        };

        if let Err(err) = auth::authenticate(&mut handle, &config.user, &config.auth, secret).await
        {
            let _ = handle
                .disconnect(Disconnect::ByApplication, "authentication failed", "en")
                .await;
            return Err(err);
        }

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|err| SshError::Forward(format!("could not bind local tunnel port: {err}")))?;
        let local_addr = listener.local_addr().map_err(|err| {
            SshError::Forward(format!("could not read local tunnel address: {err}"))
        })?;

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let handle = Arc::new(handle);
        let target_host = target_host.to_owned();

        tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            loop {
                while tasks.try_join_next().is_some() {}
                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => break,
                    accepted = listener.accept() => {
                        let Ok((mut stream, peer)) = accepted else {
                            break;
                        };
                        let _ = stream.set_nodelay(true);
                        let handle = Arc::clone(&handle);
                        let target_host = target_host.clone();
                        let mut task_shutdown = shutdown_rx.clone();
                        tasks.spawn(async move {
                            let channel = tokio::select! {
                                biased;
                                _ = task_shutdown.changed() => return,
                                opened = handle.channel_open_direct_tcpip(
                                    target_host,
                                    u32::from(target_port),
                                    peer.ip().to_string(),
                                    u32::from(peer.port()),
                                ) => match opened {
                                    Ok(channel) => channel,
                                    Err(_) => return,
                                }
                            };
                            let mut channel_stream = channel.into_stream();
                            tokio::select! {
                                biased;
                                _ = task_shutdown.changed() => {}
                                _ = tokio::io::copy_bidirectional(&mut stream, &mut channel_stream) => {}
                            }
                        });
                    }
                }
            }
            drop(listener);
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            let _ = handle
                .disconnect(Disconnect::ByApplication, "tunnel closed", "en")
                .await;
        });

        Ok(Self {
            local_addr,
            shutdown: Some(shutdown_tx),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn local_port(&self) -> u16 {
        self.local_addr.port()
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(true);
        }
    }
}

fn client_config(host: &str, port: u16, known_hosts: &KnownHosts) -> Config {
    let mut preferred = Preferred::DEFAULT;
    let recorded = recorded_algorithms(host, port, known_hosts.path());
    if !recorded.is_empty() {
        let mut ordered = Vec::with_capacity(preferred.key.len());
        for alg in preferred.key.iter() {
            if matches_recorded(alg, &recorded) {
                ordered.push(alg.clone());
            }
        }
        for alg in preferred.key.iter() {
            if !matches_recorded(alg, &recorded) {
                ordered.push(alg.clone());
            }
        }
        preferred.key = Cow::Owned(ordered);
    }
    Config {
        preferred,
        keepalive_interval: Some(KEEPALIVE_INTERVAL),
        keepalive_max: 3,
        nodelay: true,
        ..Config::default()
    }
}

fn matches_recorded(candidate: &Algorithm, recorded: &[Algorithm]) -> bool {
    recorded.iter().any(|rec| match (candidate, rec) {
        (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }) => true,
        (a, b) => a == b,
    })
}

struct ClientHandler {
    host: String,
    port: u16,
    known_hosts: KnownHosts,
    host_key_error: Arc<Mutex<Option<SshError>>>,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let pubkey = server_public_key.public_key();
        let host_key = match HostKey::from_public_key(&self.host, self.port, &pubkey) {
            Ok(key) => key,
            Err(err) => {
                *self.host_key_error.lock().expect("lock host key error") = Some(err);
                return Ok(false);
            }
        };

        let decision = check_file(&self.host, self.port, &host_key, self.known_hosts.path());
        match decision {
            Ok(HostKeyCheck::Trusted) => Ok(true),
            Ok(HostKeyCheck::Unknown) => {
                *self.host_key_error.lock().expect("lock host key error") =
                    Some(SshError::UnknownHostKey(host_key));
                Ok(false)
            }
            Ok(HostKeyCheck::Changed {
                line,
                expected_fingerprint,
            }) => {
                *self.host_key_error.lock().expect("lock host key error") =
                    Some(SshError::HostKeyChanged {
                        host: self.host.clone(),
                        port: self.port,
                        line,
                        path: self.known_hosts.path().to_path_buf(),
                        expected_fingerprint,
                        actual_fingerprint: host_key.fingerprint,
                    });
                Ok(false)
            }
            Ok(HostKeyCheck::Revoked { line }) => {
                *self.host_key_error.lock().expect("lock host key error") =
                    Some(SshError::HostKeyRevoked {
                        host: self.host.clone(),
                        port: self.port,
                        line,
                        path: self.known_hosts.path().to_path_buf(),
                    });
                Ok(false)
            }
            Err(err) => {
                *self.host_key_error.lock().expect("lock host key error") = Some(err);
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use russh::{
        Channel,
        keys::{PrivateKey, PublicKey, decode_secret_key, ssh_key::private::Ed25519Keypair},
        server::{self, Auth, ChannelOpenHandle, Msg, Server as _, VerifiedPublicKey},
    };
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpStream,
    };

    use super::*;
    use crate::model::SshAuth;

    const ENCRYPTED_CLIENT_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
b3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0AAAAGAAAABD1phlku5\n\
A2G7Q9iP+DcOc9AAAAEAAAAAEAAAAzAAAAC3NzaC1lZDI1NTE5AAAAIHeLC1lWiCYrXsf/\n\
85O/pkbUFZ6OGIt49PX3nw8iRoXEAAAAkKRF0st5ZI7xxo9g6A4m4l6NarkQre3mycqNXQ\n\
dP3jryYgvsCIBAA5jMWSjrmnOTXhidqcOy4xYCrAttzSnZ/cUadfBenL+DQq6neffw7j8r\n\
0tbCxVGp6yCQlKrgSZf6c0Hy7dNEIU2bJFGxLe6/kWChcUAt/5Ll5rI7DVQPJdLgehLzvv\n\
sJWR7W+cGvJ/vLsw==\n\
-----END OPENSSH PRIVATE KEY-----\n";

    #[derive(Clone)]
    struct TestSshServer {
        allowed_user: String,
        allowed_password: String,
        allowed_pubkey: PublicKey,
    }

    impl server::Server for TestSshServer {
        type Handler = Self;

        fn new_client(&mut self, _peer_addr: Option<SocketAddr>) -> Self::Handler {
            self.clone()
        }
    }

    impl server::Handler for TestSshServer {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            if user == self.allowed_user && password == self.allowed_password {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::reject())
            }
        }

        async fn auth_publickey(
            &mut self,
            user: &str,
            key: VerifiedPublicKey<'_>,
        ) -> Result<Auth, Self::Error> {
            if user == self.allowed_user
                && key.public_key.key_data() == self.allowed_pubkey.key_data()
            {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::reject())
            }
        }

        async fn channel_open_direct_tcpip(
            &mut self,
            channel: Channel<Msg>,
            host_to_connect: &str,
            port_to_connect: u32,
            _originator_address: &str,
            _originator_port: u32,
            reply: ChannelOpenHandle,
            _session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            let Ok(mut upstream) =
                TcpStream::connect((host_to_connect, port_to_connect as u16)).await
            else {
                reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                return Ok(());
            };
            reply.accept().await;
            tokio::spawn(async move {
                let mut channel_stream = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut upstream, &mut channel_stream).await;
            });
            Ok(())
        }
    }

    async fn spawn_echo_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 256];
                    while let Ok(n) = socket.read(&mut buf).await {
                        if n == 0 || socket.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (addr, task)
    }

    async fn spawn_ssh_server(
        host_seed: u8,
        allowed_pubkey: PublicKey,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let host_key = PrivateKey::from(Ed25519Keypair::from_seed(&[host_seed; 32]));
        let config = Arc::new(server::Config {
            auth_rejection_time: Duration::from_millis(10),
            keys: vec![host_key],
            ..server::Config::default()
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut ssh_server = TestSshServer {
            allowed_user: "krust".into(),
            allowed_password: "secret".into(),
            allowed_pubkey,
        };
        let task = tokio::spawn(async move {
            let _ = ssh_server.run_on_socket(config, &listener).await;
        });
        (addr, task)
    }

    async fn assert_echo(addr: SocketAddr, payload: &[u8]) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(payload).await.unwrap();
        let mut reply = vec![0u8; payload.len()];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply, payload);
    }

    #[test]
    fn tunnel_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Tunnel>();
    }

    #[tokio::test]
    async fn in_process_tunnel_checks_host_keys_auths_forwards_and_closes_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let kh = KnownHosts::new(dir.path().join("known_hosts"));
        let key_path = dir.path().join("id_ed25519");
        fs::write(&key_path, ENCRYPTED_CLIENT_KEY).unwrap();
        let client_pub = decode_secret_key(ENCRYPTED_CLIENT_KEY, Some("test"))
            .unwrap()
            .public_key()
            .clone();

        let (echo_addr, echo_task) = spawn_echo_server().await;
        let (ssh_addr, ssh_task) = spawn_ssh_server(77, client_pub.clone()).await;

        let password_cfg = SshTunnel {
            host: "127.0.0.1".into(),
            port: ssh_addr.port(),
            user: "krust".into(),
            auth: SshAuth::Password,
        };

        let err = Tunnel::open(
            &password_cfg,
            Some(&Secret::new("wrong-password")),
            "127.0.0.1",
            echo_addr.port(),
            &kh,
        )
        .await
        .err()
        .unwrap();
        let SshError::UnknownHostKey(host_key) = err else {
            panic!("expected UnknownHostKey, got {err:?}");
        };
        assert!(host_key.fingerprint.starts_with("SHA256:"));

        kh.trust(&host_key).unwrap();
        let tunnel = Tunnel::open(
            &password_cfg,
            Some(&Secret::new("secret")),
            "127.0.0.1",
            echo_addr.port(),
            &kh,
        )
        .await
        .unwrap();
        let local_addr = tunnel.local_addr();
        assert_echo(local_addr, b"hello over password tunnel").await;

        drop(tunnel);
        let mut closed = false;
        for _ in 0..40 {
            if TcpStream::connect(local_addr).await.is_err() {
                closed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            closed,
            "local tunnel port {local_addr} remained open after drop"
        );

        let key_cfg = SshTunnel {
            host: "127.0.0.1".into(),
            port: ssh_addr.port(),
            user: "krust".into(),
            auth: SshAuth::KeyFile {
                path: key_path.clone(),
            },
        };
        let err = Tunnel::open(&key_cfg, None, "127.0.0.1", echo_addr.port(), &kh)
            .await
            .err()
            .unwrap();
        assert_eq!(err, SshError::PassphraseRequired { path: key_path });

        let key_tunnel = Tunnel::open(
            &key_cfg,
            Some(&Secret::new("test")),
            "127.0.0.1",
            echo_addr.port(),
            &kh,
        )
        .await
        .unwrap();
        assert_echo(key_tunnel.local_addr(), b"hello over key tunnel").await;
        drop(key_tunnel);

        let (ssh_addr2, ssh_task2) = spawn_ssh_server(88, client_pub).await;
        let stale_key = HostKey {
            port: ssh_addr2.port(),
            ..host_key.clone()
        };
        kh.trust(&stale_key).unwrap();
        let changed_cfg = SshTunnel {
            port: ssh_addr2.port(),
            ..password_cfg
        };
        let err = Tunnel::open(
            &changed_cfg,
            Some(&Secret::new("secret")),
            "127.0.0.1",
            echo_addr.port(),
            &kh,
        )
        .await
        .err()
        .unwrap();
        assert!(
            matches!(&err, SshError::HostKeyChanged { host, port, .. } if host == "127.0.0.1" && *port == ssh_addr2.port()),
            "expected HostKeyChanged, got {err:?}"
        );

        ssh_task.abort();
        ssh_task2.abort();
        echo_task.abort();
    }
}
