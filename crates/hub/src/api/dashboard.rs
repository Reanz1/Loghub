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
use loghub_proto::{SourceKind, SourceState};
use serde::Serialize;
use serde_json::{Value, json};
use utoipa::ToSchema;

use crate::auth::internal_in;
use crate::ingest::registry::ConnInfo;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{
    self, CollectorRow, HostId, HostSample, LatestMetrics, Origin, PerOrigin, SourceId, SourceRow,
    StoreError,
};

/// A collector sample younger than this wins over a Proxmox one; any sample
/// at least this old is shown with `stale: true`. Sample times are hub
/// receive times (see `ingest`), so a guest clock cannot skew this.
pub const COLLECTOR_FRESH_MS: i64 = 30_000;

/// True when a sample taken at `ts_ms` is too old to present as current.
pub fn is_stale(ts_ms: i64, now: i64) -> bool {
    now - ts_ms >= COLLECTOR_FRESH_MS
}

/// Newest collector sample time per host, from the store (seeds the
/// `collector_ts` map of [`show_host`]).
pub(crate) async fn collector_times(st: &AppState) -> HashMap<HostId, i64> {
    match store::blocking(st.store.clone(), |s| s.latest_metrics()).await {
        Ok(m) => m
            .hosts
            .into_iter()
            .filter_map(|(h, p)| p.collector.map(|c| (h, c.ts_ms)))
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "live: cannot read latest metrics");
            HashMap::new()
        }
    }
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
        Origin::Proxmox => collector_ts
            .get(host)
            .is_none_or(|&ts| now - ts >= COLLECTOR_FRESH_MS),
    }
}

/// One hour, the window of the `errors_1h` counters.
pub(crate) const HOUR_MS: i64 = 3_600_000;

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
    host_metrics_json_str(cpu_pct, mem_pct, origin_str(origin), ts_ms, stale)
}

/// [`host_metrics_json`] with the origin already rendered.
fn host_metrics_json_str(
    cpu_pct: f32,
    mem_pct: f32,
    origin: &str,
    ts_ms: i64,
    stale: bool,
) -> Value {
    json!({
        "cpu_pct": cpu_pct,
        "mem_pct": mem_pct,
        "origin": origin,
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

/// Host, source and metrics figures as shown by the public API. Fields
/// marked `skip` exist only for the dashboard, whose JSON is fixed.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct HostView {
    pub id: String,
    pub name: String,
    /// Stored kind: `qemu`, `lxc` or `standalone`.
    pub kind: String,
    pub node: Option<String>,
    pub vmid: Option<u32>,
    /// `None` for a standalone host: no inventory, no claim.
    pub status: Option<String>,
    pub removed: bool,
    pub metrics: Option<MetricsView>,
    pub collector: Option<CollectorView>,
    pub sources: Vec<SourceView>,
    #[serde(skip)]
    pub(crate) color_tag: Option<String>,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct MetricsView {
    pub cpu_pct: f32,
    pub mem_pct: f32,
    /// `collector` or `proxmox`.
    pub origin: &'static str,
    pub ts_ms: i64,
    pub stale: bool,
    #[serde(skip)]
    pub(crate) cpu_docker_pct: f32,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct CollectorView {
    pub id: String,
    pub online: bool,
    pub version: Option<String>,
    pub cipher: Option<String>,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct SourceView {
    pub id: i64,
    pub name: String,
    pub stack: Option<String>,
    /// `running`, `exited`, `restarting`, `paused`, `created` or `unknown`.
    #[schema(value_type = String, example = "running")]
    pub state: SourceState,
    pub logs_available: bool,
    pub metrics: Option<MetricsView>,
    pub errors_1h: u32,
    #[serde(skip)]
    pub(crate) key: String,
    #[serde(skip)]
    pub(crate) kind: SourceKind,
    #[serde(skip)]
    pub(crate) unavailable_reason: Option<String>,
}

/// The collector shown for a host: an online one, else the newest.
fn pick_collector<'a>(st: &AppState, list: &[&'a CollectorRow]) -> Option<&'a CollectorRow> {
    list.iter()
        .copied()
        .find(|c| st.registry.online(&c.id))
        .or_else(|| list.iter().copied().max_by_key(|c| c.created_ms))
}

fn collector_view(st: &AppState, c: &CollectorRow) -> CollectorView {
    let live = st.registry.info(&c.id);
    let (version, cipher) = version_cipher(live.as_ref(), c);
    CollectorView {
        id: c.id.0.clone(),
        online: live.is_some(),
        version,
        cipher,
    }
}

fn source_view(
    r: &SourceRow,
    metrics: &LatestMetrics,
    errors: &HashMap<SourceId, u32>,
    now: i64,
) -> SourceView {
    let i = &r.info;
    let m = metrics
        .sources
        .get(&r.id)
        .and_then(|m| m.collector.as_ref())
        .map(|s| MetricsView {
            cpu_pct: s.cpu_pct,
            mem_pct: s.mem_pct,
            origin: origin_str(Origin::Collector),
            ts_ms: s.ts_ms,
            stale: is_stale(s.ts_ms, now),
            cpu_docker_pct: s.cpu_docker_pct,
        });
    SourceView {
        id: r.id.0,
        name: i.name.clone(),
        stack: i.stack.clone(),
        state: i.state,
        logs_available: i.logs_available,
        metrics: m,
        errors_1h: errors.get(&r.id).copied().unwrap_or(0),
        key: i.key.clone(),
        kind: i.kind,
        unavailable_reason: i.unavailable_reason.clone(),
    }
}

/// Every host with its collector, sources and latest figures. With
/// `errors` false, `errors_1h` stays 0 and the log table is not read (for
/// callers that never show it). Blocking: call from `spawn_blocking`.
pub(crate) fn snapshot(st: &AppState, now: i64, errors: bool) -> Result<Vec<HostView>, StoreError> {
    let s = st.store.as_ref();
    let hosts = s.list_hosts()?;
    let collectors = s.list_collectors()?;
    let mut sources = HashMap::with_capacity(hosts.len());
    for h in &hosts {
        sources.insert(h.id.clone(), s.list_sources(&h.id)?);
    }
    let metrics = s.latest_metrics()?;
    let errors = if errors {
        s.error_counts_since(now - HOUR_MS)?
    } else {
        HashMap::new()
    };

    let mut by_host: HashMap<&HostId, Vec<&CollectorRow>> = HashMap::new();
    for c in &collectors {
        by_host.entry(&c.host_id).or_default().push(c);
    }
    Ok(hosts
        .iter()
        .map(|h| HostView {
            id: h.id.0.clone(),
            name: h.name.clone(),
            kind: h.kind.clone(),
            node: h.proxmox_node.clone(),
            vmid: h.proxmox_vmid,
            // A standalone host has no inventory: whether it runs is
            // known only from its collector, so no status is claimed.
            status: (h.kind != "standalone").then(|| h.status.clone()),
            removed: h.status == "removed",
            metrics: metrics
                .hosts
                .get(&h.id)
                .and_then(|m| pick_host_sample(m, now))
                .map(|(s, o)| MetricsView {
                    cpu_pct: s.cpu_pct,
                    mem_pct: s.mem_pct,
                    origin: origin_str(o),
                    ts_ms: s.ts_ms,
                    stale: is_stale(s.ts_ms, now),
                    cpu_docker_pct: 0.0,
                }),
            collector: by_host
                .get(&h.id)
                .and_then(|l| pick_collector(st, l))
                .map(|c| collector_view(st, c)),
            sources: sources
                .get(&h.id)
                .map(|l| {
                    l.iter()
                        .map(|r| source_view(r, &metrics, &errors, now))
                        .collect()
                })
                .unwrap_or_default(),
            color_tag: h.color_tag.clone(),
        })
        .collect())
}

fn source_json(v: &SourceView) -> Value {
    let m = v
        .metrics
        .as_ref()
        .map(|m| source_metrics_json(m.cpu_pct, m.cpu_docker_pct, m.mem_pct, m.ts_ms, m.stale));
    json!({
        "id": v.id,
        "key": v.key,
        "name": v.name,
        "kind": v.kind,
        "stack": v.stack,
        "logs_available": v.logs_available,
        "unavailable_reason": v.unavailable_reason,
        "state": v.state,
        "metrics": m,
    })
}

async fn dashboard(State(st): State<AppState>) -> Result<Response, Response> {
    let now = now_ms();
    // The UI dashboard does not show `errors_1h`: skip the log scan.
    let hosts = spawn_snapshot(st, now, false).await.map_err(internal)?;
    let out: Vec<Value> = hosts
        .iter()
        .map(|h| {
            let m = h
                .metrics
                .as_ref()
                .map(|m| host_metrics_json_str(m.cpu_pct, m.mem_pct, m.origin, m.ts_ms, m.stale));
            let srcs: Vec<Value> = h.sources.iter().map(source_json).collect();
            json!({
                "id": h.id,
                "name": h.name,
                "kind": h.kind,
                "node": h.node,
                "vmid": h.vmid,
                "status": h.status,
                "color_tag": h.color_tag,
                "metrics": m,
                "collector": h.collector,
                "sources": srcs,
            })
        })
        .collect();
    Ok(Json(json!({ "hosts": out })).into_response())
}

/// [`snapshot`] on the blocking pool.
pub(crate) async fn spawn_snapshot(
    st: AppState,
    now: i64,
    errors: bool,
) -> Result<Vec<HostView>, StoreError> {
    spawn_blocking_resume(move || snapshot(&st, now, errors)).await
}

/// Runs `f` on the blocking pool; a panic in `f` resumes here.
pub(crate) async fn spawn_blocking_resume<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(r) => r,
        Err(e) => match e.try_into_panic() {
            Ok(p) => std::panic::resume_unwind(p),
            Err(e) => panic!("blocking task failed: {e}"),
        },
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
