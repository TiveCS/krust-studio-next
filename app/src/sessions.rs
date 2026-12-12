//! Open connections, shared by every view. Each saved connection has at most
//! one session; views borrow its driver from here.

use std::{collections::HashMap, sync::Arc};

use gpui_kit::{Context, EventEmitter};
use krust_core::{
    connections::{Connected, Session},
    model::{Connection, ConnectionId, Secret},
    sql::SqlDriver,
};

pub enum SessionState {
    Connecting { attempt: u64 },
    Open(Connected),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Opened(ConnectionId),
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

    /// The SQL driver of an open SQL session.
    pub fn sql(&self, id: &ConnectionId) -> Option<Arc<dyn SqlDriver>> {
        match self.states.get(id)? {
            SessionState::Open(Connected {
                session: Session::Sql(driver),
                ..
            }) => Some(driver.clone()),
            SessionState::Connecting { .. } | SessionState::Failed(_) => None,
        }
    }

    /// Opens a session for `connection`. Does nothing while one is open or
    /// connecting; after a failure it tries again.
    pub fn connect(
        &mut self,
        connection: &Connection,
        password: Option<Secret>,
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
            krust_core::connections::connect(&config, password.as_ref()).await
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
                let state = match result {
                    Ok(Ok(connected)) => SessionState::Open(connected),
                    Ok(Err(error)) => SessionState::Failed(error.to_string()),
                    Err(error) => {
                        SessionState::Failed(format!("the connect task stopped: {error}"))
                    }
                };
                let opened = matches!(state, SessionState::Open(_));
                this.states.insert(id.clone(), state);
                if opened {
                    cx.emit(SessionEvent::Opened(id));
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
