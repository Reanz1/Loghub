//! End-to-end proof of the public API over real TLS: admin setup, tokens of
//! each scope, read endpoints, Prometheus, search, SSE, revoke and CORS. No
//! container engine is needed.

use std::sync::Arc;
use std::time::Duration;

use loghub_hub::crypto::tls;
use loghub_hub::state::AppState;
use loghub_hub::store::{GuestKind, Origin, ProxmoxGuest, SqliteStore, Store};
use loghub_proto::{HostMetrics, Level};
use loghub_tls::pinned_client_config;
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};

mod common;

use common::{now_ms, serve_tls, temp_dir};

const PASSWORD: &str = "correct horse battery";

fn client(pin: loghub_tls::Fingerprint) -> Client {
    let mut cfg = (*pinned_client_config(pin)).clone();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Client::builder()
        .tls_backend_preconfigured(cfg)
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

struct Hub {
    http: Client,
    base: String,
    cookie: String,
    csrf: String,
}

impl Hub {
    /// Session request with the CSRF header.
    async fn session(&self, m: Method, path: &str, body: Option<Value>) -> reqwest::Response {
        let mut r = self
            .http
            .request(m, format!("{}{path}", self.base))
            .header("cookie", &self.cookie)
            .header("x-csrf-token", &self.csrf);
        if let Some(b) = body {
            r = r.json(&b);
        }
        r.send().await.unwrap()
    }

    async fn make_token(&self, name: &str, scopes: &[&str]) -> (u64, String) {
        let r = self
            .session(
                Method::POST,
                "/api/v1/tokens",
                Some(json!({"name": name, "scopes": scopes})),
            )
            .await;
        assert_eq!(r.status(), StatusCode::CREATED);
        let j: Value = r.json().await.unwrap();
        let secret = j["token"].as_str().unwrap().to_string();
        assert!(secret.starts_with("lht_") && secret.len() == 47);
        (j["info"]["id"].as_u64().unwrap(), secret)
    }

    fn get(&self, path: &str, token: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(token)
    }
}

fn fixture(store: &Arc<dyn Store>) {
    store
        .upsert_proxmox_guests(&[ProxmoxGuest {
            node: "pve1".into(),
            vmid: 101,
            kind: GuestKind::Qemu,
            name: "vm-a".into(),
            status: "running".into(),
            cpu_pct: Some(5.0),
            mem_pct: Some(60.0),
        }])
        .unwrap();
    let hm = HostMetrics {
        ts_ms: now_ms(),
        cpu_pct: 5.0,
        mem_pct: 60.0,
        mem_used_bytes: 1,
        mem_total_bytes: 2,
    };
    for h in store.list_hosts().unwrap() {
        store
            .record_metrics(&h.id, Origin::Proxmox, &hm, &[])
            .unwrap();
    }
    let host = store.create_standalone_host("docker-main").unwrap();
    let ids = store
        .upsert_sources(&host, &[common::source("docker:api", Some("web"))])
        .unwrap();
    let mut l = common::line("docker:api", Level::Error, "boom e2e-needle");
    l.ts_ms = now_ms() - 60_000;
    store.insert_lines(&[(ids[0].1, l)]).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn api_end_to_end_over_tls() {
    let dir = temp_dir("e2e-api");
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(dir.join("loghub.db")).unwrap());
    let cert = tls::load_or_create(&dir).unwrap();
    let mut state = AppState::for_tests(store.clone());
    state.tls_fingerprint = cert.fingerprint;
    let code = state.current_setup_code().expect("setup code");
    let app = loghub_hub::api::router(state.clone());
    let (addr, server) = serve_tls(app, &cert);
    let http = client(cert.fingerprint);
    let base = format!("https://{addr}");
    fixture(&store);

    // Admin setup with the code.
    let r = http
        .post(format!("{base}/api/v1/setup"))
        .json(&json!({"code": code, "username": "admin", "password": PASSWORD}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let cookie = r
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf = r.json::<Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let hub = Hub {
        http,
        base,
        cookie,
        csrf,
    };

    // One token per scope.
    let (metrics_id, metrics) = hub.make_token("m", &["read:metrics"]).await;
    let (_, logs) = hub.make_token("l", &["read:logs"]).await;
    let (_, integ) = hub.make_token("i", &["read:integrations"]).await;
    let (_, admin) = hub.make_token("a", &["admin"]).await;

    // Metrics token: summary, guests, history, Prometheus.
    let r = hub.get("/api/v1/summary", &metrics).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let s: Value = r.json().await.unwrap();
    assert_eq!(s["guests"]["total"], 1);
    let r = hub.get("/api/v1/guests", &metrics).send().await.unwrap();
    let g: Value = r.json().await.unwrap();
    assert!(g.to_string().contains("vm-a"), "{g}");
    let r = hub
        .get("/api/v1/metrics/history?guest=unknown&minutes=5", &metrics)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = hub.get("/api/v1/metrics", &metrics).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        r.headers().get("content-type").unwrap(),
        "text/plain; version=0.0.4"
    );
    assert!(r.text().await.unwrap().contains("# TYPE "));

    // Scopes are enforced; admin implies all.
    let r = hub.get("/api/v1/summary", &logs).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = hub.get("/api/v1/summary", &integ).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = hub.get("/api/v1/summary", &admin).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // Logs token: search finds the stored line; metrics token may not.
    let r = hub
        .get("/api/v1/logs/search?q=E2E-NEEDLE", &logs)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.text().await.unwrap().contains("boom e2e-needle"));
    let r = hub
        .get("/api/v1/logs/search?q=boom", &metrics)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // SSE: a `summary` event within 2 s.
    let mut sse = hub.get("/api/v1/stream", &metrics).send().await.unwrap();
    assert_eq!(sse.status(), StatusCode::OK);
    let mut seen = String::new();
    let got = tokio::time::timeout(Duration::from_secs(2), async {
        while !seen.contains("event: summary") {
            match sse.chunk().await.unwrap() {
                Some(c) => seen.push_str(&String::from_utf8_lossy(&c)),
                None => break,
            }
        }
    })
    .await;
    assert!(got.is_ok() && seen.contains("event: summary"), "{seen}");
    drop(sse);

    // CORS: preflight from an allowed origin, none before it is allowed.
    let preflight = |origin: &'static str| {
        hub.http
            .request(Method::OPTIONS, format!("{}/api/v1/summary", hub.base))
            .header("origin", origin)
            .header("access-control-request-method", "GET")
            .header("access-control-request-headers", "authorization")
            .send()
    };
    let r = preflight("https://widget.example").await.unwrap();
    assert!(r.headers().get("access-control-allow-origin").is_none());
    let r = hub
        .session(
            Method::PUT,
            "/api/v1/settings/api",
            Some(
                json!({"prometheus_enabled": true, "allowed_origins": ["https://widget.example"]}),
            ),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = preflight("https://widget.example").await.unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        r.headers().get("access-control-allow-origin").unwrap(),
        "https://widget.example"
    );
    assert!(
        r.headers()
            .get("access-control-allow-credentials")
            .is_none()
    );

    // Revoke: the token stops working at once.
    let r = hub
        .session(
            Method::DELETE,
            &format!("/api/v1/tokens/{metrics_id}"),
            None,
        )
        .await;
    assert!(r.status().is_success(), "{}", r.status());
    let r = hub.get("/api/v1/summary", &metrics).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
