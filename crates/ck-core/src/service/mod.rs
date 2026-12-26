//! Services: their definitions, states, processes and identity records.
//!
//! The manager runs inside the supervisor and owns every service process. It
//! returns errors and outcomes for the supervisor to log; the one thing it
//! reports on its own, restart on crash, goes through the log sink the
//! supervisor installs (`Manager::set_log`).

pub mod adapters;
pub mod desired;
pub mod fleet;
pub mod identity;
pub mod manager;
mod process;
pub mod record;
pub mod restart;
pub mod spec;
pub mod state;
pub mod supervise;

pub use manager::Manager;
pub use restart::{RestartReport, ServiceFailure, Session, apply};
pub use spec::{ServiceId, ServiceSpec, StopMethod, StopSignal};
pub use state::ServiceState;
pub use supervise::RestartPolicy;
