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
use utoipa::IntoParams;

use super::dashboard::{
    collector_times, host_metrics_json, show_host, source_metrics_json, spawn_blocking_resume,
};
use super::logs::LineView;
use super::openapi::ErrorBody;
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

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct StreamQuery {
    /// Comma-separated event names: `summary`, `metrics`, `inventory`,
    /// `lines`. Default `summary,metrics,inventory`.
    events: Option<String>,
    /// Comma-separated source ids that limit `lines` events. Default: all.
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

#[utoipa::path(
    get,
    path = "/api/v1/stream",
    tag = "stream",
    description = "Server-sent events (`text/event-stream`). Required scope: read:metrics, plus read:logs when `lines` is requested. Events: `summary` (the same JSON as `/summary`, sent first and then about every 5 s after a change), `metrics` (`{guest_id, metrics, sources:[{id, metrics}]}` for one host, as samples arrive), `inventory` (`{}`: hosts or sources changed, refetch `/guests`), `lines` (`{source_id, lines:[...]}`, only when requested), `resync` (`{}`: events were missed or could not be encoded, refetch everything). A comment line `: ping` is sent every 15 s as keep-alive and carries no data. The stream ends when the credential is revoked or expires. No `Last-Event-ID` replay: reconnect and refetch.",
    params(StreamQuery),
    responses(
        (status = 200, description = "Event stream.", content_type = "text/event-stream", body = String),
        (status = 400, description = "Unknown event name or bad source list.", body = ErrorBody), (status = 401, description = "Missing, invalid, expired or revoked credential.", body = ErrorBody), (status = 403, description = "Credential lacks read:metrics, or `lines` was requested without read:logs.", body = ErrorBody)
    ),
    security(("bearerAuth" = [])),
    extensions(("x-scope" = json!("read:metrics"))),
)]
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
        dirty_gen: 0,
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
/// per [`SUMMARY_EVERY`], not K. An entry is reused only if it is young and
/// was built after the change that made the caller ask.
#[derive(Default)]
pub struct SummaryCache {
    slot: Mutex<Option<Cached>>,
    /// Bumped on every change a stream sees.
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

    /// Records a change; returns its generation, to pass to [`get`](Self::get).
    fn bump(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// A summary built at or after generation `min_gen` and less than
    /// [`SUMMARY_EVERY`] ago, else a fresh one. Concurrent callers wait for
    /// one build.
    async fn get(&self, st: &AppState, min_gen: u64) -> Option<Arc<SummaryView>> {
        let mut slot = self.slot.lock().await;
        if let Some(c) = slot.as_ref()
            && c.generation >= min_gen
            && c.at.elapsed() < SUMMARY_EVERY
        {
            return Some(c.view.clone());
        }
        let at = Instant::now();
        let generation = self.generation.load(Ordering::SeqCst);
        let (s, now) = (st.clone(), now_ms());
        match spawn_blocking_resume(move || summary(&s, now)).await {
            Ok(v) => {
                self.builds.fetch_add(1, Ordering::Relaxed);
                let view = Arc::new(v);
                *slot = Some(Cached {
                    at,
                    generation,
                    view: view.clone(),
                });
                Some(view)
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
    /// Generation of the newest change this stream saw.
    dirty_gen: u64,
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
                        self.mark_dirty();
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

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.dirty_gen = self.st.summary_cache.bump();
    }

    async fn summary(&mut self) -> Option<Event> {
        self.dirty = false;
        self.last_summary = Instant::now();
        let v = self.st.summary_cache.get(&self.st, self.dirty_gen).await?;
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
                match store::blocking(self.st.store.clone(), move |s| s.api_token_by_id(id)).await {
                    Ok(row) => {
                        row.is_some_and(|r| !r.revoked && r.expires_ms.is_none_or(|e| now < e))
                    }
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
                self.mark_dirty();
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
                self.mark_dirty();
                self.wanted
                    .inventory
                    .then(|| event("inventory", &json!({})))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{GuestKind, ProxmoxGuest, SqliteStore};

    #[tokio::test]
    async fn cache_rebuilds_for_a_newer_change() {
        let st = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
        let cache = &st.summary_cache;
        assert_eq!(cache.get(&st, 0).await.unwrap().guests.total, 0);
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
        // Young and nothing newer asked for: the cached body is reused.
        assert_eq!(cache.get(&st, 0).await.unwrap().guests.total, 0);
        let g = cache.bump();
        assert_eq!(cache.get(&st, g).await.unwrap().guests.total, 1);
        assert_eq!(cache.builds(), 2);
    }
}
