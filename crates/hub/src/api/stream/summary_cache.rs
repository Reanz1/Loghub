//! The summary shared by all open streams.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::api::public::{SummaryView, summary};
use crate::now_ms;
use crate::state::AppState;

/// Least time between two `summary` events.
pub(super) const SUMMARY_EVERY: Duration = Duration::from_secs(5);

/// The newest summary, shared by all streams so K widgets cost about one
/// build per [`SUMMARY_EVERY`], not K. A young entry is always served; it
/// counts as fresh for a caller only if it was built after the change that
/// made the caller ask.
#[derive(Default)]
pub struct SummaryCache {
    slot: Mutex<Option<Cached>>,
    /// Bumped once per published change, by
    /// [`AppState::publish`](crate::state::AppState::publish).
    generation: AtomicU64,
    builds: AtomicU64,
}

struct Cached {
    /// Taken before the build started.
    at: Instant,
    /// Generation read before the build started.
    generation: u64,
    view: Arc<SummaryView>,
}

impl SummaryCache {
    /// Summaries built so far (tests).
    pub fn builds(&self) -> u64 {
        self.builds.load(Ordering::Relaxed)
    }

    /// Records a change; call before publishing it.
    pub(crate) fn bump(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The generation of the newest published change.
    pub(super) fn current(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// The cached summary if it is less than [`SUMMARY_EVERY`] old, else a
    /// new one. The flag is true when the body was built at or after
    /// generation `min_gen`, i.e. it shows the caller's change. Concurrent
    /// callers wait for one build.
    pub(super) async fn get(
        &self,
        st: &AppState,
        min_gen: u64,
    ) -> Option<(Arc<SummaryView>, bool)> {
        let mut slot = self.slot.lock().await;
        if let Some(c) = slot.as_ref()
            && c.at.elapsed() < SUMMARY_EVERY
        {
            return Some((c.view.clone(), c.generation >= min_gen));
        }
        let at = Instant::now();
        let generation = self.generation.load(Ordering::SeqCst);
        let (s, now) = (st.clone(), now_ms());
        match crate::run_blocking("blocking task", move || summary(&s, now)).await {
            Ok(v) => {
                self.builds.fetch_add(1, Ordering::Relaxed);
                let view = Arc::new(v);
                *slot = Some(Cached {
                    at,
                    generation,
                    view: view.clone(),
                });
                Some((view, generation >= min_gen))
            }
            Err(e) => {
                tracing::warn!(
                    target: "loghub_hub::api::stream",
                    error = %e,
                    "stream: cannot build summary"
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{GuestKind, ProxmoxGuest, SqliteStore};

    #[tokio::test(start_paused = true)]
    async fn cache_serves_young_body_then_rebuilds() {
        let st = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
        let cache = &st.summary_cache;
        let total = |r: Option<(Arc<SummaryView>, bool)>| {
            let (v, fresh) = r.unwrap();
            (v.guests.total, fresh)
        };
        assert_eq!(total(cache.get(&st, 0).await), (0, true));
        st.store
            .upsert_proxmox_guests(&[ProxmoxGuest {
                node: "pve1".into(),
                vmid: 101,
                kind: GuestKind::Qemu,
                name: "vm-a".into(),
                status: "running".into(),
                cpu_pct: None,
                mem_pct: None,
            }])
            .unwrap();
        // Young: the cached body is reused, but it predates change `g`.
        assert_eq!(total(cache.get(&st, 0).await), (0, true));
        let g = cache.bump();
        assert_eq!(total(cache.get(&st, g).await), (0, false));
        assert_eq!(cache.builds(), 1);
        tokio::time::advance(SUMMARY_EVERY).await;
        assert_eq!(total(cache.get(&st, g).await), (1, true));
        assert_eq!(cache.builds(), 2);
    }
}
