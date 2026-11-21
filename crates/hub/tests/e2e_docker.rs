//! End-to-end proof with a real container engine. Gated by
//! `LOGHUB_TEST_DOCKER=1`; the engine is reached through `DOCKER_HOST` (for
//! rootless Podman: `unix:///run/user/<uid>/podman/podman.sock`) and the
//! `podman` CLI starts the `loghub-test-*` container.
//!
//! The collector is the real `loghub-collector` binary. Cargo only exposes
//! `CARGO_BIN_EXE_*` for binaries of the package under test, so the collector
//! is built with `cargo build -p loghub-collector` (a no-op when current) and
//! taken from the directory that holds the hub binary.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use futures_util::SinkExt;
use loghub_hub::crypto::tls;
use loghub_hub::state::AppState;
use loghub_hub::store::{self, HostId, SourceId, SqliteStore, Store};
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;

mod common;

use common::{Req, Ws, seed_session, serve_tls, temp_dir, ws_connect_pinned};

const MASKED: &str = "password=•••••• ERROR test";
const DEADLINE: Duration = Duration::from_secs(15);

fn enabled() -> bool {
    if std::env::var("LOGHUB_TEST_DOCKER").as_deref() == Ok("1") {
        return true;
    }
    eprintln!("skipped: set LOGHUB_TEST_DOCKER=1 (and DOCKER_HOST) to run");
    false
}

fn docker_host() -> String {
    std::env::var("DOCKER_HOST").expect("DOCKER_HOST must point at the container engine socket")
}

// ---------------------------------------------------------------------------
// Process guards: everything started here is stopped on drop, even on panic.

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Container(String);

impl Container {
    fn start(tag: &str) -> Container {
        let name = format!("loghub-test-{tag}-{}", std::process::id());
        let _ = Command::new("podman").args(["rm", "-f", &name]).output();
        let out = Command::new("podman")
            .args(["run", "-d", "--name", &name, "docker.io/library/alpine:3"])
            .args(["sh", "-c"])
            .arg("while true; do echo 'password=hunter2 ERROR test'; sleep 0.2; done")
            .output()
            .expect("podman runs");
        assert!(
            out.status.success(),
            "podman run: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Container(name)
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("podman")
            .args(["rm", "-f", "-t", "0", &self.0])
            .output();
    }
}

fn collector_bin(hub_bin: &Path) -> PathBuf {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let st = Command::new(cargo)
        .args(["build", "-p", "loghub-collector"])
        .status()
        .expect("cargo runs");
    assert!(st.success(), "cargo build -p loghub-collector failed");
    let p = hub_bin.parent().unwrap().join("loghub-collector");
    assert!(p.exists(), "{} missing", p.display());
    p
}

fn spawn_collector(bin: &Path, hub_port_url: &str, token: &str, pin: &str, dir: &Path) -> Proc {
    let state = dir.join("collector-state");
    std::fs::create_dir_all(&state).unwrap();
    Proc(
        Command::new(bin)
            .arg("run")
            .env("LOGHUB_HUB_URL", hub_port_url)
            .env("LOGHUB_TOKEN", token)
            .env("LOGHUB_FINGERPRINT", pin)
            .env("DOCKER_HOST", docker_host())
            .env("LOGHUB_STATE_DIR", &state)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("collector starts"),
    )
}

async fn wait_container_source(store: &Arc<dyn Store>, host: &HostId, name: &str) -> SourceId {
    let start = Instant::now();
    while start.elapsed() < DEADLINE {
        let (s, h) = (store.clone(), host.clone());
        let rows = store::blocking(s, move |s| s.list_sources(&h))
            .await
            .unwrap();
        if let Some(r) = rows.into_iter().find(|r| r.info.key.contains(name)) {
            return r.id;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for the container source {name}");
}

async fn subscribe(ws: &mut Ws, id: SourceId) {
    ws.send(Message::text(json!({ "subscribe": [id.0] }).to_string()))
        .await
        .unwrap();
}

/// Reads live messages until `masked` shows up or the deadline passes;
/// panics if `hunter2` appears in any message.
async fn live_sees_masked(ws: &mut Ws) -> bool {
    use futures_util::StreamExt;
    let start = Instant::now();
    let mut seen = false;
    while start.elapsed() < Duration::from_secs(6) {
        match tokio::time::timeout(Duration::from_millis(500), ws.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => {
                assert!(!t.contains("hunter2"), "secret on the live socket: {t}");
                seen |= t.contains(MASKED);
            }
            Ok(Some(Ok(_))) => {}
            Ok(_) => break,
            Err(_) => {}
        }
    }
    seen
}

fn read_or_empty(p: PathBuf) -> Vec<u8> {
    std::fs::read(p).unwrap_or_default()
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn container_secret_is_masked_everywhere() {
    if !enabled() {
        return;
    }
    let dir = temp_dir("e2e");
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(dir.join("loghub.db")).unwrap());
    let cert = tls::load_or_create(&dir).unwrap();
    let mut state = AppState::for_tests(store.clone());
    state.tls_fingerprint = cert.fingerprint;
    let (cookie, csrf) = seed_session(&state);
    let app = loghub_hub::api::router(state.clone());
    let (addr, server) = serve_tls(app.clone(), &cert);

    let r = Req::new(Method::POST, "/api/v1/collectors")
        .host("127.0.0.1:8443")
        .cookie(&cookie)
        .csrf(&csrf)
        .json(json!({"new_host_name": "docker-main"}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let token = r.json["token"].as_str().unwrap().to_string();
    let host = HostId(r.json["host_id"].as_str().unwrap().to_string());

    let ctr = Container::start("mask");
    let bin = collector_bin(Path::new(env!("CARGO_BIN_EXE_loghub-hub")));
    let _collector = spawn_collector(
        &bin,
        &format!("wss://{addr}"),
        &token,
        &cert.fingerprint.to_string(),
        &dir,
    );

    let sid = wait_container_source(&store, &host, &ctr.0).await;

    let origin = format!("https://{addr}");
    let mut ws = ws_connect_pinned(
        &format!("wss://{addr}/api/v1/live"),
        cert.fingerprint,
        &[("cookie", &cookie), ("origin", &origin)],
    )
    .await
    .unwrap();
    subscribe(&mut ws, sid).await;

    // Logs API: masked text within the deadline.
    let start = Instant::now();
    let mut found = false;
    while start.elapsed() < DEADLINE && !found {
        let r = Req::new(Method::GET, &format!("/api/v1/sources/{}/logs", sid.0))
            .host("127.0.0.1:8443")
            .cookie(&cookie)
            .csrf(&csrf)
            .send(&app)
            .await;
        assert!(!r.text.contains("hunter2"), "secret in the logs API");
        found = r.json["lines"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["text"] == MASKED));
        if !found {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    assert!(found, "masked line not served within {DEADLINE:?}");

    assert!(live_sees_masked(&mut ws).await, "no masked line live");

    // Database file and WAL never held the secret.
    for f in ["loghub.db", "loghub.db-wal"] {
        let bytes = read_or_empty(dir.join(f));
        assert!(!contains(&bytes, b"hunter2"), "{f} contains the secret");
    }

    // Clean stop of the in-process side.
    drop(ws);
    server.abort();
    drop(_collector);
    drop(ctr);
    let _ = std::fs::remove_dir_all(&dir);
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The real `loghub-hub` with a connected collector and a connected live
/// client must leave cleanly on SIGTERM.
#[tokio::test(flavor = "multi_thread")]
async fn hub_binary_exits_zero_on_sigterm_with_clients() {
    if !enabled() {
        return;
    }
    let dir = temp_dir("e2e-bin");
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();

    // Seed the data dir the binary will open: certificate, session, enrolment.
    let cert = tls::load_or_create(&data).unwrap();
    let (cookie, token, host) = {
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open(data.join("loghub.db")).unwrap());
        let state = AppState::for_tests(store);
        let (cookie, csrf) = seed_session(&state);
        let app = loghub_hub::api::router(state);
        let r = Req::new(Method::POST, "/api/v1/collectors")
            .host("127.0.0.1:8443")
            .cookie(&cookie)
            .csrf(&csrf)
            .json(json!({"new_host_name": "docker-main"}))
            .send(&app)
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        (
            cookie,
            r.json["token"].as_str().unwrap().to_string(),
            HostId(r.json["host_id"].as_str().unwrap().to_string()),
        )
    };

    let port = free_port();
    let hub_bin = PathBuf::from(env!("CARGO_BIN_EXE_loghub-hub"));
    let mut hub = Proc(
        Command::new(&hub_bin)
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .arg("--data-dir")
            .arg(&data)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("hub starts"),
    );

    let ctr = Container::start("term");
    let bin = collector_bin(&hub_bin);
    let _collector = spawn_collector(
        &bin,
        &format!("wss://127.0.0.1:{port}"),
        &token,
        &cert.fingerprint.to_string(),
        &dir,
    );

    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(data.join("loghub.db")).unwrap());
    let sid = wait_container_source(&store, &host, &ctr.0).await;

    let origin = format!("https://127.0.0.1:{port}");
    let url = format!("wss://127.0.0.1:{port}/api/v1/live");
    let mut ws = ws_connect_pinned(
        &url,
        cert.fingerprint,
        &[("cookie", &cookie), ("origin", &origin)],
    )
    .await
    .expect("live client connects");
    subscribe(&mut ws, sid).await;
    assert!(live_sees_masked(&mut ws).await, "no masked line live");

    // SAFETY: plain kill(2) on a child we own.
    let rc = unsafe { libc::kill(hub.0.id() as i32, libc::SIGTERM) };
    assert_eq!(rc, 0);
    let start = Instant::now();
    let status = loop {
        if let Some(s) = hub.0.try_wait().unwrap() {
            break s;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "hub still running 15 s after SIGTERM"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(status.code(), Some(0), "hub exit status {status:?}");

    drop(ws);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
