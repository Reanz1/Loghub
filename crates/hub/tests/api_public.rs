//! Integration tests for the public read API: summary, guests, containers.

use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode};
use loghub_hub::auth::scope::Scope;
use loghub_hub::crypto::tokens;
use loghub_hub::state::AppState;
use loghub_hub::store::{GuestKind, Origin, ProxmoxGuest, SqliteStore};
use loghub_proto::{HostMetrics, Level, SourceState};
use serde_json::Value;

mod common;

use common::{Req, now_ms, seed_session};

const MIN_MS: i64 = 60_000;

struct Ctx {
    state: AppState,
    app: Router,
}

fn ctx() -> Ctx {
    let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
    let app = loghub_hub::api::router(state.clone());
    Ctx { state, app }
}

fn guest(
    vmid: u32,
    kind: GuestKind,
    name: &str,
    status: &str,
    cpu: Option<f32>,
    mem: Option<f32>,
) -> ProxmoxGuest {
    ProxmoxGuest {
        node: "pve1".into(),
        vmid,
        kind,
        name: name.into(),
        status: status.into(),
        cpu_pct: cpu,
        mem_pct: mem,
    }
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

    async fn get(&self, uri: &str) -> common::Resp {
        let t = self.token(&[Scope::ReadMetrics]);
        Req::new(Method::GET, uri).bearer(&t).send(&self.app).await
    }

    /// 3 guests (one stopped), a standalone host with 2 containers (one
    /// exited), one error line 10 min ago and one 2 h ago.
    fn fixture(&self) {
        let st = &self.state.store;
        st.upsert_proxmox_guests(&[
            guest(
                101,
                GuestKind::Qemu,
                "vm-a",
                "running",
                Some(5.04),
                Some(60.0),
            ),
            guest(102, GuestKind::Qemu, "vm-b", "stopped", None, None),
            guest(
                103,
                GuestKind::Lxc,
                "ct-c",
                "running",
                Some(40.0),
                Some(10.26),
            ),
        ])
        .unwrap();
        let now = now_ms();
        let hm = |cpu, mem| HostMetrics {
            ts_ms: now,
            cpu_pct: cpu,
            mem_pct: mem,
            mem_used_bytes: 1,
            mem_total_bytes: 2,
        };
        for h in st.list_hosts().unwrap() {
            let m = match h.name.as_str() {
                "vm-a" => hm(5.04, 60.0),
                "ct-c" => hm(40.0, 10.26),
                _ => continue,
            };
            st.record_metrics(&h.id, Origin::Proxmox, &m, &[]).unwrap();
        }
        let host = st.create_standalone_host("docker-main").unwrap();
        let mut db = common::source("docker:db", Some("data"));
        db.state = SourceState::Exited;
        let api = common::source("docker:api", Some("web"));
        let mut loop_ = common::source("docker:loop", None);
        loop_.state = SourceState::Restarting;
        let mut paused = common::source("docker:paused", None);
        paused.state = SourceState::Paused;
        let mut created = common::source("docker:created", None);
        created.state = SourceState::Created;
        let ids = st
            .upsert_sources(&host, &[api, db, loop_, paused, created])
            .unwrap();
        let api_id = ids.iter().find(|(k, _)| k == "docker:api").unwrap().1;
        let mut recent = common::line("docker:api", Level::Error, "boom");
        recent.ts_ms = now - 10 * MIN_MS;
        let mut old = common::line("docker:api", Level::Error, "ancient");
        old.ts_ms = now - 120 * MIN_MS;
        let mut info = common::line("docker:api", Level::Info, "fine");
        info.ts_ms = now - MIN_MS;
        st.insert_lines(&[(api_id, recent), (api_id, old), (api_id, info)])
            .unwrap();
    }
}

#[tokio::test]
async fn summary_counts_and_maxima() {
    let c = ctx();
    c.fixture();
    let r = c.get("/api/v1/summary").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(r.no_store());
    let j = &r.json;
    assert_eq!(j["guests"]["total"], 3);
    assert_eq!(j["guests"]["running"], 2);
    assert_eq!(j["guests"]["stopped"], 1);
    assert_eq!(j["guests"]["removed"], 0);
    assert_eq!(j["containers"]["total"], 5);
    assert_eq!(j["containers"]["running"], 1);
    assert_eq!(j["containers"]["down"], 2);
    assert_eq!(j["collectors"]["online"], 0);
    assert_eq!(j["collectors"]["offline"], 0);
    assert_eq!(j["cpu_max"]["name"], "ct-c");
    assert_eq!(j["cpu_max"]["pct"].as_f64().unwrap(), 40.0);
    assert_eq!(j["mem_max"]["name"], "vm-a");
    assert_eq!(j["mem_max"]["pct"].as_f64().unwrap(), 60.0);
    assert_eq!(j["errors_1h"], 1);
    let mut down: Vec<&str> = j["down"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    down.sort();
    assert_eq!(down, ["db", "loop", "vm-b"]);
    assert!(j["ts_ms"].as_i64().unwrap() > 0);
}

#[tokio::test]
async fn summary_empty_hub_has_nulls() {
    let c = ctx();
    let r = c.get("/api/v1/summary").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["cpu_max"], Value::Null);
    assert_eq!(r.json["mem_max"], Value::Null);
    assert_eq!(r.json["guests"]["total"], 0);
    assert_eq!(r.json["errors_1h"], 0);
    assert_eq!(r.json["down"], serde_json::json!([]));
}

#[tokio::test]
async fn guests_and_guest_by_id() {
    let c = ctx();
    c.fixture();
    let r = c.get("/api/v1/guests").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let guests = r.json["guests"].as_array().unwrap();
    assert_eq!(guests.len(), 4, "3 guests + standalone host");
    let a = guests.iter().find(|g| g["name"] == "vm-a").unwrap();
    assert_eq!(a["kind"], "qemu");
    assert_eq!(a["node"], "pve1");
    assert_eq!(a["vmid"], 101);
    assert_eq!(a["status"], "running");
    assert_eq!(a["removed"], false);
    assert_eq!(a["metrics"]["origin"], "proxmox");
    let d = guests.iter().find(|g| g["name"] == "docker-main").unwrap();
    assert_eq!(d["kind"], "standalone");
    let srcs = d["sources"].as_array().unwrap();
    assert_eq!(srcs.len(), 5);
    let api = srcs.iter().find(|s| s["name"] == "api").unwrap();
    assert_eq!(api["errors_1h"], 1);
    assert_eq!(api["state"], "running");
    assert_eq!(api["logs_available"], true);

    let id = a["id"].as_str().unwrap();
    let one = c.get(&format!("/api/v1/guests/{id}")).await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.text);
    assert_eq!(one.json["name"], "vm-a");
    let missing = c.get("/api/v1/guests/nope").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn containers_flat_list_has_guest_name() {
    let c = ctx();
    c.fixture();
    let r = c.get("/api/v1/containers").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let list = r.json["containers"].as_array().unwrap();
    assert_eq!(list.len(), 5);
    let db = list.iter().find(|s| s["name"] == "db").unwrap();
    assert_eq!(db["guest"], "docker-main");
    assert!(db["guest_id"].is_string());
    assert_eq!(db["state"], "exited");
    assert_eq!(db["stack"], "data");
}

#[tokio::test]
async fn metrics_token_ok_logs_token_403_on_summary() {
    let c = ctx();
    let logs = c.token(&[Scope::ReadLogs]);
    for uri in ["/api/v1/summary", "/api/v1/guests", "/api/v1/containers"] {
        let r = Req::new(Method::GET, uri).bearer(&logs).send(&c.app).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}");
    }
    let none = Req::new(Method::GET, "/api/v1/summary").send(&c.app).await;
    assert_eq!(none.status, StatusCode::UNAUTHORIZED);
    let (cookie, _) = seed_session(&c.state);
    let s = Req::new(Method::GET, "/api/v1/summary")
        .cookie(&cookie)
        .send(&c.app)
        .await;
    assert_eq!(s.status, StatusCode::OK);
}

#[tokio::test]
async fn dashboard_unchanged() {
    let c = ctx();
    c.fixture();
    let (cookie, _) = seed_session(&c.state);
    let r = Req::new(Method::GET, "/api/v1/dashboard")
        .cookie(&cookie)
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let hosts = r.json["hosts"].as_array().unwrap();
    let h = hosts.iter().find(|h| h["name"] == "vm-a").unwrap();
    let mut keys: Vec<&str> = h.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "collector",
            "color_tag",
            "id",
            "kind",
            "metrics",
            "name",
            "node",
            "sources",
            "status",
            "vmid"
        ]
    );
    let d = hosts.iter().find(|h| h["name"] == "docker-main").unwrap();
    assert_eq!(d["status"], Value::Null);
    let mut skeys: Vec<&str> = d["sources"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    skeys.sort();
    assert_eq!(
        skeys,
        [
            "id",
            "key",
            "kind",
            "logs_available",
            "metrics",
            "name",
            "stack",
            "state",
            "unavailable_reason"
        ]
    );
}

#[tokio::test]
async fn cross_site_session_rejected_on_public_routes() {
    let c = ctx();
    c.fixture();
    let (cookie, _) = seed_session(&c.state);
    let host = "hub.example:8443";
    let send = |uri: &'static str, headers: &'static [(&'static str, &'static str)]| {
        let mut r = Req::new(Method::GET, uri).cookie(&cookie).host(host);
        for (k, v) in headers {
            r = r.header(k, v);
        }
        r.send(&c.app)
    };
    for uri in ["/api/v1/logs/search", "/api/v1/summary"] {
        for bad in [
            &[("origin", "https://evil.example")][..],
            &[("origin", "https://hub.example:9443")][..],
            &[("sec-fetch-site", "cross-site")][..],
            &[("sec-fetch-site", "same-site")][..],
        ] {
            let r = send(uri, bad).await;
            assert_eq!(
                r.status,
                StatusCode::UNAUTHORIZED,
                "{uri} {bad:?}: {}",
                r.text
            );
            assert_eq!(r.json, serde_json::json!({ "error": "unauthorized" }));
        }
        for ok in [
            &[("sec-fetch-site", "same-origin")][..],
            &[
                ("origin", "https://hub.example:8443"),
                ("sec-fetch-site", "same-origin"),
            ][..],
            &[("sec-fetch-site", "none")][..],
            &[][..],
        ] {
            let r = send(uri, ok).await;
            assert_eq!(r.status, StatusCode::OK, "{uri} {ok:?}: {}", r.text);
        }
    }
    // A bearer token is unaffected by the browser headers.
    let t = c.token(&[Scope::ReadMetrics]);
    let r = Req::new(Method::GET, "/api/v1/summary")
        .bearer(&t)
        .host(host)
        .header("origin", "https://evil.example")
        .header("sec-fetch-site", "cross-site")
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}

// ---------------------------------------------------------------------------
// Logs

impl Ctx {
    async fn get_logs(&self, uri: &str) -> common::Resp {
        let t = self.token(&[Scope::ReadLogs]);
        Req::new(Method::GET, uri).bearer(&t).send(&self.app).await
    }

    /// Two hosts, one source each; returns both source ids.
    fn log_fixture(&self) -> (i64, i64) {
        let st = &self.state.store;
        let h1 = st.create_standalone_host("docker-main").unwrap();
        let h2 = st.create_standalone_host("pve1-ct").unwrap();
        let a = st
            .upsert_sources(&h1, &[common::source("docker:api", None)])
            .unwrap()[0]
            .1;
        let b = st
            .upsert_sources(&h2, &[common::source("docker:db", None)])
            .unwrap()[0]
            .1;
        let mk = |key: &str, level, text: &str, ts| {
            let mut l = common::line(key, level, text);
            l.ts_ms = ts;
            l
        };
        st.insert_lines(&[
            (a, mk("docker:api", Level::Info, "api started", 1000)),
            (b, mk("docker:db", Level::Error, "db Crashed", 2000)),
            (a, mk("docker:api", Level::Warn, "api slow", 3000)),
        ])
        .unwrap();
        (a.0, b.0)
    }
}

#[tokio::test]
async fn search_across_sources_with_guest_names() {
    let c = ctx();
    let (a, b) = c.log_fixture();
    let r = c.get_logs("/api/v1/logs/search").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(r.no_store());
    let lines = r.json["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["text"], "api started");
    assert_eq!(lines[0]["source"], "api");
    assert_eq!(lines[0]["guest"], "docker-main");
    assert_eq!(lines[0]["source_id"], a);
    assert_eq!(lines[1]["guest"], "pve1-ct");
    assert_eq!(lines[1]["source_id"], b);
    assert_eq!(lines[1]["level"], "error");
    assert_eq!(lines[1]["stream"], "stdout");
    assert_eq!(lines[1]["ts_ms"], 2000);
    assert!(lines[1]["id"].is_i64());

    let r = c.get_logs("/api/v1/logs/search?q=CRASHED").await;
    assert_eq!(r.json["lines"].as_array().unwrap().len(), 1);
    let r = c.get_logs("/api/v1/logs/search?level=warn").await;
    assert_eq!(r.json["lines"].as_array().unwrap().len(), 2);
    let r = c
        .get_logs(&format!("/api/v1/logs/search?source={b},9999"))
        .await;
    assert_eq!(r.json["lines"].as_array().unwrap().len(), 1);
    let r = c
        .get_logs("/api/v1/logs/search?since=1500&until=2500")
        .await;
    assert_eq!(r.json["lines"].as_array().unwrap().len(), 1);
    let r = c.get_logs("/api/v1/logs/search?level=loud").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = c.get_logs("/api/v1/logs/search?source=x").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = c.get_logs("/api/v1/logs/search?limit=abc").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn search_bad_range_400() {
    let c = ctx();
    let r = c.get_logs("/api/v1/logs/search?since=10&until=5").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json["error"], "invalid_range");
    let r = c.get_logs("/api/v1/logs/search?since=abc").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn search_caps_q_and_source_list() {
    let c = ctx();
    let q = "a".repeat(256);
    let r = c.get_logs(&format!("/api/v1/logs/search?q={q}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    // 256 characters, not bytes.
    let r = c
        .get_logs(&format!("/api/v1/logs/search?q={}", "%C3%A9".repeat(256)))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    for uri in [
        format!("/api/v1/logs/search?q={q}a"),
        format!("/api/v1/sources/1/logs?q={q}a"),
        format!("/api/v1/logs/search?q={}", "a".repeat(60_000)),
    ] {
        let r = c.get_logs(&uri).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", &uri[..40]);
        assert_eq!(r.json, serde_json::json!({ "error": "bad_request" }));
    }
    let ids = |n: i64| (1..=n).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    let r = c
        .get_logs(&format!("/api/v1/logs/search?source={}", ids(100)))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    for n in [101, 5_000] {
        let r = c
            .get_logs(&format!("/api/v1/logs/search?source={}", ids(n)))
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{n} sources");
        assert_eq!(r.json, serde_json::json!({ "error": "bad_request" }));
    }
}

#[tokio::test]
async fn search_limit_clamped() {
    let c = ctx();
    let st = &c.state.store;
    let h = st.create_standalone_host("h").unwrap();
    let sid = st
        .upsert_sources(&h, &[common::source("docker:api", None)])
        .unwrap()[0]
        .1;
    let batch: Vec<_> = (0..1005)
        .map(|i| {
            (
                sid,
                common::line("docker:api", Level::Info, &format!("l{i}")),
            )
        })
        .collect();
    st.insert_lines(&batch).unwrap();
    let n = |r: &common::Resp| r.json["lines"].as_array().unwrap().len();
    assert_eq!(n(&c.get_logs("/api/v1/logs/search").await), 200);
    assert_eq!(n(&c.get_logs("/api/v1/logs/search?limit=5000").await), 1000);
    assert_eq!(n(&c.get_logs("/api/v1/logs/search?limit=0").await), 1);
    let r = c.get_logs("/api/v1/logs/search?limit=3").await;
    assert_eq!(r.json["lines"][2]["text"], "l1004");
}

#[tokio::test]
async fn metrics_token_gets_403_on_logs_and_search() {
    let c = ctx();
    let (a, _) = c.log_fixture();
    for uri in [
        "/api/v1/logs/search".to_string(),
        format!("/api/v1/sources/{a}/logs"),
    ] {
        let r = c.get(&uri).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}");
        assert_eq!(r.json["needed"], "read:logs");
    }
    let r = c
        .get_logs(&format!("/api/v1/sources/{a}/logs?level=warn&q=slow"))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["lines"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn ui_before_limit_still_works() {
    let c = ctx();
    let (a, _) = c.log_fixture();
    let (cookie, _) = seed_session(&c.state);
    let r = Req::new(Method::GET, &format!("/api/v1/sources/{a}/logs?limit=1"))
        .cookie(&cookie)
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["lines"][0]["text"], "api slow");
    let id = r.json["lines"][0]["id"].as_i64().unwrap();
    let r = Req::new(
        Method::GET,
        &format!("/api/v1/sources/{a}/logs?before={id}&limit=5"),
    )
    .cookie(&cookie)
    .send(&c.app)
    .await;
    assert_eq!(r.json["lines"].as_array().unwrap().len(), 1);
    assert_eq!(r.json["lines"][0]["text"], "api started");
    let r = Req::new(Method::GET, "/api/v1/sources/9999/logs")
        .cookie(&cookie)
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn history_requires_exactly_one_target() {
    let c = ctx();
    for uri in [
        "/api/v1/metrics/history",
        "/api/v1/metrics/history?guest=h&source=1",
        "/api/v1/metrics/history?source=x",
        "/api/v1/metrics/history?guest=h&minutes=0",
        "/api/v1/metrics/history?guest=h&minutes=61",
        "/api/v1/metrics/history?guest=h&minutes=abc",
    ] {
        assert_eq!(c.get(uri).await.status, StatusCode::BAD_REQUEST, "{uri}");
    }
    let r = c.get("/api/v1/metrics/history?guest=h").await;
    assert_eq!(r.status, StatusCode::OK);
    let logs_only = c.token(&[Scope::ReadLogs]);
    let r = Req::new(Method::GET, "/api/v1/metrics/history?guest=h")
        .bearer(&logs_only)
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn history_minutes_window() {
    use loghub_hub::history::SeriesKey;
    use loghub_hub::store::{HostId, SourceId};
    let c = ctx();
    let now = now_ms();
    for i in 0..30 {
        c.state.history.record(
            SeriesKey::Host(HostId("h".into())),
            Origin::Collector,
            now - i * 10 * 1000 * 6,
            i as f32,
            2.0,
        );
    }
    c.state.history.record(
        SeriesKey::Source(SourceId(5)),
        Origin::Collector,
        now,
        7.0,
        8.0,
    );
    let all = c.get("/api/v1/metrics/history?guest=h").await.json;
    assert_eq!(all["origin"], "collector");
    assert_eq!(all["points"].as_array().unwrap().len(), 30);
    let five = c
        .get("/api/v1/metrics/history?guest=h&minutes=5")
        .await
        .json;
    let pts = five["points"].as_array().unwrap();
    assert!(pts.len() >= 5 && pts.len() <= 6, "{}", pts.len());
    assert!(pts[0]["ts_ms"].as_i64().unwrap() < pts[1]["ts_ms"].as_i64().unwrap());
    let s = c.get("/api/v1/metrics/history?source=5").await.json;
    assert_eq!(s["points"][0]["cpu_pct"], 7.0);
    assert_eq!(s["points"][0]["mem_pct"], 8.0);
}

#[tokio::test]
async fn history_task_records_live_metrics() {
    use loghub_hub::ingest::LiveEvent;
    use loghub_hub::store::HostId;
    let c = ctx();
    let _task = loghub_hub::history::spawn(&c.state);
    let hm = HostMetrics {
        ts_ms: now_ms(),
        cpu_pct: 3.0,
        mem_pct: 4.0,
        mem_used_bytes: 1,
        mem_total_bytes: 2,
    };
    c.state
        .live
        .send(LiveEvent::Metrics {
            host: HostId("h".into()),
            origin: Origin::Collector,
            host_metrics: hm,
            sources: Vec::new().into(),
        })
        .unwrap();
    for _ in 0..100 {
        let r = c.get("/api/v1/metrics/history?guest=h").await.json;
        if r["points"].as_array().is_some_and(|p| p.len() == 1) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("point never recorded");
}

// ---------------------------------------------------------------------------
// Prometheus, API settings, CORS

impl Ctx {
    /// Session `PUT /api/v1/settings/api`.
    async fn put_api(&self, body: Value) -> common::Resp {
        let (cookie, csrf) = seed_session(&self.state);
        Req::new(Method::PUT, "/api/v1/settings/api")
            .cookie(&cookie)
            .csrf(&csrf)
            .json(body)
            .send(&self.app)
            .await
    }

    async fn allow(&self, origins: &[&str]) {
        let r = self
            .put_api(serde_json::json!({
                "prometheus_enabled": true,
                "allowed_origins": origins,
            }))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    }

    async fn get_origin(&self, uri: &str, origin: &str) -> common::Resp {
        let t = self.token(&[Scope::ReadMetrics]);
        Req::new(Method::GET, uri)
            .bearer(&t)
            .header("origin", origin)
            .send(&self.app)
            .await
    }
}

#[tokio::test]
async fn prometheus_text_parses() {
    let c = ctx();
    c.fixture();
    let host = c
        .state
        .store
        .create_standalone_host("we\"ird\\name")
        .unwrap();
    c.state
        .store
        .upsert_sources(&host, &[common::source("docker:x", None)])
        .unwrap();
    let r = c.get("/api/v1/metrics").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.headers.get("content-type").unwrap(),
        "text/plain; version=0.0.4"
    );
    assert!(r.no_store());
    let line_re = |l: &str| {
        let Some((head, val)) = l.rsplit_once(' ') else {
            return false;
        };
        let Some((name, labels)) = head.split_once('{') else {
            return false;
        };
        name.chars().all(|c| c.is_ascii_lowercase() || c == '_')
            && labels.ends_with('}')
            && !val.is_empty()
            && val
                .chars()
                .all(|c| c.is_ascii_digit() || ".eE+-".contains(c))
    };
    for l in r.text.lines().filter(|l| !l.starts_with('#')) {
        assert!(line_re(l), "bad line: {l}");
    }
    for fam in [
        "loghub_guest_up",
        "loghub_guest_cpu_percent",
        "loghub_guest_memory_percent",
        "loghub_container_up",
        "loghub_container_cpu_percent",
        "loghub_container_memory_percent",
        "loghub_collector_online",
        "loghub_container_log_errors_last_hour",
    ] {
        assert!(r.text.contains(&format!("# HELP {fam} ")), "{fam}");
        assert!(r.text.contains(&format!("# TYPE {fam} gauge")), "{fam}");
    }
    assert!(
        r.text
            .contains(r#"loghub_guest_up{guest="vm-a",kind="qemu",node="pve1",vmid="101"} 1"#),
        "{}",
        r.text
    );
    assert!(
        r.text
            .contains(r#"loghub_guest_up{guest="vm-b",kind="qemu",node="pve1",vmid="102"} 0"#)
    );
    assert!(
        r.text.contains(
            r#"loghub_container_log_errors_last_hour{guest="docker-main",node="",container="api"} 1"#
        ),
        "{}",
        r.text
    );
    assert!(r.text.contains(r#"guest="we\"ird\\name""#), "{}", r.text);
    assert!(
        r.text.contains(
            r#"loghub_container_up{guest="docker-main",node="",container="api",stack="web"} 1"#
        ),
        "{}",
        r.text
    );
}

#[tokio::test]
async fn prometheus_keeps_same_named_guests_on_two_nodes_apart() {
    let c = ctx();
    let a = guest(101, GuestKind::Lxc, "web", "running", Some(1.0), Some(2.0));
    let mut b = a.clone();
    b.node = "pve2".into();
    b.vmid = 201;
    c.state.store.upsert_proxmox_guests(&[a, b]).unwrap();
    let r = c.get("/api/v1/metrics").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let mut up: Vec<&str> = r
        .text
        .lines()
        .filter(|l| l.starts_with("loghub_guest_up{"))
        .collect();
    up.sort_unstable();
    assert_eq!(
        up,
        [
            r#"loghub_guest_up{guest="web",kind="lxc",node="pve1",vmid="101"} 1"#,
            r#"loghub_guest_up{guest="web",kind="lxc",node="pve2",vmid="201"} 1"#,
        ],
        "{}",
        r.text
    );
}

#[tokio::test]
async fn prometheus_can_be_disabled() {
    let c = ctx();
    let r = c.get("/api/v1/metrics").await;
    assert_eq!(r.status, StatusCode::OK);
    let r = c
        .put_api(serde_json::json!({"prometheus_enabled": false, "allowed_origins": []}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = c.get("/api/v1/metrics").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.json["error"], "disabled");
}

#[tokio::test]
async fn api_settings_validate_origins() {
    let c = ctx();
    let (cookie, csrf) = seed_session(&c.state);
    let g = Req::new(Method::GET, "/api/v1/settings/api")
        .cookie(&cookie)
        .send(&c.app)
        .await;
    assert_eq!(g.status, StatusCode::OK);
    assert_eq!(g.json["prometheus_enabled"], true);
    assert_eq!(g.json["allowed_origins"], serde_json::json!([]));
    for bad in [
        "ftp://a.example",
        "http://a.example/path",
        "http://a.example/",
        "a.example",
        "http://",
        "http://a.example?x=1",
        "http://u@a.example",
        "*",
        "",
    ] {
        let r = c
            .put_api(serde_json::json!({"prometheus_enabled": true, "allowed_origins": [bad]}))
            .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(r.json["error"], "invalid_origin", "{bad}");
    }
    let many: Vec<String> = (0..33).map(|i| format!("https://h{i}.example")).collect();
    let r = c
        .put_api(serde_json::json!({"prometheus_enabled": true, "allowed_origins": many}))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = c
        .put_api(serde_json::json!({
            "prometheus_enabled": false,
            "allowed_origins": ["https://a.example", "http://127.0.0.1:8080"]
        }))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let g = Req::new(Method::GET, "/api/v1/settings/api")
        .cookie(&cookie)
        .send(&c.app)
        .await;
    assert_eq!(g.json["prometheus_enabled"], false);
    assert_eq!(
        g.json["allowed_origins"],
        serde_json::json!(["https://a.example", "http://127.0.0.1:8080"])
    );
    // Session with CSRF required; a token is not enough.
    let t = c.token(&[Scope::Admin]);
    let r = Req::new(Method::PUT, "/api/v1/settings/api")
        .bearer(&t)
        .json(serde_json::json!({"prometheus_enabled": true, "allowed_origins": []}))
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = Req::new(Method::PUT, "/api/v1/settings/api")
        .cookie(&cookie)
        .json(serde_json::json!({"prometheus_enabled": true, "allowed_origins": []}))
        .send(&c.app)
        .await;
    assert!(r.status.is_client_error());
    let _ = csrf;
}

#[tokio::test]
async fn cors_allowed_origin_gets_headers() {
    let c = ctx();
    c.allow(&["https://widget.example"]).await;
    for uri in [
        "/api/v1/summary",
        "/api/v1/guests",
        "/api/v1/containers",
        "/api/v1/metrics/history?guest=x",
        "/api/v1/metrics",
    ] {
        let r = c.get_origin(uri, "https://widget.example").await;
        assert_eq!(
            r.headers.get("access-control-allow-origin").unwrap(),
            "https://widget.example",
            "{uri}"
        );
        assert_eq!(r.headers.get("vary").unwrap(), "Origin", "{uri}");
    }
    // Errors carry the headers too, so a widget can read them.
    let r = Req::new(Method::GET, "/api/v1/summary")
        .header("origin", "https://widget.example")
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.headers.contains_key("access-control-allow-origin"));
    // Preflight carries no Authorization.
    for uri in [
        "/api/v1/summary",
        "/api/v1/stream",
        "/api/v1/sources/1/logs",
    ] {
        let r = Req::new(Method::OPTIONS, uri)
            .header("origin", "https://widget.example")
            .header("access-control-request-method", "GET")
            .header("access-control-request-headers", "authorization")
            .send(&c.app)
            .await;
        assert_eq!(r.status, StatusCode::NO_CONTENT, "{uri}");
        let h = &r.headers;
        assert_eq!(
            h.get("access-control-allow-origin").unwrap(),
            "https://widget.example"
        );
        assert_eq!(h.get("access-control-allow-methods").unwrap(), "GET");
        assert_eq!(
            h.get("access-control-allow-headers").unwrap(),
            "Authorization"
        );
        assert_eq!(h.get("access-control-max-age").unwrap(), "600");
        assert_eq!(h.get("vary").unwrap(), "Origin");
    }
}

#[tokio::test]
async fn api_settings_cached_and_replaced_on_put() {
    let c = ctx();
    let origin = "https://dash.example:3000";
    c.allow(&[origin]).await;
    // Written behind the hub's back: the cached settings stay in force,
    // so requests do not read the store.
    c.state
        .store
        .set_setting(
            loghub_hub::api::settings::API_SETTING,
            &serde_json::json!({"prometheus_enabled": false, "allowed_origins": []}),
        )
        .unwrap();
    let r = c.get_origin("/api/v1/summary", origin).await;
    assert_eq!(r.headers["access-control-allow-origin"], origin);
    assert_eq!(c.get("/api/v1/metrics").await.status, StatusCode::OK);
    // A PUT replaces the cache at once.
    let r = c
        .put_api(serde_json::json!({ "prometheus_enabled": false, "allowed_origins": [] }))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = c.get_origin("/api/v1/summary", origin).await;
    assert!(r.headers.get("access-control-allow-origin").is_none());
    assert_eq!(c.get("/api/v1/metrics").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn cors_unlisted_origin_gets_none() {
    let c = ctx();
    // Default: nothing allowed.
    let r = c
        .get_origin("/api/v1/summary", "https://widget.example")
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.headers.contains_key("access-control-allow-origin"));
    c.allow(&["https://widget.example"]).await;
    for o in ["https://evil.example", "http://widget.example", "null"] {
        let r = c.get_origin("/api/v1/summary", o).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(
            !r.headers.contains_key("access-control-allow-origin"),
            "{o}"
        );
        let p = Req::new(Method::OPTIONS, "/api/v1/summary")
            .header("origin", o)
            .header("access-control-request-method", "GET")
            .send(&c.app)
            .await;
        assert_ne!(p.status, StatusCode::NO_CONTENT, "{o}");
        assert!(
            !p.headers.contains_key("access-control-allow-origin"),
            "{o}"
        );
    }
    // No Origin header: no CORS headers.
    let r = c.get("/api/v1/summary").await;
    assert!(!r.headers.contains_key("access-control-allow-origin"));
}

#[tokio::test]
async fn cors_never_sends_credentials() {
    let c = ctx();
    c.allow(&["https://widget.example"]).await;
    let r = c
        .get_origin("/api/v1/summary", "https://widget.example")
        .await;
    assert!(!r.headers.contains_key("access-control-allow-credentials"));
    let p = Req::new(Method::OPTIONS, "/api/v1/summary")
        .header("origin", "https://widget.example")
        .header("access-control-request-method", "GET")
        .send(&c.app)
        .await;
    assert_eq!(p.status, StatusCode::NO_CONTENT);
    assert!(!p.headers.contains_key("access-control-allow-credentials"));
}

#[tokio::test]
async fn cors_not_on_settings_routes() {
    let c = ctx();
    c.allow(&["https://widget.example"]).await;
    let (cookie, _) = seed_session(&c.state);
    for uri in [
        "/api/v1/settings/api",
        "/api/v1/tokens",
        "/api/v1/settings/appearance",
    ] {
        let r = Req::new(Method::GET, uri)
            .cookie(&cookie)
            .header("origin", "https://widget.example")
            .send(&c.app)
            .await;
        assert!(
            !r.headers.contains_key("access-control-allow-origin"),
            "{uri}"
        );
        let p = Req::new(Method::OPTIONS, uri)
            .header("origin", "https://widget.example")
            .header("access-control-request-method", "GET")
            .send(&c.app)
            .await;
        assert_ne!(p.status, StatusCode::NO_CONTENT, "{uri}");
        assert!(
            !p.headers.contains_key("access-control-allow-origin"),
            "{uri}"
        );
    }
}
