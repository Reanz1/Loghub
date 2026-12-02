//! Listen mode end to end: the real hub dialer connects to the real collector
//! listener (`listen::accept_loop` + `listen::session_loop`) on `127.0.0.1`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::{Method, StatusCode};
use loghub_collector::identity::{self, Identity};
use loghub_collector::listen::{self, ListenConfig};
use loghub_collector::outbox::Outbox;
use loghub_hub::crypto::tls::{self, ServerTls};
use loghub_hub::dialer::{self, LinkState, LinkStatus};
use loghub_hub::ingest::{DialPhase, Dialed, dialed_router};
use loghub_hub::state::AppState;
use loghub_hub::store::{self, CollectorId, CollectorRow, HostId, SqliteStore, Store};
use loghub_proto::{CollectorConfig, Level};
use loghub_tls::{Fingerprint, Strength};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::Error as WsError;

mod common;

use common::{Req, WAIT, seed_session, serve_tls, wait_until, ws_connect_pinned};

const WAITING_DETAIL: &str =
    "closed before any request; check the hub fingerprint and allow_from in the collector's config";
const CERT_CHANGED_DETAIL: &str = "the collector at this address has a different certificate: \
     if you reinstalled it or moved it to another host, use Forget certificate; \
     otherwise check the address";
const CLOSED_DURING_TLS_DETAIL: &str = "the collector closed the connection during TLS: \
     check that its allow_from lists this hub's address (as the collector sees it) \
     and that its fingerprint is this hub's";

// ---------------------------------------------------------------------------
// Harness

/// A hub with a real certificate, its dialer running, and its normal HTTPS
/// server on `127.0.0.1:0` (for inbound connections).
struct Hub {
    state: AppState,
    app: Router,
    addr: SocketAddr,
    pin: Fingerprint,
    dir: PathBuf,
    cookie: String,
    csrf: String,
    dialer: JoinHandle<()>,
    server: JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.dialer.abort();
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn start_hub() -> Hub {
    let dir = common::temp_dir("dial");
    let store = Arc::new(SqliteStore::open(dir.join("loghub.db")).unwrap());
    let cert = tls::load_or_create(&dir).unwrap();
    let mut state = AppState::for_tests(store);
    state.tls_fingerprint = cert.fingerprint;
    state.server_tls = Some(Arc::new(ServerTls::new(&cert, Strength::Auto).unwrap()));
    let (cookie, csrf) = seed_session(&state);
    let app = loghub_hub::api::router(state.clone());
    let (addr, server) = serve_tls(app.clone(), &cert);
    let dialer = dialer::spawn(state.clone());
    Hub {
        state,
        app,
        addr,
        pin: cert.fingerprint,
        dir,
        cookie,
        csrf,
        dialer,
        server,
    }
}

struct Enrolled {
    token: String,
    host: HostId,
    collector: CollectorId,
}

impl Hub {
    fn store(&self) -> Arc<dyn Store> {
        self.state.store.clone()
    }

    /// Enrols a collector for a new host `name` (dial mode).
    async fn enrol(&self, name: &str) -> Enrolled {
        let r = Req::new(Method::POST, "/api/v1/collectors")
            .json(json!({ "new_host_name": name }))
            .cookie(&self.cookie)
            .csrf(&self.csrf)
            .host("192.0.2.10:8443")
            .send(&self.app)
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        Enrolled {
            token: r.json["token"].as_str().unwrap().to_string(),
            host: HostId(r.json["host_id"].as_str().unwrap().to_string()),
            collector: CollectorId(r.json["collector_id"].as_str().unwrap().to_string()),
        }
    }

    /// Enrols a collector for a new host `name` in listen mode at `addr`.
    async fn enrol_listen(&self, name: &str, addr: &str) -> Enrolled {
        let r = Req::new(Method::POST, "/api/v1/collectors")
            .json(json!({ "new_host_name": name, "address": addr }))
            .cookie(&self.cookie)
            .csrf(&self.csrf)
            .host("192.0.2.10:8443")
            .send(&self.app)
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        Enrolled {
            token: r.json["token"].as_str().unwrap().to_string(),
            host: HostId(r.json["host_id"].as_str().unwrap().to_string()),
            collector: CollectorId(r.json["collector_id"].as_str().unwrap().to_string()),
        }
    }

    /// Sets the collector's link columns and wakes the dialer.
    async fn set_link(&self, id: &CollectorId, addr: Option<&str>, pin: Option<Fingerprint>) {
        let (id, addr) = (id.clone(), addr.map(str::to_string));
        store::blocking(self.store(), move |s| {
            s.set_collector_link(&id, addr.as_deref(), pin.as_ref())
        })
        .await
        .unwrap();
        self.state.dialer.poke();
    }

    async fn row(&self, id: &CollectorId) -> Option<CollectorRow> {
        let id = id.clone();
        store::blocking(self.store(), |s| s.list_collectors())
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
    }

    fn status(&self, id: &CollectorId) -> Option<LinkStatus> {
        self.state.dialer.status(id)
    }

    fn state_of(&self, id: &CollectorId) -> Option<LinkState> {
        self.status(id).map(|s| s.state)
    }

    async fn wait_state(&self, id: &CollectorId, want: LinkState) -> LinkStatus {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let st = self.status(id);
            match st {
                Some(st) if st.state == want => return st,
                _ if tokio::time::Instant::now() >= deadline => {
                    panic!("timed out waiting for link state {want:?}; last status {st:?}")
                }
                _ => tokio::time::sleep(Duration::from_millis(25)).await,
            }
        }
    }

    /// Stored lines of `key` on `host`.
    async fn lines(&self, host: &HostId, key: &str) -> Vec<String> {
        let (host, key) = (host.clone(), key.to_string());
        store::blocking(self.store(), move |s| {
            let Some(src) = s
                .list_sources(&host)?
                .into_iter()
                .find(|r| r.info.key == key)
            else {
                return Ok(Vec::new());
            };
            Ok::<_, store::StoreError>(
                s.logs_before(src.id, None, 1000)?
                    .into_iter()
                    .map(|l| l.text)
                    .collect(),
            )
        })
        .await
        .unwrap()
    }
}

/// The real collector listener: `accept_loop` + `session_loop` over one outbox.
struct Listener {
    addr: SocketAddr,
    outbox: Arc<Mutex<Outbox>>,
    notify: Arc<Notify>,
    accept: JoinHandle<()>,
    session: JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.accept.abort();
        self.session.abort();
    }
}

impl Listener {
    async fn start(hub_pin: Fingerprint, id: &Identity, token: &str) -> Listener {
        Listener::start_on(
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
            hub_pin,
            id,
            token,
        )
    }

    fn start_on(tcp: TcpListener, hub_pin: Fingerprint, id: &Identity, token: &str) -> Listener {
        Listener::start_allowing(tcp, hub_pin, id, token, Vec::new())
    }

    fn start_allowing(
        tcp: TcpListener,
        hub_pin: Fingerprint,
        id: &Identity,
        token: &str,
        allow_from: Vec<std::net::IpAddr>,
    ) -> Listener {
        let addr = tcp.local_addr().unwrap();
        let tls =
            loghub_tls::listener_server_config(id.cert_der.clone(), id.key_der.clone(), hub_pin)
                .unwrap();
        let cfg = ListenConfig {
            allow_from,
            tls,
            token: token.to_string(),
            hostname: "docker-main".into(),
            handshake_timeout: listen::HANDSHAKE_TIMEOUT,
        };
        let mut ob = Outbox::new(64 << 20);
        ob.set_sources(vec![common::source("docker:app", None)]);
        let outbox = Arc::new(Mutex::new(ob));
        let notify = Arc::new(Notify::new());
        let (config_tx, _) = watch::channel(CollectorConfig {
            sample_interval_s: 0,
            custom_mask_rules: Vec::new(),
        });
        let (ready_tx, ready_rx) = mpsc::channel(1);
        let (_stop_tx, stop_rx) = watch::channel(false);
        let accept = tokio::spawn(listen::accept_loop(tcp, cfg, config_tx.clone(), ready_tx));
        let session = tokio::spawn(listen::session_loop(
            ready_rx,
            outbox.clone(),
            notify.clone(),
            config_tx,
            stop_rx,
        ));
        Listener {
            addr,
            outbox,
            notify,
            accept,
            session,
        }
    }

    fn push_line(&self, text: &str) {
        self.outbox
            .lock()
            .unwrap()
            .push_line(common::line("docker:app", Level::Info, text));
        self.notify.notify_one();
    }
}

fn identity() -> (Identity, PathBuf) {
    let dir = common::temp_dir("dial-identity");
    (identity::load_or_create(&dir).unwrap(), dir)
}

/// A `127.0.0.1` port with nothing listening on it.
fn closed_port() -> SocketAddr {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap()
}

/// Forwards each connection on `127.0.0.1:0` to `target`; counts accepted
/// and currently open connections.
struct Proxy {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    open: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn proxy(target: SocketAddr) -> Proxy {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let open = Arc::new(AtomicUsize::new(0));
    let (a, o) = (accepted.clone(), open.clone());
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut inbound, _)) = l.accept().await else {
                return;
            };
            a.fetch_add(1, Ordering::SeqCst);
            o.fetch_add(1, Ordering::SeqCst);
            let o = o.clone();
            tokio::spawn(async move {
                if let Ok(mut outbound) = tokio::net::TcpStream::connect(target).await {
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                }
                o.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Proxy {
        addr,
        accepted,
        open,
        task,
    }
}

// ---------------------------------------------------------------------------
// Tests

#[tokio::test(flavor = "multi_thread")]
async fn hub_dials_and_lines_are_stored() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let (id, _d) = identity();
    let l = Listener::start(hub.pin, &id, &c.token).await;
    hub.set_link(&c.collector, Some(&l.addr.to_string()), None)
        .await;

    let st = hub.wait_state(&c.collector, LinkState::Connected).await;
    assert!(st.since_ms > 0);
    wait_until("collector online", || async {
        hub.state.registry.online(&c.collector)
    })
    .await;
    l.push_line("hello over a dialed link");
    wait_until("line stored", || async {
        hub.lines(&c.host, "docker:app").await == vec!["hello over a dialed link"]
    })
    .await;
    assert_eq!(hub.state_of(&c.collector), Some(LinkState::Connected));
}

#[tokio::test(flavor = "multi_thread")]
async fn first_session_pins_the_collector_certificate() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let (id, _d) = identity();
    let l = Listener::start(hub.pin, &id, &c.token).await;
    assert_eq!(hub.row(&c.collector).await.unwrap().peer_fingerprint, None);
    hub.set_link(&c.collector, Some(&l.addr.to_string()), None)
        .await;

    hub.wait_state(&c.collector, LinkState::Connected).await;
    let row = hub.row(&c.collector).await.unwrap();
    assert_eq!(row.peer_fingerprint, Some(id.fingerprint));
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_collector_certificate_is_refused() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let (id, _d) = identity();
    let l = Listener::start(hub.pin, &id, &c.token).await;
    let addr = l.addr.to_string();
    let other = Fingerprint::of_der(b"the certificate before the reinstall");
    hub.set_link(&c.collector, Some(&addr), Some(other)).await;

    let st = hub.wait_state(&c.collector, LinkState::CertChanged).await;
    assert_eq!(st.detail, CERT_CHANGED_DETAIL);
    assert!(!hub.state.registry.online(&c.collector));
    assert_eq!(
        hub.row(&c.collector).await.unwrap().peer_fingerprint,
        Some(other)
    );

    // "Forget certificate": the next session pins the new one.
    hub.set_link(&c.collector, Some(&addr), None).await;
    hub.wait_state(&c.collector, LinkState::Connected).await;
    assert_eq!(
        hub.row(&c.collector).await.unwrap().peer_fingerprint,
        Some(id.fingerprint)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn collector_with_wrong_hub_pin_is_handshake_failed() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let (id, _d) = identity();
    let wrong_hub = Fingerprint::of_der(b"some other hub");
    let l = Listener::start(wrong_hub, &id, &c.token).await;
    l.push_line("must not arrive");
    hub.set_link(&c.collector, Some(&l.addr.to_string()), None)
        .await;

    let st = hub
        .wait_state(&c.collector, LinkState::HandshakeFailed)
        .await;
    assert_eq!(st.detail, WAITING_DETAIL);
    assert!(!hub.state.registry.online(&c.collector));
    assert_eq!(hub.row(&c.collector).await.unwrap().peer_fingerprint, None);
    assert!(hub.lines(&c.host, "docker:app").await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn token_of_another_collector_is_rejected() {
    let hub = start_hub().await;
    let a = hub.enrol("docker-a").await;
    let b = hub.enrol("docker-b").await;
    let (id, _d) = identity();
    let l = Listener::start(hub.pin, &id, &a.token).await;
    hub.set_link(&a.collector, Some(&l.addr.to_string()), None)
        .await;
    let a_since = hub
        .wait_state(&a.collector, LinkState::Connected)
        .await
        .since_ms;
    wait_until("a online", || async {
        hub.state.registry.online(&a.collector)
    })
    .await;

    // A typo: B's address is A's host (same port, another spelling).
    let typo = format!("localhost:{}", l.addr.port());
    hub.set_link(&b.collector, Some(&typo), None).await;
    let st = hub.wait_state(&b.collector, LinkState::Rejected).await;
    assert_eq!(st.detail, "token belongs to another collector");
    assert_eq!(hub.row(&b.collector).await.unwrap().peer_fingerprint, None);

    // A keeps its session and keeps delivering.
    assert_eq!(hub.state_of(&a.collector), Some(LinkState::Connected));
    assert_eq!(hub.status(&a.collector).unwrap().since_ms, a_since);
    assert!(hub.state.registry.online(&a.collector));
    l.push_line("a is still here");
    wait_until("line stored", || async {
        hub.lines(&a.host, "docker:app").await == vec!["a is still here"]
    })
    .await;
    assert_eq!(hub.state_of(&a.collector), Some(LinkState::Connected));
    assert!(hub.lines(&b.host, "docker:app").await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn pinned_token_of_another_collector_is_rejected() {
    let hub = start_hub().await;
    let a = hub.enrol("docker-a").await;
    let b = hub.enrol("docker-b").await;
    let (id, _d) = identity();
    let l = Listener::start(hub.pin, &id, &a.token).await;
    hub.set_link(&a.collector, Some(&l.addr.to_string()), None)
        .await;
    let a_since = hub
        .wait_state(&a.collector, LinkState::Connected)
        .await
        .since_ms;
    assert_eq!(
        hub.row(&a.collector).await.unwrap().peer_fingerprint,
        Some(id.fingerprint)
    );

    // B has its own pinned certificate; a typo points B at A's host.
    let b_pin = Fingerprint::of_der(b"collector b's certificate");
    let typo = format!("localhost:{}", l.addr.port());
    hub.set_link(&b.collector, Some(&typo), Some(b_pin)).await;
    let st = hub.wait_state(&b.collector, LinkState::Rejected).await;
    assert_eq!(st.detail, "this address answers as collector docker-a");
    assert_eq!(
        hub.row(&b.collector).await.unwrap().peer_fingerprint,
        Some(b_pin)
    );

    // A keeps its session and keeps delivering.
    assert_eq!(hub.status(&a.collector).unwrap().since_ms, a_since);
    l.push_line("a is still here");
    wait_until("line stored", || async {
        hub.lines(&a.host, "docker:app").await == vec!["a is still here"]
    })
    .await;
    assert!(hub.lines(&b.host, "docker:app").await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn collector_refusing_the_hub_address_names_allow_from() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let (id, _d) = identity();
    let l = Listener::start_allowing(
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        hub.pin,
        &id,
        &c.token,
        vec!["192.0.2.10".parse().unwrap()],
    );
    hub.set_link(&c.collector, Some(&l.addr.to_string()), None)
        .await;

    let st = hub
        .wait_state(&c.collector, LinkState::HandshakeFailed)
        .await;
    assert_eq!(st.detail, CLOSED_DURING_TLS_DETAIL);
    assert_eq!(hub.row(&c.collector).await.unwrap().peer_fingerprint, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn listen_enrolment_dials_at_once() {
    let hub = start_hub().await;
    // Let the supervisor's first read pass, so only a poke can wake it in time.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (id, _d) = identity();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let c = hub.enrol_listen("docker-main", &addr.to_string()).await;
    let _l = Listener::start_on(tcp, hub.pin, &id, &c.token);
    hub.wait_state(&c.collector, LinkState::Connected).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn address_change_ends_the_live_session() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let (id, _d) = identity();
    let l = Listener::start(hub.pin, &id, &c.token).await;
    let p = proxy(l.addr).await;
    hub.set_link(&c.collector, Some(&p.addr.to_string()), None)
        .await;
    hub.wait_state(&c.collector, LinkState::Connected).await;
    wait_until("collector online", || async {
        hub.state.registry.online(&c.collector)
    })
    .await;

    // Store change and poke only: the supervisor must end the old session.
    let pin = hub.row(&c.collector).await.unwrap().peer_fingerprint;
    hub.set_link(&c.collector, Some(&closed_port().to_string()), pin)
        .await;
    wait_until("old session ended", || async {
        p.open.load(Ordering::SeqCst) == 0
    })
    .await;
    wait_until("collector offline", || async {
        !hub.state.registry.online(&c.collector)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unreachable_address_is_reported_then_recovers() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let (id, _d) = identity();
    let addr = closed_port();
    hub.set_link(&c.collector, Some(&addr.to_string()), None)
        .await;

    let st = hub.wait_state(&c.collector, LinkState::Unreachable).await;
    assert!(!st.detail.is_empty());

    let _l = Listener::start_on(
        TcpListener::bind(addr).await.unwrap(),
        hub.pin,
        &id,
        &c.token,
    );
    hub.state.dialer.poke();
    hub.wait_state(&c.collector, LinkState::Connected).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unresolvable_name_is_unreachable() {
    let hub = start_hub().await;
    let bad = hub.enrol("docker-bad").await;
    let good = hub.enrol("docker-good").await;
    hub.set_link(&bad.collector, Some("nonexistent.invalid:8444"), None)
        .await;
    hub.wait_state(&bad.collector, LinkState::Unreachable).await;

    let (id, _d) = identity();
    let l = Listener::start(hub.pin, &id, &good.token).await;
    hub.set_link(&good.collector, Some(&l.addr.to_string()), None)
        .await;
    hub.wait_state(&good.collector, LinkState::Connected).await;
    assert_eq!(hub.state_of(&bad.collector), Some(LinkState::Unreachable));
}

#[tokio::test(flavor = "multi_thread")]
async fn inbound_connection_with_a_listen_mode_token_gets_403() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    // Nothing listens there; only the mode matters.
    hub.set_link(&c.collector, Some(&closed_port().to_string()), None)
        .await;

    let auth = format!("Bearer {}", c.token);
    let url = format!("wss://{}/ingest/v1", hub.addr);
    match ws_connect_pinned(&url, hub.pin, &[("authorization", &auth)]).await {
        Err(WsError::Http(resp)) => {
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
            let body: serde_json::Value =
                serde_json::from_slice(resp.body().as_deref().unwrap_or_default()).unwrap();
            assert_eq!(body, json!({ "error": "listen_mode" }));
        }
        Err(e) => panic!("expected HTTP 403, got {e}"),
        Ok(_) => panic!("expected HTTP 403, got a WebSocket"),
    }
    assert!(!hub.state.registry.online(&c.collector));
}

#[tokio::test(flavor = "multi_thread")]
async fn dialed_connection_serves_only_ingest() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let (id, _d) = identity();
    // A TLS server that takes the dial and asks for the API instead.
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let tls = loghub_tls::listener_server_config(id.cert_der.clone(), id.key_der.clone(), hub.pin)
        .unwrap();
    hub.set_link(&c.collector, Some(&addr.to_string()), None)
        .await;

    let (sock, _) = tokio::time::timeout(WAIT, tcp.accept())
        .await
        .expect("hub dials in time")
        .unwrap();
    let mut s = TlsAcceptor::from(tls).accept(sock).await.unwrap();
    s.write_all(b"GET /api/v1/collectors HTTP/1.1\r\nHost: loghub-hub\r\n\r\n")
        .await
        .unwrap();
    let mut buf = Vec::new();
    tokio::time::timeout(WAIT, s.read_to_end(&mut buf))
        .await
        .expect("response in time")
        .ok();
    let head = String::from_utf8_lossy(&buf);
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_the_collector_stops_dialing() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let (id, _d) = identity();
    let l = Listener::start(hub.pin, &id, &c.token).await;
    let p = proxy(l.addr).await;
    hub.set_link(&c.collector, Some(&p.addr.to_string()), None)
        .await;
    hub.wait_state(&c.collector, LinkState::Connected).await;
    wait_until("collector online", || async {
        hub.state.registry.online(&c.collector)
    })
    .await;
    assert_eq!(p.open.load(Ordering::SeqCst), 1);

    let target = c.collector.clone();
    store::blocking(hub.store(), move |s| s.delete_collector(&target))
        .await
        .unwrap();
    hub.state.registry.kick(&c.collector);
    hub.state.dialer.poke();

    wait_until("session ended", || async {
        p.open.load(Ordering::SeqCst) == 0
    })
    .await;
    let accepted = p.accepted.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(p.accepted.load(Ordering::SeqCst), accepted);
    assert_eq!(hub.status(&c.collector), None);
}

/// Answers one request through `dialed_router` for `collector` dialed at
/// `addr`, presenting `peer`; returns the HTTP status and the phase reported
/// to the dialer.
async fn dialed_request(
    hub: &Hub,
    collector: &CollectorId,
    addr: &str,
    peer: Fingerprint,
    req: Req,
) -> (StatusCode, DialPhase) {
    let (tx, rx) = watch::channel(DialPhase::Waiting);
    let dialed = Dialed {
        collector: collector.clone(),
        addr: addr.to_string(),
        peer,
        phase: Arc::new(tx),
    };
    let r = req.send(&dialed_router(hub.state.clone(), dialed)).await;
    (r.status, *rx.borrow())
}

#[tokio::test(flavor = "multi_thread")]
async fn pin_conflict_on_the_request_is_cert_changed() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let pinned = Fingerprint::of_der(b"the pinned certificate");
    let addr = closed_port().to_string();
    let (target, a) = (c.collector.clone(), addr.clone());
    store::blocking(hub.store(), move |s| {
        s.set_collector_link(&target, Some(&a), Some(&pinned))
    })
    .await
    .unwrap();

    let req = Req::new(Method::GET, "/ingest/v1").bearer(&c.token);
    let other = Fingerprint::of_der(b"another certificate");
    let (status, phase) = dialed_request(&hub, &c.collector, &addr, other, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(phase, DialPhase::CertChanged);
    assert_eq!(
        hub.row(&c.collector).await.unwrap().peer_fingerprint,
        Some(pinned)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn right_token_without_an_upgrade_is_rejected() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let addr = closed_port().to_string();
    let (target, a) = (c.collector.clone(), addr.clone());
    store::blocking(hub.store(), move |s| {
        s.set_collector_link(&target, Some(&a), None)
    })
    .await
    .unwrap();
    let req = Req::new(Method::GET, "/ingest/v1").bearer(&c.token);
    let peer = Fingerprint::of_der(b"collector certificate");
    let (status, phase) = dialed_request(&hub, &c.collector, &addr, peer, req).await;
    assert!(status.is_client_error(), "{status}");
    assert_eq!(phase, DialPhase::Rejected("not a WebSocket upgrade"));
}

#[tokio::test(flavor = "multi_thread")]
async fn request_on_a_connection_to_an_old_address_is_refused() {
    let hub = start_hub().await;
    let c = hub.enrol("docker-main").await;
    let (old, new) = (closed_port().to_string(), closed_port().to_string());
    let (target, a) = (c.collector.clone(), new.clone());
    store::blocking(hub.store(), move |s| {
        s.set_collector_link(&target, Some(&a), None)
    })
    .await
    .unwrap();
    let req = Req::new(Method::GET, "/ingest/v1").bearer(&c.token);
    let peer = Fingerprint::of_der(b"collector certificate");
    let (status, phase) = dialed_request(&hub, &c.collector, &old, peer, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(phase, DialPhase::Rejected("address changed"));
    assert_eq!(hub.row(&c.collector).await.unwrap().peer_fingerprint, None);
}
