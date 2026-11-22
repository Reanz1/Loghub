//! Loghub hub: central server. Modules are public for integration tests.

pub mod api;
pub mod auth;
pub mod cli;
pub mod crypto;
pub mod history;
pub mod ingest;
pub mod live;
pub mod logging;
pub mod proxmox;
pub mod retention;
pub mod state;
pub mod store;
pub mod web;

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch (0 if the clock is before it).
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
