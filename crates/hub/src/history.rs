//! One hour of CPU/RAM history per host and source, for widget graphs.
//!
//! Memory only, fixed size: 360 buckets of 10 s per key and origin. A
//! subscriber task ([`spawn`]) feeds it from [`LiveEvent::Metrics`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

use crate::freshness::pick_origin;
use crate::ingest::LiveEvent;
use crate::state::AppState;
use crate::store::{self, HostId, Origin, SourceId, Store};

/// Width of one bucket.
pub const BUCKET_MS: i64 = 10_000;
/// Buckets per ring: one hour.
pub const BUCKETS: usize = 360;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SeriesKey {
    Host(HostId),
    Source(SourceId),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, utoipa::ToSchema)]
pub struct Point {
    pub ts_ms: i64,
    pub cpu_pct: f32,
    pub mem_pct: f32,
}

#[derive(Clone, Copy)]
struct Slot {
    bucket: i64,
    point: Point,
}

struct Ring {
    slots: [Option<Slot>; BUCKETS],
}

fn bucket_of(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(BUCKET_MS)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn index(bucket: i64) -> usize {
    bucket.rem_euclid(BUCKETS as i64) as usize
}

impl Ring {
    fn new() -> Ring {
        Ring {
            slots: [None; BUCKETS],
        }
    }

    fn record(&mut self, p: Point) {
        let bucket = bucket_of(p.ts_ms);
        let slot = &mut self.slots[index(bucket)];
        // An older sample must not overwrite a newer one that shares the slot.
        if slot.is_none_or(|s| s.bucket <= bucket) {
            *slot = Some(Slot { bucket, point: p });
        }
    }

    fn newest(&self) -> Option<Point> {
        self.slots
            .iter()
            .flatten()
            .max_by_key(|s| s.bucket)
            .map(|s| s.point)
    }

    /// Points in the last hour before `now` that are not older than
    /// `since_ms`, oldest first.
    fn points(&self, since_ms: i64, now: i64) -> Vec<Point> {
        let last = bucket_of(now);
        let first = last - BUCKETS as i64 + 1;
        let mut v: Vec<(i64, Point)> = self
            .slots
            .iter()
            .flatten()
            .filter(|s| s.bucket >= first && s.bucket <= last && s.point.ts_ms >= since_ms)
            .map(|s| (s.bucket, s.point))
            .collect();
        v.sort_by_key(|(b, _)| *b);
        v.into_iter().map(|(_, p)| p).collect()
    }
}

struct Pair {
    collector: Ring,
    proxmox: Ring,
}

#[derive(Default)]
pub struct History {
    map: Mutex<HashMap<SeriesKey, Pair>>,
}

impl History {
    pub fn new() -> History {
        History::default()
    }

    pub fn record(&self, key: SeriesKey, origin: Origin, ts_ms: i64, cpu: f32, mem: f32) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let pair = map.entry(key).or_insert_with(|| Pair {
            collector: Ring::new(),
            proxmox: Ring::new(),
        });
        let ring = match origin {
            Origin::Collector => &mut pair.collector,
            Origin::Proxmox => &mut pair.proxmox,
        };
        ring.record(Point {
            ts_ms,
            cpu_pct: cpu,
            mem_pct: mem,
        });
    }

    /// The series to show, with its origin: collector points while the
    /// newest one is fresh, else Proxmox, else stale collector points.
    /// `None` when nothing was recorded.
    pub fn series_with_origin(
        &self,
        key: &SeriesKey,
        since_ms: i64,
        now: i64,
    ) -> Option<(Origin, Vec<Point>)> {
        let map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let pair = map.get(key)?;
        let (c, p) = (pair.collector.newest(), pair.proxmox.newest());
        let origin = pick_origin(c.map(|c| c.ts_ms), p.is_some(), now)?;
        let ring = match origin {
            Origin::Collector => &pair.collector,
            Origin::Proxmox => &pair.proxmox,
        };
        Some((origin, ring.points(since_ms, now)))
    }

    pub fn series(&self, key: &SeriesKey, since_ms: i64, now: i64) -> Vec<Point> {
        self.series_with_origin(key, since_ms, now)
            .map(|(_, p)| p)
            .unwrap_or_default()
    }

    /// Forgets every point of `origin`; the other origin's points stay.
    pub fn clear_origin(&self, origin: Origin) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        for pair in map.values_mut() {
            match origin {
                Origin::Collector => pair.collector = Ring::new(),
                Origin::Proxmox => pair.proxmox = Ring::new(),
            }
        }
    }

    /// Drops every key not in `hosts` or `sources`.
    pub fn retain_inventory(&self, hosts: &HashSet<HostId>, sources: &HashSet<SourceId>) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|k, _| match k {
            SeriesKey::Host(h) => hosts.contains(h),
            SeriesKey::Source(s) => sources.contains(s),
        });
    }
}

fn prune(store: &dyn Store, history: &History) -> store::Result<()> {
    let mut hosts = HashSet::new();
    let mut sources = HashSet::new();
    for h in store.list_hosts()? {
        sources.extend(store.list_sources(&h.id)?.into_iter().map(|s| s.id));
        hosts.insert(h.id);
    }
    history.retain_inventory(&hosts, &sources);
    Ok(())
}

/// [`prune`] on the blocking pool; failures are logged.
async fn prune_logged(store: &Arc<dyn Store>, history: &Arc<History>) {
    let h = Arc::clone(history);
    if let Err(e) = store::blocking(Arc::clone(store), move |s| prune(s, &h)).await {
        tracing::error!(error = %e, "history: prune failed");
    }
}

/// Records every [`LiveEvent::Metrics`] into `state.history` and prunes keys
/// on [`LiveEvent::InventoryChanged`], and after a lag (which may have
/// swallowed one). Subscribes before returning, so events sent after the
/// call are not missed. Ends when the channel closes.
pub fn spawn(state: &AppState) -> JoinHandle<()> {
    let mut rx = state.live.subscribe();
    let history = Arc::clone(&state.history);
    let store = Arc::clone(&state.store);
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(LiveEvent::Metrics {
                    host,
                    origin,
                    host_metrics: m,
                    sources,
                }) => {
                    history.record(SeriesKey::Host(host), origin, m.ts_ms, m.cpu_pct, m.mem_pct);
                    for (id, c) in sources.iter() {
                        history.record(
                            SeriesKey::Source(*id),
                            origin,
                            c.ts_ms,
                            c.cpu_pct,
                            c.mem_pct,
                        );
                    }
                }
                Ok(LiveEvent::InventoryChanged) => prune_logged(&store, &history).await,
                Ok(LiveEvent::Lines { .. } | LiveEvent::ContainerUpdated { .. }) => {}
                // Missed metrics only leave gaps in the graph; a missed
                // inventory change is caught up by pruning now.
                Err(RecvError::Lagged(n)) => {
                    tracing::warn!(missed = n, "history: lagged");
                    prune_logged(&store, &history).await;
                }
                Err(RecvError::Closed) => break,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freshness::COLLECTOR_FRESH_MS;

    fn k() -> SeriesKey {
        SeriesKey::Host(HostId("h".into()))
    }

    #[test]
    fn ring_keeps_last_hour_only() {
        let h = History::new();
        for i in 0..400 {
            h.record(k(), Origin::Collector, i * BUCKET_MS, i as f32, 1.0);
        }
        let now = 399 * BUCKET_MS;
        let pts = h.series(&k(), 0, now);
        assert_eq!(pts.len(), 360);
        assert_eq!(pts[0].cpu_pct, 40.0);
        assert_eq!(pts[359].cpu_pct, 399.0);
    }

    #[test]
    fn bucket_latest_wins() {
        let h = History::new();
        h.record(k(), Origin::Collector, 100_000, 1.0, 1.0);
        h.record(k(), Origin::Collector, 105_000, 2.0, 3.0);
        let pts = h.series(&k(), 0, 106_000);
        assert_eq!(pts.len(), 1);
        assert_eq!((pts[0].cpu_pct, pts[0].mem_pct), (2.0, 3.0));
    }

    #[test]
    fn prefers_fresh_collector_else_proxmox() {
        let h = History::new();
        h.record(k(), Origin::Proxmox, 100_000, 9.0, 9.0);
        h.record(k(), Origin::Collector, 100_000, 1.0, 1.0);
        let (o, p) = h.series_with_origin(&k(), 0, 110_000).unwrap();
        assert_eq!((o, p[0].cpu_pct), (Origin::Collector, 1.0));
        let later = 100_000 + COLLECTOR_FRESH_MS;
        let (o, p) = h.series_with_origin(&k(), 0, later).unwrap();
        assert_eq!((o, p[0].cpu_pct), (Origin::Proxmox, 9.0));
    }

    #[test]
    fn stale_collector_used_when_no_proxmox() {
        let h = History::new();
        h.record(k(), Origin::Collector, 100_000, 1.0, 1.0);
        let (o, _) = h.series_with_origin(&k(), 0, 500_000).unwrap();
        assert_eq!(o, Origin::Collector);
    }

    #[tokio::test]
    async fn lag_prunes_inventory() {
        use crate::state::{AppState, LIVE_CAPACITY};
        use crate::store::SqliteStore;
        let st = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
        let task = spawn(&st);
        // A host the store does not know: only a prune drops it.
        st.history.record(k(), Origin::Collector, 1, 1.0, 1.0);
        // Overflow the channel before the task runs; no InventoryChanged
        // is ever received.
        for _ in 0..LIVE_CAPACITY + 10 {
            let _ = st.live.send(LiveEvent::Lines {
                source: SourceId(1),
                lines: Vec::new().into(),
            });
        }
        for _ in 0..200 {
            if st.history.series(&k(), 0, 2).is_empty() {
                task.abort();
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("lag did not prune the history");
    }

    #[test]
    fn retain_drops_unknown_keys() {
        let h = History::new();
        h.record(k(), Origin::Collector, 1, 1.0, 1.0);
        h.record(
            SeriesKey::Source(SourceId(7)),
            Origin::Collector,
            1,
            1.0,
            1.0,
        );
        h.retain_inventory(&HashSet::from([HostId("h".into())]), &HashSet::new());
        assert_eq!(h.series(&k(), 0, 2).len(), 1);
        assert!(h.series(&SeriesKey::Source(SourceId(7)), 0, 2).is_empty());
    }

    #[test]
    fn clear_origin_drops_only_that_origin() {
        let h = History::new();
        h.record(k(), Origin::Proxmox, 100_000, 9.0, 9.0);
        h.record(k(), Origin::Collector, 100_000, 1.0, 1.0);
        h.clear_origin(Origin::Proxmox);
        let (o, p) = h.series_with_origin(&k(), 0, 110_000).unwrap();
        assert_eq!((o, p[0].cpu_pct), (Origin::Collector, 1.0));
        h.clear_origin(Origin::Collector);
        assert!(h.series_with_origin(&k(), 0, 110_000).is_none());
    }
}
