//! The background session service: sessions, tunnels, jobs, schema cache,
//! query log, safety gate, events. No tokio types appear in its public API.

mod audit;
pub mod events;
pub mod formats;
pub mod import;
pub mod jobs;
pub mod log;
pub mod reads;
pub mod safety;
mod schema_cache;
pub mod service;
pub mod sessions;
#[cfg(feature = "test-hooks")]
pub mod test_hooks;
mod tunnels;

pub use events::{ConnectionHandle, Event, EventKind, EventRx, JobId, SessionId};
pub use jobs::{Destroy, Exported, Job};
pub use log::LogEntry;
pub use reads::{KeyValue, Read, Rows};
/// The MongoDB query tab's statements, for the app to split and classify.
pub use rt_nosql::shell;
pub use service::{Connecting, SessionService};
pub use sessions::{Connector, Drivers, SecretFor, SecretSource};
