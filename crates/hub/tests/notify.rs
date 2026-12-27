//! Notifications: the settings API, the request shapes sent to ntfy and
//! Gotify, retries, and the notifier from a stored line to a sent message.
//! The "server" is a plain HTTP listener on `127.0.0.1:0`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use loghub_hub::crypto::tls;
use loghub_hub::ingest::LiveEvent;
use loghub_hub::notify::send::{Message, SendError, Sender};
use loghub_hub::notify::{self, NotifyConfig, Service};
use loghub_hub::state::AppState;
use loghub_hub::store::{SourceId, SqliteStore, StoredLine};
use loghub_proto::{Level, SourceInfo, SourceKind, SourceState, Stream};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

mod common;

use common::{Req, Resp, now_ms, seed_session};

const URI: &str = "/api/v1/settings/notifications";
const TEST_URI: &str = "/api/v1/settings/notifications/test";
const TOKEN: &str = "tk_not_a_real_token";

// ---------------------------------------------------------------------------
// Fake notification server

#[derive(Clone, Debug)]
struct Got {
    path: String,
    headers: HeaderMap,
    body: String,
}

impl Got {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(name)
            .map(|v| std::str::from_utf8(v.as_bytes()).unwrap())
    }
}

#[derive(Clone, Default)]
struct Seen {
    got: Arc<Mutex<Vec<Got>>>,
    /// Statuses to answer with, in order; `200` once empty.
    replies: Arc<Mutex<VecDeque<u16>>>,
}

struct Server {
    url: String,
    seen: Seen,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(replies: &[u16]) -> Server {
        let seen = Seen::default();
        seen.replies.lock().unwrap().extend(replies);
        let app = Router::new()
            .fallback(
                |State(s): State<Seen>, uri: Uri, headers: HeaderMap, body: Bytes| async move {
                    s.got.lock().unwrap().push(Got {
                        path: uri.path().to_string(),
                        headers,
                        body: String::from_utf8(body.to_vec()).unwrap(),
                    });
                    let status = s.replies.lock().unwrap().pop_front().unwrap_or(200);
                    StatusCode::from_u16(status).unwrap()
                },
            )
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Server { url, seen, task }
    }

    fn got(&self) -> Vec<Got> {
        self.seen.got.lock().unwrap().clone()
    }
}

fn config(service: Service, url: &str) -> NotifyConfig {
    NotifyConfig {
        enabled: true,
        service,
        url: url.into(),
        topic: "updates".into(),
        ..NotifyConfig::default()
    }
}

fn message(errors: bool) -> Message {
    Message {
        title: "nas: alpine updates ran".into(),
        body: "2 new lines\n\na\nb".into(),
        errors,
        containers: false,
    }
}

#[tokio::test]
async fn ntfy_request_shape() {
    let server = Server::start(&[]).await;
    let cfg = config(Service::Ntfy, &server.url);
    let mut loud = message(true);
    loud.title = "Küche: alpine updates ran".into();
    Sender::new(&cfg, Some(TOKEN.into()))
        .send(&loud)
        .await
        .unwrap();
    Sender::new(&cfg, None).send(&message(false)).await.unwrap();

    let got = server.got();
    assert_eq!(got[0].path, "/");
    assert_eq!(got[0].header("content-type"), Some("application/json"));
    assert_eq!(got[0].header("title"), None);
    assert_eq!(
        got[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    let body: Value = serde_json::from_str(&got[0].body).unwrap();
    assert_eq!(
        body,
        json!({
            "topic": "updates",
            "title": "Küche: alpine updates ran",
            "message": "2 new lines\n\na\nb",
            "priority": 4,
            "tags": ["warning"],
        })
    );
    let body: Value = serde_json::from_str(&got[1].body).unwrap();
    assert_eq!(body["priority"], 3);
    assert_eq!(body["tags"], json!(["package"]));
    assert_eq!(got[1].header("authorization"), None);

    let update = Message {
        containers: true,
        ..message(false)
    };
    Sender::new(&cfg, None).send(&update).await.unwrap();
    let body: Value = serde_json::from_str(&server.got()[2].body).unwrap();
    assert_eq!(body["priority"], 3);
    assert_eq!(body["tags"], json!(["whale"]));
}

#[tokio::test]
async fn gotify_request_shape() {
    let server = Server::start(&[]).await;
    let cfg = config(Service::Gotify, &format!("{}/push", server.url));
    let sender = Sender::new(&cfg, Some(TOKEN.into()));
    sender.send(&message(true)).await.unwrap();
    sender.send(&message(false)).await.unwrap();

    let got = server.got();
    assert_eq!(got[0].path, "/push/message");
    assert_eq!(got[0].header("x-gotify-key"), Some(TOKEN));
    assert_eq!(got[0].header("content-type"), Some("application/json"));
    let body: Value = serde_json::from_str(&got[0].body).unwrap();
    assert_eq!(
        body,
        json!({
            "title": "nas: alpine updates ran",
            "message": "2 new lines\n\na\nb",
            "priority": 8,
        })
    );
    let body: Value = serde_json::from_str(&got[1].body).unwrap();
    assert_eq!(body["priority"], 5);
}

const FAST: [Duration; 2] = [Duration::from_millis(1), Duration::from_millis(1)];

#[tokio::test]
async fn retries_server_errors_but_not_client_errors() {
    let cases: [(&[u16], Result<(), SendError>, usize); 5] = [
        (&[503], Ok(()), 2),
        (&[500, 502, 503], Err(SendError::Status(503)), 3),
        (&[429], Err(SendError::Status(429)), 1),
        (&[401], Err(SendError::Status(401)), 1),
        (&[302], Err(SendError::Status(302)), 1),
    ];
    for (replies, want, requests) in cases {
        let server = Server::start(replies).await;
        let cfg = config(Service::Ntfy, &server.url);
        let got = Sender::new(&cfg, None)
            .backoff(&FAST)
            .send(&message(false))
            .await;
        assert_eq!(got, want, "{replies:?}");
        assert_eq!(server.got().len(), requests, "{replies:?}");
    }
}

#[tokio::test]
async fn unreachable_server_is_a_connect_error() {
    // Bound, then closed: nothing listens there.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let cfg = config(Service::Ntfy, &format!("http://127.0.0.1:{port}"));
    let got = Sender::new(&cfg, None)
        .backoff(&FAST)
        .send(&message(false))
        .await;
    assert_eq!(got, Err(SendError::Connect));
}

#[tokio::test]
async fn https_needs_a_trusted_or_pinned_certificate() {
    let dir = common::temp_dir("notify-tls");
    let cert = tls::load_or_create(&dir).unwrap();
    let app = Router::new().fallback(|| async { StatusCode::OK });
    let (addr, task) = common::serve_tls(app, &cert);
    let mut cfg = config(Service::Ntfy, &format!("https://{addr}"));
    let send = |cfg: &NotifyConfig| {
        let sender = Sender::new(cfg, None).backoff(&[]);
        async move { sender.send(&message(false)).await }
    };
    // Self-signed: the bundled roots refuse it.
    assert_eq!(send(&cfg).await, Err(SendError::Connect));
    cfg.fingerprint = Some(cert.fingerprint);
    assert_eq!(send(&cfg).await, Ok(()));
    cfg.fingerprint = Some(loghub_tls::Fingerprint::of_der(b"someone else"));
    assert_eq!(send(&cfg).await, Err(SendError::Connect));
    task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Settings API

struct Hub {
    state: AppState,
    app: Router,
    cookie: String,
    csrf: String,
}

fn hub() -> Hub {
    let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
    let (cookie, csrf) = seed_session(&state);
    let app = loghub_hub::api::router(state.clone());
    Hub {
        state,
        app,
        cookie,
        csrf,
    }
}

impl Hub {
    async fn api(&self, method: Method, uri: &str, body: Option<Value>) -> Resp {
        Req::new(method, uri)
            .cookie(&self.cookie)
            .csrf(&self.csrf)
            .body(body)
            .send(&self.app)
            .await
    }

    async fn put(&self, body: Value) -> Resp {
        self.api(Method::PUT, URI, Some(body)).await
    }
}

#[tokio::test]
async fn defaults_and_auth() {
    let hub = hub();
    let r = hub.api(Method::GET, URI, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.no_store());
    assert_eq!(
        r.json,
        json!({
            "enabled": false, "service": "ntfy", "url": "", "topic": "",
            "token_set": false, "fingerprint": null, "quiet_secs": 60,
            "os_updates": true, "container_updates": true,
        })
    );

    let r = Req::new(Method::GET, URI).send(&hub.app).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    for (method, uri) in [(Method::PUT, URI), (Method::POST, TEST_URI)] {
        let r = Req::new(method, uri)
            .cookie(&hub.cookie)
            .json(json!({}))
            .send(&hub.app)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}");
    }
}

#[tokio::test]
async fn token_is_sealed_and_never_returned() {
    let hub = hub();
    let body = json!({
        "enabled": true, "service": "gotify", "url": "https://gotify.example.com/",
        "token": TOKEN,
    });
    let put = hub.put(body).await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text);
    assert_eq!(put.json["token_set"], true);
    assert_eq!(put.json["url"], "https://gotify.example.com");
    let get = hub.api(Method::GET, URI, None).await;
    for r in [&put, &get] {
        assert!(!r.text.contains(TOKEN), "{}", r.text);
        assert!(!r.text.contains("token_sealed"), "{}", r.text);
    }

    let stored = hub.state.store.get_setting("notifications").unwrap();
    assert!(!stored.unwrap().to_string().contains(TOKEN));
    let cfg = notify::stored(hub.state.store.as_ref()).unwrap();
    assert_eq!(
        cfg.open_token(&hub.state.secrets).unwrap().as_deref(),
        Some(TOKEN)
    );

    // Blank keeps it; another server needs it typed again or cleared.
    // A save replaces everything, so `enabled` is sent again.
    let same = json!({
        "enabled": true, "service": "gotify", "url": "https://gotify.example.com", "token": "",
    });
    let r = hub.put(same).await;
    assert_eq!(r.json["token_set"], true);
    assert_eq!(r.json["enabled"], true);

    let both = json!({
        "service": "gotify", "url": "https://gotify.example.com",
        "token": TOKEN, "clear_token": true,
    });
    let r = hub.put(both).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "notify_token_conflict"}));
    let pinned = json!({
        "service": "gotify", "url": "https://gotify.example.com",
        "fingerprint": loghub_tls::Fingerprint::of_der(b"new").to_string(),
    });
    let r = hub.put(pinned).await;
    assert_eq!(r.json, json!({"error": "notify_token_reenter"}));
    let other_service = json!({"url": "https://gotify.example.com", "topic": "updates"});
    let r = hub.put(other_service).await;
    assert_eq!(r.json, json!({"error": "notify_token_reenter"}));
    let moved = json!({"service": "gotify", "url": "https://other.example.com"});
    let r = hub.put(moved).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "notify_token_reenter"}));
    let clear = json!({
        "service": "gotify", "url": "https://other.example.com", "clear_token": true,
    });
    assert_eq!(hub.put(clear).await.json["token_set"], false);
}

#[tokio::test]
async fn invalid_settings_are_refused_and_not_stored() {
    let hub = hub();
    let r = hub.put(json!({"url": "ftp://example.com"})).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "notify_bad_url"}));
    assert!(
        hub.state
            .store
            .get_setting("notifications")
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn test_send_uses_the_saved_settings() {
    let hub = hub();
    let r = hub.api(Method::POST, TEST_URI, None).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "notify_not_configured"}));

    let server = Server::start(&[200, 401]).await;
    // Saved while disabled: the test button still works.
    let body = json!({"url": server.url, "topic": "updates", "token": TOKEN});
    assert_eq!(hub.put(body).await.status, StatusCode::OK);
    let r = hub.api(Method::POST, TEST_URI, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json, json!({"ok": true}));
    let body: Value = serde_json::from_str(&server.got()[0].body).unwrap();
    assert_eq!(body["title"], "Loghub test");

    let r = hub.api(Method::POST, TEST_URI, None).await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY);
    assert_eq!(r.json, json!({"error": "notify_http_401"}));
}

// ---------------------------------------------------------------------------
// Notifier

fn file_source(key: &str, name: &str) -> SourceInfo {
    SourceInfo {
        key: key.into(),
        name: name.into(),
        kind: SourceKind::File,
        stack: None,
        logs_available: true,
        unavailable_reason: None,
        state: SourceState::Running,
        image: None,
    }
}

fn publish(state: &AppState, source: SourceId, text: &str) {
    state.publish(LiveEvent::Lines {
        source,
        lines: Arc::from([StoredLine {
            id: 1,
            source_id: source,
            ts_ms: now_ms(),
            level: Level::Info,
            stream: Stream::File,
            text: text.into(),
        }]),
    });
}

/// The whole path, from a published line to the HTTP request. The quiet time
/// is skipped with paused time; the send itself runs in real time, so that
/// the HTTP timeout cannot fire early.
#[tokio::test]
async fn an_update_run_sends_one_message() {
    let server = Server::start(&[]).await;
    let hub = hub();
    let body = json!({
        "enabled": true, "url": server.url, "topic": "updates", "quiet_secs": 10,
    });
    assert_eq!(hub.put(body).await.status, StatusCode::OK);
    let host = hub.state.store.create_standalone_host("nas").unwrap();
    let ids = hub
        .state
        .store
        .upsert_sources(
            &host,
            &[
                file_source("file:/var/log/alpine-updates.log", "alpine updates"),
                file_source("file:/var/log/other.log", "other"),
            ],
        )
        .unwrap();
    let id = |suffix: &str| ids.iter().find(|(k, _)| k.ends_with(suffix)).unwrap().1;

    let notifier = notify::spawn(&hub.state);
    publish(&hub.state, id("other.log"), "not an update log");
    publish(&hub.state, id("alpine-updates.log"), "upgrading musl");
    publish(&hub.state, id("alpine-updates.log"), "OK: 42 MiB");
    // Let the notifier take the lines in before the clock jumps.
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    tokio::time::resume();

    for _ in 0..100 {
        if !server.got().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    notifier.shutdown().await;
    let got = server.got();
    assert_eq!(got.len(), 1, "{got:?}");
    let body: Value = serde_json::from_str(&got[0].body).unwrap();
    assert_eq!(body["title"], "nas: alpine updates ran");
    assert_eq!(body["message"], "2 new lines\n\nupgrading musl\nOK: 42 MiB");
}
