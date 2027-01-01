//! The service state machine: stopped, starting, running, stopping, failed. A protected service
//! whose stop timed out stays `stopping`; restart on crash (D39) adds no state, only `restarts` and
//! `restart_at`.

use serde::{Deserialize, Serialize};

/// Where a service is in its life cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceState {
    Stopped,
    Starting,
    Running,
    Stopping,
    Failed,
}
