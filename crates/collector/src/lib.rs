//! Loghub collector library: log and metric sources, shared with the hub's tests.

pub mod backoff;
pub mod check;
pub mod cli;
pub mod config;
pub mod docker;
pub mod host;
pub mod level;
pub mod line;
pub mod link;
pub mod logging;
pub mod outbox;
pub mod positions;
pub mod run;
pub mod stats;

/// Locks `m`, ignoring poisoning (a panicked holder leaves the data usable).
pub(crate) fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Milliseconds since the Unix epoch; 0 if the clock is before it.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
