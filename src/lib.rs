//! Device-side control lifecycle for the DN7 Linux agent.
//!
//! This module consumes authenticated events and never opens a socket.
pub mod coordinator;
pub mod metrics;
pub mod protocol;
pub mod update;
