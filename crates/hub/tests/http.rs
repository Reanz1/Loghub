//! Integration tests for the assembled hub HTTP surface: dashboard and log
//! endpoints, appearance and strength settings, the browser live socket, the
//! embedded UI fallback and the security headers. WebSocket tests serve the
//! full router over real TLS on `127.0.0.1:0`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::{HeaderMap, Method, StatusCode, header};
use futures_util::{SinkExt, StreamExt};
use loghub_hub::crypto::tls::{self, ServerTls};
use loghub_hub::crypto::tokens;
use loghub_hub::state::AppState;
use loghub_hub::store::{
    self, CollectorId, GuestKind, HostId, Origin, ProxmoxGuest, SourceId, SqliteStore, Store,
};
use loghub_proto::{
    CollectorMsg, ContainerMetrics, HostMetrics, HubMsg, Level, LogLine, PROTOCOL_VERSION,
    SourceInfo,
};
use loghub_tls::{Fingerprint, Strength, pinned_client_config};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio_tungstenite::MaybeTlsStream;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

mod common;

use common::{
    Req, Resp, WAIT, Ws, hello, next_text, now_ms, seed_session, send_json, serve_tls_with,
    wait_until, ws_connect_pinned,
};

const SUFFIX: &str = " …[truncated]";

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

// ---------------------------------------------------------------------------
// Harness

struct Hub {
    state: AppState,
    app: Router,
    addr: SocketAddr,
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
    common::temp_dir("http")
}

async fn start_hub() -> Hub {
    let dir = temp_dir();
    let store = Arc::new(SqliteStore::open(dir.join("loghub.db")).unwrap());
    let cert = tls::load_or_create(&dir).unwrap();
    let mut state = AppState::for_tests(store);
    state.tls_fingerprint = cert.fingerprint;
    let server_tls = Arc::new(ServerTls::new(&cert, Strength::Auto).unwrap());
    state.server_tls = Some(server_tls.clone());

    let (cookie, csrf) = seed_session(&state);

    let app = loghub_hub::api::router(state.clone());
    let (addr, task) = serve_tls_with(app.clone(), server_tls.rustls_config());
    Hub {
        state,
        app,
        addr,
        pin: cert.fingerprint,
        dir,
        cookie,
        csrf,
        _server: task,
    }
}

impl Hub {
    async fn api(&self, method: Method, uri: &str, body: Option<Value>) -> Resp {
        self.api_with(method, uri, body, true).await
    }

    /// A request through the router (no TLS).
    async fn api_with(&self, method: Method, uri: &str, body: Option<Value>, authed: bool) -> Resp {
        self.api_auth(method, uri, body, authed, authed).await
    }

    /// A request through the router (no TLS), with the session cookie and
    /// the CSRF header each optional.
    async fn api_auth(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
        cookie: bool,
        csrf: bool,
    ) -> Resp {
        let mut req = Req::new(method, uri).host("192.0.2.10:8443").body(body);
        if cookie {
            req = req.cookie(&self.cookie);
        }
        if csrf {
            req = req.csrf(&self.csrf);
        }
        req.send(&self.app).await
    }

    fn store(&self) -> Arc<dyn Store> {
        self.state.store.clone()
    }

    /// A standalone host with an enrolled collector; returns its token.
    fn enrol(&self, name: &str) -> (HostId, CollectorId, String) {
        let host = self.store().create_standalone_host(name).unwrap();
        let (token, hash) = tokens::new_collector_token();
        let id = self.store().create_collector(&host, &hash).unwrap();
        (host, id, token)
    }
}

fn source(key: &str) -> SourceInfo {
    common::source(key, Some("web"))
}

fn line(source: &str, text: &str) -> LogLine {
    common::line(source, Level::Info, text)
}

fn host_metrics(ts_ms: i64, cpu: f32, mem: f32) -> HostMetrics {
    HostMetrics {
        ts_ms,
        cpu_pct: cpu,
        mem_pct: mem,
        mem_used_bytes: 1,
        mem_total_bytes: 2,
    }
}

fn container_metrics(source: &str, ts_ms: i64) -> ContainerMetrics {
    ContainerMetrics {
        source: source.to_string(),
        ts_ms,
        cpu_pct: 12.5,
        cpu_docker_pct: 50.0,
        mem_pct: 40.0,
        mem_used_bytes: 1,
        mem_limit_bytes: 2,
    }
}

fn host_json<'a>(dash: &'a Value, name: &str) -> &'a Value {
    dash["hosts"]
        .as_array()
        .expect("hosts array")
        .iter()
        .find(|h| h["name"] == name)
        .unwrap_or_else(|| panic!("host {name} in {dash}"))
}

fn assert_security_headers(h: &HeaderMap, what: &str) {
    let get = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    assert_eq!(get("content-security-policy"), CSP, "{what}");
    assert_eq!(get("x-content-type-options"), "nosniff", "{what}");
    assert_eq!(get("referrer-policy"), "no-referrer", "{what}");
    assert_eq!(get("x-frame-options"), "DENY", "{what}");
}

// WebSocket clients --------------------------------------------------------

async fn ws_connect(hub: &Hub, path: &str, headers: &[(&str, &str)]) -> Result<Ws, WsError> {
    ws_connect_pinned(&format!("wss://{}{path}", hub.addr), hub.pin, headers).await
}

/// Collector side: connects with `token`, says Hello, reads Welcome + Config.
async fn collector_session(hub: &Hub, token: &str) -> Ws {
    let auth = format!("Bearer {token}");
    let mut ws = ws_connect(hub, "/ingest/v1", &[("authorization", &auth)])
        .await
        .unwrap();
    send_collector(&mut ws, &hello(PROTOCOL_VERSION, "test")).await;
    for _ in 0..2 {
        let msg = next_text(&mut ws).await.expect("welcome/config");
        let msg: HubMsg = serde_json::from_str(&msg).unwrap();
        assert!(matches!(
            msg,
            HubMsg::Welcome { .. } | HubMsg::Config { .. }
        ));
    }
    ws
}

async fn send_collector(ws: &mut Ws, m: &CollectorMsg) {
    send_json(ws, m).await;
}

/// Browser side: `/api/v1/live` with the session cookie and a same-origin
/// `Origin` header.
async fn live_connect(hub: &Hub) -> Ws {
    let origin = format!("https://{}", hub.addr);
    ws_connect(
        hub,
        "/api/v1/live",
        &[("cookie", &hub.cookie), ("origin", &origin)],
    )
    .await
    .unwrap()
}

async fn subscribe(ws: &mut Ws, ids: &[SourceId]) {
    let ids: Vec<i64> = ids.iter().map(|s| s.0).collect();
    ws.send(Message::text(json!({ "subscribe": ids }).to_string()))
        .await
        .unwrap();
}

/// Waits until the collector's source `key` is stored; returns its id.
async fn wait_source(hub: &Hub, host: &HostId, key: &str) -> SourceId {
    let start = Instant::now();
    while start.elapsed() < WAIT {
        let (st, h) = (hub.store(), host.clone());
        let rows = store::blocking(st, move |s| s.list_sources(&h))
            .await
            .unwrap();
        if let Some(r) = rows.into_iter().find(|r| r.info.key == key) {
            return r.id;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for source {key}");
}

fn http_status(e: &WsError) -> Option<(StatusCode, HeaderMap)> {
    match e {
        WsError::Http(res) => {
            let mut h = HeaderMap::new();
            for (k, v) in res.headers() {
                h.append(k.clone(), v.clone());
            }
            Some((StatusCode::from_u16(res.status().as_u16()).unwrap(), h))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Dashboard

#[tokio::test(flavor = "multi_thread")]
async fn dashboard_shape() {
    let hub = start_hub().await;
    let st = hub.store();
    let (host, collector, _) = hub.enrol("docker-main");
    let ids = st.upsert_sources(&host, &[source("docker:api")]).unwrap();
    let sid = ids[0].1;
    let now = now_ms();
    st.record_metrics(
        &host,
        Origin::Collector,
        &host_metrics(now, 10.0, 20.0),
        &[(sid, container_metrics("docker:api", now))],
    )
    .unwrap();
    st.upsert_proxmox_guests(&[ProxmoxGuest {
        node: "pve1".into(),
        vmid: 101,
        kind: GuestKind::Qemu,
        name: "vm-a".into(),
        status: "running".into(),
        cpu_pct: Some(5.0),
        mem_pct: Some(6.0),
    }])
    .unwrap();

    let r = hub.api(Method::GET, "/api/v1/dashboard", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.headers.get(header::CACHE_CONTROL).unwrap(),
        "no-store",
        "dashboard is not cached"
    );

    let h = host_json(&r.json, "docker-main");
    assert_eq!(h["id"], host.0);
    assert_eq!(h["kind"], "standalone");
    assert_eq!(h["node"], Value::Null);
    assert_eq!(h["vmid"], Value::Null);
    // A standalone host has no inventory status: running-ness comes from
    // its collector.
    assert_eq!(h["status"], Value::Null);
    assert_eq!(h["color_tag"], Value::Null);
    assert_eq!(h["metrics"]["cpu_pct"], 10.0);
    assert_eq!(h["metrics"]["mem_pct"], 20.0);
    assert_eq!(h["metrics"]["origin"], "collector");
    assert_eq!(h["metrics"]["ts_ms"], now);
    assert_eq!(h["metrics"]["stale"], false);
    assert_eq!(
        h["collector"],
        json!({"id": collector.0, "online": false, "version": null, "cipher": null})
    );
    let s = &h["sources"][0];
    assert_eq!(s["id"], sid.0);
    assert_eq!(s["key"], "docker:api");
    assert_eq!(s["name"], "api");
    assert_eq!(s["kind"], "container");
    assert_eq!(s["stack"], "web");
    assert_eq!(s["logs_available"], true);
    assert_eq!(s["unavailable_reason"], Value::Null);
    assert_eq!(s["state"], "running");
    assert_eq!(
        s["metrics"],
        json!({"cpu_pct": 12.5, "cpu_docker_pct": 50.0, "mem_pct": 40.0, "ts_ms": now, "stale": false})
    );

    let vm = host_json(&r.json, "vm-a");
    assert_eq!(vm["kind"], "qemu");
    assert_eq!(vm["node"], "pve1");
    assert_eq!(vm["vmid"], 101);
    assert_eq!(vm["status"], "running");
    assert_eq!(vm["collector"], Value::Null);
    assert_eq!(vm["metrics"], Value::Null);
    assert_eq!(vm["sources"], json!([]));

    // Session required.
    let r = hub
        .api_with(Method::GET, "/api/v1/dashboard", None, false)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn collector_metrics_preferred_when_fresh() {
    let hub = start_hub().await;
    let st = hub.store();
    let (host, _, _) = hub.enrol("docker-main");
    let now = now_ms();
    st.record_metrics(&host, Origin::Proxmox, &host_metrics(now, 70.0, 80.0), &[])
        .unwrap();
    st.record_metrics(
        &host,
        Origin::Collector,
        &host_metrics(now - 5_000, 10.0, 20.0),
        &[],
    )
    .unwrap();
    let r = hub.api(Method::GET, "/api/v1/dashboard", None).await;
    let m = &host_json(&r.json, "docker-main")["metrics"];
    assert_eq!(m["origin"], "collector", "{m}");
    assert_eq!(m["cpu_pct"], 10.0);
    assert_eq!(m["mem_pct"], 20.0);
    assert_eq!(m["ts_ms"], now - 5_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn proxmox_metrics_when_collector_stale() {
    let hub = start_hub().await;
    let st = hub.store();
    let (host, _, _) = hub.enrol("docker-main");
    let (lonely, _, _) = hub.enrol("lonely");
    let now = now_ms();
    st.record_metrics(&host, Origin::Proxmox, &host_metrics(now, 70.0, 80.0), &[])
        .unwrap();
    st.record_metrics(
        &host,
        Origin::Collector,
        &host_metrics(now - 60_000, 10.0, 20.0),
        &[],
    )
    .unwrap();
    // Stale collector sample and no Proxmox one: the stale sample is shown.
    st.record_metrics(
        &lonely,
        Origin::Collector,
        &host_metrics(now - 60_000, 1.0, 2.0),
        &[],
    )
    .unwrap();
    let r = hub.api(Method::GET, "/api/v1/dashboard", None).await;
    let m = &host_json(&r.json, "docker-main")["metrics"];
    assert_eq!(m["origin"], "proxmox", "{m}");
    assert_eq!(m["cpu_pct"], 70.0);
    assert_eq!(m["mem_pct"], 80.0);
    let m = &host_json(&r.json, "lonely")["metrics"];
    assert_eq!(m["origin"], "collector", "{m}");
    assert_eq!(m["cpu_pct"], 1.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_older_than_30_s_are_flagged_stale() {
    let hub = start_hub().await;
    let st = hub.store();
    let (host, _, _) = hub.enrol("docker-main");
    let ids = st
        .upsert_sources(&host, &[source("docker:old"), source("docker:new")])
        .unwrap();
    let now = now_ms();
    st.record_metrics(
        &host,
        Origin::Collector,
        &host_metrics(now - 31_000, 1.0, 2.0),
        &[
            (ids[0].1, container_metrics("docker:old", now - 31_000)),
            (ids[1].1, container_metrics("docker:new", now - 1_000)),
        ],
    )
    .unwrap();
    let r = hub.api(Method::GET, "/api/v1/dashboard", None).await;
    let h = host_json(&r.json, "docker-main");
    // Values are kept, only flagged.
    assert_eq!(h["metrics"]["stale"], true, "{h}");
    assert_eq!(h["metrics"]["cpu_pct"], 1.0);
    let old = &h["sources"][0]["metrics"];
    assert_eq!(old["stale"], true, "{old}");
    assert_eq!(old["cpu_pct"], 12.5);
    assert_eq!(h["sources"][1]["metrics"]["stale"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn collector_metrics_freshness_uses_hub_receive_time() {
    let hub = start_hub().await;
    let (host, _, token) = hub.enrol("docker-main");
    let mut ws = collector_session(&hub, &token).await;
    send_collector(
        &mut ws,
        &CollectorMsg::Sources {
            sources: vec![source("docker:api")],
        },
    )
    .await;
    wait_source(&hub, &host, "docker:api").await;
    // The guest clock is an hour behind.
    let guest = now_ms() - 3_600_000;
    let before = now_ms();
    send_collector(
        &mut ws,
        &CollectorMsg::Metrics {
            host: host_metrics(guest, 10.0, 20.0),
            containers: vec![container_metrics("docker:api", guest)],
        },
    )
    .await;
    wait_until("metrics stored", || async {
        let dash = hub.api(Method::GET, "/api/v1/dashboard", None).await.json;
        !host_json(&dash, "docker-main")["sources"][0]["metrics"].is_null()
    })
    .await;
    let dash = hub.api(Method::GET, "/api/v1/dashboard", None).await.json;
    let h = host_json(&dash, "docker-main");
    assert_eq!(h["metrics"]["origin"], "collector", "{h}");
    assert_eq!(h["metrics"]["stale"], false, "{h}");
    assert!(h["metrics"]["ts_ms"].as_i64().unwrap() >= before, "{h}");
    let m = &h["sources"][0]["metrics"];
    assert_eq!(m["stale"], false, "{m}");
    assert!(m["ts_ms"].as_i64().unwrap() >= before, "{m}");
}

// ---------------------------------------------------------------------------
// Logs

fn insert_n(st: &Arc<dyn Store>, sid: SourceId, n: usize) -> Vec<i64> {
    let rows: Vec<(SourceId, LogLine)> = (0..n)
        .map(|i| (sid, line("docker:api", &format!("line {i}"))))
        .collect();
    st.insert_lines(&rows).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_pagination() {
    let hub = start_hub().await;
    let st = hub.store();
    let (host, _, _) = hub.enrol("docker-main");
    let sid = st.upsert_sources(&host, &[source("docker:api")]).unwrap()[0].1;
    let ids = insert_n(&st, sid, 250);

    let r = hub
        .api(
            Method::GET,
            &format!("/api/v1/sources/{}/logs", sid.0),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    let lines = r.json["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 200);
    assert_eq!(lines[0]["id"], ids[50]);
    assert_eq!(lines[199]["id"], ids[249]);
    assert_eq!(lines[199]["text"], "line 249");
    assert_eq!(lines[0]["level"], "info");
    assert_eq!(lines[0]["stream"], "stdout");
    assert_eq!(lines[0]["ts_ms"], 1_700_000_000_000i64);
    assert_eq!(
        lines[0].as_object().unwrap().len(),
        5,
        "only id, ts_ms, level, stream, text: {}",
        lines[0]
    );

    let r = hub
        .api(
            Method::GET,
            &format!("/api/v1/sources/{}/logs?before={}&limit=30", sid.0, ids[50]),
            None,
        )
        .await;
    let lines = r.json["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 30);
    assert_eq!(lines[0]["id"], ids[20]);
    assert_eq!(lines[29]["id"], ids[49]);

    let r = hub
        .api(
            Method::GET,
            &format!("/api/v1/sources/{}/logs?before={}", sid.0, ids[0]),
            None,
        )
        .await;
    assert_eq!(r.json["lines"], json!([]));

    let r = hub
        .api_with(
            Method::GET,
            &format!("/api/v1/sources/{}/logs", sid.0),
            None,
            false,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_limit_capped_at_1000() {
    let hub = start_hub().await;
    let st = hub.store();
    let (host, _, _) = hub.enrol("docker-main");
    let sid = st.upsert_sources(&host, &[source("docker:api")]).unwrap()[0].1;
    insert_n(&st, sid, 1200);
    let uri = |q: &str| format!("/api/v1/sources/{}/logs?{q}", sid.0);

    let r = hub.api(Method::GET, &uri("limit=5000"), None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["lines"].as_array().unwrap().len(), 1000);
    let r = hub.api(Method::GET, &uri("limit=1000"), None).await;
    assert_eq!(r.json["lines"].as_array().unwrap().len(), 1000);
    let r = hub.api(Method::GET, &uri("limit=0"), None).await;
    assert_eq!(r.json["lines"].as_array().unwrap().len(), 1);
    let r = hub.api(Method::GET, &uri("limit=abc"), None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json, json!({"error": "bad_request"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_unknown_source_404() {
    let hub = start_hub().await;
    for uri in [
        "/api/v1/sources/999999/logs",
        "/api/v1/sources/999999/logs?limit=10",
        "/api/v1/sources/abc/logs",
    ] {
        let r = hub.api(Method::GET, uri, None).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(r.json, json!({"error": "not_found"}), "{uri}");
    }
    // A known source without lines is an empty list, not a 404.
    let (host, _, _) = hub.enrol("docker-main");
    let sid = hub
        .store()
        .upsert_sources(&host, &[source("docker:quiet")])
        .unwrap()[0]
        .1;
    let r = hub
        .api(
            Method::GET,
            &format!("/api/v1/sources/{}/logs", sid.0),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json, json!({"lines": []}));
}

// ---------------------------------------------------------------------------
// Settings

#[tokio::test(flavor = "multi_thread")]
async fn appearance_default_and_validation() {
    let hub = start_hub().await;
    let r = hub
        .api(Method::GET, "/api/v1/settings/appearance", None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.json,
        json!({
            "style": "papercraft", "reduce_motion": false,
            "hide_stopped": true, "trays_closed": true,
        })
    );

    let minimal = json!({
        "style": "minimal", "reduce_motion": true,
        "hide_stopped": true, "trays_closed": true,
    });
    let r = hub
        .api(
            Method::PUT,
            "/api/v1/settings/appearance",
            Some(minimal.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json, minimal);
    let r = hub
        .api(Method::GET, "/api/v1/settings/appearance", None)
        .await;
    assert_eq!(r.json, minimal);

    let r = hub
        .api(
            Method::PUT,
            "/api/v1/settings/appearance",
            Some(json!({
                "style": "neon", "reduce_motion": false,
                "hide_stopped": true, "trays_closed": true,
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "bad_request"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn appearance_old_stored_value_reads_back_with_board_options_on() {
    let hub = start_hub().await;
    // Written by a hub that only knew style and reduce_motion.
    hub.store()
        .set_setting(
            "appearance",
            &json!({"style": "minimal", "reduce_motion": true}),
        )
        .unwrap();
    let r = hub
        .api(Method::GET, "/api/v1/settings/appearance", None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        r.json,
        json!({
            "style": "minimal", "reduce_motion": true,
            "hide_stopped": true, "trays_closed": true,
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn appearance_board_options_round_trip_off() {
    let hub = start_hub().await;
    let body = json!({
        "style": "papercraft", "reduce_motion": false,
        "hide_stopped": false, "trays_closed": false,
    });
    let r = hub
        .api(
            Method::PUT,
            "/api/v1/settings/appearance",
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json, body);
    let r = hub
        .api(Method::GET, "/api/v1/settings/appearance", None)
        .await;
    assert_eq!(r.json, body);
}

#[tokio::test(flavor = "multi_thread")]
async fn strength_change_kicks_collectors() {
    let hub = start_hub().await;
    let r = hub
        .api(Method::GET, "/api/v1/settings/security/strength", None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json, json!({"strength": "auto"}));

    let (_, id, token) = hub.enrol("docker-main");
    let mut ws = collector_session(&hub, &token).await;
    send_collector(&mut ws, &CollectorMsg::Sources { sources: vec![] }).await;
    wait_until("collector online", || async {
        hub.state.registry.online(&id)
    })
    .await;

    let r = hub
        .api(
            Method::PUT,
            "/api/v1/settings/security/strength",
            Some(json!({"strength": "aes128"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json, json!({"strength": "aes128"}));

    // The old connection is closed by the hub.
    let closed = tokio::time::timeout(WAIT, async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "collector not kicked");

    // A new connection negotiates the forced suite.
    let ws = collector_session(&hub, &token).await;
    let MaybeTlsStream::Rustls(tls) = ws.get_ref() else {
        panic!("not a rustls stream");
    };
    let suite = tls.get_ref().1.negotiated_cipher_suite().unwrap().suite();
    assert_eq!(suite, rustls::CipherSuite::TLS13_AES_128_GCM_SHA256);

    let r = hub
        .api(Method::GET, "/api/v1/settings/security/strength", None)
        .await;
    assert_eq!(r.json, json!({"strength": "aes128"}));
    let r = hub
        .api(
            Method::PUT,
            "/api/v1/settings/security/strength",
            Some(json!({"strength": "des"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "bad_request"}));
    // A session is required.
    let r = hub
        .api_with(
            Method::PUT,
            "/api/v1/settings/security/strength",
            Some(json!({"strength": "auto"})),
            false,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_puts_require_csrf() {
    let hub = start_hub().await;
    let cases = [
        (
            "/api/v1/settings/appearance",
            json!({"style": "minimal", "reduce_motion": true}),
        ),
        (
            "/api/v1/settings/security/strength",
            json!({"strength": "aes128"}),
        ),
    ];
    for (uri, body) in cases {
        // Valid session cookie, no X-CSRF-Token.
        let r = hub
            .api_auth(Method::PUT, uri, Some(body), true, false)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}");
        assert_eq!(r.json, json!({"error": "csrf"}), "{uri}");
    }
    // Nothing changed.
    let r = hub
        .api(Method::GET, "/api/v1/settings/appearance", None)
        .await;
    assert_eq!(
        r.json,
        json!({
            "style": "papercraft", "reduce_motion": false,
            "hide_stopped": true, "trays_closed": true,
        })
    );
    let r = hub
        .api(Method::GET, "/api/v1/settings/security/strength", None)
        .await;
    assert_eq!(r.json, json!({"strength": "auto"}));
    assert!(hub.store().get_setting("tls_strength").unwrap().is_none());
}

// ---------------------------------------------------------------------------
// Live socket

#[tokio::test(flavor = "multi_thread")]
async fn live_rate_limit() {
    let hub = start_hub().await;
    let (host, _, token) = hub.enrol("docker-main");
    let mut col = collector_session(&hub, &token).await;
    send_collector(
        &mut col,
        &CollectorMsg::Sources {
            sources: vec![source("docker:chatty")],
        },
    )
    .await;
    let sid = wait_source(&hub, &host, "docker:chatty").await;

    let mut live = live_connect(&hub).await;
    subscribe(&mut live, &[sid]).await;

    // Probe until the subscription is active, then let the bucket refill.
    let probe = async {
        loop {
            send_collector(
                &mut col,
                &CollectorMsg::Logs {
                    lines: vec![line("docker:chatty", "probe")],
                },
            )
            .await;
            match tokio::time::timeout(Duration::from_millis(200), live.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["type"] == "lines" && !v["lines"].as_array().unwrap().is_empty() {
                        return;
                    }
                }
                Ok(Some(Ok(_))) | Err(_) => {}
                Ok(other) => panic!("live socket ended: {other:?}"),
            }
        }
    };
    tokio::time::timeout(WAIT, probe).await.expect("probe seen");
    // Drain stray probe messages and let the bucket refill.
    let _ = tokio::time::timeout(Duration::from_millis(1500), async {
        while live.next().await.is_some() {}
    })
    .await;

    let burst: Vec<LogLine> = (0..100)
        .map(|i| line("docker:chatty", &format!("burst {i}")))
        .collect();
    send_collector(&mut col, &CollectorMsg::Logs { lines: burst }).await;

    let mut delivered = 0usize;
    let mut skipped = 0u64;
    let deadline = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(Some(Ok(msg))) = tokio::time::timeout(left, live.next()).await else {
            continue;
        };
        let Message::Text(t) = msg else { continue };
        let v: Value = serde_json::from_str(&t).unwrap();
        if v["type"] != "lines" {
            continue;
        }
        assert_eq!(v["source"], sid.0);
        let lines = v["lines"].as_array().unwrap();
        for l in lines {
            assert!(l["text"].as_str().unwrap().starts_with("burst "), "{l}");
            assert!(l["id"].is_i64() && l["level"] == "info", "{l}");
        }
        delivered += lines.len();
        skipped += v["skipped"].as_u64().unwrap();
    }
    assert!(delivered > 0, "nothing delivered");
    assert!(delivered <= 20, "{delivered} lines delivered");
    assert_eq!(delivered as u64 + skipped, 100, "skipped = {skipped}");

    // Everything is stored regardless.
    let st = hub.store();
    let stored = store::blocking(st, move |s| s.logs_before(sid, None, 1000))
        .await
        .unwrap();
    assert_eq!(
        stored
            .iter()
            .filter(|l| l.text.starts_with("burst "))
            .count(),
        100
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn live_origin_mismatch_403() {
    let hub = start_hub().await;
    for origin in [Some("https://evil.example"), None] {
        let mut h = vec![("cookie", hub.cookie.as_str())];
        if let Some(o) = origin {
            h.push(("origin", o));
        }
        let err = ws_connect(&hub, "/api/v1/live", &h)
            .await
            .expect_err("upgrade must be refused");
        let (status, headers) = http_status(&err).unwrap_or_else(|| panic!("{err}"));
        assert_eq!(status, StatusCode::FORBIDDEN, "origin {origin:?}");
        assert_security_headers(&headers, "live 403");
    }
    // Same host, other port: still cross-origin.
    let other = format!("https://127.0.0.1:{}", hub.addr.port().wrapping_add(1));
    let err = ws_connect(
        &hub,
        "/api/v1/live",
        &[("cookie", &hub.cookie), ("origin", &other)],
    )
    .await
    .expect_err("other port refused");
    assert_eq!(http_status(&err).unwrap().0, StatusCode::FORBIDDEN);
    // Same origin works.
    let _ok = live_connect(&hub).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn live_requires_session() {
    let hub = start_hub().await;
    let origin = format!("https://{}", hub.addr);
    for cookie in [None, Some("lh_session=bogus")] {
        let mut h = vec![("origin", origin.as_str())];
        if let Some(c) = cookie {
            h.push(("cookie", c));
        }
        let err = ws_connect(&hub, "/api/v1/live", &h)
            .await
            .expect_err("upgrade must be refused");
        let (status, headers) = http_status(&err).unwrap_or_else(|| panic!("{err}"));
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_security_headers(&headers, "live 401");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn live_metrics_and_inventory_forwarded() {
    let hub = start_hub().await;
    let (host, _, token) = hub.enrol("docker-main");
    let mut col = collector_session(&hub, &token).await;
    send_collector(
        &mut col,
        &CollectorMsg::Sources {
            sources: vec![source("docker:api")],
        },
    )
    .await;
    let sid = wait_source(&hub, &host, "docker:api").await;
    let mut live = live_connect(&hub).await;
    subscribe(&mut live, &[sid]).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let now = now_ms();
    send_collector(
        &mut col,
        &CollectorMsg::Metrics {
            host: host_metrics(now, 33.0, 44.0),
            containers: vec![container_metrics("docker:api", now)],
        },
    )
    .await;
    send_collector(
        &mut col,
        &CollectorMsg::Sources {
            sources: vec![source("docker:api"), source("docker:db")],
        },
    )
    .await;
    let (mut metrics, mut inventory) = (None, false);
    let deadline = Instant::now() + WAIT;
    while (metrics.is_none() || !inventory) && Instant::now() < deadline {
        let t = next_text(&mut live).await.expect("live open");
        let v: Value = serde_json::from_str(&t).unwrap();
        match v["type"].as_str() {
            Some("metrics") => metrics = Some(v),
            Some("inventory_changed") => inventory = true,
            _ => {}
        }
    }
    let m = metrics.expect("metrics message");
    assert_eq!(m["hosts"][&host.0]["cpu_pct"], 33.0, "{m}");
    assert_eq!(m["hosts"][&host.0]["mem_pct"], 44.0);
    let s = &m["sources"][sid.0.to_string()];
    assert_eq!(s["cpu_pct"], 12.5, "{m}");
    assert_eq!(s["cpu_docker_pct"], 50.0);
    assert_eq!(s["mem_pct"], 40.0);
    assert!(inventory);
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_live_client_does_not_block_ingest() {
    let hub = start_hub().await;
    let (host, _, token) = hub.enrol("docker-main");
    let mut col = collector_session(&hub, &token).await;
    let keys: Vec<String> = (0..10).map(|i| format!("docker:s{i}")).collect();
    send_collector(
        &mut col,
        &CollectorMsg::Sources {
            sources: keys.iter().map(|k| source(k)).collect(),
        },
    )
    .await;
    let mut ids = Vec::new();
    for k in &keys {
        ids.push(wait_source(&hub, &host, k).await);
    }
    // Several browsers that subscribe and then never read.
    let mut lives = Vec::new();
    for _ in 0..3 {
        let mut live = live_connect(&hub).await;
        subscribe(&mut live, &ids).await;
        lives.push(live);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;

    let text = "y".repeat(2000);
    let start = Instant::now();
    for batch in 0..10 {
        let lines: Vec<LogLine> = (0..1000)
            .map(|i| line(&keys[(batch + i) % keys.len()], &text))
            .collect();
        send_collector(&mut col, &CollectorMsg::Logs { lines }).await;
    }
    let st = hub.store();
    loop {
        let ids = ids.clone();
        let total = store::blocking(st.clone(), move |s| {
            ids.iter()
                .map(|&sid| s.logs_before(sid, None, 10_000).unwrap().len())
                .sum::<usize>()
        })
        .await;
        if total == 10_000 {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "only {total} of 10000 lines stored after 2 s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(lives);
}

// ---------------------------------------------------------------------------
// Ingest edge case

#[tokio::test(flavor = "multi_thread")]
async fn huge_line_stored_truncated() {
    let hub = start_hub().await;
    let (host, _, token) = hub.enrol("docker-main");
    let mut col = collector_session(&hub, &token).await;
    send_collector(
        &mut col,
        &CollectorMsg::Sources {
            sources: vec![source("docker:big")],
        },
    )
    .await;
    let sid = wait_source(&hub, &host, "docker:big").await;
    // 1 MB of JSON-looking text.
    let mut big = String::from("{\"payload\":\"");
    while big.len() < 1_000_000 {
        big.push_str("abcdefghij");
    }
    big.push_str("\"}");
    send_collector(
        &mut col,
        &CollectorMsg::Logs {
            lines: vec![line("docker:big", &big)],
        },
    )
    .await;
    let st = hub.store();
    let start = Instant::now();
    let stored = loop {
        let rows = store::blocking(st.clone(), move |s| s.logs_before(sid, None, 10))
            .await
            .unwrap();
        if !rows.is_empty() {
            break rows;
        }
        assert!(start.elapsed() < WAIT, "huge line not stored");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let text = &stored[0].text;
    assert!(text.len() <= 16384 + SUFFIX.len(), "{}", text.len());
    assert!(text.ends_with(SUFFIX));
    assert!(big.starts_with(text.trim_end_matches(SUFFIX)));

    // The log API returns it the same way.
    let r = hub
        .api(
            Method::GET,
            &format!("/api/v1/sources/{}/logs", sid.0),
            None,
        )
        .await;
    assert_eq!(r.json["lines"][0]["text"].as_str().unwrap(), text);
}

// ---------------------------------------------------------------------------
// UI and headers

#[tokio::test(flavor = "multi_thread")]
async fn spa_fallback_and_api_404_json() {
    let hub = start_hub().await;
    for authed in [true, false] {
        let r = hub
            .api_with(Method::GET, "/api/v1/nope", None, authed)
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
        assert_eq!(r.json, json!({"error": "not_found"}));
    }
    let r = hub.api(Method::POST, "/api/nope", Some(json!({}))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json, json!({"error": "not_found"}));

    for path in ["/", "/hosts/abc", "/settings/appearance"] {
        let r = hub.api_with(Method::GET, path, None, false).await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        let ct = r
            .headers
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap();
        if r.text.contains("Loghub UI not built") {
            assert!(ct.starts_with("text/plain"), "{ct}");
            assert!(r.text.contains("cd web && npm ci && npm run build"));
        } else {
            assert!(ct.starts_with("text/html"), "{path}: {ct}");
            assert_eq!(r.headers.get(header::CACHE_CONTROL).unwrap(), "no-cache");
        }
    }
    // Path traversal is never served from disk.
    let r = hub
        .api_with(Method::GET, "/../../Cargo.toml", None, false)
        .await;
    assert!(!r.text.contains("[workspace]"));
    // A missing hashed asset is a 404, never index.html.
    let r = hub
        .api_with(Method::GET, "/assets/missing-0000.js", None, false)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn security_headers_present() {
    let hub = start_hub().await;
    let cases = [
        (Method::GET, "/api/v1/auth/state", false, StatusCode::OK),
        (
            Method::GET,
            "/api/v1/dashboard",
            false,
            StatusCode::UNAUTHORIZED,
        ),
        (Method::GET, "/api/v1/dashboard", true, StatusCode::OK),
        (Method::GET, "/api/v1/nope", false, StatusCode::NOT_FOUND),
        (Method::GET, "/", false, StatusCode::OK),
        (Method::GET, "/ingest/v1", false, StatusCode::UNAUTHORIZED),
    ];
    for (method, path, authed, want) in cases {
        let r = hub.api_with(method, path, None, authed).await;
        assert_eq!(r.status, want, "{path}");
        assert_security_headers(&r.headers, path);
    }
    // Over real TLS as well, with the documented auth state body.
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured((*pinned_client_config(hub.pin)).clone())
        .build()
        .unwrap();
    let res = client
        .get(format!("https://{}/api/v1/auth/state", hub.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    assert_security_headers(&res.headers().clone(), "tls auth state");
    let v: Value = res.json().await.unwrap();
    assert_eq!(v["setup_required"], true);
}

// ---------------------------------------------------------------------------
// Binary

#[test]
fn binary_refuses_to_start_without_secret_key_when_credentials_stored() {
    let dir = temp_dir();
    {
        let st = SqliteStore::open(dir.join("loghub.db")).unwrap();
        st.set_setting("proxmox", &json!({"base_url": "https://192.0.2.5:8006/"}))
            .unwrap();
    }
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_loghub-hub"))
        .args(["--listen", "127.0.0.1:0", "--data-dir"])
        .arg(&dir)
        .env_remove("LOGHUB_SECRET_KEY")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("secret.key"), "{stderr}");
    assert!(!dir.join("secret.key").exists(), "a new key was created");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn binary_refuses_to_start_without_secret_key_when_a_token_is_sealed() {
    let dir = temp_dir();
    {
        let st = SqliteStore::open(dir.join("loghub.db")).unwrap();
        // Does not parse as settings; the sealed token still counts.
        let value = json!({"token_sealed": "c2VhbGVk", "quiet_secs": "soon"});
        st.set_setting("notifications", &value).unwrap();
    }
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_loghub-hub"))
        .args(["--listen", "127.0.0.1:0", "--data-dir"])
        .arg(&dir)
        .env_remove("LOGHUB_SECRET_KEY")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("notification token"), "{stderr}");
    assert!(!dir.join("secret.key").exists(), "a new key was created");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn binary_usage_errors_exit_2() {
    let bin = env!("CARGO_BIN_EXE_loghub-hub");
    let out = std::process::Command::new(bin)
        .arg("--bogus")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = std::process::Command::new(bin)
        .args(["--public-url", "http://insecure.example"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = std::process::Command::new(bin)
        .arg("--help")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8_lossy(&out.stdout);
    for flag in ["--listen", "--data-dir", "--public-url"] {
        assert!(help.contains(flag), "{help}");
    }
}

#[test]
fn binary_creates_private_files_and_stops_on_sigint() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir();
    let data = dir.join("data");
    /// Kills the hub if the test fails before the clean stop.
    struct Guard(Option<std::process::Child>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(c) = self.0.as_mut() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_loghub-hub"))
        .args(["--listen", "127.0.0.1:0", "--data-dir"])
        .arg(&data)
        .env_remove("LOGHUB_SECRET_KEY")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut guard = Guard(Some(child));
    let mut seen = String::new();
    let start = Instant::now();
    while !seen.contains("loghub: setup code: ") {
        assert!(start.elapsed() < WAIT, "hub did not start: {seen}");
        let mut l = String::new();
        if stderr.read_line(&mut l).unwrap() == 0 {
            panic!("hub exited early: {seen}");
        }
        seen.push_str(&l);
    }
    assert!(seen.contains("loghub: tls fingerprint: sha256:"), "{seen}");

    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&data), 0o700);
    for f in ["loghub.db", "loghub.db-wal", "loghub.db-shm", "secret.key"] {
        let p = data.join(f);
        if p.exists() {
            assert_eq!(mode(&p), 0o600, "{f}");
        } else {
            assert_ne!(f, "loghub.db", "database missing");
        }
    }

    // SIGINT: graceful stop, exit 0.
    let mut child = guard.0.take().unwrap();
    let pid = i32::try_from(child.id()).unwrap();
    // SAFETY: plain kill(2) on our own, still running child.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}
