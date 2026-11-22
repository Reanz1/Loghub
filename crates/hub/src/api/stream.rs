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
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::time::Instant;

use super::dashboard::{
    collector_times, host_metrics_json, show_host, source_metrics_json, spawn_blocking_resume,
};
use super::logs::LineView;
use super::public::{SummaryView, summary};
use crate::auth::scope::Scope;
use crate::auth::{Principal, error, need, session};
use crate::ingest::LiveEvent;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, HostId, SourceId};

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
    headers: HeaderMap,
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
    let who = match &principal {
        Principal::Token { id, .. } => Who::Token(*id),
        Principal::Session(_) => {
            // Kept to re-check the session while the stream is open.
            let mut cookies = HeaderMap::new();
            for v in headers.get_all(header::COOKIE) {
                cookies.append(header::COOKIE, v.clone());
            }
            Who::Session(cookies)
        }
    };
    let conn = Conn {
        who,
        st,
        rx,
        wanted,
        sources,
        collector_ts,
        first: true,
        dirty: false,
        last_summary: Instant::now(),
        check: tokio::time::interval_at(Instant::now() + PING_EVERY, PING_EVERY),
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

#[derive(Serialize)]
struct LinesMsg<'a> {
    source_id: i64,
    lines: Vec<LineView<'a>>,
}

/// Who opened the stream, to end it once that credential stops working.
enum Who {
    Token(i64),
    /// The request's cookies.
    Session(HeaderMap),
}

/// The newest summary, shared by all streams so K widgets cost one build
/// per [`SUMMARY_EVERY`], not K.
#[derive(Default)]
pub struct SummaryCache {
    slot: Mutex<Option<(Instant, Arc<SummaryView>)>>,
    builds: AtomicU64,
}

impl SummaryCache {
    /// Summaries built so far (tests).
    pub fn builds(&self) -> u64 {
        self.builds.load(Ordering::Relaxed)
    }

    /// The cached summary if younger than [`SUMMARY_EVERY`], else a fresh
    /// one. Concurrent callers wait for one build.
    async fn get(&self, st: &AppState) -> Option<Arc<SummaryView>> {
        let mut slot = self.slot.lock().await;
        if let Some((at, v)) = slot.as_ref()
            && at.elapsed() < SUMMARY_EVERY
        {
            return Some(v.clone());
        }
        let (s, now) = (st.clone(), now_ms());
        match spawn_blocking_resume(move || summary(&s, now)).await {
            Ok(v) => {
                self.builds.fetch_add(1, Ordering::Relaxed);
                let v = Arc::new(v);
                *slot = Some((Instant::now(), v.clone()));
                Some(v)
            }
            Err(e) => {
                tracing::warn!(error = %e, "stream: cannot build summary");
                None
            }
        }
    }
}

struct Conn {
    who: Who,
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
    /// Ticks every [`PING_EVERY`]: time to re-check the credential.
    check: tokio::time::Interval,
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
                _ = self.check.tick() => {
                    if !self.alive().await {
                        return None;
                    }
                    None
                }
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
        let v = self.st.summary_cache.get(&self.st).await?;
        Some(event("summary", &*v))
    }

    /// False once the token is revoked, expired or gone, or the session
    /// ended. Store errors keep the stream open.
    async fn alive(&self) -> bool {
        match &self.who {
            Who::Session(cookies) => !matches!(session::lookup(&self.st, cookies).await, Ok(None)),
            Who::Token(id) => {
                let id = *id;
                let now = now_ms();
                match store::blocking(self.st.store.clone(), |s| s.list_api_tokens()).await {
                    Ok(rows) => rows
                        .iter()
                        .any(|r| r.id == id && !r.revoked && r.expires_ms.is_none_or(|e| now < e)),
                    Err(_) => true,
                }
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
                let show = show_host(&mut self.collector_ts, &host, origin, m.ts_ms, now_ms());
                if !show {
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
