//! Public read API (`read:metrics`): summary, guests and containers.
//!
//! Built for widgets and Home Assistant: flat, plain-number JSON.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::fmt::Display;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use loghub_proto::SourceState;
use serde::Serialize;
use utoipa::{IntoParams, ToSchema};

use super::openapi::{ContainersBody, ErrorBody, GuestsBody};

use super::dashboard::{HostView, MetricsView, SourceView, spawn_blocking_resume, spawn_snapshot};
use crate::auth::scope::Scope;
use crate::auth::{error, internal_in, need};
use crate::history::{Point, SeriesKey};
use crate::now_ms;
use crate::state::AppState;
use crate::store::{HostId, Origin, SourceId, StoreError};

/// Public routes. Mount behind [`require_api`](crate::auth::require_api).
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/summary", get(summary_handler))
        .route("/api/v1/guests", get(guests))
        .route("/api/v1/guests/{id}", get(guest))
        .route("/api/v1/containers", get(containers))
        .route("/api/v1/metrics/history", get(history))
        .route_layer(need(Scope::ReadMetrics))
}

fn internal(e: impl Display) -> Response {
    internal_in("public api", e)
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GuestCounts {
    pub total: u32,
    pub running: u32,
    pub stopped: u32,
    pub removed: u32,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ContainerCounts {
    pub total: u32,
    pub running: u32,
    pub down: u32,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CollectorCounts {
    pub online: u32,
    pub offline: u32,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Peak {
    /// Percent, rounded to one decimal.
    pub pct: f64,
    pub name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SummaryView {
    /// Proxmox guests only; standalone hosts are not counted here (they are
    /// listed by `/guests`).
    pub guests: GuestCounts,
    pub containers: ContainerCounts,
    pub collectors: CollectorCounts,
    pub cpu_max: Option<Peak>,
    pub mem_max: Option<Peak>,
    pub errors_1h: u32,
    pub down: Vec<String>,
    pub ts_ms: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ContainerView {
    #[serde(flatten)]
    pub source: SourceView,
    pub guest: String,
    pub guest_id: String,
}

fn round1(x: f32) -> f64 {
    (f64::from(x) * 10.0).round() / 10.0
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The highest figure among fresh host samples.
fn peak(hosts: &[HostView], pick: impl Fn(&MetricsView) -> f32) -> Option<Peak> {
    hosts
        .iter()
        .filter_map(|h| {
            let m = h.metrics.as_ref().filter(|m| !m.stale)?;
            Some((pick(m), &h.name))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(v, name)| Peak {
            pct: round1(v),
            name: name.clone(),
        })
}

/// The hub-wide summary. Blocking: call from `spawn_blocking`.
///
/// Guests are the Proxmox-linked hosts (standalone hosts have no
/// inventory status). A container is down when its state is `exited` or
/// `restarting`; a guest is down when it is `stopped`. Peaks ignore stale samples.
pub(crate) fn summary(st: &AppState, now: i64) -> Result<SummaryView, StoreError> {
    let hosts = super::dashboard::snapshot(st, now, true)?;
    let collectors = st.store.list_collectors()?;
    let online = collectors
        .iter()
        .filter(|c| st.registry.online(&c.id))
        .count();

    let mut g = GuestCounts {
        total: 0,
        running: 0,
        stopped: 0,
        removed: 0,
    };
    let mut c = ContainerCounts {
        total: 0,
        running: 0,
        down: 0,
    };
    let mut down = Vec::new();
    let mut errors = 0u32;
    for h in &hosts {
        if h.kind != "standalone" {
            g.total += 1;
            match h.status.as_deref() {
                _ if h.removed => g.removed += 1,
                Some("running") => g.running += 1,
                Some("stopped") => {
                    g.stopped += 1;
                    down.push(h.name.clone());
                }
                _ => {}
            }
        }
        for s in &h.sources {
            c.total += 1;
            match s.state {
                SourceState::Running => c.running += 1,
                SourceState::Exited | SourceState::Restarting => {
                    c.down += 1;
                    down.push(s.name.clone());
                }
                _ => {}
            }
            errors = errors.saturating_add(s.errors_1h);
        }
    }
    Ok(SummaryView {
        guests: g,
        containers: c,
        collectors: CollectorCounts {
            online: count(online),
            offline: count(collectors.len() - online),
        },
        cpu_max: peak(&hosts, |m| m.cpu_pct),
        mem_max: peak(&hosts, |m| m.mem_pct),
        errors_1h: errors,
        down,
        ts_ms: now,
    })
}

#[utoipa::path(
    get,
    path = "/api/v1/summary",
    tag = "summary",
    description = "Hub-wide counts, peak CPU/RAM and down items. Required scope: read:metrics. `guests` counts only Proxmox guests; standalone hosts are not included.",
    responses(
        (status = 200, description = "OK.", body = SummaryView),
        (status = 401, description = "Missing, invalid, expired or revoked credential.", body = ErrorBody), (status = 403, description = "Credential lacks the required scope.", body = ErrorBody)
    ),
    security(("bearerAuth" = [])),
    extensions(("x-scope" = json!("read:metrics"))),
)]
pub(crate) async fn summary_handler(State(st): State<AppState>) -> Result<Response, Response> {
    let now = now_ms();
    let view = spawn_blocking_resume(move || summary(&st, now))
        .await
        .map_err(internal)?;
    Ok(Json(view).into_response())
}

#[utoipa::path(
    get,
    path = "/api/v1/guests",
    tag = "guests",
    description = "Every host with its collector, latest metrics and sources. Required scope: read:metrics. The list includes standalone hosts (kind `standalone`, no status), while `summary.guests` counts only Proxmox guests.",
    responses(
        (status = 200, description = "OK.", body = GuestsBody),
        (status = 401, description = "Missing, invalid, expired or revoked credential.", body = ErrorBody), (status = 403, description = "Credential lacks the required scope.", body = ErrorBody)
    ),
    security(("bearerAuth" = [])),
    extensions(("x-scope" = json!("read:metrics"))),
)]
async fn guests(State(st): State<AppState>) -> Result<Response, Response> {
    let hosts = spawn_snapshot(st, now_ms(), true).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "guests": hosts })).into_response())
}

#[utoipa::path(
    get,
    path = "/api/v1/guests/{id}",
    tag = "guests",
    description = "One host by id. Required scope: read:metrics.",
    params(("id" = String, Path, description = "Host id as listed by `/guests`.")),
    responses(
        (status = 200, description = "OK.", body = HostView),
        (status = 404, description = "No host with this id.", body = ErrorBody), (status = 401, description = "Missing, invalid, expired or revoked credential.", body = ErrorBody), (status = 403, description = "Credential lacks the required scope.", body = ErrorBody)
    ),
    security(("bearerAuth" = [])),
    extensions(("x-scope" = json!("read:metrics"))),
)]
async fn guest(State(st): State<AppState>, Path(id): Path<String>) -> Result<Response, Response> {
    let hosts = spawn_snapshot(st, now_ms(), true).await.map_err(internal)?;
    match hosts.into_iter().find(|h| h.id == id) {
        Some(h) => Ok(Json(h).into_response()),
        None => Err(error(StatusCode::NOT_FOUND, "not_found")),
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/containers",
    tag = "guests",
    description = "Every log source (container, journal or file) with its host. Required scope: read:metrics.",
    responses(
        (status = 200, description = "OK.", body = ContainersBody),
        (status = 401, description = "Missing, invalid, expired or revoked credential.", body = ErrorBody), (status = 403, description = "Credential lacks the required scope.", body = ErrorBody)
    ),
    security(("bearerAuth" = [])),
    extensions(("x-scope" = json!("read:metrics"))),
)]
async fn containers(State(st): State<AppState>) -> Result<Response, Response> {
    let hosts = spawn_snapshot(st, now_ms(), true).await.map_err(internal)?;
    let list: Vec<ContainerView> = hosts
        .into_iter()
        .flat_map(|h| {
            let (guest, guest_id) = (h.name, h.id);
            h.sources.into_iter().map(move |source| ContainerView {
                source,
                guest: guest.clone(),
                guest_id: guest_id.clone(),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({ "containers": list })).into_response())
}

#[derive(Debug, serde::Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct HistoryQuery {
    /// Host id (see `/guests`). Give exactly one of `guest` and `source`.
    guest: Option<String>,
    /// Source id (see `/containers`). Give exactly one of `guest` and `source`.
    source: Option<String>,
    /// Window in minutes, 1 to 60. Default 60.
    #[param(value_type = Option<i64>, minimum = 1, maximum = 60)]
    minutes: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct HistoryView {
    points: Vec<Point>,
    /// `collector` or `proxmox`.
    origin: &'static str,
}

/// Up to one hour of CPU/RAM points for one guest or one source.
#[utoipa::path(
    get,
    path = "/api/v1/metrics/history",
    tag = "history",
    description = "Up to one hour of CPU/RAM points for one guest or one source, oldest first. Required scope: read:metrics. An unknown id gives an empty list.",
    params(HistoryQuery),
    responses(
        (status = 200, description = "OK.", body = HistoryView),
        (status = 400, description = "Both or neither of `guest` and `source`, a bad id, or `minutes` outside 1..=60.", body = ErrorBody), (status = 401, description = "Missing, invalid, expired or revoked credential.", body = ErrorBody), (status = 403, description = "Credential lacks the required scope.", body = ErrorBody)
    ),
    security(("bearerAuth" = [])),
    extensions(("x-scope" = json!("read:metrics"))),
)]
async fn history(
    State(st): State<AppState>,
    Query(q): Query<HistoryQuery>,
) -> Result<Response, Response> {
    let bad = || error(StatusCode::BAD_REQUEST, "bad_request");
    let minutes = match q.minutes.as_deref() {
        None => 60,
        Some(m) => m
            .parse::<i64>()
            .ok()
            .filter(|m| (1..=60).contains(m))
            .ok_or_else(bad)?,
    };
    let key = match (q.guest, q.source) {
        (Some(g), None) => SeriesKey::Host(HostId(g)),
        (None, Some(s)) => SeriesKey::Source(SourceId(s.parse().map_err(|_| bad())?)),
        _ => return Err(bad()),
    };
    let now = now_ms();
    let found = st
        .history
        .series_with_origin(&key, now - minutes * 60_000, now);
    let (origin, points) = found.unwrap_or((Origin::Collector, Vec::new()));
    Ok(Json(HistoryView {
        points,
        origin: super::dashboard::origin_str(origin),
    })
    .into_response())
}
