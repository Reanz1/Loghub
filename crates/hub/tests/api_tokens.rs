//! Integration tests for bearer-or-session API auth and token management.

use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode, header};
use loghub_hub::auth::scope::Scope;
use loghub_hub::crypto::tokens;
use loghub_hub::state::AppState;
use loghub_hub::store::SqliteStore;
use serde_json::{Value, json};

mod common;

use common::{Req, Resp, now_ms, seed_session};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

struct Ctx {
    state: AppState,
    app: Router,
    cookie: String,
    csrf: String,
}

fn ctx() -> Ctx {
    let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
    let (cookie, csrf) = seed_session(&state);
    let app = loghub_hub::api::router(state.clone());
    Ctx {
        state,
        app,
        cookie,
        csrf,
    }
}

impl Ctx {
    fn session(&self, method: Method, uri: &str) -> Req {
        Req::new(method, uri).cookie(&self.cookie).csrf(&self.csrf)
    }

    async fn create(&self, body: Value) -> Resp {
        self.session(Method::POST, "/api/v1/tokens")
            .json(body)
            .send(&self.app)
            .await
    }

    /// Creates a token through the API; returns `(secret, id)`.
    async fn token(&self, scopes: &[&str]) -> (String, i64) {
        let r = self.create(json!({ "name": "t", "scopes": scopes })).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        (
            r.json["token"].as_str().unwrap().to_string(),
            r.json["info"]["id"].as_i64().unwrap(),
        )
    }

    async fn list(&self) -> Vec<Value> {
        let r = self
            .session(Method::GET, "/api/v1/tokens")
            .send(&self.app)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        r.json["tokens"].as_array().unwrap().clone()
    }

    async fn bearer_get(&self, token: &str, ip: [u8; 4]) -> Resp {
        Req::new(Method::GET, "/api/v1/tokens")
            .bearer(token)
            .ip(ip)
            .send(&self.app)
            .await
    }
}

#[tokio::test]
async fn session_creates_lists_revokes_token() {
    let c = ctx();
    let before = now_ms();
    let r = c
        .create(
            json!({ "name": "  kde widget  ", "scopes": ["read:metrics"], "expires_in_days": 30 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert!(r.no_store());
    let token = r.json["token"].as_str().unwrap();
    assert!(token.starts_with("lht_"));
    assert_eq!(token.len(), 47);
    let info = &r.json["info"];
    let id = info["id"].as_i64().unwrap();
    assert_eq!(info["name"], "kde widget");
    assert_eq!(info["scopes"], json!(["read:metrics"]));
    let created = info["created_ms"].as_i64().unwrap();
    assert!(created >= before && created <= now_ms());
    assert_eq!(info["expires_ms"].as_i64().unwrap(), created + 30 * DAY_MS);
    assert_eq!(info["last_used_ms"], Value::Null);
    assert_eq!(info["revoked"], false);

    let list = c.list().await;
    assert_eq!(list, vec![info.clone()]);

    let del = |uri: String| c.session(Method::DELETE, &uri).send(&c.app);
    let r = del(format!("/api/v1/tokens/{id}")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    let list = c.list().await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["revoked"], true);
    // A second revoke, an unknown id and a non-numeric id are all 404.
    for uri in [
        format!("/api/v1/tokens/{id}"),
        format!("/api/v1/tokens/{}", id + 100),
        "/api/v1/tokens/abc".to_string(),
    ] {
        let r = del(uri.clone()).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{uri}: {}", r.text);
        assert_eq!(r.json, json!({ "error": "not_found" }));
    }
}

#[tokio::test]
async fn create_validates_and_dedupes() {
    let c = ctx();
    let r = c
        .create(json!({ "name": "x", "scopes": ["read:logs", "read:logs", "admin"] }))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.json["info"]["scopes"], json!(["read:logs", "admin"]));
    assert_eq!(r.json["info"]["expires_ms"], Value::Null);
    let r = c
        .create(json!({ "name": "x".repeat(64), "scopes": ["admin"], "expires_in_days": 3650 }))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);

    let cases = [
        (
            json!({ "name": "   ", "scopes": ["admin"] }),
            "invalid_name",
        ),
        (
            json!({ "name": "x".repeat(65), "scopes": ["admin"] }),
            "invalid_name",
        ),
        (json!({ "name": "x", "scopes": [] }), "invalid_scope"),
        (
            json!({ "name": "x", "scopes": ["read:everything"] }),
            "invalid_scope",
        ),
        (
            json!({ "name": "x", "scopes": ["admin"], "expires_in_days": 0 }),
            "invalid_expiry",
        ),
        (
            json!({ "name": "x", "scopes": ["admin"], "expires_in_days": 3651 }),
            "invalid_expiry",
        ),
    ];
    for (body, code) in cases {
        let r = c.create(body.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{body}: {}", r.text);
        assert_eq!(r.json, json!({ "error": code }), "{body}");
    }
    assert_eq!(c.list().await.len(), 2);
}

#[tokio::test]
async fn token_secret_only_returned_once() {
    let c = ctx();
    let (token, _) = c.token(&["admin"]).await;
    let r = c.session(Method::GET, "/api/v1/tokens").send(&c.app).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.text.contains("lht_"), "{}", r.text);
    assert!(!r.text.contains(&token[4..]));
    assert!(!r.text.contains("hash"));
    // Bearer listing never shows it either.
    let r = c.bearer_get(&token, [192, 0, 2, 1]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(!r.text.contains("lht_"), "{}", r.text);
}

#[tokio::test]
async fn bearer_without_scope_gets_403() {
    let c = ctx();
    let (metrics, _) = c.token(&["read:metrics", "read:logs"]).await;
    let r = c.bearer_get(&metrics, [192, 0, 2, 1]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    assert_eq!(r.json, json!({ "error": "scope", "needed": "admin" }));
    let r = Req::new(Method::POST, "/api/v1/tokens")
        .bearer(&metrics)
        .json(json!({ "name": "x", "scopes": ["admin"] }))
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    assert_eq!(c.list().await.len(), 1);

    let (admin, _) = c.token(&["admin"]).await;
    let r = c.bearer_get(&admin, [192, 0, 2, 1]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["tokens"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn ui_routes_still_need_a_session() {
    let c = ctx();
    let (admin, _) = c.token(&["admin"]).await;
    let r = Req::new(Method::GET, "/api/v1/collectors")
        .bearer(&admin)
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);
}

#[tokio::test]
async fn revoked_and_expired_tokens_get_401() {
    let c = ctx();
    let (revoked, id) = c.token(&["admin"]).await;
    assert_eq!(
        c.bearer_get(&revoked, [192, 0, 2, 1]).await.status,
        StatusCode::OK
    );
    let r = c
        .session(Method::DELETE, &format!("/api/v1/tokens/{id}"))
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    let (expired, hash) = tokens::new_api_token();
    let now = now_ms();
    c.state
        .store
        .create_api_token("old", &hash, &[Scope::Admin], Some(now - 1), now - DAY_MS)
        .unwrap();

    let malformed = "lht_short".to_string();
    let unknown = tokens::new_api_token().0;
    for (i, (what, t)) in [
        ("revoked", &revoked),
        ("expired", &expired),
        ("unknown", &unknown),
        ("malformed", &malformed),
    ]
    .into_iter()
    .enumerate()
    {
        // Each from its own address so the limiter stays out of the way.
        let r = c.bearer_get(t, [192, 0, 2, 50 + i as u8]).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{what}: {}", r.text);
        assert_eq!(r.json, json!({ "error": "unauthorized" }), "{what}");
        assert!(r.no_store(), "{what}");
    }
}

#[tokio::test]
async fn revoked_token_polling_does_not_lock_out_its_ip() {
    let c = ctx();
    let (stale, id) = c.token(&["admin"]).await;
    let r = c
        .session(Method::DELETE, &format!("/api/v1/tokens/{id}"))
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let (expired, hash) = tokens::new_api_token();
    let now = now_ms();
    c.state
        .store
        .create_api_token("old", &hash, &[Scope::Admin], Some(now - 1), now - DAY_MS)
        .unwrap();
    let (good, _) = c.token(&["admin"]).await;
    let ip = [192, 0, 2, 90];
    // A forgotten widget keeps polling with a dead token.
    for i in 0..10 {
        for t in [&stale, &expired] {
            let r = c.bearer_get(t, ip).await;
            assert_eq!(r.status, StatusCode::UNAUTHORIZED, "poll {i}: {}", r.text);
        }
    }
    assert_eq!(c.bearer_get(&good, ip).await.status, StatusCode::OK);
}

#[tokio::test]
async fn failed_last_used_write_does_not_fail_the_request() {
    let dir = common::temp_dir("touch-fail");
    let path = dir.join("hub.db");
    let state = AppState::for_tests(Arc::new(SqliteStore::open(&path).unwrap()));
    let app = loghub_hub::api::router(state.clone());
    let (secret, hash) = tokens::new_api_token();
    state
        .store
        .create_api_token("t", &hash, &[Scope::Admin], None, now_ms())
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_touch BEFORE UPDATE OF last_used_ms ON api_tokens
             BEGIN SELECT RAISE(ABORT, 'read-only'); END;",
        )
        .unwrap();
    let r = Req::new(Method::GET, "/api/v1/tokens")
        .bearer(&secret)
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["tokens"][0]["last_used_ms"], Value::Null);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn bad_bearer_burst_is_rate_limited() {
    let c = ctx();
    let (good, _) = c.token(&["admin"]).await;
    let attacker = [192, 0, 2, 66];
    // Valid requests never count.
    for _ in 0..10 {
        assert_eq!(c.bearer_get(&good, attacker).await.status, StatusCode::OK);
    }
    let bad = tokens::new_api_token().0;
    for i in 0..5 {
        let r = c.bearer_get(&bad, attacker).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "attempt {i}");
    }
    let r = c.bearer_get(&bad, attacker).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{}", r.text);
    assert_eq!(r.json, json!({ "error": "rate_limited" }));
    assert!(r.headers.contains_key(header::RETRY_AFTER));
    // Limited even with a valid token, so a hit cannot be told apart.
    let r = c.bearer_get(&good, attacker).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    // Other clients are unaffected.
    assert_eq!(
        c.bearer_get(&good, [192, 0, 2, 67]).await.status,
        StatusCode::OK
    );
    // The login limiter is separate.
    let r = Req::new(Method::POST, "/api/v1/auth/login")
        .ip(attacker)
        .json(json!({ "username": "admin", "password": "wrong password!" }))
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text);
}

#[tokio::test]
async fn bearer_needs_no_csrf_but_session_post_does() {
    let c = ctx();
    let body = json!({ "name": "x", "scopes": ["read:logs"] });
    let r = Req::new(Method::POST, "/api/v1/tokens")
        .cookie(&c.cookie)
        .json(body.clone())
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text);
    assert_eq!(r.json, json!({ "error": "csrf" }));
    let r = Req::new(Method::POST, "/api/v1/tokens")
        .cookie(&c.cookie)
        .csrf("wrong")
        .json(body.clone())
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let (admin, id) = c.token(&["admin"]).await;
    let r = Req::new(Method::POST, "/api/v1/tokens")
        .bearer(&admin)
        .json(body)
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let r = Req::new(Method::DELETE, &format!("/api/v1/tokens/{id}"))
        .cookie(&c.cookie)
        .send(&c.app)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // No credentials at all.
    let r = Req::new(Method::GET, "/api/v1/tokens").send(&c.app).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.json, json!({ "error": "unauthorized" }));
}

#[tokio::test]
async fn bearer_use_touches_at_most_once_a_minute() {
    let c = ctx();
    let (admin, id) = c.token(&["admin"]).await;
    assert_eq!(
        c.bearer_get(&admin, [192, 0, 2, 1]).await.status,
        StatusCode::OK
    );
    let used = |list: Vec<Value>| {
        list.into_iter().find(|t| t["id"] == id).unwrap()["last_used_ms"].as_i64()
    };
    let first = used(c.list().await).expect("touched on first use");
    assert!(first <= now_ms());
    // Pretend the stored value is old: the next use within a minute of the
    // last touch must not write again.
    c.state.store.touch_api_token(id, 1).unwrap();
    assert_eq!(
        c.bearer_get(&admin, [192, 0, 2, 1]).await.status,
        StatusCode::OK
    );
    assert_eq!(used(c.list().await), Some(1));
}

#[tokio::test]
async fn concurrent_valid_bearers_from_one_ip_are_not_limited() {
    let c = ctx();
    let (good, _) = c.token(&["admin"]).await;
    let ip = [192, 0, 2, 80];
    let reqs = (0..10).map(|_| c.bearer_get(&good, ip));
    for r in futures_util::future::join_all(reqs).await {
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    }
}
