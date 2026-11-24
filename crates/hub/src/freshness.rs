//! Which sample of a host is current: the collector's, else Proxmox's.
//! One place for the 30 s rule, shared by the dashboard, the live feeds
//! and the history series.

use std::collections::HashMap;

use crate::store::{HostId, HostSample, Origin, PerOrigin};

/// A collector sample younger than this wins over a Proxmox one; any sample
/// at least this old is shown with `stale: true`. Sample times are hub
/// receive times (see `ingest`), so a guest clock cannot skew this.
pub const COLLECTOR_FRESH_MS: i64 = 30_000;

/// True when a sample taken at `ts_ms` is too old to present as current.
pub fn is_stale(ts_ms: i64, now: i64) -> bool {
    now - ts_ms >= COLLECTOR_FRESH_MS
}

/// The origin to show given the newest collector sample time (if any) and
/// whether Proxmox has a sample: a fresh collector sample, else Proxmox,
/// else a stale collector sample.
pub(crate) fn pick_origin(
    collector_ts: Option<i64>,
    has_proxmox: bool,
    now: i64,
) -> Option<Origin> {
    match collector_ts {
        Some(ts) if !is_stale(ts, now) => Some(Origin::Collector),
        _ if has_proxmox => Some(Origin::Proxmox),
        Some(_) => Some(Origin::Collector),
        None => None,
    }
}

/// The host sample to show: a fresh collector sample, else the Proxmox one,
/// else a stale collector sample.
pub fn pick_host_sample(m: &PerOrigin<HostSample>, now: i64) -> Option<(&HostSample, Origin)> {
    let origin = pick_origin(
        m.collector.as_ref().map(|c| c.ts_ms),
        m.proxmox.is_some(),
        now,
    )?;
    let sample = match origin {
        Origin::Collector => m.collector.as_ref(),
        Origin::Proxmox => m.proxmox.as_ref(),
    }?;
    Some((sample, origin))
}

/// Live-update form of [`pick_host_sample`]: records a collector sample in
/// `collector_ts` and says whether a sample of `origin` taken at `ts_ms`
/// should be shown. A Proxmox sample never hides a fresh collector one.
pub(crate) fn show_host(
    collector_ts: &mut HashMap<HostId, i64>,
    host: &HostId,
    origin: Origin,
    ts_ms: i64,
    now: i64,
) -> bool {
    match origin {
        Origin::Collector => {
            let ts = collector_ts.entry(host.clone()).or_insert(ts_ms);
            *ts = (*ts).max(ts_ms);
            true
        }
        Origin::Proxmox => collector_ts.get(host).is_none_or(|&ts| is_stale(ts, now)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(ts_ms: i64, cpu: f32) -> HostSample {
        HostSample {
            ts_ms,
            cpu_pct: cpu,
            mem_pct: 0.0,
        }
    }

    #[test]
    fn host_sample_priority() {
        let now = 100_000;
        let both = |c, p| PerOrigin {
            collector: Some(s(c, 1.0)),
            proxmox: Some(s(p, 2.0)),
        };
        let (_, o) = pick_host_sample(&both(now - 29_999, now), now).unwrap();
        assert_eq!(o, Origin::Collector);
        let (_, o) = pick_host_sample(&both(now - 30_000, now), now).unwrap();
        assert_eq!(o, Origin::Proxmox);
        let only_stale = PerOrigin {
            collector: Some(s(0, 1.0)),
            proxmox: None,
        };
        let (_, o) = pick_host_sample(&only_stale, now).unwrap();
        assert_eq!(o, Origin::Collector);
        let only_px = PerOrigin {
            collector: None,
            proxmox: Some(s(0, 2.0)),
        };
        assert_eq!(pick_host_sample(&only_px, now).unwrap().1, Origin::Proxmox);
        assert!(pick_host_sample(&PerOrigin::default(), now).is_none());
    }
}
