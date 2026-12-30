//! Open connections, shared by every view. Each saved connection has at most
//! one session; views borrow its driver from here.

use std::{collections::HashMap, sync::Arc};

use gpui_kit::{Context, EventEmitter};
use krust_core::{
    connections::{ConnectError, Connected, Session},
    model::{Connection, ConnectionId, Secret},
    redis::RedisDriver,
    s3::S3Client,
    sql::SqlDriver,
    ssh::{HostKey, KnownHosts, SshError},
};

pub enum SessionState {
    Connecting { attempt: u64 },
    Open(Connected),
    TrustHostKey(HostKey),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Opened(ConnectionId),
    UnknownHostKey(ConnectionId, HostKey),
    Closed(ConnectionId),
}

#[derive(Default)]
pub struct Sessions {
    states: HashMap<ConnectionId, SessionState>,
    attempts: u64,
}

impl EventEmitter<SessionEvent> for Sessions {}

impl Sessions {
    pub fn state(&self, id: &ConnectionId) -> Option<&SessionState> {
        self.states.get(id)
    }

    /// The connections whose session is open.
    pub fn open(&self) -> Vec<ConnectionId> {
        self.states
            .iter()
            .filter(|(_, state)| matches!(state, SessionState::Open(_)))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The open connection handle, used by SQL editor tabs to open an
    /// isolated query driver over the same SSH tunnel.
    pub fn connected(&self, id: &ConnectionId) -> Option<Connected> {
        match self.states.get(id)? {
            SessionState::Open(connected) => Some(connected.clone()),
            SessionState::Connecting { .. }
            | SessionState::TrustHostKey(_)
            | SessionState::Failed(_) => None,
        }
    }

    /// The SQL driver of an open SQL session.
    pub fn sql(&self, id: &ConnectionId) -> Option<Arc<dyn SqlDriver>> {
        match self.states.get(id)? {
            SessionState::Open(Connected {
                session: Session::Sql(driver),
                ..
            }) => Some(driver.clone()),
            SessionState::Open(Connected {
                session: Session::Redis(_) | Session::S3(_),
                ..
            })
            | SessionState::Connecting { .. }
            | SessionState::TrustHostKey(_)
            | SessionState::Failed(_) => None,
        }
    }

    /// The Redis driver of an open Redis session.
    pub fn redis(&self, id: &ConnectionId) -> Option<Arc<RedisDriver>> {
        match self.states.get(id)? {
            SessionState::Open(Connected {
                session: Session::Redis(driver),
                ..
            }) => Some(driver.clone()),
            SessionState::Open(Connected {
                session: Session::Sql(_) | Session::S3(_),
                ..
            })
            | SessionState::Connecting { .. }
            | SessionState::TrustHostKey(_)
            | SessionState::Failed(_) => None,
        }
    }

    /// The client of an open S3 session.
    pub fn s3(&self, id: &ConnectionId) -> Option<Arc<S3Client>> {
        match self.states.get(id)? {
            SessionState::Open(Connected {
                session: Session::S3(client),
                ..
            }) => Some(client.clone()),
            SessionState::Open(Connected {
                session: Session::Sql(_) | Session::Redis(_),
                ..
            })
            | SessionState::Connecting { .. }
            | SessionState::TrustHostKey(_)
            | SessionState::Failed(_) => None,
        }
    }

    /// Opens a session for `connection`. Does nothing while one is open or
    /// connecting; after a failure or an untrusted host key it tries again.
    pub fn connect(
        &mut self,
        connection: &Connection,
        password: Option<Secret>,
        ssh_secret: Option<Secret>,
        known_hosts: Option<KnownHosts>,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.states.get(&connection.id),
            Some(SessionState::Connecting { .. } | SessionState::Open(_))
        ) {
            return;
        }
        self.attempts += 1;
        let attempt = self.attempts;
        let id = connection.id.clone();
        self.states
            .insert(id.clone(), SessionState::Connecting { attempt });
        cx.notify();

        let config = connection.config.clone();
        let opening = krust_core::spawn(async move {
            krust_core::connections::connect(
                &config,
                password.as_ref(),
                ssh_secret.as_ref(),
                known_hosts.as_ref(),
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let result = opening.await;
            this.update(cx, |this, cx| {
                // A disconnect or a newer attempt replaced this one.
                if !matches!(
                    this.states.get(&id),
                    Some(SessionState::Connecting { attempt: current }) if *current == attempt
                ) {
                    return;
                }
                let (state, event) = match result {
                    Ok(Ok(connected)) => (
                        SessionState::Open(connected),
                        Some(SessionEvent::Opened(id.clone())),
                    ),
                    Ok(Err(ConnectError::Ssh(SshError::UnknownHostKey(key)))) => (
                        SessionState::TrustHostKey(key.clone()),
                        Some(SessionEvent::UnknownHostKey(id.clone(), key)),
                    ),
                    Ok(Err(error)) => (SessionState::Failed(error.to_string()), None),
                    Err(error) => (
                        SessionState::Failed(format!("the connect task stopped: {error}")),
                        None,
                    ),
                };
                this.states.insert(id, state);
                if let Some(event) = event {
                    cx.emit(event);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Records a failure that happened before connecting, such as a keychain
    /// error.
    pub fn fail(&mut self, id: ConnectionId, message: String, cx: &mut Context<Self>) {
        self.close(&id, cx);
        self.states.insert(id, SessionState::Failed(message));
        cx.notify();
    }

    /// Closes the session. Dropping the last driver handle closes the
    /// connection.
    pub fn close(&mut self, id: &ConnectionId, cx: &mut Context<Self>) {
        if let Some(state) = self.states.remove(id) {
            if matches!(state, SessionState::Open(_)) {
                cx.emit(SessionEvent::Closed(id.clone()));
            }
            cx.notify();
        }
    }
}
