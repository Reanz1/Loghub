//! `GET /api/v1/dashboard`: every host with its collector, sources and the
//! latest CPU/RAM figures.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::fmt::Display;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router, middleware};
use serde_json::{Value, json};

use crate::auth::internal_in;
use crate::ingest::registry::ConnInfo;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{
    self, CollectorRow, HostId, HostSample, LatestMetrics, Origin, PerOrigin, SourceRow, StoreError,
};

/// A collector sample younger than this wins over a Proxmox one; any sample
/// at least this old is shown with `stale: true`. Sample times are hub
/// receive times (see `ingest`), so a guest clock cannot skew this.
pub const COLLECTOR_FRESH_MS: i64 = 30_000;

/// True when a sample taken at `ts_ms` is too old to present as current.
pub fn is_stale(ts_ms: i64, now: i64) -> bool {
    now - ts_ms >= COLLECTOR_FRESH_MS
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/dashboard", get(dashboard))
        .layer(middleware::map_response(super::no_store))
}

fn internal(e: impl Display) -> Response {
    internal_in("dashboard api", e)
}

/// The host sample to show: a fresh collector sample, else the Proxmox one,
/// else a stale collector sample.
pub fn pick_host_sample(m: &PerOrigin<HostSample>, now: i64) -> Option<(&HostSample, Origin)> {
    match (&m.collector, &m.proxmox) {
        (Some(c), _) if now - c.ts_ms < COLLECTOR_FRESH_MS => Some((c, Origin::Collector)),
        (_, Some(p)) => Some((p, Origin::Proxmox)),
        (Some(c), None) => Some((c, Origin::Collector)),
        (None, None) => None,
    }
}

pub(crate) fn origin_str(o: Origin) -> &'static str {
    match o {
        Origin::Collector => "collector",
        Origin::Proxmox => "proxmox",
    }
}

/// Host CPU/RAM figures as shown in the dashboard and live socket.
pub(crate) fn host_metrics_json(
    cpu_pct: f32,
    mem_pct: f32,
    origin: Origin,
    ts_ms: i64,
    stale: bool,
) -> Value {
    json!({
        "cpu_pct": cpu_pct,
        "mem_pct": mem_pct,
        "origin": origin_str(origin),
        "ts_ms": ts_ms,
        "stale": stale,
    })
}

/// Container CPU/RAM figures as shown in the dashboard and live socket.
pub(crate) fn source_metrics_json(
    cpu_pct: f32,
    cpu_docker_pct: f32,
    mem_pct: f32,
    ts_ms: i64,
    stale: bool,
) -> Value {
    json!({
        "cpu_pct": cpu_pct,
        "cpu_docker_pct": cpu_docker_pct,
        "mem_pct": mem_pct,
        "ts_ms": ts_ms,
        "stale": stale,
    })
}

/// `(version, cipher)`: the live connection's, else the last stored ones.
pub(crate) fn version_cipher(
    live: Option<&ConnInfo>,
    row: &CollectorRow,
) -> (Option<String>, Option<String>) {
    match live {
        Some(i) => (Some(i.version.clone()), Some(i.cipher.clone())),
        None => (row.version.clone(), row.cipher.clone()),
    }
}

/// The collector shown for a host: an online one, else the newest.
fn pick_collector<'a>(st: &AppState, list: &[&'a CollectorRow]) -> Option<&'a CollectorRow> {
    list.iter()
        .copied()
        .find(|c| st.registry.online(&c.id))
        .or_else(|| list.iter().copied().max_by_key(|c| c.created_ms))
}

fn collector_json(st: &AppState, c: &CollectorRow) -> Value {
    let live = st.registry.info(&c.id);
    let (version, cipher) = version_cipher(live.as_ref(), c);
    json!({
        "id": c.id.0,
        "online": live.is_some(),
        "version": version,
        "cipher": cipher,
    })
}

fn source_json(r: &SourceRow, metrics: &LatestMetrics, now: i64) -> Value {
    let i = &r.info;
    let m = metrics
        .sources
        .get(&r.id)
        .and_then(|m| m.collector.as_ref())
        .map(|s| {
            let stale = is_stale(s.ts_ms, now);
            source_metrics_json(s.cpu_pct, s.cpu_docker_pct, s.mem_pct, s.ts_ms, stale)
        });
    json!({
        "id": r.id.0,
        "key": i.key,
        "name": i.name,
        "kind": i.kind,
        "stack": i.stack,
        "logs_available": i.logs_available,
        "unavailable_reason": i.unavailable_reason,
        "state": i.state,
        "metrics": m,
    })
}

async fn dashboard(State(st): State<AppState>) -> Result<Response, Response> {
    let (hosts, collectors, sources, metrics) = store::blocking(st.store.clone(), |s| {
        let hosts = s.list_hosts()?;
        let collectors = s.list_collectors()?;
        let mut sources = HashMap::with_capacity(hosts.len());
        for h in &hosts {
            sources.insert(h.id.clone(), s.list_sources(&h.id)?);
        }
        Ok::<_, StoreError>((hosts, collectors, sources, s.latest_metrics()?))
    })
    .await
    .map_err(internal)?;

    let mut by_host: HashMap<&HostId, Vec<&CollectorRow>> = HashMap::new();
    for c in &collectors {
        by_host.entry(&c.host_id).or_default().push(c);
    }
    let now = now_ms();
    let out: Vec<Value> = hosts
        .iter()
        .map(|h| {
            let m = metrics
                .hosts
                .get(&h.id)
                .and_then(|m| pick_host_sample(m, now))
                .map(|(s, o)| {
                    host_metrics_json(s.cpu_pct, s.mem_pct, o, s.ts_ms, is_stale(s.ts_ms, now))
                });
            let collector = by_host
                .get(&h.id)
                .and_then(|l| pick_collector(&st, l))
                .map(|c| collector_json(&st, c));
            let srcs: Vec<Value> = sources
                .get(&h.id)
                .map(|l| l.iter().map(|r| source_json(r, &metrics, now)).collect())
                .unwrap_or_default();
            // A standalone host has no inventory: whether it runs is
            // known only from its collector, so no status is claimed.
            let status = (h.kind != "standalone").then_some(&h.status);
            json!({
                "id": h.id.0,
                "name": h.name,
                "kind": h.kind,
                "node": h.proxmox_node,
                "vmid": h.proxmox_vmid,
                "status": status,
                "color_tag": h.color_tag,
                "metrics": m,
                "collector": collector,
                "sources": srcs,
            })
        })
        .collect();
    Ok(Json(json!({ "hosts": out })).into_response())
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
