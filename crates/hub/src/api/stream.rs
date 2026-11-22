//! `GET /api/v1/stream`: server-sent events for widgets and scripts.
//!
//! Query: `events` (comma list of `summary`, `metrics`, `inventory`,
//! `lines`; default `summary,metrics,inventory`) and `sources` (comma list
//! of source ids; filters `lines`). Needs `read:metrics`; `lines` also needs
//! `read:logs`.
//!
//! Events, each `data:` one JSON object:
//! - `summary`: the `/summary` body; on connect, then at most every
//!   [`SUMMARY_EVERY`] while something changed.
//! - `metrics`: `{guest_id, metrics, sources:[{id, metrics}]}`. Same pick
//!   rule as the browser socket: a Proxmox sample never hides a fresh
//!   collector one.
//! - `inventory`: `{}`; clients refetch `/guests`.
//! - `lines`: `{source_id, lines:[..]}`.
//! - `resync`: events were lost (broadcast lag); clients refetch.
//!
//! A `: ping` comment goes out after 15 s without an event. Nothing here
//! waits on a slow client: the broadcast channel drops the oldest events and
//! the client is told to resync. Never log line text here.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::time::Instant;

use super::dashboard::spawn_blocking_resume;
use super::dashboard::{COLLECTOR_FRESH_MS, host_metrics_json, source_metrics_json};
use super::logs::LineView;
use super::public::summary;
use crate::auth::scope::Scope;
use crate::auth::{Principal, error, need};
use crate::ingest::LiveEvent;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, HostId, Origin, SourceId};

/// Quiet time before a `: ping` comment.
const PING_EVERY: Duration = Duration::from_secs(15);
/// Least time between two `summary` events.
const SUMMARY_EVERY: Duration = Duration::from_secs(5);
/// Most ids in `sources`; the rest are ignored.
const MAX_SOURCES: usize = 500;

/// Public stream route. Mount behind [`require_api`](crate::auth::require_api).
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/stream", get(stream))
        .route_layer(need(Scope::ReadMetrics))
}

#[derive(Deserialize)]
struct StreamQuery {
    events: Option<String>,
    sources: Option<String>,
}

#[derive(Clone, Copy, Default)]
struct Wanted {
    summary: bool,
    metrics: bool,
    inventory: bool,
    lines: bool,
}

fn parse_events(q: Option<&str>) -> Option<Wanted> {
    let Some(q) = q else {
        return Some(Wanted {
            summary: true,
            metrics: true,
            inventory: true,
            lines: false,
        });
    };
    let mut w = Wanted::default();
    for name in q.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match name {
            "summary" => w.summary = true,
            "metrics" => w.metrics = true,
            "inventory" => w.inventory = true,
            "lines" => w.lines = true,
            _ => return None,
        }
    }
    Some(w)
}

fn parse_sources(q: Option<&str>) -> Option<HashSet<SourceId>> {
    let mut set = HashSet::new();
    for id in q?.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        set.insert(SourceId(id.parse().ok()?));
    }
    Some(set)
}

async fn stream(
    State(st): State<AppState>,
    principal: Principal,
    Query(q): Query<StreamQuery>,
) -> Result<Response, Response> {
    let bad = || error(StatusCode::BAD_REQUEST, "bad_request");
    let wanted = parse_events(q.events.as_deref()).ok_or_else(bad)?;
    let sources = match q.sources.as_deref() {
        None => None,
        Some(s) => {
            let mut set = parse_sources(Some(s)).ok_or_else(bad)?;
            if set.len() > MAX_SOURCES {
                set = set.into_iter().take(MAX_SOURCES).collect();
            }
            Some(set)
        }
    };
    if wanted.lines && !principal.allows(Scope::ReadLogs) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "scope", "needed": Scope::ReadLogs.as_str() })),
        )
            .into_response());
    }
    // Subscribe before anything else so no event is missed.
    let rx = st.live.subscribe();
    let collector_ts = if wanted.metrics {
        collector_times(&st).await
    } else {
        HashMap::new()
    };
    let conn = Conn {
        st,
        rx,
        wanted,
        sources,
        collector_ts,
        first: true,
        dirty: false,
        last_summary: Instant::now(),
    };
    let events = futures_util::stream::unfold(conn, Conn::next);
    let sse = Sse::new(events).keep_alive(KeepAlive::new().interval(PING_EVERY).text("ping"));
    Ok((
        [(
            HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        )],
        sse,
    )
        .into_response())
}

/// Newest collector sample time per host, from the store.
async fn collector_times(st: &AppState) -> HashMap<HostId, i64> {
    match store::blocking(st.store.clone(), |s| s.latest_metrics()).await {
        Ok(m) => m
            .hosts
            .into_iter()
            .filter_map(|(h, p)| p.collector.map(|c| (h, c.ts_ms)))
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "stream: cannot read latest metrics");
            HashMap::new()
        }
    }
}

#[derive(Serialize)]
struct LinesMsg<'a> {
    source_id: i64,
    lines: Vec<LineView<'a>>,
}

struct Conn {
    st: AppState,
    rx: broadcast::Receiver<LiveEvent>,
    wanted: Wanted,
    sources: Option<HashSet<SourceId>>,
    /// Newest collector sample time per host.
    collector_ts: HashMap<HostId, i64>,
    /// The connect-time summary is still owed.
    first: bool,
    /// Something changed since the last summary.
    dirty: bool,
    last_summary: Instant,
}

fn event(name: &str, data: &impl Serialize) -> Event {
    Event::default()
        .event(name)
        .json_data(data)
        .unwrap_or_else(|_| Event::default().event("resync").data("{}"))
}

impl Conn {
    /// The next event to send; `None` ends the stream (hub shutting down).
    async fn next(mut self) -> Option<(Result<Event, Infallible>, Conn)> {
        if self.first {
            self.first = false;
            if self.wanted.summary
                && let Some(ev) = self.summary().await
            {
                return Some((Ok(ev), self));
            }
        }
        loop {
            let due = self.last_summary + SUMMARY_EVERY;
            let ev = tokio::select! {
                r = self.rx.recv() => match r {
                    Ok(ev) => self.on_event(ev),
                    Err(RecvError::Lagged(n)) => {
                        tracing::debug!(missed = n, "stream: subscriber lagged; resync");
                        self.dirty = true;
                        Some(Event::default().event("resync").data("{}"))
                    }
                    Err(RecvError::Closed) => return None,
                },
                () = tokio::time::sleep_until(due), if self.dirty && self.wanted.summary => {
                    self.summary().await
                }
            };
            if let Some(ev) = ev {
                return Some((Ok(ev), self));
            }
        }
    }

    async fn summary(&mut self) -> Option<Event> {
        self.dirty = false;
        self.last_summary = Instant::now();
        let st = self.st.clone();
        let now = now_ms();
        match spawn_blocking_resume(move || summary(&st, now)).await {
            Ok(v) => Some(event("summary", &v)),
            Err(e) => {
                tracing::warn!(error = %e, "stream: cannot build summary");
                None
            }
        }
    }

    fn on_event(&mut self, ev: LiveEvent) -> Option<Event> {
        match ev {
            LiveEvent::Lines { source, lines } => {
                if !self.wanted.lines || self.sources.as_ref().is_some_and(|s| !s.contains(&source))
                {
                    return None;
                }
                Some(event(
                    "lines",
                    &LinesMsg {
                        source_id: source.0,
                        lines: lines.iter().map(LineView::from).collect(),
                    },
                ))
            }
            LiveEvent::Metrics {
                host,
                origin,
                host_metrics: m,
                sources,
            } => {
                self.dirty = true;
                if !self.wanted.metrics {
                    return None;
                }
                let show_host = match origin {
                    Origin::Collector => {
                        let ts = self.collector_ts.entry(host.clone()).or_insert(m.ts_ms);
                        *ts = (*ts).max(m.ts_ms);
                        true
                    }
                    Origin::Proxmox => self
                        .collector_ts
                        .get(&host)
                        .is_none_or(|&ts| now_ms() - ts >= COLLECTOR_FRESH_MS),
                };
                if !show_host {
                    return None;
                }
                let sources: Vec<Value> = sources
                    .iter()
                    .map(|(id, c)| {
                        json!({
                            "id": id.0,
                            "metrics": source_metrics_json(
                                c.cpu_pct, c.cpu_docker_pct, c.mem_pct, c.ts_ms, false),
                        })
                    })
                    .collect();
                Some(event(
                    "metrics",
                    &json!({
                        "guest_id": host.0,
                        // Just received, so never stale.
                        "metrics": host_metrics_json(m.cpu_pct, m.mem_pct, origin, m.ts_ms, false),
                        "sources": sources,
                    }),
                ))
            }
            LiveEvent::InventoryChanged => {
                self.dirty = true;
                self.wanted
                    .inventory
                    .then(|| event("inventory", &json!({})))
            }
        }
    }
}
