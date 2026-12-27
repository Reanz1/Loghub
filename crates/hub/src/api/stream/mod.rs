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
//! the client is told to resync. At most [`MAX_STREAMS_PER_TOKEN`] streams
//! per token and [`MAX_STREAMS`] in all (sessions included) are open at
//! once; more get `429 {"error":"too_many_streams"}`. Never log line text
//! here.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::time::Duration;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::time::{Instant, MissedTickBehavior};
use utoipa::IntoParams;

mod slots;
mod summary_cache;

pub use slots::{MAX_STREAMS, MAX_STREAMS_PER_TOKEN, StreamSlot, StreamSlots};
use summary_cache::SUMMARY_EVERY;
pub use summary_cache::SummaryCache;

use super::dashboard::{collector_times, host_metrics_json, source_metrics_json};
use super::logs::LineView;
use super::openapi::ErrorBody;
use super::snapshot::origin_str;
use crate::auth::api_auth::missing_scope;
use crate::auth::scope::Scope;
use crate::auth::{Principal, error, need, session};
use crate::freshness::show_host;
use crate::ingest::LiveEvent;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, HostId, SourceId};

/// Quiet time before a `: ping` comment.
const PING_EVERY: Duration = Duration::from_secs(15);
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

fn parse_sources(q: &str) -> Option<HashSet<SourceId>> {
    let mut set = HashSet::new();
    for id in q.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        set.insert(SourceId(id.parse().ok()?));
    }
    Some(set)
}

#[utoipa::path(
    get,
    path = "/api/v1/stream",
    tag = "stream",
    description = "Server-sent events (`text/event-stream`). Required scope: read:metrics, plus read:logs when `lines` is requested. Events: `summary` (the same JSON as `/summary`, sent first and then at most every 5 s while something changed), `metrics` (one host's new sample, as samples arrive: `{\"guest_id\": \"<host id>\", \"metrics\": {\"cpu_pct\", \"mem_pct\", \"origin\": \"collector\"|\"proxmox\", \"ts_ms\", \"stale\": false}, \"sources\": [{\"id\", \"metrics\": {\"cpu_pct\", \"cpu_docker_pct\", \"mem_pct\", \"ts_ms\", \"stale\": false}}]}`), `inventory` (`{}`: hosts or sources changed, refetch `/guests`), `lines` (`{source_id, lines:[...]}`, only when requested), `resync` (`{}`: events were missed or could not be encoded, refetch everything). A comment line `: ping` is sent after 15 s without any write, as keep-alive; it carries no data. The stream ends when the credential is revoked or expires. At most 4 streams per token and 64 in all; more get `429 too_many_streams`. No `Last-Event-ID` replay: reconnect and refetch. Browsers cannot send `Authorization` with `EventSource`: read the stream with `fetch` and a streaming body reader.",
    params(StreamQuery),
    responses(
        (status = 200, description = "Event stream.", content_type = "text/event-stream", body = String),
        (status = 400, description = "Unknown event name or bad source list.", body = ErrorBody), (status = 401, description = "Missing, invalid, expired or revoked credential.", body = ErrorBody), (status = 403, description = "Credential lacks read:metrics, or `lines` was requested without read:logs.", body = ErrorBody), (status = 429, description = "Too many open streams for this token or hub (`too_many_streams`), or too many failed tokens from this IP (`rate_limited`).", body = ErrorBody)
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
            let mut set = parse_sources(s).ok_or_else(bad)?;
            if set.len() > MAX_SOURCES {
                set = set.into_iter().take(MAX_SOURCES).collect();
            }
            Some(set)
        }
    };
    if wanted.lines && !principal.allows(Scope::ReadLogs) {
        return Err(missing_scope(Scope::ReadLogs));
    }
    let who = match &principal {
        Principal::Token { id, .. } => Who::Token(*id),
        Principal::Session(_) => Who::Session(session::cookies_of(&headers)),
    };
    let token = match &who {
        Who::Token(id) => Some(*id),
        Who::Session(_) => None,
    };
    let slot = StreamSlots::acquire(&st.streams, token)
        .ok_or_else(|| error(StatusCode::TOO_MANY_REQUESTS, "too_many_streams"))?;
    // Subscribe before anything else so no event is missed.
    let rx = st.live.subscribe();
    let collector_ts = if wanted.metrics {
        collector_times(&st).await
    } else {
        HashMap::new()
    };
    let mut check = tokio::time::interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    // A slow credential check must not cause a burst of catch-up checks.
    check.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let conn = Conn {
        _slot: slot,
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
        check,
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

struct Conn {
    /// Held for the stream's life.
    _slot: StreamSlot,
    who: Who,
    st: AppState,
    rx: broadcast::Receiver<LiveEvent>,
    wanted: Wanted,
    sources: Option<HashSet<SourceId>>,
    /// Newest collector sample time per host.
    collector_ts: HashMap<HostId, i64>,
    /// The connect-time summary is still owed.
    first: bool,
    /// Something changed that no sent summary shows yet.
    dirty: bool,
    /// Generation current when this stream saw its newest change.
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
        // The publisher bumped before sending, so this covers the change.
        self.dirty_gen = self.st.summary_cache.current();
    }

    /// Sends the shared summary. A young body that predates this stream's
    /// change is sent too, but the stream stays dirty and asks again one
    /// [`SUMMARY_EVERY`] later, by which time the shared entry is rebuilt:
    /// streams share builds instead of each forcing its own.
    async fn summary(&mut self) -> Option<Event> {
        self.last_summary = Instant::now();
        let (v, fresh) = self.st.summary_cache.get(&self.st, self.dirty_gen).await?;
        if fresh {
            self.dirty = false;
        }
        Some(event("summary", &*v))
    }

    /// False once the token is revoked, expired or gone, or the session
    /// ended. Store errors keep the stream open.
    async fn alive(&self) -> bool {
        match &self.who {
            Who::Session(cookies) => session::still_valid(&self.st, cookies).await,
            Who::Token(id) => {
                let id = *id;
                let now = now_ms();
                match store::blocking(self.st.store.clone(), move |s| s.api_token_by_id(id)).await {
                    Ok(row) => row.is_some_and(|r| r.usable_at(now)),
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
                        "metrics": host_metrics_json(m.cpu_pct, m.mem_pct, origin_str(origin), m.ts_ms, false),
                        "sources": sources,
                    }),
                ))
            }
            // The notifier's; browsers see the inventory event.
            LiveEvent::ContainerUpdated { .. } => None,
            LiveEvent::InventoryChanged => {
                self.mark_dirty();
                self.wanted
                    .inventory
                    .then(|| event("inventory", &json!({})))
            }
        }
    }
}
