//! Integration tests for collector ingest, enrolment and config push. The hub
//! is served over real TLS on `127.0.0.1:0`; the collector side is the real
//! `loghub_collector::link` client, or a hand-written WebSocket client.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use futures_util::{SinkExt, StreamExt};
use loghub_collector::link::{self, LinkConfig, LinkError};
use loghub_collector::outbox::Outbox;
use loghub_hub::crypto::tls;
use loghub_hub::ingest::LiveEvent;
use loghub_hub::state::AppState;
use loghub_hub::store::{self, CollectorId, HostId, SourceId, SqliteStore, Store, StoredLine};
use loghub_proto::{
    CollectorConfig, CollectorMsg, ContainerMetrics, HostMetrics, HubMsg, ImageInfo, Level,
    LogLine, PROTOCOL_VERSION, SourceInfo, SourceState,
};
use loghub_tls::{Fingerprint, Strength};
use serde_json::{Value, json};
use tokio::sync::broadcast::Receiver;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tower::ServiceExt;
use url::Url;

mod common;

use common::{
    Req, Resp, WAIT, Ws, next_text, now_ms, seed_session, send_json, serve_tls, wait_until,
    ws_connect_pinned,
};

// ---------------------------------------------------------------------------
// Harness

struct Hub {
    state: AppState,
    app: Router,
    url: Url,
    pin: Fingerprint,
    dir: PathBuf,
    cookie: String,
    csrf: String,
    _server: JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self._server.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn temp_dir() -> PathBuf {
    common::temp_dir("ingest")
}

async fn start_hub() -> Hub {
    let dir = temp_dir();
    let store = Arc::new(SqliteStore::open(dir.join("loghub.db")).unwrap());
    let cert = tls::load_or_create(&dir).unwrap();
    let mut state = AppState::for_tests(store);
    state.tls_fingerprint = cert.fingerprint;

    // A logged-in admin session for the API calls.
    let (cookie, csrf) = seed_session(&state);

    let app = loghub_hub::api::router(state.clone());
    let (addr, task) = serve_tls(app.clone(), &cert);
    Hub {
        state,
        app,
        url: Url::parse(&format!("wss://{addr}")).unwrap(),
        pin: cert.fingerprint,
        dir,
        cookie,
        csrf,
        _server: task,
    }
}

impl Hub {
    /// API call through the router (no TLS), with the admin session.
    async fn api(&self, method: Method, uri: &str, body: Option<Value>) -> Resp {
        self.api_with(method, uri, body, true, Some("192.0.2.10:8443"))
            .await
    }

    async fn api_with(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
        authed: bool,
        host: Option<&str>,
    ) -> Resp {
        let mut req = Req::new(method, uri).body(body);
        if authed {
            req = req.cookie(&self.cookie).csrf(&self.csrf);
        }
        if let Some(h) = host {
            req = req.host(h);
        }
        req.send(&self.app).await
    }

    /// Enrols a collector for a new standalone host `docker-main`.
    async fn enrol(&self) -> Enrolled {
        let r = self
            .api(
                Method::POST,
                "/api/v1/collectors",
                Some(json!({"new_host_name": "docker-main"})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        Enrolled {
            token: r.json["token"].as_str().unwrap().to_string(),
            host: HostId(r.json["host_id"].as_str().unwrap().to_string()),
            collector: CollectorId(r.json["collector_id"].as_str().unwrap().to_string()),
        }
    }

    fn link_cfg(&self, token: &str) -> LinkConfig {
        LinkConfig {
            hub_url: self.url.clone(),
            token: token.to_string(),
            pin: self.pin,
            hostname: "docker-main".into(),
        }
    }

    fn store(&self) -> Arc<dyn Store> {
        self.state.store.clone()
    }
}

struct Enrolled {
    token: String,
    host: HostId,
    collector: CollectorId,
}

/// A `link::run` running in the background.
struct Running {
    outbox: Arc<Mutex<Outbox>>,
    notify: Arc<Notify>,
    config_rx: watch::Receiver<CollectorConfig>,
    task: JoinHandle<Result<(), LinkError>>,
}

impl Running {
    fn push_line(&self, source: &str, text: &str) {
        self.outbox.lock().unwrap().push_line(line(source, text));
        self.notify.notify_one();
    }

    fn set_sources(&self, sources: Vec<SourceInfo>) {
        self.outbox.lock().unwrap().set_sources(sources);
        self.notify.notify_one();
    }

    async fn finished(self) -> Result<(), LinkError> {
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("link::run returned in time")
            .unwrap()
    }
}

fn spawn_run(cfg: LinkConfig) -> Running {
    // Large enough that no test line is dropped by the outbox itself.
    let outbox = Arc::new(Mutex::new(Outbox::new(64 << 20)));
    let notify = Arc::new(Notify::new());
    let (config_tx, config_rx) = watch::channel(CollectorConfig {
        sample_interval_s: 0,
        custom_mask_rules: Vec::new(),
    });
    let task = tokio::spawn({
        let (o, n) = (outbox.clone(), notify.clone());
        async move { link::run(&cfg, o, n, config_tx).await }
    });
    Running {
        outbox,
        notify,
        config_rx,
        task,
    }
}

async fn run_once(cfg: LinkConfig) -> Result<(), LinkError> {
    spawn_run(cfg).finished().await
}

fn source(key: &str) -> SourceInfo {
    common::source(key, None)
}

fn line(source: &str, text: &str) -> LogLine {
    common::line(source, Level::Error, text)
}

async fn source_id(st: &Arc<dyn Store>, host: &HostId, key: &str) -> Option<SourceId> {
    let (host, key) = (host.clone(), key.to_string());
    store::blocking(st.clone(), move |s| s.list_sources(&host))
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.info.key == key)
        .map(|r| r.id)
}

/// Waits until `n` lines are stored for (`host`, `key`); returns them.
async fn wait_lines(hub: &Hub, host: &HostId, key: &str, n: usize) -> Vec<StoredLine> {
    let st = hub.store();
    let start = Instant::now();
    let mut have = 0;
    while start.elapsed() < WAIT {
        if let Some(sid) = source_id(&st, host, key).await {
            let got = store::blocking(st.clone(), move |s| s.logs_before(sid, None, 1000))
                .await
                .unwrap();
            if got.len() >= n {
                return got;
            }
            have = got.len();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {n} lines on {key} (have {have})");
}

async fn wait_online(hub: &Hub, id: &CollectorId, online: bool) {
    wait_until("registry online state", || async {
        hub.state.registry.online(id) == online
    })
    .await;
}

// Hand-written client ------------------------------------------------------

async fn raw_connect(hub: &Hub, token: Option<&str>) -> Result<Ws, WsError> {
    let url = format!("{}/ingest/v1", hub.url.as_str().trim_end_matches('/'));
    let auth = token.map(|t| format!("Bearer {t}"));
    let headers: Vec<(&str, &str)> = auth.iter().map(|a| ("authorization", a.as_str())).collect();
    ws_connect_pinned(&url, hub.pin, &headers).await
}

async fn send(ws: &mut Ws, m: &CollectorMsg) {
    send_json(ws, m).await;
}

/// Next hub message, or `None` once the socket is closed.
async fn recv(ws: &mut Ws) -> Option<HubMsg> {
    next_text(ws)
        .await
        .map(|t| serde_json::from_str(&t).unwrap())
}

fn hello(protocol: u32) -> CollectorMsg {
    common::hello(protocol, "TLS13_AES_256_GCM_SHA384")
}

/// Connects, says Hello and reads Welcome + Config.
async fn raw_session(hub: &Hub, token: &str) -> Ws {
    let mut ws = raw_connect(hub, Some(token)).await.unwrap();
    send(&mut ws, &hello(PROTOCOL_VERSION)).await;
    assert!(matches!(recv(&mut ws).await, Some(HubMsg::Welcome { .. })));
    assert!(matches!(recv(&mut ws).await, Some(HubMsg::Config { .. })));
    ws
}

/// True if the socket is closed by the hub within `WAIT` (data ignored).
async fn closed_by_hub(ws: &mut Ws) -> bool {
    tokio::time::timeout(WAIT, async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return true,
                Some(Ok(_)) => {}
            }
        }
    })
    .await
    .unwrap_or(false)
}

fn db_contains(dir: &std::path::Path, needle: &[u8]) -> bool {
    ["loghub.db", "loghub.db-wal", "loghub.db-shm"]
        .iter()
        .filter_map(|f| std::fs::read(dir.join(f)).ok())
        .any(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
}

// ---------------------------------------------------------------------------
// Masking

#[tokio::test(flavor = "multi_thread")]
async fn secret_never_stored() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let run = spawn_run(hub.link_cfg(&e.token));
    run.set_sources(vec![source("docker:db")]);
    run.push_line("docker:db", "db password=hunter2 ERROR x");

    let lines = wait_lines(&hub, &e.host, "docker:db", 1).await;
    assert_eq!(lines[0].text, "db password=•••••• ERROR x");
    assert_eq!(lines[0].level, Level::Error);
    assert!(!db_contains(&hub.dir, b"hunter2"), "secret reached the db");
    run.task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn hub_masks_even_if_collector_did_not() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_session(&hub, &e.token).await;
    send(
        &mut ws,
        &CollectorMsg::Sources {
            sources: vec![source("docker:api")],
        },
    )
    .await;
    send(
        &mut ws,
        &CollectorMsg::Logs {
            lines: vec![line("docker:api", "auth token=abc123def ok")],
        },
    )
    .await;
    let lines = wait_lines(&hub, &e.host, "docker:api", 1).await;
    assert_eq!(lines[0].text, "auth token=•••••• ok");
    assert!(!db_contains(&hub.dir, b"abc123def"));
}

#[tokio::test(flavor = "multi_thread")]
async fn huge_line_is_clamped() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_session(&hub, &e.token).await;
    send(
        &mut ws,
        &CollectorMsg::Sources {
            sources: vec![source("docker:big")],
        },
    )
    .await;
    let big = "x".repeat(100_000);
    send(
        &mut ws,
        &CollectorMsg::Logs {
            lines: vec![line("docker:big", &big)],
        },
    )
    .await;
    let lines = wait_lines(&hub, &e.host, "docker:big", 1).await;
    assert!(lines[0].text.len() < 16384 + 64, "{}", lines[0].text.len());
    assert!(lines[0].text.starts_with(&"x".repeat(16384)));
}

// ---------------------------------------------------------------------------
// Handshake

#[tokio::test(flavor = "multi_thread")]
async fn unknown_token_rejected() {
    let hub = start_hub().await;
    let r = run_once(hub.link_cfg("lhc_unknownunknownunknownunknownunknownunknow")).await;
    assert!(matches!(r, Err(LinkError::Rejected(_))), "{r:?}");
    let p = link::probe(&hub.link_cfg("lhc_nope")).await;
    assert!(matches!(p, Err(LinkError::Rejected(_))), "{p:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_bearer_is_401() {
    let hub = start_hub().await;
    match raw_connect(&hub, None).await {
        Err(WsError::Http(resp)) => assert_eq!(resp.status().as_u16(), 401),
        Err(e) => panic!("expected HTTP 401, got {e}"),
        Ok(_) => panic!("upgrade without a token succeeded"),
    }
    // Plain GET without upgrade headers and without a token: also 401.
    let r = hub
        .api_with(Method::GET, "/ingest/v1", None, false, None)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_pin_rejected() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut cfg = hub.link_cfg(&e.token);
    cfg.pin = Fingerprint::of_der(b"not the hub certificate");
    match run_once(cfg).await {
        Err(LinkError::Rejected(m)) => {
            assert!(m.contains("certificate fingerprint mismatch"), "{m}")
        }
        r => panic!("expected Rejected, got {r:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn protocol_2_rejected() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_connect(&hub, Some(&e.token)).await.unwrap();
    send(&mut ws, &hello(2)).await;
    match recv(&mut ws).await {
        Some(HubMsg::Error { code, .. }) => assert_eq!(code, "protocol_unsupported"),
        m => panic!("expected protocol_unsupported, got {m:?}"),
    }
    assert!(closed_by_hub(&mut ws).await);
    assert!(!hub.state.registry.online(&e.collector));
}

#[tokio::test(flavor = "multi_thread")]
async fn first_message_must_be_hello() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_connect(&hub, Some(&e.token)).await.unwrap();
    send(&mut ws, &CollectorMsg::Dropped { count: 1 }).await;
    assert!(matches!(recv(&mut ws).await, Some(HubMsg::Error { .. })));
    assert!(closed_by_hub(&mut ws).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn welcome_carries_host_and_hello_touches_collector() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_connect(&hub, Some(&e.token)).await.unwrap();
    send(&mut ws, &hello(PROTOCOL_VERSION)).await;
    match recv(&mut ws).await {
        Some(HubMsg::Welcome { host_id }) => assert_eq!(host_id, e.host.0),
        m => panic!("expected Welcome, got {m:?}"),
    }
    match recv(&mut ws).await {
        Some(HubMsg::Config { config }) => assert_eq!(config, CollectorConfig::default()),
        m => panic!("expected Config, got {m:?}"),
    }
    let rows = hub.store().list_collectors().unwrap();
    let row = rows.iter().find(|r| r.id == e.collector).unwrap();
    assert_eq!(row.version.as_deref(), Some("0.1.0-test"));
    assert_eq!(row.cipher.as_deref(), Some("TLS13_AES_256_GCM_SHA384"));
    assert!(row.last_seen_ms.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn probe_returns_host_id() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let host = link::probe(&hub.link_cfg(&e.token)).await.unwrap();
    assert_eq!(host, e.host.0);
}

// ---------------------------------------------------------------------------
// Limits

#[tokio::test(flavor = "multi_thread")]
async fn batch_over_5000_lines_rejected() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_session(&hub, &e.token).await;
    send(
        &mut ws,
        &CollectorMsg::Sources {
            sources: vec![source("docker:x")],
        },
    )
    .await;
    let lines = (0..5001).map(|_| line("docker:x", "y")).collect();
    send(&mut ws, &CollectorMsg::Logs { lines }).await;
    match recv(&mut ws).await {
        Some(HubMsg::Error { code, .. }) => assert_eq!(code, "batch_too_large"),
        m => panic!("expected batch_too_large, got {m:?}"),
    }
    assert!(closed_by_hub(&mut ws).await);
    let sid = source_id(&hub.store(), &e.host, "docker:x").await.unwrap();
    assert!(hub.store().logs_before(sid, None, 10).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn frame_over_4_mib_closes() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_session(&hub, &e.token).await;
    let big = "a".repeat(4 * 1024 * 1024 + 1);
    // The hub may reset the socket before the whole frame is written.
    let _ = ws.send(Message::text(big)).await;
    let (mut code, mut close) = (None, None);
    tokio::time::timeout(WAIT, async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(HubMsg::Error { code: c, .. }) = serde_json::from_str(&t) {
                        code = Some(c);
                    }
                }
                Some(Ok(Message::Close(f))) => {
                    close = f.map(|f| u16::from(f.code));
                    break;
                }
                None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            }
        }
    })
    .await
    .expect("hub closed the socket");
    // The hub stops reading mid-frame, so its error and close frame can be
    // lost to a TCP reset while the client is still writing. When they
    // arrive they must be these.
    if let Some(c) = code {
        assert_eq!(c, "message_too_large");
    }
    if let Some(c) = close {
        assert_eq!(c, 1009);
    }
    wait_online(&hub, &e.collector, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn message_just_under_4_mib_accepted() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_session(&hub, &e.token).await;
    send(
        &mut ws,
        &CollectorMsg::Sources {
            sources: vec![source("docker:big")],
        },
    )
    .await;
    let text = "z".repeat(4 * 1024 * 1024 - 512);
    send(
        &mut ws,
        &CollectorMsg::Logs {
            lines: vec![line("docker:big", &text)],
        },
    )
    .await;
    let lines = wait_lines(&hub, &e.host, "docker:big", 1).await;
    assert!(lines[0].text.starts_with("zzz"));
    assert!(hub.state.registry.online(&e.collector));
}

// ---------------------------------------------------------------------------
// Live events, metrics, config push

#[tokio::test(flavor = "multi_thread")]
async fn lines_metrics_and_inventory_published() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut live = hub.state.live.subscribe();
    let run = spawn_run(hub.link_cfg(&e.token));
    run.set_sources(vec![source("docker:web")]);
    run.push_line("docker:web", "GET / 200");
    run.outbox.lock().unwrap().set_metrics(
        HostMetrics {
            ts_ms: now_ms(),
            cpu_pct: 12.5,
            mem_pct: 40.0,
            mem_used_bytes: 4,
            mem_total_bytes: 10,
        },
        vec![ContainerMetrics {
            source: "docker:web".into(),
            ts_ms: now_ms(),
            cpu_pct: 1.5,
            cpu_docker_pct: 3.0,
            mem_pct: 2.0,
            mem_used_bytes: 1,
            mem_limit_bytes: 50,
        }],
    );
    run.notify.notify_one();

    let (mut inv, mut lines, mut metrics) = (false, None, None);
    tokio::time::timeout(WAIT, async {
        while !(inv && lines.is_some() && metrics.is_some()) {
            match live.recv().await.unwrap() {
                LiveEvent::InventoryChanged => inv = true,
                LiveEvent::Lines { source, lines: l } => lines = Some((source, l)),
                ev @ LiveEvent::Metrics { .. } => metrics = Some(ev),
                ev @ LiveEvent::ContainerUpdated { .. } => panic!("unexpected {ev:?}"),
            }
        }
    })
    .await
    .expect("all live events");

    let sid = source_id(&hub.store(), &e.host, "docker:web")
        .await
        .unwrap();
    let (src, l) = lines.unwrap();
    assert_eq!(src, sid);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].text, "GET / 200");
    assert_eq!(l[0].source_id, sid);
    assert!(l[0].id > 0);
    match metrics.unwrap() {
        LiveEvent::Metrics {
            host,
            origin,
            host_metrics,
            sources,
        } => {
            assert_eq!(host, e.host);
            assert_eq!(origin, store::Origin::Collector);
            assert_eq!(host_metrics.cpu_pct, 12.5);
            assert_eq!(sources.len(), 1);
            assert_eq!(sources[0].0, sid);
        }
        _ => unreachable!(),
    }
    let latest = hub.store().latest_metrics().unwrap();
    assert!(latest.hosts[&e.host].collector.is_some());
    assert!(latest.sources[&sid].collector.is_some());
    run.task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn dropped_counted_on_registry() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_session(&hub, &e.token).await;
    send(&mut ws, &CollectorMsg::Dropped { count: 7 }).await;
    send(&mut ws, &CollectorMsg::Dropped { count: 3 }).await;
    wait_until("dropped count", || async {
        hub.state
            .registry
            .info(&e.collector)
            .is_some_and(|i| i.dropped == 10)
    })
    .await;
    let info = hub.state.registry.info(&e.collector).unwrap();
    assert_eq!(info.version, "0.1.0-test");
    assert_eq!(info.cipher, "TLS13_AES_256_GCM_SHA384");
    assert!(info.connected_ms > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn config_pushed_to_connected_collector() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut run = spawn_run(hub.link_cfg(&e.token));
    // Config is sent right after Welcome.
    tokio::time::timeout(WAIT, run.config_rx.wait_for(|c| c.sample_interval_s == 5))
        .await
        .unwrap()
        .unwrap();
    wait_online(&hub, &e.collector, true).await;
    hub.state.registry.push_config(&CollectorConfig {
        sample_interval_s: 7,
        custom_mask_rules: Vec::new(),
    });
    tokio::time::timeout(WAIT, run.config_rx.wait_for(|c| c.sample_interval_s == 7))
        .await
        .expect("config push arrived")
        .unwrap();
    hub.state.registry.kick_all();
    assert!(run.finished().await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn inventory_changed_on_promote_and_disconnect() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut live = hub.state.live.subscribe();
    async fn next_inventory(live: &mut tokio::sync::broadcast::Receiver<LiveEvent>) {
        tokio::time::timeout(WAIT, async {
            while !matches!(live.recv().await.unwrap(), LiveEvent::InventoryChanged) {}
        })
        .await
        .expect("InventoryChanged");
    }
    // No data sent: promotion after the 1 s window must still be announced.
    let mut ws = raw_session(&hub, &e.token).await;
    next_inventory(&mut live).await;
    assert!(hub.state.registry.online(&e.collector));
    // Going offline is announced too.
    ws.close(None).await.unwrap();
    drop(ws);
    next_inventory(&mut live).await;
    wait_online(&hub, &e.collector, false).await;
}

// ---------------------------------------------------------------------------
// One connection per collector

#[tokio::test(flavor = "multi_thread")]
async fn probe_does_not_kick_running_collector() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let run = spawn_run(hub.link_cfg(&e.token));
    run.set_sources(vec![source("docker:app")]);
    run.push_line("docker:app", "first");
    wait_lines(&hub, &e.host, "docker:app", 1).await;

    let host = link::probe(&hub.link_cfg(&e.token)).await.unwrap();
    assert_eq!(host, e.host.0);
    // Past the 1 s promotion window of the probe connection.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        !run.task.is_finished(),
        "probe kicked the running collector"
    );
    assert!(hub.state.registry.online(&e.collector));
    run.push_line("docker:app", "second");
    let lines = wait_lines(&hub, &e.host, "docker:app", 2).await;
    assert_eq!(lines[1].text, "second");
    run.task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn second_connection_replaces_first() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let first = spawn_run(hub.link_cfg(&e.token));
    first.set_sources(vec![source("docker:app")]);
    first.push_line("docker:app", "from first");
    wait_lines(&hub, &e.host, "docker:app", 1).await;

    let second = spawn_run(hub.link_cfg(&e.token));
    second.push_line("docker:app", "from second");
    // The hub closes the first one cleanly: run returns Ok.
    assert!(first.finished().await.is_ok());
    let lines = wait_lines(&hub, &e.host, "docker:app", 2).await;
    assert_eq!(lines[1].text, "from second");
    assert!(!second.task.is_finished());
    assert!(hub.state.registry.online(&e.collector));
    second.task.abort();
}

// ---------------------------------------------------------------------------
// Enrolment API

#[tokio::test(flavor = "multi_thread")]
async fn enrol_returns_token_once() {
    let hub = start_hub().await;
    let r = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"new_host_name": "  docker-main  "})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert!(r.no_store());
    let token = r.json["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("lhc_"));
    let fp = hub.pin.to_string();
    assert_eq!(r.json["fingerprint"], fp);
    assert_eq!(r.json["hub_url"], "wss://192.0.2.10:8443");
    assert_eq!(
        r.json["commands"]["systemd"],
        format!(
            "sudo ./install.sh --hub-url wss://192.0.2.10:8443 --token {token} --fingerprint {fp}"
        )
    );
    assert_eq!(
        r.json["commands"]["openrc"],
        format!(
            "./install.sh --init openrc --hub-url wss://192.0.2.10:8443 --token {token} --fingerprint {fp}"
        )
    );
    let compose = r.json["commands"]["docker_compose"].as_str().unwrap();
    for want in [
        "loghub-collector:",
        "image: docker.io/randomsi/loghub-collector:latest",
        "restart: unless-stopped",
        "LOGHUB_HUB_URL: \"wss://192.0.2.10:8443\"",
        &format!("LOGHUB_TOKEN: \"{token}\""),
        &format!("LOGHUB_FINGERPRINT: \"{fp}\""),
        "- /var/run/docker.sock:/var/run/docker.sock:ro",
        "- collector-state:/var/lib/loghub-collector",
        "group_add:",
        "- \"<DOCKER_GID>\"",
        "# replace with: getent group docker | cut -d: -f3",
        "read_only: true",
        "cap_drop: [ALL]",
        "- no-new-privileges:true",
        "\nvolumes:\n  collector-state:\n",
    ] {
        assert!(compose.contains(want), "missing {want:?} in\n{compose}");
    }
    assert!(!compose.contains("on-failure"), "{compose}");
    let host_id = r.json["host_id"].as_str().unwrap().to_string();
    let collector_id = r.json["collector_id"].as_str().unwrap().to_string();
    let hosts = hub.store().list_hosts().unwrap();
    let h = hosts.iter().find(|h| h.id.0 == host_id).unwrap();
    assert_eq!(h.name, "docker-main");
    assert_eq!(h.kind, "standalone");

    let list = hub.api(Method::GET, "/api/v1/collectors", None).await;
    assert_eq!(list.status, StatusCode::OK);
    assert!(!list.text.contains(&token), "token leaked in list");
    assert!(!list.text.contains(&token[4..]), "token leaked in list");
    let c = &list.json["collectors"][0];
    assert_eq!(c["id"], collector_id.as_str());
    assert_eq!(c["host_id"], host_id.as_str());
    assert_eq!(c["online"], false);
    assert!(c["version"].is_null());
    assert!(c["last_seen_ms"].is_null());

    // Once connected the list shows it online with version and cipher.
    let run = spawn_run(hub.link_cfg(&token));
    wait_online(&hub, &CollectorId(collector_id.clone()), true).await;
    let list = hub.api(Method::GET, "/api/v1/collectors", None).await;
    let c = &list.json["collectors"][0];
    assert_eq!(c["online"], true);
    assert_eq!(c["version"], env!("CARGO_PKG_VERSION"));
    assert!(c["cipher"].as_str().unwrap().starts_with("TLS13_"));
    assert!(c["last_seen_ms"].as_i64().is_some());
    assert!(!list.text.contains(&token));
    run.task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn enrol_existing_host_and_validation() {
    let hub = start_hub().await;
    let host = hub.store().create_standalone_host("nas").unwrap();
    let r = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"host_id": host.0})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.json["host_id"], host.0.as_str());

    // One collector per host: a second enrolment is refused.
    let r = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"host_id": host.0})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.json, json!({"error": "host_has_collector"}));
    assert_eq!(hub.store().list_collectors().unwrap().len(), 1);

    let bad = [
        json!({}),
        json!({"host_id": host.0, "new_host_name": "x"}),
        json!({"new_host_name": "   "}),
        json!({"new_host_name": "x".repeat(65)}),
    ];
    for body in bad {
        let r = hub
            .api(Method::POST, "/api/v1/collectors", Some(body.clone()))
            .await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(r.json, json!({"error": "bad_request"}));
    }
    let ok64 = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"new_host_name": "é".repeat(64)})),
        )
        .await;
    assert_eq!(ok64.status, StatusCode::CREATED);

    let r = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"host_id": "nope"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json, json!({"error": "not_found"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn collectors_api_requires_session_and_csrf() {
    let hub = start_hub().await;
    let body = json!({"new_host_name": "docker-main"});
    let r = hub
        .api_with(
            Method::POST,
            "/api/v1/collectors",
            Some(body.clone()),
            false,
            Some("192.0.2.10"),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = hub
        .api_with(Method::GET, "/api/v1/collectors", None, false, None)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Session cookie without the CSRF header.
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/collectors")
        .header(header::COOKIE, &hub.cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 40000))));
    let res = hub.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(hub.store().list_collectors().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Listen-mode enrolment and editing

const FP_B: &str = "sha256:abababababababababababababababababababababababababababababababab";

impl Hub {
    async fn enrol_listen(&self, name: &str, address: &str) -> Resp {
        self.api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"new_host_name": name, "address": address})),
        )
        .await
    }

    async fn patch(&self, id: &str, body: Value) -> Resp {
        self.api(
            Method::PATCH,
            &format!("/api/v1/collectors/{id}"),
            Some(body),
        )
        .await
    }

    fn row(&self, id: &str) -> store::CollectorRow {
        self.store()
            .list_collectors()
            .unwrap()
            .into_iter()
            .find(|c| c.id.0 == id)
            .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn enrol_listen_mode_returns_listen_commands() {
    let hub = start_hub().await;
    let r = hub.enrol_listen("n", "192.0.2.50").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.json["mode"], "listen");
    assert_eq!(r.json["address"], "192.0.2.50:8444");
    assert_eq!(r.json["allow_from"], "192.0.2.10");
    let token = r.json["token"].as_str().unwrap();
    let fp = hub.pin.to_string();
    assert_eq!(
        r.json["commands"]["systemd"],
        format!(
            "sudo ./install.sh --listen 0.0.0.0:8444 --allow-from 192.0.2.10 --token {token} --fingerprint {fp}"
        )
    );
    assert_eq!(
        r.json["commands"]["openrc"],
        format!(
            "./install.sh --init openrc --listen 0.0.0.0:8444 --allow-from 192.0.2.10 --token {token} --fingerprint {fp}"
        )
    );
    let compose = r.json["commands"]["docker_compose"].as_str().unwrap();
    assert!(compose.contains("LOGHUB_MODE: \"listen\""), "{compose}");
    assert!(compose.contains("\"8444:8444\""), "{compose}");
    assert!(!compose.contains("LOGHUB_HUB_URL"), "{compose}");
    let id = r.json["collector_id"].as_str().unwrap();
    assert_eq!(hub.row(id).dial_addr.as_deref(), Some("192.0.2.50:8444"));
}

#[tokio::test(flavor = "multi_thread")]
async fn enrol_listen_mode_on_ipv6_listens_on_any_ipv6() {
    let hub = start_hub().await;
    // The hub URL host is IPv4: no --allow-from for an IPv6 address.
    let r = hub.enrol_listen("n", "2001:db8::50").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.json["address"], "[2001:db8::50]:8444");
    assert!(r.json["allow_from"].is_null());
    let token = r.json["token"].as_str().unwrap();
    let fp = hub.pin.to_string();
    assert_eq!(
        r.json["commands"]["systemd"],
        format!("sudo ./install.sh --listen [::]:8444 --token {token} --fingerprint {fp}")
    );
    let compose = r.json["commands"]["docker_compose"].as_str().unwrap();
    assert!(
        compose.contains("LOGHUB_LISTEN: \"[::]:8444\""),
        "{compose}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn enrol_rejects_bad_address() {
    let hub = start_hub().await;
    let r = hub.enrol_listen("n", "a b").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(r.json, json!({"error": "bad_address"}));
    assert!(hub.store().list_collectors().unwrap().is_empty());
    assert!(hub.store().list_hosts().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn enrol_rejects_a_used_address() {
    let hub = start_hub().await;
    let r = hub.enrol_listen("one", "192.0.2.50").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let r = hub.enrol_listen("two", "192.0.2.50:8444").await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.json, json!({"error": "address_in_use"}));
    assert_eq!(hub.store().list_collectors().unwrap().len(), 1);
    assert_eq!(hub.store().list_hosts().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn enrol_with_peer_fingerprint_stores_it() {
    let hub = start_hub().await;
    let r = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"new_host_name": "n", "address": "192.0.2.50", "peer_fingerprint": FP_B})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let id = r.json["collector_id"].as_str().unwrap();
    assert_eq!(
        hub.row(id).peer_fingerprint,
        Some(FP_B.parse::<Fingerprint>().unwrap())
    );
    // An empty string counts as absent.
    let r = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"new_host_name": "m", "address": "192.0.2.51", "peer_fingerprint": " "})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let id = r.json["collector_id"].as_str().unwrap();
    assert!(hub.row(id).peer_fingerprint.is_none());
    let before = hub.store().list_collectors().unwrap().len();
    let r = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(
                json!({"new_host_name": "k", "address": "192.0.2.52", "peer_fingerprint": "nope"}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(r.json, json!({"error": "bad_fingerprint"}));
    assert_eq!(hub.store().list_collectors().unwrap().len(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn enrol_without_address_is_unchanged() {
    let hub = start_hub().await;
    let r = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"new_host_name": "n"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.json["mode"], "dial");
    assert!(r.json["address"].is_null());
    assert!(r.json["allow_from"].is_null());
    let token = r.json["token"].as_str().unwrap();
    let fp = hub.pin.to_string();
    assert_eq!(
        r.json["commands"]["systemd"],
        format!(
            "sudo ./install.sh --hub-url wss://192.0.2.10:8443 --token {token} --fingerprint {fp}"
        )
    );
    assert_eq!(
        r.json["commands"]["openrc"],
        format!(
            "./install.sh --init openrc --hub-url wss://192.0.2.10:8443 --token {token} --fingerprint {fp}"
        )
    );
    assert!(
        r.json["commands"]["docker_compose"]
            .as_str()
            .unwrap()
            .contains("LOGHUB_HUB_URL: \"wss://192.0.2.10:8443\"")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn list_shows_mode_address_and_link() {
    let hub = start_hub().await;
    let d = hub.enrol().await;
    let r = hub.enrol_listen("l", "192.0.2.50").await;
    let lid = r.json["collector_id"].as_str().unwrap().to_string();
    hub.store()
        .set_collector_link(
            &CollectorId(lid.clone()),
            Some("192.0.2.50:8444"),
            Some(&FP_B.parse().unwrap()),
        )
        .unwrap();
    let list = hub.api(Method::GET, "/api/v1/collectors", None).await;
    let items = list.json["collectors"].as_array().unwrap();
    let dial = items
        .iter()
        .find(|c| c["id"] == d.collector.0.as_str())
        .unwrap();
    assert_eq!(dial["mode"], "dial");
    assert!(dial["address"].is_null());
    assert!(dial["peer_fingerprint"].is_null());
    assert!(dial["link"].is_null());
    let l = items.iter().find(|c| c["id"] == lid.as_str()).unwrap();
    assert_eq!(l["mode"], "listen");
    assert_eq!(l["address"], "192.0.2.50:8444");
    assert_eq!(l["peer_fingerprint"], FP_B);
    assert_eq!(l["link"]["state"], "connecting");
    assert!(l["link"]["since_ms"].is_i64());
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_changes_the_address() {
    let hub = start_hub().await;
    let r = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"new_host_name": "n", "address": "192.0.2.50", "peer_fingerprint": FP_B})),
        )
        .await;
    let id = r.json["collector_id"].as_str().unwrap();
    let r = hub.patch(id, json!({"address": "192.0.2.60:9000"})).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    let row = hub.row(id);
    assert_eq!(row.dial_addr.as_deref(), Some("192.0.2.60:9000"));
    assert!(row.peer_fingerprint.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_null_address_switches_to_dial() {
    let hub = start_hub().await;
    let r = hub.enrol_listen("n", "192.0.2.50").await;
    let id = r.json["collector_id"].as_str().unwrap();
    let r = hub.patch(id, json!({"address": null})).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert!(hub.row(id).dial_addr.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_forget_fingerprint_clears_the_pin() {
    let hub = start_hub().await;
    let r = hub
        .api(
            Method::POST,
            "/api/v1/collectors",
            Some(json!({"new_host_name": "n", "address": "192.0.2.50", "peer_fingerprint": FP_B})),
        )
        .await;
    let id = r.json["collector_id"].as_str().unwrap();
    let r = hub.patch(id, json!({"forget_fingerprint": true})).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    let row = hub.row(id);
    assert!(row.peer_fingerprint.is_none());
    assert_eq!(row.dial_addr.as_deref(), Some("192.0.2.50:8444"));
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_errors() {
    let hub = start_hub().await;
    let a = hub.enrol_listen("a", "192.0.2.50").await;
    let b = hub.enrol_listen("b", "192.0.2.51").await;
    let bid = b.json["collector_id"].as_str().unwrap();
    let r = hub.patch("nope", json!({"address": "192.0.2.60"})).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
    assert_eq!(r.json, json!({"error": "not_found"}));
    let r = hub.patch(bid, json!({"address": "a b"})).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(r.json, json!({"error": "bad_address"}));
    let r = hub.patch(bid, json!({"address": "192.0.2.50"})).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(r.json, json!({"error": "address_in_use"}));
    assert_eq!(hub.row(bid).dial_addr.as_deref(), Some("192.0.2.51:8444"));
    let r = hub.patch(bid, json!({})).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(r.json, json!({"error": "bad_request"}));
    drop(a);
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_needs_session_and_csrf() {
    let hub = start_hub().await;
    let r = hub.enrol_listen("n", "192.0.2.50").await;
    let id = r.json["collector_id"].as_str().unwrap();
    let uri = format!("/api/v1/collectors/{id}");
    let body = json!({"address": null});
    let r = hub
        .api_with(Method::PATCH, &uri, Some(body.clone()), false, None)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = Req::new(Method::PATCH, &uri)
        .body(Some(body))
        .cookie(&hub.cookie)
        .send(&hub.app)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(hub.row(id).dial_addr.as_deref(), Some("192.0.2.50:8444"));
}

#[tokio::test(flavor = "multi_thread")]
async fn hub_url_precedence() {
    let hub = start_hub().await;
    let body = || Some(json!({"new_host_name": "docker-main"}));

    // Request Host without a port: 443.
    let r = hub
        .api_with(
            Method::POST,
            "/api/v1/collectors",
            body(),
            true,
            Some("logs.example.org"),
        )
        .await;
    assert_eq!(r.json["hub_url"], "wss://logs.example.org:443");

    // Hostile Host header is refused, nothing created.
    let before = hub.store().list_collectors().unwrap().len();
    let r = hub
        .api_with(
            Method::POST,
            "/api/v1/collectors",
            body(),
            true,
            Some("a;b$(id).example.org"),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text);
    assert_eq!(hub.store().list_collectors().unwrap().len(), before);

    // --public-url beats the Host header.
    let mut state = hub.state.clone();
    state.public_url = Some(Url::parse("https://192.0.2.20:9443/ui/").unwrap());
    let app = loghub_hub::api::router(state.clone());
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/collectors")
        .header(header::COOKIE, &hub.cookie)
        .header("x-csrf-token", &hub.csrf)
        .header(header::HOST, "192.0.2.10:8443")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body().unwrap().to_string()))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 40000))));
    let res = app.clone().oneshot(req).await.unwrap();
    let v: Value = serde_json::from_slice(
        &axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(v["hub_url"], "wss://192.0.2.20:9443");

    // The `public_url` setting beats both.
    hub.store()
        .set_setting("public_url", &json!("wss://logs.example.org:8443"))
        .unwrap();
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/collectors")
        .header(header::COOKIE, &hub.cookie)
        .header("x-csrf-token", &hub.csrf)
        .header(header::HOST, "192.0.2.10:8443")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body().unwrap().to_string()))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 40000))));
    let res = app.oneshot(req).await.unwrap();
    let v: Value = serde_json::from_slice(
        &axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(v["hub_url"], "wss://logs.example.org:8443");
}

#[tokio::test(flavor = "multi_thread")]
async fn revoke_closes_connection() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let run = spawn_run(hub.link_cfg(&e.token));
    wait_online(&hub, &e.collector, true).await;

    let r = hub
        .api(
            Method::DELETE,
            &format!("/api/v1/collectors/{}", e.collector.0),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    // Closed cleanly by the hub after Welcome.
    assert!(run.finished().await.is_ok());
    assert!(!hub.state.registry.online(&e.collector));
    assert!(hub.store().list_collectors().unwrap().is_empty());
    // The token no longer works.
    let p = link::probe(&hub.link_cfg(&e.token)).await;
    assert!(matches!(p, Err(LinkError::Rejected(_))), "{p:?}");

    let again = hub
        .api(
            Method::DELETE,
            &format!("/api/v1/collectors/{}", e.collector.0),
            None,
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn remove_host_closes_connection_and_deletes_data() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let run = spawn_run(hub.link_cfg(&e.token));
    wait_online(&hub, &e.collector, true).await;
    run.set_sources(vec![source("docker:web")]);
    run.push_line("docker:web", "boom");
    run.outbox.lock().unwrap().set_metrics(
        HostMetrics {
            ts_ms: now_ms(),
            cpu_pct: 1.0,
            mem_pct: 2.0,
            mem_used_bytes: 1,
            mem_total_bytes: 2,
        },
        vec![ContainerMetrics {
            source: "docker:web".into(),
            ts_ms: now_ms(),
            cpu_pct: 1.0,
            cpu_docker_pct: 1.0,
            mem_pct: 2.0,
            mem_used_bytes: 1,
            mem_limit_bytes: 2,
        }],
    );
    run.notify.notify_one();
    wait_lines(&hub, &e.host, "docker:web", 1).await;
    let sid = source_id(&hub.store(), &e.host, "docker:web")
        .await
        .unwrap();
    wait_until("metrics stored", || async {
        !hub.store().latest_metrics().unwrap().hosts.is_empty()
    })
    .await;
    let mut live = hub.state.live.subscribe();

    let path = format!("/api/v1/hosts/{}", e.host.0);
    let r = hub.api(Method::DELETE, &path, None).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert!(run.finished().await.is_ok());
    assert!(!hub.state.registry.online(&e.collector));
    let st = hub.store();
    assert!(st.list_hosts().unwrap().is_empty());
    assert!(st.list_collectors().unwrap().is_empty());
    assert!(st.list_sources(&e.host).unwrap().is_empty());
    assert!(st.logs_before(sid, None, 1000).unwrap().is_empty());
    let latest = st.latest_metrics().unwrap();
    assert!(latest.hosts.is_empty() && latest.sources.is_empty());
    tokio::time::timeout(WAIT, async {
        while !matches!(live.recv().await.unwrap(), LiveEvent::InventoryChanged) {}
    })
    .await
    .expect("InventoryChanged");
    let p = link::probe(&hub.link_cfg(&e.token)).await;
    assert!(matches!(p, Err(LinkError::Rejected(_))), "{p:?}");

    let again = hub.api(Method::DELETE, &path, None).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    assert_eq!(again.json, json!({"error": "not_found"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn remove_host_requires_session_and_csrf() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let path = format!("/api/v1/hosts/{}", e.host.0);
    let r = hub.api_with(Method::DELETE, &path, None, false, None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Session cookie without the CSRF header.
    let res = Req::new(Method::DELETE, &path)
        .cookie(&hub.cookie)
        .send(&hub.app)
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert_eq!(hub.store().list_hosts().unwrap().len(), 1);
    assert_eq!(hub.store().list_collectors().unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// Fix round 1

#[tokio::test(flavor = "multi_thread")]
async fn backlog_of_500_huge_lines_all_stored() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut live = hub.state.live.subscribe();
    let run = spawn_run(hub.link_cfg(&e.token));
    {
        // ESC grows to `\u001b` in JSON: 500 x 16 KiB is far over 4 MiB.
        let mut o = run.outbox.lock().unwrap();
        o.set_sources(vec![source("docker:big")]);
        for i in 0..500 {
            let mut text = format!("{i:04} ");
            while text.len() < 16 * 1024 {
                text.push_str("\x1b[1m");
            }
            text.truncate(16 * 1024);
            o.push_line(line("docker:big", &text));
        }
    }
    run.notify.notify_one();
    let lines = wait_lines(&hub, &e.host, "docker:big", 500).await;
    assert_eq!(lines.len(), 500);
    for (i, l) in lines.iter().enumerate() {
        assert!(
            l.text.starts_with(&format!("{i:04} ")),
            "line {i} out of order"
        );
        assert_eq!(l.text.len(), 16 * 1024);
    }
    assert!(!run.task.is_finished(), "connection was closed");
    assert!(hub.state.registry.online(&e.collector));
    // Every line was published once, nothing lost.
    let mut published = 0;
    while let Ok(ev) = live.try_recv() {
        if let LiveEvent::Lines { lines, .. } = ev {
            published += lines.len();
        }
    }
    assert_eq!(published, 500);
    run.task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn live_subscriber_sees_masked_line_only() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut live = hub.state.live.subscribe();
    let run = spawn_run(hub.link_cfg(&e.token));
    run.set_sources(vec![source("docker:db")]);
    run.push_line("docker:db", "db password=hunter2 ERROR x");
    let got = tokio::time::timeout(WAIT, async {
        loop {
            let ev = live.recv().await.unwrap();
            assert!(!format!("{ev:?}").contains("hunter2"), "secret published");
            if let LiveEvent::Lines { lines, .. } = ev {
                return lines;
            }
        }
    })
    .await
    .expect("lines published");
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].text, "db password=•••••• ERROR x");
    run.task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn pem_block_state_is_per_source() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_session(&hub, &e.token).await;
    send(
        &mut ws,
        &CollectorMsg::Sources {
            sources: vec![source("docker:a"), source("docker:b")],
        },
    )
    .await;
    send(
        &mut ws,
        &CollectorMsg::Logs {
            lines: vec![
                line("docker:a", "-----BEGIN RSA PRIVATE KEY-----"),
                line("docker:b", "plain line from b"),
                line("docker:a", "MIIEowIBAAKCAQEAexamplekeybody"),
            ],
        },
    )
    .await;
    let b = wait_lines(&hub, &e.host, "docker:b", 1).await;
    assert_eq!(b[0].text, "plain line from b");
    let a = wait_lines(&hub, &e.host, "docker:a", 2).await;
    assert_eq!(a[1].text, "••••••");
    assert!(!db_contains(&hub.dir, b"MIIEowIBAAKCAQEA"));
}

async fn sources_sync(hub: &Hub, ws: &mut Ws, host: &HostId, key: &str, n: usize) {
    // Messages are handled in order: once this line is stored, the
    // preceding Sources message has been applied.
    send(
        ws,
        &CollectorMsg::Logs {
            lines: vec![line(key, "sync")],
        },
    )
    .await;
    wait_lines(hub, host, key, n).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sources_capped_at_1000_per_host() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut ws = raw_session(&hub, &e.token).await;
    let keys: Vec<String> = (0..1005).map(|i| format!("docker:s{i:04}")).collect();
    send(
        &mut ws,
        &CollectorMsg::Sources {
            sources: keys.iter().map(|k| source(k)).collect(),
        },
    )
    .await;
    sources_sync(&hub, &mut ws, &e.host, "docker:s0000", 1).await;
    let stored = hub.store().list_sources(&e.host).unwrap();
    assert_eq!(stored.len(), 1000);
    let stored_keys: Vec<&str> = stored.iter().map(|r| r.info.key.as_str()).collect();
    assert!(stored_keys.contains(&"docker:s0999"));
    assert!(!stored_keys.contains(&"docker:s1000"));

    // Existing sources still update; new ones stay out.
    let mut again: Vec<SourceInfo> = keys[..10].iter().map(|k| source(k)).collect();
    again[0].state = SourceState::Exited;
    again.push(source("docker:newcomer"));
    send(&mut ws, &CollectorMsg::Sources { sources: again }).await;
    sources_sync(&hub, &mut ws, &e.host, "docker:s0000", 2).await;
    let stored = hub.store().list_sources(&e.host).unwrap();
    assert_eq!(stored.len(), 1000);
    assert!(!stored.iter().any(|r| r.info.key == "docker:newcomer"));
    let s0 = stored
        .iter()
        .find(|r| r.info.key == "docker:s0000")
        .unwrap();
    assert_eq!(s0.info.state, SourceState::Exited);
    assert!(hub.state.registry.online(&e.collector));
}

// ---------------------------------------------------------------------------
// Hub restart

/// A hub served on a fixed listener with a handle that drops every
/// connection on shutdown, like a stopped process.
fn serve_hub_on(
    listener: std::net::TcpListener,
    dir: &std::path::Path,
) -> (AppState, axum_server::Handle<SocketAddr>) {
    let store = Arc::new(SqliteStore::open(dir.join("loghub.db")).unwrap());
    let cert = tls::load_or_create(dir).unwrap();
    let mut state = AppState::for_tests(store);
    state.tls_fingerprint = cert.fingerprint;
    let rustls =
        loghub_tls::server_config(cert.cert_der.clone(), cert.key_der.clone(), Strength::Auto)
            .unwrap();
    let server = axum_server::from_tcp_rustls(
        listener,
        axum_server::tls_rustls::RustlsConfig::from_config(rustls),
    )
    .unwrap();
    let handle = axum_server::Handle::new();
    let app = loghub_hub::api::router(state.clone());
    let svc = app.into_make_service_with_connect_info::<SocketAddr>();
    let h = handle.clone();
    tokio::spawn(async move {
        let _ = server.handle(h).serve(svc).await;
    });
    (state, handle)
}

#[tokio::test(flavor = "multi_thread")]
async fn hub_restart_loses_no_buffered_lines_and_duplicates_none() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let cfg_dir = hub.dir.clone();
    // Run our own hub on a fixed port, over the enrolled database.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (state, handle) = serve_hub_on(listener, &cfg_dir);
    let mut lcfg = hub.link_cfg(&e.token);
    lcfg.hub_url = Url::parse(&format!("wss://{addr}")).unwrap();

    // The collector side: link::run in a reconnect loop over one outbox.
    let outbox = Arc::new(Mutex::new(Outbox::new(64 << 20)));
    let notify = Arc::new(Notify::new());
    let ends = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let collector = tokio::spawn({
        let (o, n, ends) = (outbox.clone(), notify.clone(), ends.clone());
        async move {
            loop {
                let (config_tx, _rx) = watch::channel(CollectorConfig::default());
                let _ = link::run(&lcfg, o.clone(), n.clone(), config_tx).await;
                ends.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    });
    let push = |text: String| {
        outbox.lock().unwrap().push_line(line("docker:app", &text));
        notify.notify_one();
    };
    outbox
        .lock()
        .unwrap()
        .set_sources(vec![source("docker:app")]);
    for i in 0..20 {
        push(format!("before {i}"));
    }
    wait_lines(&hub, &e.host, "docker:app", 20).await;

    // Stop the hub the way SIGTERM does: collectors are closed, then the
    // server stops and the port closes.
    state.registry.kick_all();
    handle.shutdown();
    drop(state);
    wait_until("collector saw the hub go away", || async {
        ends.load(std::sync::atomic::Ordering::SeqCst) >= 1
    })
    .await;
    for i in 0..300 {
        push(format!("during {i}"));
    }
    // Let a few reconnect attempts fail against the closed port.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(outbox.lock().unwrap().dropped(), 0);

    // Start it again on the same port with the same certificate.
    let listener = std::net::TcpListener::bind(addr).unwrap();
    let (_state2, handle2) = serve_hub_on(listener, &cfg_dir);
    for i in 0..20 {
        push(format!("after {i}"));
    }
    wait_lines(&hub, &e.host, "docker:app", 340).await;
    // Give any duplicate a chance to arrive before counting.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let stored: Vec<String> = wait_lines(&hub, &e.host, "docker:app", 340)
        .await
        .into_iter()
        .map(|l| l.text)
        .collect();
    let mut want: Vec<String> = (0..20).map(|i| format!("before {i}")).collect();
    want.extend((0..300).map(|i| format!("during {i}")));
    want.extend((0..20).map(|i| format!("after {i}")));
    let mut got = stored.clone();
    got.sort();
    want.sort();
    assert_eq!(got, want, "every line exactly once");
    assert_eq!(outbox.lock().unwrap().dropped(), 0);
    collector.abort();
    handle2.shutdown();
}

// ---------------------------------------------------------------------------
// Container updates

/// Sends `sources`, then a marker line, and returns the update events the
/// frame published as (updates, overflow).
async fn report(
    ws: &mut Ws,
    rx: &mut Receiver<LiveEvent>,
    sources: Vec<SourceInfo>,
) -> Vec<(Vec<String>, usize)> {
    send(ws, &CollectorMsg::Sources { sources }).await;
    send(
        ws,
        &CollectorMsg::Logs {
            lines: vec![line("docker:marker", "done")],
        },
    )
    .await;
    let mut events = Vec::new();
    tokio::time::timeout(WAIT, async {
        loop {
            match rx.recv().await.unwrap() {
                LiveEvent::ContainerUpdated {
                    updates, overflow, ..
                } => events.push((
                    updates
                        .iter()
                        .map(|u| format!("{} {} {}", u.name, u.old.id, u.new.id))
                        .collect(),
                    overflow,
                )),
                LiveEvent::Lines { .. } => return,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    events
}

fn container(name: &str, id: &str) -> SourceInfo {
    SourceInfo {
        image: Some(ImageInfo {
            reference: "nginx:latest".into(),
            id: id.into(),
            version: None,
        }),
        ..source(&format!("docker:{name}"))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_image_publishes_one_update_even_across_a_reconnect() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut rx = hub.state.live.subscribe();
    let web = |id: &str| container("web", id);
    let marker = source("docker:marker");

    let mut ws = raw_session(&hub, &e.token).await;
    let list = vec![web("sha256:a"), marker.clone()];
    assert!(report(&mut ws, &mut rx, list.clone()).await.is_empty());
    assert!(report(&mut ws, &mut rx, list).await.is_empty());
    // Removed, then recreated under the same name after a reconnect.
    assert!(
        report(&mut ws, &mut rx, vec![marker.clone()])
            .await
            .is_empty()
    );
    drop(ws);
    let mut ws = raw_session(&hub, &e.token).await;
    let list = vec![web("sha256:b\n\u{202e}"), marker];
    assert_eq!(
        report(&mut ws, &mut rx, list.clone()).await,
        [(vec!["web sha256:a sha256:b".to_string()], 0)]
    );
    assert!(report(&mut ws, &mut rx, list).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frame_makes_one_event_with_one_update_per_key() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut rx = hub.state.live.subscribe();
    let mut ws = raw_session(&hub, &e.token).await;
    let first = vec![
        container("web", "a"),
        container("db", "a"),
        source("docker:marker"),
    ];
    assert!(report(&mut ws, &mut rx, first).await.is_empty());

    // Duplicates: only the last of each key counts.
    let mut frame: Vec<_> = (0..500)
        .map(|i| container("web", &format!("x{i}")))
        .collect();
    frame.push(container("db", "b"));
    frame.push(container("web", "b"));
    frame.push(source("docker:marker"));
    assert_eq!(
        report(&mut ws, &mut rx, frame).await,
        [(vec!["db a b".to_string(), "web a b".to_string()], 0)]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn updates_per_host_are_limited() {
    let hub = start_hub().await;
    let e = hub.enrol().await;
    let mut rx = hub.state.live.subscribe();
    let mut ws = raw_session(&hub, &e.token).await;
    let frame = |id: &str| {
        let mut list: Vec<_> = (0..55).map(|i| container(&format!("c{i}"), id)).collect();
        list.push(source("docker:marker"));
        list
    };
    assert!(report(&mut ws, &mut rx, frame("a")).await.is_empty());
    let events = report(&mut ws, &mut rx, frame("b")).await;
    assert_eq!(events.len(), 1);
    assert_eq!((events[0].0.len(), events[0].1), (50, 5));
    assert_eq!(hub.store().pending_updates(None).unwrap().len(), 50);
}
