//! Harness code shared by the integration test binaries. Each binary uses a
//! different subset, so unused items are expected.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use futures_util::{SinkExt, StreamExt};
use loghub_hub::crypto::tls::CertBundle;
use loghub_hub::crypto::tokens;
use loghub_hub::state::AppState;
use loghub_hub::store::SessionRow;
use loghub_proto::{CollectorMsg, Level, LogLine, SourceInfo, SourceKind, SourceState, Stream};
use loghub_tls::{Fingerprint, Strength, pinned_client_config};
use serde::Serialize;
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};
use tower::ServiceExt;

pub const WAIT: Duration = Duration::from_secs(10);

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// A fresh empty directory under the system temp dir.
pub fn temp_dir(prefix: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!(
        "loghub-{prefix}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Stores a logged-in admin session; returns `(cookie, csrf)`.
pub fn seed_session(state: &AppState) -> (String, String) {
    let (sid, id_hash) = tokens::new_session_id();
    let csrf = tokens::new_session_id().0;
    let now = now_ms();
    state
        .store
        .create_session(&SessionRow {
            id_hash,
            csrf: csrf.clone(),
            created_ms: now,
            expires_ms: now + 3_600_000,
            last_seen_ms: now,
            must_change: false,
        })
        .unwrap();
    (format!("lh_session={sid}"), csrf)
}

/// Serves `app` over TLS on `127.0.0.1:0` with `cert`.
pub fn serve_tls(app: Router, cert: &CertBundle) -> (SocketAddr, JoinHandle<()>) {
    let rustls =
        loghub_tls::server_config(cert.cert_der.clone(), cert.key_der.clone(), Strength::Auto)
            .unwrap();
    serve_tls_with(
        app,
        axum_server::tls_rustls::RustlsConfig::from_config(rustls),
    )
}

/// Like [`serve_tls`] with a ready (possibly reloadable) TLS config.
pub fn serve_tls_with(
    app: Router,
    config: axum_server::tls_rustls::RustlsConfig,
) -> (SocketAddr, JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = axum_server::from_tcp_rustls(listener, config).unwrap();
    let svc = app.into_make_service_with_connect_info::<SocketAddr>();
    let task = tokio::spawn(async move {
        server.serve(svc).await.unwrap();
    });
    (addr, task)
}

// ---------------------------------------------------------------------------
// Requests through the router

/// A request for [`send_request`].
pub struct Req {
    pub method: Method,
    pub uri: String,
    pub host: Option<String>,
    pub cookie: Option<String>,
    pub csrf: Option<String>,
    pub body: Option<Value>,
    /// `Authorization: Bearer <token>` when set.
    pub bearer: Option<String>,
    /// Peer address for `ConnectInfo` (port 40000); `None` inserts none.
    pub ip: Option<[u8; 4]>,
    /// Extra request headers.
    pub headers: Vec<(String, String)>,
}

impl Req {
    pub fn new(method: Method, uri: &str) -> Req {
        Req {
            method,
            uri: uri.to_string(),
            host: None,
            cookie: None,
            csrf: None,
            body: None,
            bearer: None,
            ip: Some([192, 0, 2, 1]),
            headers: Vec::new(),
        }
    }

    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_string(), v.to_string()));
        self
    }

    pub fn host(mut self, h: &str) -> Self {
        self.host = Some(h.to_string());
        self
    }

    pub fn cookie(mut self, c: &str) -> Self {
        self.cookie = Some(c.to_string());
        self
    }

    pub fn csrf(mut self, c: &str) -> Self {
        self.csrf = Some(c.to_string());
        self
    }

    pub fn json(mut self, v: Value) -> Self {
        self.body = Some(v);
        self
    }

    pub fn body(mut self, v: Option<Value>) -> Self {
        self.body = v;
        self
    }

    pub fn bearer(mut self, t: &str) -> Self {
        self.bearer = Some(t.to_string());
        self
    }

    pub fn ip(mut self, ip: [u8; 4]) -> Self {
        self.ip = Some(ip);
        self
    }

    pub fn no_ip(mut self) -> Self {
        self.ip = None;
        self
    }

    pub async fn send(self, app: &Router) -> Resp {
        send_request(app, self).await
    }
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub json: Value,
    pub text: String,
}

impl Resp {
    pub fn no_store(&self) -> bool {
        self.headers
            .get(header::CACHE_CONTROL)
            .is_some_and(|v| v == "no-store")
    }
}

/// Runs `req` through the router (no TLS) and reads the whole response.
pub async fn send_request(app: &Router, req: Req) -> Resp {
    let mut b = Request::builder().method(req.method).uri(req.uri);
    if let Some(h) = &req.host {
        b = b.header(header::HOST, h);
    }
    if let Some(c) = &req.cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some(c) = &req.csrf {
        b = b.header("x-csrf-token", c);
    }
    if let Some(t) = &req.bearer {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    for (k, v) in &req.headers {
        b = b.header(k, v);
    }
    let mut request = match req.body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    if let Some(ip) = req.ip {
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((ip, 40000))));
    }
    let res = app.clone().oneshot(request).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), 16 << 20)
        .await
        .unwrap();
    Resp {
        status,
        headers,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

pub async fn wait_until<F, Fut>(what: &str, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let start = Instant::now();
    while start.elapsed() < WAIT {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

// ---------------------------------------------------------------------------
// WebSocket client

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Connects to `url` trusting only the certificate `pin`, with extra request
/// `headers`.
pub async fn ws_connect_pinned(
    url: &str,
    pin: Fingerprint,
    headers: &[(&str, &str)],
) -> Result<Ws, WsError> {
    let mut req = url.into_client_request().unwrap();
    for (k, v) in headers {
        req.headers_mut().insert(
            HeaderName::from_bytes(k.as_bytes()).unwrap(),
            HeaderValue::from_str(v).unwrap(),
        );
    }
    let connector = Connector::Rustls(pinned_client_config(pin));
    let (ws, _) =
        tokio_tungstenite::connect_async_tls_with_config(req, None, false, Some(connector)).await?;
    Ok(ws)
}

pub async fn send_json<T: Serialize>(ws: &mut Ws, m: &T) {
    ws.send(Message::text(serde_json::to_string(m).unwrap()))
        .await
        .unwrap();
}

/// Next text message, or `None` once the socket is closed.
pub async fn next_text(ws: &mut Ws) -> Option<String> {
    loop {
        match tokio::time::timeout(WAIT, ws.next())
            .await
            .expect("message in time")
        {
            Some(Ok(Message::Text(t))) => return Some(t.to_string()),
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return None,
            Some(Ok(_)) => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Fixtures

pub fn source(key: &str, stack: Option<&str>) -> SourceInfo {
    SourceInfo {
        key: key.to_string(),
        name: key.trim_start_matches("docker:").to_string(),
        kind: SourceKind::Container,
        stack: stack.map(str::to_string),
        logs_available: true,
        unavailable_reason: None,
        state: SourceState::Running,
        image: None,
    }
}

pub fn line(source: &str, level: Level, text: &str) -> LogLine {
    LogLine {
        source: source.to_string(),
        ts_ms: 1_700_000_000_000,
        level,
        stream: Stream::Stdout,
        text: text.to_string(),
    }
}

pub fn hello(protocol: u32, cipher: &str) -> CollectorMsg {
    CollectorMsg::Hello {
        protocol,
        collector_version: "0.1.0-test".into(),
        hostname: "docker-main".into(),
        cipher: cipher.into(),
    }
}
