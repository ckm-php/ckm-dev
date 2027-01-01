//! Service definitions, states, processes and records. The manager owns every process; restart on
//! crash reports through `Manager::set_log`.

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
