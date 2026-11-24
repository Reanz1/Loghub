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

use super::snapshot::{SourceView, spawn_snapshot};
use crate::auth::internal_in;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, HostId};

/// Newest collector sample time per host, from the store (seeds the
/// `collector_ts` map of [`show_host`](crate::freshness::show_host)).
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

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/dashboard", get(dashboard))
        .layer(middleware::map_response(super::no_store))
}

fn internal(e: impl Display) -> Response {
    internal_in("dashboard api", e)
}

/// Host CPU/RAM figures as shown in the dashboard and live socket.
pub(crate) fn host_metrics_json(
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
                .map(|m| host_metrics_json(m.cpu_pct, m.mem_pct, m.origin, m.ts_ms, m.stale));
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
