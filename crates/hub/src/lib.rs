//! Loghub hub: central server. Modules are public for integration tests.

pub mod api;
pub mod auth;
pub mod cli;
pub mod crypto;
pub mod dialer;
pub mod freshness;
pub mod history;
pub mod ingest;
pub mod live;
pub mod logging;
pub mod notify;
pub mod proxmox;
pub mod retention;
pub mod state;
pub mod store;
mod text;
pub mod web;

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch (0 if the clock is before it).
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Runs `f` on the blocking pool; a panic in `f` resumes here. `what` names
/// the task in the panic raised when the pool cancels it.
pub(crate) async fn run_blocking<T: Send + 'static>(
    what: &'static str,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(r) => r,
        Err(e) => match e.try_into_panic() {
            Ok(p) => std::panic::resume_unwind(p),
            Err(e) => panic!("{what} failed: {e}"),
        },
    }
}
