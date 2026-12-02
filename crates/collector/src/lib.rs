//! Loghub collector library: log and metric sources, shared with the hub's tests.

pub mod backoff;
pub mod check;
pub mod cli;
pub mod config;
pub mod docker;
pub mod files;
pub mod host;
pub mod identity;
pub mod level;
pub mod line;
pub mod link;
pub mod listen;
pub mod logging;
pub mod outbox;
pub mod positions;
pub mod run;
pub mod stats;

/// Locks `m`, ignoring poisoning (a panicked holder leaves the data usable).
pub(crate) fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Sampling timer; a slow tick delays the next one instead of bursting.
pub(crate) fn ticker(secs: u32) -> tokio::time::Interval {
    let mut t = tokio::time::interval(std::time::Duration::from_secs(u64::from(secs.max(1))));
    t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    t
}

/// Milliseconds since the Unix epoch; 0 if the clock is before it.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
