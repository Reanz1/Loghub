//! Proxmox client, poller and settings API. A TLS stand-in plays the Proxmox
//! API; the hub router is driven in-process with an admin session.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use loghub_hub::crypto::tls;
use loghub_hub::ingest::LiveEvent;
use loghub_hub::proxmox::client::{ProxmoxClient, ProxmoxError, parse_resources};
use loghub_hub::proxmox::poller;
use loghub_hub::state::AppState;
use loghub_hub::store::{GuestKind, Origin, SqliteStore};
use loghub_tls::Fingerprint;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tower::ServiceExt;
use url::Url;

mod common;

use common::{Req, Resp, seed_session, serve_tls};

const FIXTURE: &str = include_str!("fixtures/proxmox/cluster_resources.json");
const TOKEN_ID: &str = "loghub@pve!hub";
const SECRET: &str = "00000000-0000-0000-0000-000000000000";
const AUTH: &str = "PVEAPIToken=loghub@pve!hub=00000000-0000-0000-0000-000000000000";
const WAIT: Duration = common::WAIT;

fn temp_dir() -> PathBuf {
    common::temp_dir("proxmox")
}

// ---------------------------------------------------------------------------
// Stand-in Proxmox server

#[derive(Clone)]
struct PveState {
    body: Arc<Mutex<String>>,
    status: Arc<Mutex<u16>>,
    hits: Arc<AtomicUsize>,
    /// Milliseconds the resources endpoint waits before answering.
    delay_ms: Arc<AtomicU64>,
}

async fn resources(
    State(s): State<PveState>,
    headers: HeaderMap,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    s.hits.fetch_add(1, Ordering::SeqCst);
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if auth != Some(AUTH) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if q.get("type").map(String::as_str) != Some("vm") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let delay = s.delay_ms.load(Ordering::SeqCst);
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    let code = *s.status.lock().unwrap();
    if code != 200 {
        return StatusCode::from_u16(code).unwrap().into_response();
    }
    (
        [(header::CONTENT_TYPE, "application/json")],
        s.body.lock().unwrap().clone(),
    )
        .into_response()
}

struct Pve {
    url: Url,
    pin: Fingerprint,
    st: PveState,
    dir: PathBuf,
    task: JoinHandle<()>,
}

impl Drop for Pve {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn start_pve() -> Pve {
    let dir = temp_dir();
    let cert = tls::load_or_create(&dir).unwrap();
    let st = PveState {
        body: Arc::new(Mutex::new(FIXTURE.to_string())),
        status: Arc::new(Mutex::new(200)),
        hits: Arc::new(AtomicUsize::new(0)),
        delay_ms: Arc::new(AtomicU64::new(0)),
    };
    let app = Router::new()
        .route("/api2/json/cluster/resources", get(resources))
        .with_state(st.clone());
    let (addr, task) = serve_tls(app, &cert);
    Pve {
        url: Url::parse(&format!("https://{addr}/")).unwrap(),
        pin: cert.fingerprint,
        st,
        dir,
        task,
    }
}

fn client(pve: &Pve, secret: &str, pin: Option<Fingerprint>) -> ProxmoxClient {
    ProxmoxClient::new(
        pve.url.clone(),
        TOKEN_ID.to_string(),
        secret.to_string(),
        pin,
    )
}

// ---------------------------------------------------------------------------
// Hub harness

struct Hub {
    state: AppState,
    app: Router,
    cookie: String,
    csrf: String,
    dir: PathBuf,
}

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn start_hub() -> Hub {
    let dir = temp_dir();
    let store = Arc::new(SqliteStore::open(dir.join("loghub.db")).unwrap());
    let state = AppState::for_tests(store);
    let (cookie, csrf) = seed_session(&state);
    Hub {
        app: loghub_hub::api::router(state.clone()),
        state,
        cookie,
        csrf,
        dir,
    }
}

impl Hub {
    async fn call(&self, method: Method, uri: &str, body: Option<Value>, csrf: bool) -> Resp {
        let mut req = Req::new(method, uri).body(body).cookie(&self.cookie);
        if csrf {
            req = req.csrf(&self.csrf);
        }
        req.send(&self.app).await
    }

    async fn api(&self, method: Method, uri: &str, body: Option<Value>) -> Resp {
        self.call(method, uri, body, true).await
    }

    async fn put(&self, body: Value) -> Resp {
        self.api(Method::PUT, "/api/v1/settings/proxmox", Some(body))
            .await
    }

    /// Saves a config pointing at `pve`, pinned.
    async fn configure(&self, pve: &Pve, secret: &str) {
        let r = self
            .put(json!({
                "base_url": pve.url.as_str(),
                "token_id": TOKEN_ID,
                "token_secret": secret,
                "fingerprint": pve.pin.to_string(),
            }))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    }

    fn setting(&self, key: &str) -> Option<Value> {
        self.state.store.get_setting(key).unwrap()
    }
}

// ---------------------------------------------------------------------------
// Parsing

#[test]
fn parses_fixture() {
    let guests = parse_resources(FIXTURE.as_bytes()).unwrap();
    assert_eq!(guests.len(), 3);
    let docker = guests.iter().find(|g| g.guest.vmid == 101).unwrap();
    assert_eq!(docker.guest.name, "docker-main");
    assert_eq!(docker.guest.node, "pve1");
    assert_eq!(docker.guest.kind, GuestKind::Qemu);
    assert_eq!(docker.guest.status, "running");
    assert!((docker.guest.cpu_pct.unwrap() - 34.0).abs() < 0.01);
    assert!((docker.guest.mem_pct.unwrap() - 50.0).abs() < 0.01);
    assert_eq!(docker.mem_used_bytes, 2 << 30);
    assert_eq!(docker.mem_total_bytes, 4 << 30);
    let nginx = guests.iter().find(|g| g.guest.vmid == 203).unwrap();
    assert_eq!(nginx.guest.kind, GuestKind::Lxc);
    assert_eq!(nginx.guest.name, "nginx-proxy");
    // Stopped guests carry no metrics; templates and non-guests are skipped.
    let win = guests.iter().find(|g| g.guest.vmid == 110).unwrap();
    assert_eq!(win.guest.status, "stopped");
    assert_eq!(win.guest.cpu_pct, None);
    assert_eq!(win.guest.mem_pct, None);
    assert!(guests.iter().all(|g| g.guest.vmid != 9000));
}

#[test]
fn zero_maxmem_is_none() {
    let body = json!({"data": [{
        "type": "qemu", "node": "pve1", "vmid": 101, "name": "docker-main",
        "status": "running", "cpu": 0.5, "maxcpu": 2, "mem": 0, "maxmem": 0
    }]});
    let g = parse_resources(body.to_string().as_bytes()).unwrap();
    assert_eq!(g[0].guest.mem_pct, None);
    assert!((g[0].guest.cpu_pct.unwrap() - 50.0).abs() < 0.01);
}

#[test]
fn percentages_are_clamped() {
    let body = json!({"data": [{
        "type": "lxc", "node": "pve1", "vmid": 203, "name": "nginx-proxy",
        "status": "running", "cpu": 1.7, "maxcpu": 2, "mem": 900, "maxmem": 100
    }]});
    let g = parse_resources(body.to_string().as_bytes()).unwrap();
    assert_eq!(g[0].guest.cpu_pct, Some(100.0));
    assert_eq!(g[0].guest.mem_pct, Some(100.0));
}

#[test]
fn garbage_is_bad_response() {
    assert!(matches!(
        parse_resources(b"<html>nope</html>"),
        Err(ProxmoxError::BadResponse)
    ));
    assert!(matches!(
        parse_resources(br#"{"nodata": []}"#),
        Err(ProxmoxError::BadResponse)
    ));
}

// ---------------------------------------------------------------------------
// Client against the TLS stand-in

#[tokio::test]
async fn untrusted_cert_reports_fingerprint() {
    let pve = start_pve().await;
    let c = client(&pve, SECRET, None);
    match c.list_guests().await {
        Err(ProxmoxError::Untrusted { fingerprint }) => assert_eq!(fingerprint, pve.pin),
        other => panic!("expected Untrusted, got {other:?}"),
    }
    // The handshake failed before any request was sent.
    assert_eq!(pve.st.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn pinned_cert_accepted() {
    let pve = start_pve().await;
    let c = client(&pve, SECRET, Some(pve.pin));
    let guests = c.list_guests().await.unwrap();
    assert_eq!(guests.len(), 3);
    assert_eq!(c.seen_fingerprint(), Some(pve.pin));
}

#[tokio::test]
async fn wrong_pin_rejected() {
    let pve = start_pve().await;
    let other = Fingerprint::of_der(b"some other certificate");
    let c = client(&pve, SECRET, Some(other));
    assert!(matches!(
        c.list_guests().await,
        Err(ProxmoxError::PinMismatch)
    ));
    assert_eq!(c.seen_fingerprint(), Some(pve.pin));
    assert_eq!(pve.st.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn http_errors_map() {
    let pve = start_pve().await;
    let bad = client(&pve, "wrong-secret", Some(pve.pin));
    assert!(matches!(
        bad.list_guests().await,
        Err(ProxmoxError::Unauthorized)
    ));
    *pve.st.status.lock().unwrap() = 500;
    let c = client(&pve, SECRET, Some(pve.pin));
    assert!(matches!(
        c.list_guests().await,
        Err(ProxmoxError::Http(500))
    ));
    *pve.st.status.lock().unwrap() = 200;
    *pve.st.body.lock().unwrap() = "not json".into();
    assert!(matches!(
        c.list_guests().await,
        Err(ProxmoxError::BadResponse)
    ));
}

#[tokio::test]
async fn closed_port_is_unreachable() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let c = ProxmoxClient::new(
        Url::parse(&format!("https://127.0.0.1:{port}/")).unwrap(),
        TOKEN_ID.into(),
        SECRET.into(),
        Some(Fingerprint::of_der(b"x")),
    );
    assert!(matches!(
        c.list_guests().await,
        Err(ProxmoxError::Unreachable(_))
    ));
}

#[test]
fn error_texts_hold_no_secret() {
    for e in [
        ProxmoxError::Unauthorized,
        ProxmoxError::Http(503),
        ProxmoxError::PinMismatch,
        ProxmoxError::BadResponse,
        ProxmoxError::Unreachable("timed out".into()),
    ] {
        let t = e.to_string();
        assert!(!t.is_empty() && !t.contains(SECRET), "{t}");
    }
}

// ---------------------------------------------------------------------------
// Poller

async fn wait_for<F: FnMut() -> bool>(mut f: F) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !f() {
        assert!(tokio::time::Instant::now() < deadline, "timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn poller_upserts_against_stand_in() {
    let pve = start_pve().await;
    let hub = start_hub();
    hub.configure(&pve, SECRET).await;
    let mut rx = hub.state.live.subscribe();
    let handle = poller::spawn(hub.state.clone());

    wait_for(|| hub.setting("proxmox_status").is_some()).await;
    handle.abort();

    let status = hub.setting("proxmox_status").unwrap();
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["last_error"], Value::Null);
    assert!(status["last_ok_ms"].as_i64().unwrap() > 0);

    let hosts = hub.state.store.list_hosts().unwrap();
    assert_eq!(hosts.len(), 3);
    let by_name = |n: &str| hosts.iter().find(|h| h.name == n).unwrap();
    assert_eq!(by_name("docker-main").proxmox_vmid, Some(101));
    assert_eq!(by_name("nginx-proxy").proxmox_node.as_deref(), Some("pve1"));

    let latest = hub.state.store.latest_metrics().unwrap();
    let docker = latest.hosts.get(&by_name("docker-main").id).unwrap();
    let s = docker.proxmox.as_ref().unwrap();
    assert!(docker.collector.is_none());
    assert!((s.cpu_pct - 34.0).abs() < 0.01 && (s.mem_pct - 50.0).abs() < 0.01);
    assert!(latest.hosts.contains_key(&by_name("nginx-proxy").id));
    // Stopped guest: host exists, no sample.
    assert!(!latest.hosts.contains_key(&by_name("win-test").id));

    let (mut metrics, mut inventory) = (0, 0);
    while let Ok(ev) = rx.try_recv() {
        match ev {
            LiveEvent::Metrics {
                origin,
                host_metrics,
                sources,
                ..
            } => {
                assert_eq!(origin, Origin::Proxmox);
                assert!(sources.is_empty());
                assert!(host_metrics.mem_total_bytes > 0);
                metrics += 1;
            }
            LiveEvent::InventoryChanged => inventory += 1,
            _ => {}
        }
    }
    assert_eq!(metrics, 2);
    assert_eq!(inventory, 1);
}

#[tokio::test]
async fn inventory_event_only_on_change() {
    let pve = start_pve().await;
    let hub = start_hub();
    hub.configure(&pve, SECRET).await;
    let mut rx = hub.state.live.subscribe();
    let mut last = None;

    poller::poll_once(&hub.state, &mut last).await;
    poller::poll_once(&hub.state, &mut last).await;
    let count = |rx: &mut tokio::sync::broadcast::Receiver<LiveEvent>| {
        let mut n = 0;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, LiveEvent::InventoryChanged) {
                n += 1;
            }
        }
        n
    };
    assert_eq!(count(&mut rx), 1);

    *pve.st.body.lock().unwrap() = FIXTURE.replace("\"stopped\"", "\"running\"");
    poller::poll_once(&hub.state, &mut last).await;
    assert_eq!(count(&mut rx), 1);
}

#[tokio::test]
async fn poller_error_status_keeps_last_ok() {
    let pve = start_pve().await;
    let hub = start_hub();
    hub.configure(&pve, SECRET).await;
    let mut last = None;
    poller::poll_once(&hub.state, &mut last).await;
    let ok = hub.setting("proxmox_status").unwrap();
    assert_eq!(ok["ok"], true);

    *pve.st.status.lock().unwrap() = 500;
    poller::poll_once(&hub.state, &mut last).await;
    let bad = hub.setting("proxmox_status").unwrap();
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["last_ok_ms"], ok["last_ok_ms"]);
    let err = bad["last_error"].as_str().unwrap();
    assert!(err.contains("500") && !err.contains(SECRET), "{err}");
}

#[tokio::test]
async fn poller_marks_vanished_guest_removed() {
    let pve = start_pve().await;
    let hub = start_hub();
    hub.configure(&pve, SECRET).await;
    let mut last = None;
    poller::poll_once(&hub.state, &mut last).await;
    let status = |name: &str| {
        hub.state
            .store
            .list_hosts()
            .unwrap()
            .into_iter()
            .find(|h| h.name == name)
            .unwrap()
            .status
    };
    assert_eq!(status("nginx-proxy"), "running");

    // Guest 203 is deleted in Proxmox: it is gone from the next result.
    let mut body: Value = serde_json::from_str(FIXTURE).unwrap();
    body["data"]
        .as_array_mut()
        .unwrap()
        .retain(|g| g["vmid"] != 203);
    *pve.st.body.lock().unwrap() = body.to_string();
    let mut rx = hub.state.live.subscribe();
    poller::poll_once(&hub.state, &mut last).await;
    assert_eq!(status("nginx-proxy"), "removed");
    assert_eq!(status("docker-main"), "running");
    let mut inventory = 0;
    while let Ok(ev) = rx.try_recv() {
        inventory += usize::from(matches!(ev, LiveEvent::InventoryChanged));
    }
    assert_eq!(inventory, 1);

    // A failed poll proves nothing: no further change.
    *pve.st.status.lock().unwrap() = 500;
    poller::poll_once(&hub.state, &mut last).await;
    assert_eq!(status("docker-main"), "running");
}

#[tokio::test]
async fn settings_get_includes_poll_status() {
    let pve = start_pve().await;
    let hub = start_hub();
    let r = hub.api(Method::GET, "/api/v1/settings/proxmox", None).await;
    assert_eq!(r.json["status"], Value::Null, "{}", r.text);

    hub.configure(&pve, SECRET).await;
    let mut last = None;
    poller::poll_once(&hub.state, &mut last).await;
    let r = hub.api(Method::GET, "/api/v1/settings/proxmox", None).await;
    let s = &r.json["status"];
    assert_eq!(s["ok"], true, "{}", r.text);
    assert_eq!(s["last_error"], Value::Null);
    let ok_ms = s["last_ok_ms"].as_i64().unwrap();
    assert!(ok_ms > 0);

    *pve.st.status.lock().unwrap() = 500;
    poller::poll_once(&hub.state, &mut last).await;
    let r = hub.api(Method::GET, "/api/v1/settings/proxmox", None).await;
    let s = &r.json["status"];
    assert_eq!(s["ok"], false, "{}", r.text);
    assert_eq!(s["last_error"], "HTTP status 500");
    assert_eq!(s["last_ok_ms"], ok_ms);
    assert!(!r.text.contains(SECRET));
}

#[tokio::test]
async fn poller_idle_without_pin_or_config() {
    let pve = start_pve().await;
    let hub = start_hub();
    let mut last = None;
    poller::poll_once(&hub.state, &mut last).await;
    assert!(hub.setting("proxmox_status").is_none());

    let r = hub
        .put(json!({
            "base_url": pve.url.as_str(), "token_id": TOKEN_ID,
            "token_secret": SECRET, "fingerprint": null,
        }))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    poller::poll_once(&hub.state, &mut last).await;
    assert!(hub.setting("proxmox_status").is_none());
    assert_eq!(pve.st.hits.load(Ordering::SeqCst), 0);
    assert!(hub.state.store.list_hosts().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Settings API

#[tokio::test]
async fn get_never_returns_secret() {
    let pve = start_pve().await;
    let hub = start_hub();

    let r = hub.api(Method::GET, "/api/v1/settings/proxmox", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["token_secret_set"], false);

    // Dashes-free marker so a substring check cannot hit by accident.
    let secret = "s3cr3t-marker-7f3a";
    let put = hub
        .put(json!({
            "base_url": pve.url.as_str(), "token_id": TOKEN_ID,
            "token_secret": secret, "fingerprint": pve.pin.to_string(),
        }))
        .await;
    assert_eq!(put.status, StatusCode::OK);
    assert!(!put.text.contains(secret));

    let r = hub.api(Method::GET, "/api/v1/settings/proxmox", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.text.contains(secret), "{}", r.text);
    assert!(!r.text.contains("sealed"), "{}", r.text);
    assert_eq!(r.json["token_secret_set"], true);
    assert_eq!(r.json["token_id"], TOKEN_ID);
    assert_eq!(r.json["base_url"], pve.url.as_str());
    assert_eq!(r.json["fingerprint"], pve.pin.to_string());
    // Stored sealed, not in clear.
    let stored = hub.setting("proxmox").unwrap();
    assert!(!stored.to_string().contains(secret));
    assert!(stored["token_secret_sealed"].is_string());
}

#[tokio::test]
async fn put_validation() {
    let hub = start_hub();
    let base = json!({
        "base_url": "https://192.0.2.5:8006", "token_id": TOKEN_ID,
        "token_secret": SECRET, "fingerprint": null,
    });
    let with = |k: &str, v: Value| {
        let mut b = base.clone();
        b[k] = v;
        b
    };
    for (body, code) in [
        (with("base_url", json!("http://192.0.2.5:8006")), "bad_url"),
        (with("base_url", json!("not a url")), "bad_url"),
        (with("token_id", json!("loghub")), "bad_token_id"),
        (with("token_id", json!("a@b!c d")), "bad_token_id"),
        (with("token_id", json!("a@b!")), "bad_token_id"),
        (with("token_secret", Value::Null), "token_secret_required"),
    ] {
        let r = hub.put(body).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{code}");
        assert_eq!(r.json, json!({"error": code}));
    }
    let r = hub.put(with("fingerprint", json!("zz"))).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(hub.setting("proxmox").is_none());

    // Proxmox's own colon format is accepted and stored as sha256:.
    let fp = Fingerprint::of_der(b"x");
    let hex = fp.to_string();
    let colon: Vec<String> = hex.as_bytes()["sha256:".len()..]
        .chunks(2)
        .map(|c| String::from_utf8_lossy(c).to_uppercase())
        .collect();
    let r = hub
        .put(with("fingerprint", json!(format!(" {} ", colon.join(":")))))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["fingerprint"], hex);
}

#[tokio::test]
async fn put_requires_csrf_and_session() {
    let hub = start_hub();
    let body = json!({"base_url": "https://192.0.2.5:8006", "token_id": TOKEN_ID,
        "token_secret": SECRET, "fingerprint": null});
    let r = hub
        .call(Method::PUT, "/api/v1/settings/proxmox", Some(body), false)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let req = Request::builder()
        .uri("/api/v1/settings/proxmox")
        .body(Body::empty())
        .unwrap();
    let res = hub.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn put_keeps_secret_and_blocks_url_change() {
    let pve = start_pve().await;
    let hub = start_hub();
    hub.configure(&pve, SECRET).await;
    let before = hub.setting("proxmox").unwrap()["token_secret_sealed"].clone();

    // Same URL, no secret: kept (poller still authenticates).
    let r = hub
        .put(json!({
            "base_url": pve.url.as_str(), "token_id": TOKEN_ID,
            "fingerprint": pve.pin.to_string(),
        }))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["token_secret_set"], true);
    assert_eq!(
        hub.setting("proxmox").unwrap()["token_secret_sealed"],
        before
    );
    let mut last = None;
    poller::poll_once(&hub.state, &mut last).await;
    assert_eq!(hub.setting("proxmox_status").unwrap()["ok"], true);

    // Other URL, no secret: refused, nothing changed.
    let r = hub
        .put(json!({
            "base_url": "https://192.0.2.99:8006/", "token_id": TOKEN_ID,
            "fingerprint": null,
        }))
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "token_secret_required"}));
    assert_eq!(
        hub.setting("proxmox").unwrap()["base_url"],
        pve.url.as_str()
    );
}

#[tokio::test]
async fn test_endpoint() {
    let pve = start_pve().await;
    let hub = start_hub();
    let url = "/api/v1/settings/proxmox/test";

    // Nothing stored, no pin: untrusted, fingerprint offered for approval.
    let r = hub
        .api(
            Method::POST,
            url,
            Some(json!({"base_url": pve.url.as_str(), "token_id": TOKEN_ID,
                "token_secret": SECRET})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["ok"], false);
    assert_eq!(r.json["fingerprint_seen"], pve.pin.to_string());
    assert_eq!(r.json["guests_found"], Value::Null);
    assert!(r.json["error"].as_str().is_some());
    assert!(hub.setting("proxmox").is_none(), "test must not save");

    // No stored config and no secret: refused.
    let r = hub
        .api(
            Method::POST,
            url,
            Some(json!({"base_url": pve.url.as_str(), "token_id": TOKEN_ID})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "token_secret_required"}));

    // Stored + pinned: omitted secret and stored pin are used.
    hub.configure(&pve, SECRET).await;
    let stored = hub.setting("proxmox").unwrap();
    let r = hub
        .api(
            Method::POST,
            url,
            Some(json!({"base_url": pve.url.as_str(), "token_id": TOKEN_ID})),
        )
        .await;
    assert_eq!(r.json["ok"], true, "{}", r.text);
    assert_eq!(r.json["guests_found"], 3);
    assert_eq!(r.json["error"], Value::Null);
    assert_eq!(r.json["fingerprint_seen"], pve.pin.to_string());

    // Wrong secret reports unauthorized.
    let r = hub
        .api(
            Method::POST,
            url,
            Some(json!({"base_url": pve.url.as_str(), "token_id": TOKEN_ID,
                "token_secret": "nope"})),
        )
        .await;
    assert_eq!(r.json["ok"], false);
    assert!(r.json["error"].as_str().unwrap().contains("unauthorized"));

    // Different base_url (same server, other spelling): stored secret is not used.
    let other = pve.url.as_str().replace("127.0.0.1", "localhost");
    let r = hub
        .api(
            Method::POST,
            url,
            Some(json!({"base_url": other, "token_id": TOKEN_ID})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "token_secret_required"}));

    // Still nothing written.
    assert_eq!(hub.setting("proxmox").unwrap(), stored);
    assert!(hub.setting("proxmox_status").is_none());
}

// ---------------------------------------------------------------------------
// Remove host and disconnect

impl Hub {
    fn host(&self, name: &str) -> loghub_hub::store::HostRow {
        self.state
            .store
            .list_hosts()
            .unwrap()
            .into_iter()
            .find(|h| h.name == name)
            .unwrap_or_else(|| panic!("no host {name}"))
    }

    async fn remove_host(&self, id: &loghub_hub::store::HostId) -> Resp {
        self.api(Method::DELETE, &format!("/api/v1/hosts/{}", id.0), None)
            .await
    }

    async fn disconnect(&self) -> Resp {
        self.api(Method::DELETE, "/api/v1/settings/proxmox", None)
            .await
    }
}

fn inventory_events(rx: &mut tokio::sync::broadcast::Receiver<LiveEvent>) -> usize {
    let mut n = 0;
    while let Ok(ev) = rx.try_recv() {
        n += usize::from(matches!(ev, LiveEvent::InventoryChanged));
    }
    n
}

#[tokio::test]
async fn remove_host_refused_while_proxmox_lists_it() {
    let pve = start_pve().await;
    let hub = start_hub();
    hub.configure(&pve, SECRET).await;
    let mut last = None;
    poller::poll_once(&hub.state, &mut last).await;

    // Running and stopped guests are both listed.
    for name in ["docker-main", "win-test"] {
        let r = hub.remove_host(&hub.host(name).id).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
        assert_eq!(r.json, json!({"error": "host_in_proxmox"}));
    }
    assert_eq!(hub.state.store.list_hosts().unwrap().len(), 3);

    // Deleted in Proxmox: the host shows as removed and may go.
    let mut body: Value = serde_json::from_str(FIXTURE).unwrap();
    body["data"]
        .as_array_mut()
        .unwrap()
        .retain(|g| g["vmid"] != 203);
    *pve.st.body.lock().unwrap() = body.to_string();
    poller::poll_once(&hub.state, &mut last).await;
    let r = hub.remove_host(&hub.host("nginx-proxy").id).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert_eq!(hub.state.store.list_hosts().unwrap().len(), 2);

    // A stored config that does not parse counts as no Proxmox.
    hub.state
        .store
        .set_setting("proxmox", &json!({"garbage": true}))
        .unwrap();
    let r = hub.remove_host(&hub.host("docker-main").id).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
}

#[tokio::test]
async fn disconnect_clears_settings_and_proxmox_only_hosts() {
    let pve = start_pve().await;
    let hub = start_hub();
    hub.configure(&pve, SECRET).await;
    let mut last = None;
    poller::poll_once(&hub.state, &mut last).await;
    assert!(hub.setting("proxmox_status").is_some());
    let kept = hub.host("docker-main");
    hub.state
        .store
        .create_collector(&kept.id, &[3; 32])
        .unwrap();
    let standalone = hub.state.store.create_standalone_host("plain").unwrap();
    let history_key = loghub_hub::history::SeriesKey::Host(kept.id.clone());
    hub.state
        .history
        .record(history_key.clone(), Origin::Proxmox, 1, 5.0, 5.0);
    let mut rx = hub.state.live.subscribe();

    let r = hub.disconnect().await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json, json!({"hosts_removed": 2, "hosts_detached": 1}));
    assert!(hub.setting("proxmox").is_none());
    assert!(hub.setting("proxmox_status").is_none());
    assert_eq!(inventory_events(&mut rx), 1);
    assert!(hub.state.history.series(&history_key, 0, 2).is_empty());

    let hosts = hub.state.store.list_hosts().unwrap();
    assert_eq!(hosts.len(), 2);
    let now = hub.host("docker-main");
    assert_eq!(now.id, kept.id);
    assert_eq!(
        (now.kind.as_str(), now.status.as_str(), now.proxmox_vmid),
        ("standalone", "unknown", None)
    );
    assert!(hosts.iter().any(|h| h.id == standalone));
    let latest = hub.state.store.latest_metrics().unwrap();
    assert!(latest.hosts.is_empty(), "{latest:?}");

    // GET shows an unconfigured Proxmox.
    let r = hub.api(Method::GET, "/api/v1/settings/proxmox", None).await;
    assert_eq!(r.json["base_url"], Value::Null);
    assert_eq!(r.json["status"], Value::Null);
    // The poller has nothing to poll.
    let hits = pve.st.hits.load(Ordering::SeqCst);
    poller::poll_once(&hub.state, &mut last).await;
    assert_eq!(pve.st.hits.load(Ordering::SeqCst), hits);
}

#[tokio::test]
async fn disconnect_discards_poll_in_flight() {
    let pve = start_pve().await;
    let hub = start_hub();
    hub.configure(&pve, SECRET).await;
    pve.st.delay_ms.store(600, Ordering::SeqCst);
    let state = hub.state.clone();
    let poll = tokio::spawn(async move {
        let mut last = None;
        poller::poll_once(&state, &mut last).await;
    });
    wait_for(|| pve.st.hits.load(Ordering::SeqCst) == 1).await;

    let r = hub.disconnect().await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    poll.await.unwrap();
    assert!(hub.state.store.list_hosts().unwrap().is_empty());
    assert!(hub.setting("proxmox_status").is_none());
    assert!(hub.state.store.latest_metrics().unwrap().hosts.is_empty());
}

#[tokio::test]
async fn reconnect_after_disconnect_publishes_inventory() {
    let pve = start_pve().await;
    let hub = start_hub();
    hub.configure(&pve, SECRET).await;
    let mut last = None;
    poller::poll_once(&hub.state, &mut last).await;
    assert_eq!(hub.disconnect().await.status, StatusCode::OK);
    assert!(hub.state.store.list_hosts().unwrap().is_empty());

    // The same inventory as before: `last` alone would call it unchanged.
    hub.configure(&pve, SECRET).await;
    let mut rx = hub.state.live.subscribe();
    poller::poll_once(&hub.state, &mut last).await;
    assert_eq!(hub.state.store.list_hosts().unwrap().len(), 3);
    assert_eq!(inventory_events(&mut rx), 1);
}

#[tokio::test]
async fn disconnect_requires_csrf_and_is_idempotent() {
    let hub = start_hub();
    let r = hub
        .call(Method::DELETE, "/api/v1/settings/proxmox", None, false)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let res = Req::new(Method::DELETE, "/api/v1/settings/proxmox")
        .no_ip()
        .send(&hub.app)
        .await;
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);

    // Nothing configured: still 200 with zeros, twice.
    for _ in 0..2 {
        let r = hub.disconnect().await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json, json!({"hosts_removed": 0, "hosts_detached": 0}));
    }
}
