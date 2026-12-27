//! Age-based log retention: an hourly task deletes `log_lines` older than
//! setting `log_retention_days` (default 7). Size-based limits arrive in
//! phase 2.

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::now_ms;
use crate::store::{self, Store};

/// Setting holding the number of days logs are kept (a JSON integer).
pub const RETENTION_SETTING: &str = "log_retention_days";
pub const DEFAULT_RETENTION_DAYS: u64 = 7;
/// Longest accepted retention; larger or invalid values use the default.
const MAX_RETENTION_DAYS: u64 = 3650;
/// Time between prune runs. The first run is immediate.
pub const PRUNE_EVERY: Duration = Duration::from_secs(3600);
const DAY_MS: i64 = 86_400_000;

/// The configured retention in days, falling back to the default.
pub fn retention_days(store: &dyn Store) -> store::Result<u64> {
    let days = store
        .get_setting(RETENTION_SETTING)?
        .and_then(|v| v.as_u64())
        .filter(|d| (1..=MAX_RETENTION_DAYS).contains(d));
    Ok(days.unwrap_or(DEFAULT_RETENTION_DAYS))
}

/// One prune at time `now`; returns the number of deleted lines.
pub fn prune_once(store: &dyn Store, now: i64) -> store::Result<u64> {
    let days = retention_days(store)?;
    // `days` is at most MAX_RETENTION_DAYS, so this cannot overflow.
    store.prune_logs_before(now - days as i64 * DAY_MS)
}

/// Starts the hourly prune task.
pub fn spawn(store: Arc<dyn Store>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(PRUNE_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            match store::blocking(store.clone(), |s| prune_once(s, now_ms())).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(lines = n, "retention: deleted old log lines"),
                Err(e) => tracing::error!(error = %e, "retention: prune failed"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SqliteStore;
    use loghub_proto::{Level, LogLine, SourceInfo, SourceKind, SourceState, Stream};
    use serde_json::json;

    #[test]
    fn prune_uses_the_setting_and_defaults_to_7_days() {
        let s = SqliteStore::memory().unwrap();
        assert_eq!(retention_days(&s).unwrap(), 7);
        let h = s.create_standalone_host("h").unwrap();
        let src = SourceInfo {
            key: "docker:a".into(),
            name: "a".into(),
            kind: SourceKind::Container,
            stack: None,
            logs_available: true,
            unavailable_reason: None,
            state: SourceState::Running,
            image: None,
        };
        let sid = s.upsert_sources(&h, &[src]).unwrap()[0].1;
        let now = 100 * DAY_MS;
        let at = |days_ago: i64| LogLine {
            source: "docker:a".into(),
            ts_ms: now - days_ago * DAY_MS,
            level: Level::Info,
            stream: Stream::Stdout,
            text: format!("{days_ago} days ago"),
        };
        let rows: Vec<_> = [10, 8, 6, 2, 0].into_iter().map(|d| (sid, at(d))).collect();
        s.insert_lines(&rows).unwrap();
        assert_eq!(prune_once(&s, now).unwrap(), 2);
        s.set_setting(RETENTION_SETTING, &json!(3)).unwrap();
        assert_eq!(prune_once(&s, now).unwrap(), 1);
        for bad in [json!(0), json!("x"), json!(100_000)] {
            s.set_setting(RETENTION_SETTING, &bad).unwrap();
            assert_eq!(retention_days(&s).unwrap(), 7, "{bad}");
        }
        assert_eq!(s.logs_before(sid, None, 10).unwrap().len(), 2);
    }
}
