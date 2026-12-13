//! Saved connections in the app: the store as a GPUI entity, and the
//! connection dialog that creates, edits, tests and deletes them.

mod dialog;
pub mod form;
pub(crate) mod host_key;
pub mod ssh_form;

use std::path::Path;

use gpui_kit::Context;
use krust_core::{
    connections::{ConnectionStore, PasswordChange, StoreError},
    model::{Connection, ConnectionId, Secret},
};

pub use dialog::{ConnectionDialog, DialogEvent, open_connection_dialog};

/// The saved connections. When `connections.json` cannot be read, the list
/// is empty, the error shows in the shell, and saving is refused so the
/// file is never overwritten.
pub struct Connections {
    store: Result<ConnectionStore, StoreError>,
}

impl Connections {
    pub fn new(store: Result<ConnectionStore, StoreError>) -> Self {
        Self { store }
    }

    pub fn list(&self) -> &[Connection] {
        self.store.as_ref().map_or(&[], ConnectionStore::list)
    }

    pub fn get(&self, id: &ConnectionId) -> Option<&Connection> {
        self.store.as_ref().ok()?.get(id)
    }

    pub fn load_error(&self) -> Option<&StoreError> {
        self.store.as_ref().err()
    }

    pub fn path(&self) -> Option<&Path> {
        Some(self.store.as_ref().ok()?.path())
    }

    pub fn new_id(&self) -> Result<ConnectionId, StoreError> {
        Ok(self.store()?.new_id())
    }

    pub fn password(&self, id: &ConnectionId) -> Result<Option<Secret>, StoreError> {
        self.store()?.password(id)
    }

    pub fn ssh_secret(&self, id: &ConnectionId) -> Result<Option<Secret>, StoreError> {
        self.store()?.ssh_secret(id)
    }

    pub fn save(
        &mut self,
        connection: Connection,
        password: PasswordChange,
        ssh_secret: PasswordChange,
        cx: &mut Context<Self>,
    ) -> Result<(), StoreError> {
        self.store_mut()?.save(connection, password, ssh_secret)?;
        cx.notify();
        Ok(())
    }

    pub fn delete(&mut self, id: &ConnectionId, cx: &mut Context<Self>) -> Result<(), StoreError> {
        self.store_mut()?.delete(id)?;
        cx.notify();
        Ok(())
    }

    fn store(&self) -> Result<&ConnectionStore, StoreError> {
        self.store.as_ref().map_err(Clone::clone)
    }

    fn store_mut(&mut self) -> Result<&mut ConnectionStore, StoreError> {
        self.store.as_mut().map_err(|error| error.clone())
    }
}
