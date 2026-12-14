//! Saved connections and opening them: the connection store (`connections.json`
//! plus the OS keychain) and [`connect`], which turns a saved config into an
//! open [`Session`].

mod secrets;
mod session;
mod store;

pub use secrets::{Keychain, MemorySecrets, SecretError, SecretStore};
pub use session::{ConnectError, Connected, QuerySession, Session, connect};
pub use store::{
    CONFIG_DIR_ENV, ConnectionStore, FILE_NAME, PasswordChange, StoreError, config_dir,
};
