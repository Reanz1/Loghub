//! Integration tests for the SSE stream `GET /api/v1/stream`.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use futures_util::StreamExt;
use loghub_hub::auth::scope::Scope;
use loghub_hub::crypto::tokens;
use loghub_hub::ingest::LiveEvent;
use loghub_hub::state::{AppState, LIVE_CAPACITY};
use loghub_hub::store::{HostId, Origin, SourceId, SqliteStore, StoredLine};
use loghub_proto::{ContainerMetrics, HostMetrics, Level, Stream};
use serde_json::Value;
use tower::ServiceExt;

mod common;

use common::now_ms;

struct Ctx {
    state: AppState,
    app: Router,
}

fn ctx() -> Ctx {
    let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
    let app = loghub_hub::api::router(state.clone());
    Ctx { state, app }
}

type Body_ = std::pin::Pin<Box<dyn futures_util::Stream<Item = String> + Send>>;

struct Sse {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Body_,
}

impl Ctx {
    fn token(&self, scopes: &[Scope]) -> String {
        let (secret, hash) = tokens::new_api_token();
        self.state
            .store
            .create_api_token("t", &hash, scopes, None, now_ms())
            .unwrap();
        secret
    }

    async fn open(&self, query: &str, scopes: &[Scope]) -> Sse {
        let t = self.token(scopes);
        self.open_with(query, &t).await
    }

    async fn open_session(&self, cookie: &str) -> Sse {
        self.send(
            Request::builder()
                .uri("/api/v1/stream")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    async fn open_with(&self, query: &str, t: &str) -> Sse {
        self.send(
            Request::builder()
                .uri(format!("/api/v1/stream{query}"))
                .header(header::AUTHORIZATION, format!("Bearer {t}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    async fn send(&self, mut req: Request<Body>) -> Sse {
        req.extensions_mut()
            .insert(ConnectInfo(std::net::SocketAddr::from((
                [192, 0, 2, 1],
                40000,
            ))));
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res
            .into_body()
            .into_data_stream()
            .map(|c| String::from_utf8_lossy(&c.unwrap()).into_owned());
        Sse {
            status,
            headers,
            body: Box::pin(body),
        }
    }
}

impl Sse {
    /// The next chunk (one event or comment).
    async fn chunk(&mut self) -> String {
        tokio::time::timeout(Duration::from_secs(10), self.body.next())
            .await
            .expect("chunk in time")
            .expect("stream open")
    }

    /// The next event as `(name, data)`.
    async fn event(&mut self) -> (String, Value) {
        let c = self.chunk().await;
        let mut name = String::new();
        let mut data = String::new();
        for l in c.lines() {
            if let Some(v) = l.strip_prefix("event: ") {
                name = v.to_string();
            } else if let Some(v) = l.strip_prefix("data: ") {
                data.push_str(v);
            }
        }
        (name, serde_json::from_str(&data).unwrap_or(Value::Null))
    }
}

fn host_metrics(cpu: f32) -> HostMetrics {
    HostMetrics {
        ts_ms: now_ms(),
        cpu_pct: cpu,
        mem_pct: 40.0,
        mem_used_bytes: 1,
        mem_total_bytes: 2,
    }
}

fn container_metrics() -> ContainerMetrics {
    ContainerMetrics {
        source: "docker:web".into(),
        ts_ms: now_ms(),
        cpu_pct: 1.5,
        cpu_docker_pct: 1.0,
        mem_pct: 20.0,
        mem_used_bytes: 1,
        mem_limit_bytes: 2,
    }
}

fn lines(source: i64, texts: &[&str]) -> LiveEvent {
    LiveEvent::Lines {
        source: SourceId(source),
        lines: texts
            .iter()
            .enumerate()
            .map(|(i, t)| StoredLine {
                id: i as i64 + 1,
                source_id: SourceId(source),
                ts_ms: 1_700_000_000_000,
                level: Level::Info,
                stream: Stream::Stdout,
                text: (*t).to_string(),
            })
            .collect::<Vec<_>>()
            .into(),
    }
}

const M: &[Scope] = &[Scope::ReadMetrics];
const ML: &[Scope] = &[Scope::ReadMetrics, Scope::ReadLogs];

#[tokio::test]
async fn stream_sends_summary_first() {
    let c = ctx();
    let mut s = c.open("", M).await;
    assert_eq!(s.status, StatusCode::OK);
    assert_eq!(s.headers[header::CONTENT_TYPE], "text/event-stream");
    assert_eq!(s.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(s.headers["x-accel-buffering"], "no");
    let (name, data) = s.event().await;
    assert_eq!(name, "summary");
    assert_eq!(data["guests"]["total"], 0);
    assert!(data["ts_ms"].is_i64());
}

#[tokio::test]
async fn requires_token() {
    let c = ctx();
    let req = Request::builder()
        .uri("/api/v1/stream")
        .body(Body::empty())
        .unwrap();
    let res = c.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let s = c.open("", &[Scope::ReadLogs]).await;
    assert_eq!(s.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn metrics_event_after_ingest_publish() {
    let c = ctx();
    let mut s = c.open("", M).await;
    assert_eq!(s.event().await.0, "summary");
    c.state
        .live
        .send(LiveEvent::Metrics {
            host: HostId("h1".into()),
            origin: Origin::Collector,
            host_metrics: host_metrics(12.5),
            sources: vec![(SourceId(7), container_metrics())].into(),
        })
        .unwrap();
    let (name, d) = s.event().await;
    assert_eq!(name, "metrics");
    assert_eq!(d["guest_id"], "h1");
    assert_eq!(d["metrics"]["cpu_pct"], 12.5);
    assert_eq!(d["metrics"]["origin"], "collector");
    assert_eq!(d["metrics"]["stale"], false);
    assert_eq!(d["sources"][0]["id"], 7);
    assert_eq!(d["sources"][0]["metrics"]["cpu_pct"], 1.5);
}

#[tokio::test]
async fn proxmox_metrics_hidden_while_collector_fresh() {
    let c = ctx();
    let mut s = c.open("?events=metrics,inventory", M).await;
    let send = |origin, cpu| {
        c.state
            .live
            .send(LiveEvent::Metrics {
                host: HostId("h1".into()),
                origin,
                host_metrics: host_metrics(cpu),
                sources: Vec::new().into(),
            })
            .unwrap();
    };
    send(Origin::Collector, 1.0);
    send(Origin::Proxmox, 2.0);
    c.state.live.send(LiveEvent::InventoryChanged).unwrap();
    let (n, d) = s.event().await;
    assert_eq!(
        (n.as_str(), d["metrics"]["cpu_pct"].as_f64()),
        ("metrics", Some(1.0))
    );
    let (n, d) = s.event().await;
    assert_eq!(n, "inventory");
    assert_eq!(d, serde_json::json!({}));
}

#[tokio::test]
async fn lines_need_read_logs_scope() {
    let c = ctx();
    let s = c.open("?events=summary,lines", M).await;
    assert_eq!(s.status, StatusCode::FORBIDDEN);
    let t = c.token(M);
    let req = Request::builder()
        .uri("/api/v1/stream?events=lines")
        .header(header::AUTHORIZATION, format!("Bearer {t}"))
        .body(Body::empty())
        .unwrap();
    let res = c.app.clone().oneshot(req).await.unwrap();
    let body = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v, serde_json::json!({"error":"scope","needed":"read:logs"}));
    let s = c.open("?events=lines", ML).await;
    assert_eq!(s.status, StatusCode::OK);
}

#[tokio::test]
async fn lines_filtered_by_sources() {
    let c = ctx();
    let mut s = c.open("?events=lines&sources=1,2", ML).await;
    assert_eq!(s.status, StatusCode::OK);
    c.state.live.send(lines(3, &["no"])).unwrap();
    c.state.live.send(lines(2, &["yes", "also"])).unwrap();
    let (name, d) = s.event().await;
    assert_eq!(name, "lines");
    assert_eq!(d["source_id"], 2);
    assert_eq!(d["lines"][0]["text"], "yes");
    assert_eq!(d["lines"][1]["text"], "also");
    assert_eq!(d["lines"][0]["level"], "info");
}

#[tokio::test]
async fn rejects_bad_query() {
    let c = ctx();
    assert_eq!(
        c.open("?events=bogus", M).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        c.open("?sources=a", M).await.status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn lag_yields_resync() {
    let c = ctx();
    let mut s = c.open("", M).await;
    for _ in 0..LIVE_CAPACITY + 10 {
        let _ = c.state.live.send(LiveEvent::InventoryChanged);
    }
    assert_eq!(s.event().await.0, "summary");
    assert_eq!(s.event().await.0, "resync");
}

#[tokio::test(start_paused = true)]
async fn keepalive_ping() {
    let c = ctx();
    let mut s = c.open("", M).await;
    assert_eq!(s.event().await.0, "summary");
    tokio::time::advance(Duration::from_secs(16)).await;
    assert_eq!(s.chunk().await, ": ping\n\n");
}

#[tokio::test(start_paused = true)]
async fn revoked_token_ends_stream() {
    let c = ctx();
    let t = c.token(M);
    let id = c.state.store.list_api_tokens().unwrap()[0].id;
    let mut req = Request::builder()
        .uri("/api/v1/stream")
        .header(header::AUTHORIZATION, format!("Bearer {t}"))
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(std::net::SocketAddr::from((
            [192, 0, 2, 1],
            40000,
        ))));
    let res = c.app.clone().oneshot(req).await.unwrap();
    let mut body = res.into_body().into_data_stream();
    assert!(body.next().await.is_some()); // summary
    assert!(c.state.store.revoke_api_token(id).unwrap());
    tokio::time::advance(Duration::from_secs(16)).await;
    // Anything queued (a ping) may come first; the body must then end.
    let end = tokio::time::timeout(Duration::from_secs(60), async {
        while body.next().await.is_some() {}
    })
    .await;
    assert!(end.is_ok(), "stream still open after revoke");
}

#[tokio::test]
async fn summary_is_built_once_for_two_streams() {
    let c = ctx();
    let mut a = c.open("", M).await;
    let mut b = c.open("", M).await;
    assert_eq!(a.event().await.0, "summary");
    assert_eq!(b.event().await.0, "summary");
    assert_eq!(c.state.summary_cache.builds(), 1);
}

#[tokio::test(start_paused = true)]
async fn change_shows_in_next_summary() {
    let c = ctx();
    let mut a = c.open("", M).await;
    let mut b = c.open("", M).await;
    assert_eq!(a.event().await.1["guests"]["total"], 0);
    assert_eq!(b.event().await.1["guests"]["total"], 0);
    c.state
        .store
        .upsert_proxmox_guests(&[loghub_hub::store::ProxmoxGuest {
            node: "pve1".into(),
            vmid: 101,
            kind: loghub_hub::store::GuestKind::Qemu,
            name: "vm-a".into(),
            status: "running".into(),
            cpu_pct: None,
            mem_pct: None,
        }])
        .unwrap();
    c.state.publish(LiveEvent::InventoryChanged);
    assert_eq!(a.event().await.0, "inventory");
    tokio::time::advance(Duration::from_secs(5)).await;
    let (n, d) = a.event().await;
    assert_eq!(
        (n.as_str(), d["guests"]["total"].clone()),
        ("summary", 1.into())
    );
}

#[tokio::test]
async fn fifth_stream_on_a_token_is_refused_until_one_closes() {
    use loghub_hub::api::stream::MAX_STREAMS_PER_TOKEN;
    let c = ctx();
    let t = c.token(M);
    let mut open = Vec::new();
    for _ in 0..MAX_STREAMS_PER_TOKEN {
        let s = c.open_with("", &t).await;
        assert_eq!(s.status, StatusCode::OK);
        open.push(s);
    }
    let mut extra = c.open_with("", &t).await;
    assert_eq!(extra.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(extra.chunk().await, r#"{"error":"too_many_streams"}"#);
    // Another token is not affected.
    assert_eq!(c.open("", M).await.status, StatusCode::OK);
    // Closing one stream frees its slot.
    drop(open.pop());
    assert_eq!(c.state.streams.open(), MAX_STREAMS_PER_TOKEN - 1);
    assert_eq!(c.open_with("", &t).await.status, StatusCode::OK);
}

#[tokio::test]
async fn hub_wide_stream_cap_counts_sessions() {
    use loghub_hub::api::stream::{MAX_STREAMS, MAX_STREAMS_PER_TOKEN};
    let c = ctx();
    let (cookie, _) = common::seed_session(&c.state);
    // Sessions have no per-token cap but count toward the hub-wide one.
    let mut held = Vec::new();
    for _ in 0..MAX_STREAMS - MAX_STREAMS_PER_TOKEN {
        let s = c.open_session(&cookie).await;
        assert_eq!(s.status, StatusCode::OK);
        held.push(s);
    }
    let t = c.token(M);
    for _ in 0..MAX_STREAMS_PER_TOKEN {
        let s = c.open_with("", &t).await;
        assert_eq!(s.status, StatusCode::OK);
        held.push(s);
    }
    assert_eq!(c.state.streams.open(), MAX_STREAMS);
    assert_eq!(c.open("", M).await.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        c.open_session(&cookie).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    drop(held.remove(0));
    assert_eq!(c.open("", M).await.status, StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn streams_share_summary_builds_under_constant_change() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    const K: usize = 6;
    let c = ctx();
    let stop = Arc::new(AtomicBool::new(false));
    let publisher = {
        let (st, stop) = (c.state.clone(), stop.clone());
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                st.publish(LiveEvent::Metrics {
                    host: HostId("h1".into()),
                    origin: Origin::Collector,
                    host_metrics: host_metrics(5.0),
                    sources: Vec::new().into(),
                });
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
    };
    // Streams opened at different moments, so their summary timers are
    // out of phase.
    let mut counts = Vec::new();
    for _ in 0..K {
        let mut s = c.open("", M).await;
        assert_eq!(s.status, StatusCode::OK);
        let n = Arc::new(AtomicUsize::new(0));
        counts.push(n.clone());
        tokio::spawn(async move {
            while let Some(chunk) = s.body.next().await {
                if chunk.starts_with("event: summary") {
                    n.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
    let before = c.state.summary_cache.builds();
    let seen: Vec<usize> = counts.iter().map(|n| n.load(Ordering::Relaxed)).collect();
    tokio::time::sleep(Duration::from_secs(30)).await;
    let builds = c.state.summary_cache.builds() - before;
    stop.store(true, Ordering::Relaxed);
    publisher.await.unwrap();
    // About one build per SUMMARY_EVERY (5 s), not one per stream.
    assert!((5..=7).contains(&builds), "{builds} builds in 30 s");
    for (i, n) in counts.iter().enumerate() {
        let got = n.load(Ordering::Relaxed) - seen[i];
        assert!(
            (5..=7).contains(&got),
            "stream {i}: {got} summaries in 30 s"
        );
    }
}
