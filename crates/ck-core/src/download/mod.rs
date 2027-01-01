//! Downloads (D3): URL policy, the transport trait and fetching to a checked file. Synchronous;
//! async callers use `spawn_blocking`.

pub mod fetch;
pub mod policy;
pub mod transport;
pub mod verified;
