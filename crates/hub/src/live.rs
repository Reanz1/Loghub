//! Browser live socket: `GET /api/v1/live` (session required; the `Origin`
//! host must equal the `Host` header).
//!
//! The client sends `{"subscribe":[source ids]}`, which replaces its set. The
//! server sends:
//! - `{"type":"lines","source":id,"lines":[..],"skipped":n}`: at most
//!   [`LINES_PER_SEC`] lines per second and source (token bucket); the rest
//!   are only counted in `skipped`, carried by the next `lines` message or a
//!   flush every second (with empty `lines`).
//! - `{"type":"metrics","hosts":{..},"sources":{..}}`: coalesced, at most
//!   once per second; sources only if subscribed.
//! - `{"type":"inventory_changed"}`, at most once per second.
//! - `{"type":"resync"}`: messages were lost (broadcast lag or a full
//!   outgoing queue); the client should reload over REST.
//!
//! The session is checked again every 30 s; once it has ended (logout or
//! expiry) the socket is dropped at once, queued messages included.
//!
//! Each connection is one task reading [`AppState::live`] plus a writer task
//! fed through a queue bounded to [`OUT_QUEUE`] messages and
//! [`OUT_QUEUE_BYTES`] serialised bytes. Nothing here ever waits on a slow
//! browser: when either bound is hit messages are dropped and a resync is
//! owed.
//!
//! Never log line text here.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Router, middleware};
use futures_util::{SinkExt, StreamExt};
use loghub_proto::{ContainerMetrics, HostMetrics};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{self, error::TrySendError};
use url::Url;

use crate::api::dashboard::{COLLECTOR_FRESH_MS, origin_str};
use crate::api::logs::LineView;
use crate::auth::error;
use crate::auth::session::{self, now_ms};
use crate::ingest::LiveEvent;
use crate::state::AppState;
use crate::store::{self, HostId, Origin, SourceId, StoredLine};

/// Lines per second and source delivered to one connection (also the burst).
pub const LINES_PER_SEC: f64 = 20.0;
/// Most source ids in one subscription; the rest are ignored.
pub const MAX_SUBSCRIPTIONS: usize = 500;
/// Outgoing messages queued per connection before messages are dropped.
pub const OUT_QUEUE: usize = 256;
/// Serialised bytes queued per connection before messages are dropped.
pub const OUT_QUEUE_BYTES: usize = 8 * 1024 * 1024;
const FLUSH_EVERY: Duration = Duration::from_secs(1);
const MAX_CLIENT_MESSAGE: usize = 64 * 1024;
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(30);
/// Closed when nothing (not even a pong) arrives for this long.
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// The live route; must sit behind [`require_session`](crate::auth::require_session).
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/live", get(live))
        .layer(middleware::map_response(crate::api::no_store))
}

/// True if `Origin` is an `https://` origin naming the same host and port as
/// `Host` (443 when either omits the port). The hub is only ever served over
/// HTTPS, so a plain-HTTP page (another vhost, or injected by a MITM) never
/// passes. A missing or opaque Origin is not same-origin.
pub fn same_origin(headers: &HeaderMap) -> bool {
    let get = |k| headers.get(k).and_then(|v| v.to_str().ok());
    let (Some(origin), Some(host)) = (get(header::ORIGIN), get(header::HOST)) else {
        return false;
    };
    let Ok(o) = Url::parse(origin) else {
        return false;
    };
    if o.scheme() != "https" || o.host_str().is_none() {
        return false;
    }
    let Ok(h) = Url::parse(&format!("https://{host}")) else {
        return false;
    };
    // `Host` must be a bare authority.
    if h.path() != "/" || h.query().is_some() || !h.username().is_empty() || h.password().is_some()
    {
        return false;
    }
    o.host_str() == h.host_str() && o.port_or_known_default() == h.port_or_known_default()
}

async fn live(
    State(st): State<AppState>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if !same_origin(&headers) {
        return error(StatusCode::FORBIDDEN, "bad_origin");
    }
    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => return rejection.into_response(),
    };
    // Kept to re-check the session while the socket is open.
    let mut cookies = HeaderMap::new();
    for v in headers.get_all(header::COOKIE) {
        cookies.append(header::COOKIE, v.clone());
    }
    ws.max_message_size(MAX_CLIENT_MESSAGE)
        .max_frame_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| run(st, cookies, socket))
}

// ---------------------------------------------------------------------------
// Per-connection state, independent of the socket.

struct Bucket {
    tokens: f64,
    last: Instant,
    skipped: u64,
}

impl Bucket {
    fn full(now: Instant) -> Bucket {
        Bucket {
            tokens: LINES_PER_SEC,
            last: now,
            skipped: 0,
        }
    }

    fn refill(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + dt * LINES_PER_SEC).min(LINES_PER_SEC);
        self.last = now;
    }
}

#[derive(Serialize)]
struct LinesMsg<'a> {
    r#type: &'static str,
    source: i64,
    lines: Vec<LineView<'a>>,
    skipped: u64,
}

fn lines_msg(source: SourceId, lines: &[StoredLine], skipped: u64) -> String {
    serde_json::to_string(&LinesMsg {
        r#type: "lines",
        source: source.0,
        lines: lines.iter().map(LineView::from).collect(),
        skipped,
    })
    .expect("lines message serializes")
}

const RESYNC: &str = r#"{"type":"resync"}"#;
const INVENTORY_CHANGED: &str = r#"{"type":"inventory_changed"}"#;

#[derive(Deserialize)]
struct ClientMsg {
    subscribe: Vec<i64>,
}

/// What one browser connection is subscribed to and what it is owed.
#[derive(Default)]
struct Subscriber {
    subs: HashMap<SourceId, Bucket>,
    /// Pending host metrics, by host id.
    hosts: Map<String, Value>,
    /// Pending source metrics, by source id.
    sources: Map<String, Value>,
    /// Newest collector sample time per host, so a Proxmox sample does not
    /// override a fresh collector one.
    collector_ts: HashMap<HostId, i64>,
    inventory: bool,
}

impl Subscriber {
    fn subscribe(&mut self, ids: &[i64], now: Instant) {
        if ids.len() > MAX_SUBSCRIPTIONS {
            tracing::debug!(
                requested = ids.len(),
                max = MAX_SUBSCRIPTIONS,
                "live: subscription capped"
            );
        }
        let set: HashSet<SourceId> = ids
            .iter()
            .take(MAX_SUBSCRIPTIONS)
            .map(|&i| SourceId(i))
            .collect();
        self.subs.retain(|k, _| set.contains(k));
        for id in set {
            self.subs.entry(id).or_insert_with(|| Bucket::full(now));
        }
        let subs = &self.subs;
        self.sources.retain(|k, _| {
            k.parse::<i64>()
                .is_ok_and(|i| subs.contains_key(&SourceId(i)))
        });
    }

    /// A `lines` message with as many of the newest `lines` as the bucket
    /// allows, or `None` if nothing may be sent now.
    fn on_lines(&mut self, source: SourceId, lines: &[StoredLine], now: Instant) -> Option<String> {
        let b = self.subs.get_mut(&source)?;
        b.refill(now);
        let n = (b.tokens.floor() as usize).min(lines.len());
        let skip = (lines.len() - n) as u64;
        if n == 0 {
            b.skipped = b.skipped.saturating_add(skip);
            return None;
        }
        b.tokens -= n as f64;
        let skipped = b.skipped.saturating_add(skip);
        b.skipped = 0;
        Some(lines_msg(source, &lines[lines.len() - n..], skipped))
    }

    fn on_metrics(
        &mut self,
        host: &HostId,
        origin: Origin,
        m: &HostMetrics,
        sources: &[(SourceId, ContainerMetrics)],
        now_ms: i64,
    ) {
        let show_host = match origin {
            Origin::Collector => {
                let ts = self.collector_ts.entry(host.clone()).or_insert(m.ts_ms);
                *ts = (*ts).max(m.ts_ms);
                true
            }
            Origin::Proxmox => self
                .collector_ts
                .get(host)
                .is_none_or(|&ts| now_ms - ts >= COLLECTOR_FRESH_MS),
        };
        if show_host {
            self.hosts.insert(
                host.0.clone(),
                json!({
                    "cpu_pct": m.cpu_pct,
                    "mem_pct": m.mem_pct,
                    "origin": origin_str(origin),
                    "ts_ms": m.ts_ms,
                }),
            );
        }
        for (sid, c) in sources {
            if self.subs.contains_key(sid) {
                self.sources.insert(
                    sid.0.to_string(),
                    json!({
                        "cpu_pct": c.cpu_pct,
                        "cpu_docker_pct": c.cpu_docker_pct,
                        "mem_pct": c.mem_pct,
                        "ts_ms": c.ts_ms,
                    }),
                );
            }
        }
    }

    /// Owed skipped counts, inventory change and coalesced metrics.
    fn flush(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        for (sid, b) in &mut self.subs {
            if b.skipped > 0 {
                out.push(lines_msg(*sid, &[], b.skipped));
                b.skipped = 0;
            }
        }
        if std::mem::take(&mut self.inventory) {
            out.push(INVENTORY_CHANGED.to_string());
        }
        if !self.hosts.is_empty() || !self.sources.is_empty() {
            let msg = json!({
                "type": "metrics",
                "hosts": std::mem::take(&mut self.hosts),
                "sources": std::mem::take(&mut self.sources),
            });
            out.push(msg.to_string());
        }
        out
    }

    /// After a resync the client reloads everything; owed data is moot.
    fn reset_owed(&mut self) {
        for b in self.subs.values_mut() {
            b.skipped = 0;
        }
        self.hosts.clear();
        self.sources.clear();
        self.inventory = false;
    }
}

/// Bytes a queued message counts against [`OUT_QUEUE_BYTES`].
fn msg_bytes(m: &Message) -> usize {
    match m {
        Message::Text(t) => t.len(),
        Message::Binary(b) => b.len(),
        _ => 0,
    }
}

/// Called by the writer once a message of `n` bytes ([`msg_bytes`]) has left
/// the queue and been sent (or failed).
fn sent(bytes: &AtomicUsize, n: usize) {
    bytes.fetch_sub(n, AtomicOrdering::SeqCst);
}

/// The outgoing queue: bounded both in messages and in queued bytes.
struct Queue {
    tx: mpsc::Sender<Message>,
    bytes: Arc<AtomicUsize>,
    budget: usize,
}

impl Queue {
    fn new(capacity: usize, budget: usize) -> (Queue, mpsc::Receiver<Message>, Arc<AtomicUsize>) {
        let (tx, rx) = mpsc::channel(capacity);
        let bytes = Arc::new(AtomicUsize::new(0));
        let q = Queue {
            tx,
            bytes: bytes.clone(),
            budget,
        };
        (q, rx, bytes)
    }

    /// Queues `msg` without waiting; `false` if the queue is full or the
    /// byte budget would be exceeded (a closed queue counts as sent).
    fn try_push(&self, msg: Message) -> bool {
        let n = msg_bytes(&msg);
        let before = self.bytes.fetch_add(n, AtomicOrdering::SeqCst);
        if before.saturating_add(n) > self.budget {
            self.bytes.fetch_sub(n, AtomicOrdering::SeqCst);
            return false;
        }
        match self.tx.try_send(msg) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.bytes.fetch_sub(n, AtomicOrdering::SeqCst);
                false
            }
            Err(TrySendError::Closed(_)) => true,
        }
    }
}

/// The subscriber plus its outgoing queue.
struct Conn {
    sub: Subscriber,
    queue: Queue,
    resync_owed: bool,
}

impl Conn {
    /// Queues `msg` without waiting. A full queue (messages or bytes) drops
    /// it and owes a resync, which goes out first as soon as there is room.
    fn push(&mut self, msg: Message) {
        if self.resync_owed {
            if !self.try_send(Message::text(RESYNC)) {
                return;
            }
            self.resync_owed = false;
            self.sub.reset_owed();
        }
        if !self.try_send(msg) {
            self.resync_owed = true;
        }
    }

    fn try_send(&self, msg: Message) -> bool {
        self.queue.try_push(msg)
    }

    fn on_event(&mut self, ev: LiveEvent) {
        match ev {
            LiveEvent::Lines { source, lines } => {
                if let Some(m) = self.sub.on_lines(source, &lines, Instant::now()) {
                    self.push(Message::text(m));
                }
            }
            LiveEvent::Metrics {
                host,
                origin,
                host_metrics,
                sources,
            } => self
                .sub
                .on_metrics(&host, origin, &host_metrics, &sources, now_ms()),
            LiveEvent::InventoryChanged => self.sub.inventory = true,
        }
    }

    fn flush(&mut self) {
        if self.resync_owed {
            // Sends the resync if there is room, and nothing else.
            self.push_resync_only();
        }
        for m in self.sub.flush() {
            self.push(Message::text(m));
        }
    }

    fn push_resync_only(&mut self) {
        if self.try_send(Message::text(RESYNC)) {
            self.resync_owed = false;
            self.sub.reset_owed();
        }
    }

    fn on_client_text(&mut self, text: &str) {
        match serde_json::from_str::<ClientMsg>(text) {
            Ok(m) => self.sub.subscribe(&m.subscribe, Instant::now()),
            Err(_) => tracing::debug!("live: ignoring unparsable client message"),
        }
    }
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
            tracing::warn!(error = %e, "live: cannot read latest metrics");
            HashMap::new()
        }
    }
}

/// True while the session that opened the socket is still valid (logout,
/// expiry). Store errors keep the socket open.
async fn session_alive(st: &AppState, headers: &HeaderMap) -> bool {
    !matches!(session::lookup(st, headers).await, Ok(None))
}

async fn run(st: AppState, cookies: HeaderMap, socket: WebSocket) {
    // Subscribe before anything else so no event is missed.
    let mut rx = st.live.subscribe();
    let (mut sink, mut stream) = socket.split();
    let (queue, mut out_rx, bytes) = Queue::new(OUT_QUEUE, OUT_QUEUE_BYTES);
    let mut writer = tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            let close = matches!(m, Message::Close(_));
            let n = msg_bytes(&m);
            let res = tokio::time::timeout(SEND_TIMEOUT, sink.send(m)).await;
            sent(&bytes, n);
            match res {
                Ok(Ok(())) if !close => {}
                _ => return,
            }
        }
    });
    let mut conn = Conn {
        sub: Subscriber {
            collector_ts: collector_times(&st).await,
            ..Subscriber::default()
        },
        queue,
        resync_owed: false,
    };
    let mut flush = tokio::time::interval(FLUSH_EVERY);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    let mut last_rx = Instant::now();
    let mut writer_done = false;
    loop {
        tokio::select! {
            incoming = stream.next() => {
                last_rx = Instant::now();
                match incoming {
                    Some(Ok(Message::Text(t))) => conn.on_client_text(t.as_str()),
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {} // pongs and binary
                }
            }
            ev = rx.recv() => match ev {
                Ok(ev) => conn.on_event(ev),
                Err(RecvError::Lagged(n)) => {
                    tracing::debug!(missed = n, "live: subscriber lagged; resync");
                    conn.resync_owed = true;
                    conn.push_resync_only();
                }
                Err(RecvError::Closed) => break,
            },
            _ = flush.tick() => conn.flush(),
            _ = ping.tick() => {
                if !session_alive(&st, &cookies).await {
                    // Logged out or expired: stop now, queued data included.
                    writer.abort();
                    return;
                }
                if last_rx.elapsed() >= IDLE_TIMEOUT {
                    break;
                }
                conn.push(Message::Ping(Default::default()));
            }
            _ = &mut writer, if !writer_done => {
                writer_done = true;
                break;
            }
        }
    }
    if !writer_done {
        // The writer drains what is queued, sends the close frame and stops;
        // each send is bounded by SEND_TIMEOUT.
        let _ = conn.queue.tx.try_send(Message::Close(None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use loghub_proto::{Level, Stream};

    fn lines(n: usize) -> Vec<StoredLine> {
        (0..n)
            .map(|i| StoredLine {
                id: i as i64 + 1,
                source_id: SourceId(1),
                ts_ms: 0,
                level: Level::Info,
                stream: Stream::Stdout,
                text: format!("l{i}"),
            })
            .collect()
    }

    fn parse(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn bucket_limits_and_counts_skipped() {
        let t0 = Instant::now();
        let mut s = Subscriber::default();
        s.subscribe(&[1], t0);
        let m = parse(&s.on_lines(SourceId(1), &lines(100), t0).unwrap());
        assert_eq!(m["lines"].as_array().unwrap().len(), 20);
        assert_eq!(m["skipped"], 80);
        // The newest lines are the ones delivered.
        assert_eq!(m["lines"][19]["text"], "l99");
        assert_eq!(m["lines"][0]["text"], "l80");
        // Bucket empty: counted only.
        assert!(s.on_lines(SourceId(1), &lines(5), t0).is_none());
        // Half a second later: 10 tokens.
        let t1 = t0 + Duration::from_millis(500);
        let m = parse(&s.on_lines(SourceId(1), &lines(30), t1).unwrap());
        assert_eq!(m["lines"].as_array().unwrap().len(), 10);
        assert_eq!(m["skipped"], 5 + 20);
        // Nothing owed now; then 3 more skipped are flushed.
        assert!(s.flush().is_empty());
        assert!(s.on_lines(SourceId(1), &lines(3), t1).is_none());
        let f = s.flush();
        assert_eq!(f.len(), 1);
        let m = parse(&f[0]);
        assert_eq!(m["type"], "lines");
        assert_eq!(m["lines"], json!([]));
        assert_eq!(m["skipped"], 3);
        // Unsubscribed sources get nothing.
        assert!(s.on_lines(SourceId(2), &lines(1), t1).is_none());
    }

    #[test]
    fn subscribe_replaces_and_caps() {
        let t0 = Instant::now();
        let mut s = Subscriber::default();
        let ids: Vec<i64> = (0..1000).collect();
        s.subscribe(&ids, t0);
        assert_eq!(s.subs.len(), MAX_SUBSCRIPTIONS);
        s.subscribe(&[7, 7, 8], t0);
        assert_eq!(s.subs.len(), 2);
        // A source that stays subscribed keeps its bucket.
        s.on_lines(SourceId(7), &lines(20), t0).unwrap();
        s.subscribe(&[7], t0);
        assert!(s.on_lines(SourceId(7), &lines(1), t0).is_none());
    }

    fn hm(ts_ms: i64, cpu: f32) -> HostMetrics {
        HostMetrics {
            ts_ms,
            cpu_pct: cpu,
            mem_pct: 1.0,
            mem_used_bytes: 0,
            mem_total_bytes: 0,
        }
    }

    #[test]
    fn metrics_coalesced_and_proxmox_yields_to_fresh_collector() {
        let now = 1_000_000;
        let h = HostId("h".into());
        let mut s = Subscriber::default();
        s.subscribe(&[1], Instant::now());
        let cm = |src: i64| {
            (
                SourceId(src),
                ContainerMetrics {
                    source: "docker:x".into(),
                    ts_ms: now,
                    cpu_pct: 3.0,
                    cpu_docker_pct: 6.0,
                    mem_pct: 9.0,
                    mem_used_bytes: 0,
                    mem_limit_bytes: 0,
                },
            )
        };
        s.on_metrics(
            &h,
            Origin::Collector,
            &hm(now - 1000, 10.0),
            &[cm(1), cm(2)],
            now,
        );
        s.on_metrics(&h, Origin::Collector, &hm(now, 11.0), &[], now);
        s.on_metrics(&h, Origin::Proxmox, &hm(now, 99.0), &[], now);
        let f = s.flush();
        assert_eq!(f.len(), 1);
        let m = parse(&f[0]);
        assert_eq!(m["type"], "metrics");
        assert_eq!(m["hosts"]["h"]["cpu_pct"], 11.0);
        assert_eq!(m["hosts"]["h"]["origin"], "collector");
        assert_eq!(m["sources"]["1"]["cpu_docker_pct"], 6.0);
        assert!(m["sources"].get("2").is_none(), "unsubscribed source sent");
        assert!(s.flush().is_empty(), "sent once");
        // Collector gone quiet: Proxmox is shown again.
        s.on_metrics(
            &h,
            Origin::Proxmox,
            &hm(now + 30_000, 50.0),
            &[],
            now + 30_000,
        );
        let m = parse(&s.flush()[0]);
        assert_eq!(m["hosts"]["h"]["origin"], "proxmox");
    }

    #[test]
    fn full_queue_drops_and_owes_resync() {
        let (queue, mut rx, _) = Queue::new(2, usize::MAX);
        let mut c = Conn {
            sub: Subscriber::default(),
            queue,
            resync_owed: false,
        };
        c.sub.subscribe(&[1], Instant::now());
        c.push(Message::text("a"));
        c.push(Message::text("b"));
        c.push(Message::text("c")); // dropped
        assert!(c.resync_owed);
        c.sub.inventory = true;
        c.flush(); // still full: nothing
        assert!(c.resync_owed);
        let text = |m: Option<Message>| match m {
            Some(Message::Text(t)) => t.to_string(),
            other => panic!("{other:?}"),
        };
        assert_eq!(text(rx.try_recv().ok()), "a");
        assert_eq!(text(rx.try_recv().ok()), "b");
        c.flush();
        assert!(!c.resync_owed);
        assert_eq!(text(rx.try_recv().ok()), RESYNC);
        // Owed data was reset by the resync.
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn byte_budget_drops_and_owes_resync() {
        let (queue, mut rx, bytes) = Queue::new(100, 20);
        let mut c = Conn {
            sub: Subscriber::default(),
            queue,
            resync_owed: false,
        };
        c.push(Message::text("12345678901234")); // 14 bytes queued
        assert_eq!(bytes.load(AtomicOrdering::SeqCst), 14);
        c.push(Message::text("abcdefgh")); // 22 > 20: dropped
        assert!(c.resync_owed);
        assert_eq!(bytes.load(AtomicOrdering::SeqCst), 14);
        // The writer sends the first message and releases its bytes.
        let m = rx.try_recv().unwrap();
        sent(&bytes, msg_bytes(&m));
        assert_eq!(bytes.load(AtomicOrdering::SeqCst), 0);
        c.flush();
        assert!(!c.resync_owed);
        match rx.try_recv().unwrap() {
            Message::Text(t) => assert_eq!(t.as_str(), RESYNC),
            other => panic!("{other:?}"),
        }
        assert_eq!(bytes.load(AtomicOrdering::SeqCst), RESYNC.len());
        // Pings and close frames cost nothing against the budget.
        assert_eq!(msg_bytes(&Message::Ping(Default::default())), 0);
        assert_eq!(msg_bytes(&Message::Close(None)), 0);
    }

    fn headers(origin: Option<&str>, host: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(o) = origin {
            h.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        if let Some(v) = host {
            h.insert(header::HOST, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn origin_rules() {
        let ok = |o, h| same_origin(&headers(Some(o), Some(h)));
        assert!(ok("https://192.0.2.10:8443", "192.0.2.10:8443"));
        // Plain-HTTP pages never pass, whatever the Host.
        assert!(!ok("http://logs.example.org", "logs.example.org"));
        assert!(!ok("http://logs.example.org:80", "logs.example.org:80"));
        assert!(!ok("http://192.0.2.10:8443", "192.0.2.10:8443"));
        assert!(ok("https://logs.example.org", "logs.example.org"));
        assert!(ok("https://logs.example.org:443", "logs.example.org"));
        assert!(!ok("https://logs.example.org:8443", "logs.example.org"));
        assert!(!ok("null", "x"));
        assert!(ok("https://Logs.Example.org", "logs.example.org"));
        assert!(ok("https://logs.example.org", "logs.example.org:443"));
        assert!(ok("https://[2001:db8::1]:8443", "[2001:db8::1]:8443"));
        assert!(!ok("https://192.0.2.10:8443", "192.0.2.10:9443"));
        assert!(!ok("https://evil.example", "logs.example.org"));
        assert!(!ok("https://logs.example.org:8443", "logs.example.org"));
        assert!(!ok("null", "logs.example.org"));
        assert!(!ok("https://a.example", "a.example/x"));
        assert!(!ok("https://a.example", "u@a.example"));
        assert!(!ok("file:///x", "x"));
        assert!(!same_origin(&headers(None, Some("a.example"))));
        assert!(!same_origin(&headers(Some("https://a.example"), None)));
    }
}
