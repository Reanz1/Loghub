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
