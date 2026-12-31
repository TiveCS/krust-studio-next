//! The data shapes that every later PR builds on: saved connections, result
//! sets, filters, and change sets. See "Core data shapes" in `docs/plan.md`.

mod change;
mod connection;
mod filter;
mod result;

pub use change::{RowChange, RowKey, Value, bytes_of_hex};
pub use connection::{
    ColorPreset, Connection, ConnectionConfig, ConnectionId, RedisConfig, S3Config, Secret,
    SqlConfig, SshAuth, SshTunnel, StoreKind, TlsMode,
};
pub use filter::{Direction, Filter, Op, Sort};
pub use result::{BYTES_PREVIEW_LEN, Cell, Column, ColumnKind, ResultSet};
