use std::{
    borrow::Cow,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use russh::{
    Channel, Disconnect, Preferred,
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
/// When the SSH session ends (the server restarts it, or the network drops
/// it), the next connection to the local port opens a new session with the
/// same settings and the same host key check. The local port stays the same,
/// so connections that reconnect through it reach the target again.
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
        let session = open_session(config, secret, known_hosts).await?;

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|err| SshError::Forward(format!("could not bind local tunnel port: {err}")))?;
        let local_addr = listener.local_addr().map_err(|err| {
            SshError::Forward(format!("could not read local tunnel address: {err}"))
        })?;

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let forwarder = Arc::new(Forwarder {
            config: config.clone(),
            secret: secret.cloned(),
            known_hosts: known_hosts.clone(),
            target_host: target_host.to_owned(),
            target_port,
            session: tokio::sync::Mutex::new(Arc::new(session)),
        });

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
                        let forwarder = Arc::clone(&forwarder);
                        let mut task_shutdown = shutdown_rx.clone();
                        tasks.spawn(async move {
                            let channel = tokio::select! {
                                biased;
                                _ = task_shutdown.changed() => return,
                                channel = forwarder.channel(peer) => match channel {
                                    Some(channel) => channel,
                                    None => return,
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
            let session = Arc::clone(&*forwarder.session.lock().await);
            let _ = session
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

/// Forwards the tunnel's connections over one SSH session, and opens a new
/// session when that one is gone.
struct Forwarder {
    config: SshTunnel,
    secret: Option<Secret>,
    known_hosts: KnownHosts,
    target_host: String,
    target_port: u16,
    /// The SSH session in use. Connections that find it gone at the same
    /// time wait on this lock, and the first one replaces it for all of them.
    session: tokio::sync::Mutex<Arc<client::Handle<ClientHandler>>>,
}

impl Forwarder {
    /// Opens a channel to the target for a connection from `peer`. When the
    /// SSH session is gone, opens a new one and tries once more.
    async fn channel(&self, peer: SocketAddr) -> Option<Channel<client::Msg>> {
        let session = Arc::clone(&*self.session.lock().await);
        match self.open_channel(&session, peer).await {
            Ok(channel) => return Some(channel),
            // The session is gone.
            Err(russh::Error::SendError | russh::Error::Disconnect) => {}
            // The server answered but did not open the channel, for example
            // because it cannot reach the target.
            Err(_) => return None,
        }
        let session = self.reopen(&session).await.ok()?;
        self.open_channel(&session, peer).await.ok()
    }

    /// Replaces the session `gone` with a new one, unless another connection
    /// already did while this one waited for the lock.
    async fn reopen(
        &self,
        gone: &Arc<client::Handle<ClientHandler>>,
    ) -> Result<Arc<client::Handle<ClientHandler>>, SshError> {
        let mut session = self.session.lock().await;
        if Arc::ptr_eq(&session, gone) {
            let fresh = open_session(&self.config, self.secret.as_ref(), &self.known_hosts).await?;
            *session = Arc::new(fresh);
        }
        Ok(Arc::clone(&session))
    }

    async fn open_channel(
        &self,
        session: &client::Handle<ClientHandler>,
        peer: SocketAddr,
    ) -> Result<Channel<client::Msg>, russh::Error> {
        session
            .channel_open_direct_tcpip(
                self.target_host.clone(),
                u32::from(self.target_port),
                peer.ip().to_string(),
                u32::from(peer.port()),
            )
            .await
    }
}

/// Connects to the SSH server, verifies its host key against `known_hosts`
/// before sending any credentials, and authenticates.
async fn open_session(
    config: &SshTunnel,
    secret: Option<&Secret>,
    known_hosts: &KnownHosts,
) -> Result<client::Handle<ClientHandler>, SshError> {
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

    if let Err(err) = auth::authenticate(&mut handle, &config.user, &config.auth, secret).await {
        let _ = handle
            .disconnect(Disconnect::ByApplication, "authentication failed", "en")
            .await;
        return Err(err);
    }
    Ok(handle)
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
    use std::{
        fs,
        sync::atomic::{AtomicUsize, Ordering},
    };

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
        /// How many times a client sent a password.
        passwords: Arc<AtomicUsize>,
        /// The sessions that opened a forwarding channel, to end them.
        sessions: Arc<Mutex<Vec<server::Handle>>>,
    }

    impl TestSshServer {
        /// Ends every session from the server side, as a restart would.
        async fn end_sessions(&self) {
            let sessions = std::mem::take(&mut *self.sessions.lock().unwrap());
            for session in sessions {
                let _ = session
                    .disconnect(Disconnect::ByApplication, "ended".into(), "en".into())
                    .await;
            }
            // Give the client a moment to see the session end.
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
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
            self.passwords.fetch_add(1, Ordering::SeqCst);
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
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            self.sessions.lock().unwrap().push(session.handle());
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
    ) -> (SocketAddr, TestSshServer, tokio::task::JoinHandle<()>) {
        let host_key = PrivateKey::from(Ed25519Keypair::from_seed(&[host_seed; 32]));
        let config = Arc::new(server::Config {
            auth_rejection_time: Duration::from_millis(10),
            keys: vec![host_key],
            ..server::Config::default()
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ssh_server = TestSshServer {
            allowed_user: "krust".into(),
            allowed_password: "secret".into(),
            allowed_pubkey,
            passwords: Arc::default(),
            sessions: Arc::default(),
        };
        let mut running = ssh_server.clone();
        let task = tokio::spawn(async move {
            let _ = running.run_on_socket(config, &listener).await;
        });
        (addr, ssh_server, task)
    }

    /// The `known_hosts` entry for a test server on `port` whose host key
    /// comes from `seed`.
    fn ed25519_host_key(seed: u8, port: u16) -> HostKey {
        let key = PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
        HostKey::from_public_key("127.0.0.1", port, key.public_key()).unwrap()
    }

    /// Asserts that the tunnel closes a connection to `addr` without
    /// forwarding it.
    async fn assert_no_echo(addr: SocketAddr) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let _ = stream.write_all(b"ping").await;
        let mut reply = [0u8; 4];
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut reply))
            .await
            .expect("the tunnel should close the connection");
        assert!(read.is_err(), "the connection was forwarded");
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
        let (ssh_addr, _, ssh_task) = spawn_ssh_server(77, client_pub.clone()).await;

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

        let (ssh_addr2, _, ssh_task2) = spawn_ssh_server(88, client_pub).await;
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

    #[tokio::test]
    async fn a_dropped_session_is_opened_again_once_with_its_host_key_checked() {
        let dir = tempfile::tempdir().unwrap();
        let kh = KnownHosts::new(dir.path().join("known_hosts"));
        let (echo_addr, echo_task) = spawn_echo_server().await;
        let unused_key = PrivateKey::from(Ed25519Keypair::from_seed(&[1; 32]));
        let (ssh_addr, server, ssh_task) =
            spawn_ssh_server(77, unused_key.public_key().clone()).await;
        let host_key = ed25519_host_key(77, ssh_addr.port());
        kh.trust(&host_key).unwrap();
        let config = SshTunnel {
            host: "127.0.0.1".into(),
            port: ssh_addr.port(),
            user: "krust".into(),
            auth: SshAuth::Password,
        };
        let tunnel = Tunnel::open(
            &config,
            Some(&Secret::new("secret")),
            "127.0.0.1",
            echo_addr.port(),
            &kh,
        )
        .await
        .unwrap();
        let addr = tunnel.local_addr();
        assert_echo(addr, b"first session").await;
        assert_eq!(server.passwords.load(Ordering::SeqCst), 1);

        // Connections that find the session gone together open one new session.
        server.end_sessions().await;
        tokio::join!(
            assert_echo(addr, b"one"),
            assert_echo(addr, b"two"),
            assert_echo(addr, b"three"),
            assert_echo(addr, b"four"),
        );
        assert_eq!(server.passwords.load(Ordering::SeqCst), 2);

        // A new session checks the host key again, and a changed key is
        // refused before the password is sent.
        fs::write(kh.path(), "").unwrap();
        kh.trust(&ed25519_host_key(99, ssh_addr.port())).unwrap();
        server.end_sessions().await;
        assert_no_echo(addr).await;
        assert_eq!(server.passwords.load(Ordering::SeqCst), 2);

        // A failed attempt does not stop the next connection from trying again.
        fs::write(kh.path(), "").unwrap();
        kh.trust(&host_key).unwrap();
        assert_echo(addr, b"after the key is trusted again").await;
        assert_eq!(server.passwords.load(Ordering::SeqCst), 3);

        drop(tunnel);
        ssh_task.abort();
        echo_task.abort();
    }
}
