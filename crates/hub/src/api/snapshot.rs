//! The host/source view shared by the dashboard, the public API and the
//! Prometheus exporter.

use std::collections::HashMap;

use loghub_proto::{SourceKind, SourceState};
use serde::Serialize;
use utoipa::ToSchema;

use crate::freshness::{is_stale, pick_host_sample};
use crate::ingest::registry::ConnInfo;
use crate::state::AppState;
use crate::store::{
    CollectorRow, HostId, HostRow, LatestMetrics, Origin, SourceId, SourceRow, StoreError,
};

/// One hour, the window of the `errors_1h` counters.
pub(crate) const HOUR_MS: i64 = 3_600_000;

pub(crate) fn origin_str(o: Origin) -> &'static str {
    match o {
        Origin::Collector => "collector",
        Origin::Proxmox => "proxmox",
    }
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

/// One host with its collector, sources and latest figures.
fn host_view(
    st: &AppState,
    h: &HostRow,
    collectors: Option<&Vec<&CollectorRow>>,
    sources: &[SourceRow],
    metrics: &LatestMetrics,
    errors: &HashMap<SourceId, u32>,
    now: i64,
) -> HostView {
    HostView {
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
        collector: collectors
            .and_then(|l| pick_collector(st, l))
            .map(|c| collector_view(st, c)),
        sources: sources
            .iter()
            .map(|r| source_view(r, metrics, errors, now))
            .collect(),
        color_tag: h.color_tag.clone(),
    }
}

/// Every host with its collector, sources and latest figures. With
/// `errors` false, `errors_1h` stays 0 and the log table is not read (for
/// callers that never show it). Blocking: call from `spawn_blocking`.
pub(crate) fn snapshot(st: &AppState, now: i64, errors: bool) -> Result<Vec<HostView>, StoreError> {
    let s = st.store.as_ref();
    let hosts = s.list_hosts()?;
    let collectors = s.list_collectors()?;
    let sources = hosts
        .iter()
        .map(|h| s.list_sources(&h.id))
        .collect::<Result<Vec<_>, _>>()?;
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
        .zip(&sources)
        .map(|(h, src)| host_view(st, h, by_host.get(&h.id), src, &metrics, &errors, now))
        .collect())
}

/// [`snapshot`] on the blocking pool.
pub(crate) async fn spawn_snapshot(
    st: AppState,
    now: i64,
    errors: bool,
) -> Result<Vec<HostView>, StoreError> {
    crate::run_blocking("blocking task", move || snapshot(&st, now, errors)).await
}
