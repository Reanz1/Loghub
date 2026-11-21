//! Integration tests for hub login, setup code and sessions.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::middleware;
use axum::routing::get;
use loghub_hub::auth::{self, Session};
use loghub_hub::crypto::tokens;
use loghub_hub::state::AppState;
use loghub_hub::store::{SessionRow, SqliteStore};
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn new_state() -> AppState {
    AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()))
}

async fn pong(s: Session) -> &'static str {
    assert!(!s.csrf.is_empty());
    "pong"
}

/// Auth routes plus test-only routes: `/api/v1/ping` (all methods) behind
/// `require_session`, and `/api/v1/unlayered` using `Session` without it.
fn app(state: &AppState) -> Router {
    let protected = Router::new()
        .route(
            "/api/v1/ping",
            get(pong).post(pong).put(pong).patch(pong).delete(pong),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_session,
        ));
    Router::new()
        .merge(auth::router())
        .merge(protected)
        .route("/api/v1/unlayered", get(pong).post(pong))
        .with_state(state.clone())
}

fn code(state: &AppState) -> String {
    state
        .setup_code
        .lock()
        .unwrap()
        .clone()
        .expect("setup code")
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    json: Value,
}

impl Resp {
    /// `lh_session=<id>` from Set-Cookie, ready for a Cookie header.
    fn cookie(&self) -> String {
        let sc = self.set_cookie();
        sc.split(';').next().unwrap().to_string()
    }

    fn set_cookie(&self) -> String {
        self.headers
            .get(header::SET_COOKIE)
            .expect("set-cookie")
            .to_str()
            .unwrap()
            .to_string()
    }

    fn csrf(&self) -> String {
        self.json["csrf"].as_str().expect("csrf").to_string()
    }
}

struct Call {
    method: Method,
    uri: String,
    ip: Option<[u8; 4]>,
    cookie: Option<String>,
    csrf: Option<String>,
    body: Option<Value>,
}

fn call(method: Method, uri: &str) -> Call {
    Call {
        method,
        uri: uri.to_string(),
        ip: Some([10, 0, 0, 1]),
        cookie: None,
        csrf: None,
        body: None,
    }
}

impl Call {
    fn ip(mut self, ip: [u8; 4]) -> Self {
        self.ip = Some(ip);
        self
    }
    fn no_ip(mut self) -> Self {
        self.ip = None;
        self
    }
    fn cookie(mut self, c: &str) -> Self {
        self.cookie = Some(c.to_string());
        self
    }
    fn csrf(mut self, c: &str) -> Self {
        self.csrf = Some(c.to_string());
        self
    }
    fn json(mut self, v: Value) -> Self {
        self.body = Some(v);
        self
    }

    async fn send(self, app: &Router) -> Resp {
        let mut b = Request::builder().method(self.method).uri(self.uri);
        if let Some(c) = &self.cookie {
            b = b.header(header::COOKIE, c);
        }
        if let Some(c) = &self.csrf {
            b = b.header("x-csrf-token", c);
        }
        let mut req = match self.body {
            Some(v) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => b.body(Body::empty()).unwrap(),
        };
        if let Some(ip) = self.ip {
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from((ip, 40000))));
        }
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        Resp {
            status,
            headers,
            json,
        }
    }
}

async fn setup(app: &Router, state: &AppState) -> Resp {
    let r = call(Method::POST, "/api/v1/setup")
        .json(json!({"code": code(state), "username": "admin", "password": PASSWORD}))
        .send(app)
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{:?}", r.json);
    r
}

async fn login(app: &Router, username: &str, password: &str, ip: [u8; 4]) -> Resp {
    call(Method::POST, "/api/v1/auth/login")
        .ip(ip)
        .json(json!({"username": username, "password": password}))
        .send(app)
        .await
}

#[tokio::test]
async fn setup_code_shape() {
    let state = new_state();
    let c = code(&state);
    assert_eq!(c.len(), 9);
    assert_eq!(&c[4..5], "-");
    let alphabet = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    assert!(
        c.chars()
            .filter(|&ch| ch != '-')
            .all(|ch| alphabet.contains(ch))
    );
    assert_eq!(state.current_setup_code(), Some(c));
}

#[tokio::test]
async fn setup_with_code_then_login() {
    let state = new_state();
    let app = app(&state);

    let st = call(Method::GET, "/api/v1/auth/state").send(&app).await;
    assert_eq!(st.status, StatusCode::OK);
    assert_eq!(
        st.json,
        json!({"setup_required": true, "logged_in": false, "csrf": null})
    );

    setup(&app, &state).await;

    let r = login(&app, "admin", PASSWORD, [10, 0, 0, 1]).await;
    assert_eq!(r.status, StatusCode::OK);
    let csrf = r.csrf();
    let cookie = r.cookie();

    let st = call(Method::GET, "/api/v1/auth/state")
        .cookie(&cookie)
        .send(&app)
        .await;
    assert_eq!(
        st.json,
        json!({"setup_required": false, "logged_in": true, "csrf": csrf})
    );

    let p = call(Method::POST, "/api/v1/ping")
        .cookie(&cookie)
        .csrf(&csrf)
        .send(&app)
        .await;
    assert_eq!(p.status, StatusCode::OK);
}

#[tokio::test]
async fn setup_logs_in_and_clears_code() {
    let state = new_state();
    let app = app(&state);
    let r = setup(&app, &state).await;
    let csrf = r.csrf();
    let cookie = r.cookie();
    assert!(state.setup_code.lock().unwrap().is_none());
    assert_eq!(state.current_setup_code(), None);
    let admin = state.store.admin().unwrap().unwrap();
    assert_eq!(admin.username, "admin");
    assert!(admin.password_hash.starts_with("$argon2id$"));
    assert!(!admin.password_hash.contains(PASSWORD));

    let p = call(Method::POST, "/api/v1/ping")
        .cookie(&cookie)
        .csrf(&csrf)
        .send(&app)
        .await;
    assert_eq!(p.status, StatusCode::OK);

    let st = call(Method::GET, "/api/v1/auth/state")
        .cookie(&cookie)
        .send(&app)
        .await;
    assert_eq!(
        st.json,
        json!({"setup_required": false, "logged_in": true, "csrf": csrf})
    );
}

#[tokio::test]
async fn wrong_setup_code_403() {
    let state = new_state();
    let app = app(&state);
    let real = code(&state);
    let wrong = if real == "AAAA-AAAA" {
        "BBBB-BBBB"
    } else {
        "AAAA-AAAA"
    };
    let r = call(Method::POST, "/api/v1/setup")
        .json(json!({"code": wrong, "username": "admin", "password": PASSWORD}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json, json!({"error": "bad_setup_code"}));
    assert!(r.headers.get(header::SET_COOKIE).is_none());
    assert!(state.store.admin().unwrap().is_none());
    assert_eq!(code(&state), real);
}

#[tokio::test]
async fn setup_twice_409() {
    let state = new_state();
    let app = app(&state);
    setup(&app, &state).await;
    let r = call(Method::POST, "/api/v1/setup")
        .json(json!({"code": "AAAA-AAAA", "username": "evil", "password": PASSWORD}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json, json!({"error": "already_set_up"}));
    assert_eq!(state.store.admin().unwrap().unwrap().username, "admin");
}

#[tokio::test]
async fn short_password_422() {
    let state = new_state();
    let app = app(&state);
    let r = call(Method::POST, "/api/v1/setup")
        .json(json!({"code": code(&state), "username": "admin", "password": "elevenchars"}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "password_too_short"}));
    assert!(state.store.admin().unwrap().is_none());
    // The code is still valid after a validation error.
    assert!(state.current_setup_code().is_some());
}

#[tokio::test]
async fn long_password_and_bad_username_422() {
    let state = new_state();
    let app = app(&state);
    let long = "x".repeat(1025);
    let r = call(Method::POST, "/api/v1/setup")
        .json(json!({"code": code(&state), "username": "admin", "password": long}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "password_too_long"}));

    for bad in ["   ", &"u".repeat(65)] {
        let r = call(Method::POST, "/api/v1/setup")
            .json(json!({"code": code(&state), "username": bad, "password": PASSWORD}))
            .send(&app)
            .await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(r.json, json!({"error": "invalid_username"}));
    }
    assert!(state.store.admin().unwrap().is_none());

    // Username is trimmed and stored as given; compare is case-sensitive.
    let r = call(Method::POST, "/api/v1/setup")
        .json(json!({"code": code(&state), "username": "  Admin ", "password": PASSWORD}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(state.store.admin().unwrap().unwrap().username, "Admin");
    assert_eq!(
        login(&app, " Admin", PASSWORD, [10, 0, 0, 2]).await.status,
        StatusCode::OK
    );
    assert_eq!(
        login(&app, "admin", PASSWORD, [10, 0, 0, 2]).await.status,
        StatusCode::UNAUTHORIZED
    );
    let r = login(&app, "Admin", &"x".repeat(1025), [10, 0, 0, 2]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json, json!({"error": "password_too_long"}));
}

#[tokio::test]
async fn login_wrong_password_401_same_body_as_unknown_user() {
    let state = new_state();
    let app = app(&state);

    // Before setup: no admin at all.
    let none = login(&app, "admin", PASSWORD, [10, 0, 0, 3]).await;
    assert_eq!(none.status, StatusCode::UNAUTHORIZED);

    setup(&app, &state).await;
    let wrong_pw = login(&app, "admin", "wrong password!!", [10, 0, 0, 4]).await;
    let unknown = login(&app, "nobody", PASSWORD, [10, 0, 0, 5]).await;
    for r in [&none, &wrong_pw, &unknown] {
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert_eq!(r.json, json!({"error": "invalid_credentials"}));
        assert!(r.headers.get(header::SET_COOKIE).is_none());
    }
}

#[tokio::test]
async fn sixth_failure_429_with_retry_after() {
    let state = new_state();
    let app = app(&state);
    setup(&app, &state).await;
    let ip = [192, 0, 2, 7];
    for _ in 0..5 {
        let r = login(&app, "admin", "wrong password!!", ip).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    // Blocked even with the right password.
    let r = login(&app, "admin", PASSWORD, ip).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.json, json!({"error": "rate_limited"}));
    let secs: u64 = r.headers[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=900).contains(&secs), "{secs}");

    // Another IP is unaffected, and its success does not unblock the first.
    let other = login(&app, "admin", PASSWORD, [192, 0, 2, 8]).await;
    assert_eq!(other.status, StatusCode::OK);
    let r = login(&app, "admin", PASSWORD, ip).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn failed_setup_codes_count_toward_limit() {
    let state = new_state();
    let app = app(&state);
    let real = code(&state);
    let wrong = if real == "AAAA-AAAA" {
        "BBBB-BBBB"
    } else {
        "AAAA-AAAA"
    };
    let ip = [192, 0, 2, 9];
    for _ in 0..3 {
        let r = call(Method::POST, "/api/v1/setup")
            .ip(ip)
            .json(json!({"code": wrong, "username": "admin", "password": PASSWORD}))
            .send(&app)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    for _ in 0..2 {
        let r = login(&app, "admin", PASSWORD, ip).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    // Sixth failure-capable attempt, even with the right code.
    let r = call(Method::POST, "/api/v1/setup")
        .ip(ip)
        .json(json!({"code": real, "username": "admin", "password": PASSWORD}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.get(header::RETRY_AFTER).is_some());
    assert!(state.store.admin().unwrap().is_none());
}

#[tokio::test]
async fn missing_connect_info_does_not_panic() {
    let state = new_state();
    let app = app(&state);
    let r = call(Method::POST, "/api/v1/auth/login")
        .no_ip()
        .json(json!({"username": "admin", "password": PASSWORD}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn mutation_without_csrf_403() {
    let state = new_state();
    let app = app(&state);
    let r = setup(&app, &state).await;
    let cookie = r.cookie();
    let csrf = r.csrf();

    let no_header = call(Method::POST, "/api/v1/ping")
        .cookie(&cookie)
        .send(&app)
        .await;
    assert_eq!(no_header.status, StatusCode::FORBIDDEN);
    assert_eq!(no_header.json, json!({"error": "csrf"}));

    let wrong = call(Method::POST, "/api/v1/ping")
        .cookie(&cookie)
        .csrf("not-the-token")
        .send(&app)
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    assert_eq!(wrong.json, json!({"error": "csrf"}));

    let ok = call(Method::POST, "/api/v1/ping")
        .cookie(&cookie)
        .csrf(&csrf)
        .send(&app)
        .await;
    assert_eq!(ok.status, StatusCode::OK);

    let anon = call(Method::POST, "/api/v1/ping")
        .csrf(&csrf)
        .send(&app)
        .await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
    assert_eq!(anon.json, json!({"error": "unauthorized"}));
}

#[tokio::test]
async fn cookie_flags_present() {
    let state = new_state();
    let app = app(&state);
    let r = setup(&app, &state).await;
    let sc = r.set_cookie();
    let id = sc
        .strip_prefix("lh_session=")
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(id.len(), 43);
    assert_eq!(
        sc,
        format!("lh_session={id}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=604800")
    );
    // Stored by SHA-256, never in the clear.
    let row = state.store.session(&tokens::hash(id)).unwrap().unwrap();
    assert_eq!(row.csrf, r.csrf());
    assert!(row.expires_ms - row.created_ms <= 7 * DAY_MS);

    let l = login(&app, "admin", PASSWORD, [10, 0, 0, 1]).await;
    let lsc = l.set_cookie();
    assert!(lsc.ends_with("; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=604800"));
}

#[tokio::test]
async fn logout_clears_cookie_and_session() {
    let state = new_state();
    let app = app(&state);
    let r = setup(&app, &state).await;
    let cookie = r.cookie();
    let csrf = r.csrf();
    let id = cookie.strip_prefix("lh_session=").unwrap().to_string();

    let no_csrf = call(Method::POST, "/api/v1/auth/logout")
        .cookie(&cookie)
        .send(&app)
        .await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
    assert!(state.store.session(&tokens::hash(&id)).unwrap().is_some());

    let out = call(Method::POST, "/api/v1/auth/logout")
        .cookie(&cookie)
        .csrf(&csrf)
        .send(&app)
        .await;
    assert_eq!(out.status, StatusCode::NO_CONTENT);
    let sc = out.set_cookie();
    assert!(sc.starts_with("lh_session=;"), "{sc}");
    assert!(sc.contains("Max-Age=0"));
    assert!(state.store.session(&tokens::hash(&id)).unwrap().is_none());

    let p = call(Method::POST, "/api/v1/ping")
        .cookie(&cookie)
        .csrf(&csrf)
        .send(&app)
        .await;
    assert_eq!(p.status, StatusCode::UNAUTHORIZED);
}

fn insert_session(state: &AppState, created_ms: i64, expires_ms: i64) -> (String, String) {
    let (id, hash) = tokens::new_session_id();
    let csrf = "test-csrf-token".to_string();
    state
        .store
        .create_session(&SessionRow {
            id_hash: hash,
            csrf: csrf.clone(),
            created_ms,
            expires_ms,
            last_seen_ms: created_ms,
        })
        .unwrap();
    (format!("lh_session={id}"), csrf)
}

#[tokio::test]
async fn expired_session_401() {
    let state = new_state();
    let app = app(&state);
    let now = now_ms();

    // Sliding expiry passed.
    let (cookie, csrf) = insert_session(&state, now - 8 * DAY_MS, now - DAY_MS);
    let r = call(Method::POST, "/api/v1/ping")
        .cookie(&cookie)
        .csrf(&csrf)
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.json, json!({"error": "unauthorized"}));
    let id = cookie.strip_prefix("lh_session=").unwrap();
    assert!(state.store.session(&tokens::hash(id)).unwrap().is_none());

    // Absolute 30-day cap passed, even if the sliding expiry is ahead.
    let (cookie, csrf) = insert_session(&state, now - 31 * DAY_MS, now + DAY_MS);
    let r = call(Method::POST, "/api/v1/ping")
        .cookie(&cookie)
        .csrf(&csrf)
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let id = cookie.strip_prefix("lh_session=").unwrap();
    assert!(state.store.session(&tokens::hash(id)).unwrap().is_none());

    // auth/state reports logged out for an expired session.
    let (cookie, _) = insert_session(&state, now - 8 * DAY_MS, now - DAY_MS);
    let st = call(Method::GET, "/api/v1/auth/state")
        .cookie(&cookie)
        .send(&app)
        .await;
    assert_eq!(st.json["logged_in"], json!(false));
    assert_eq!(st.json["csrf"], Value::Null);
}

#[tokio::test]
async fn session_slides_but_not_past_absolute_cap() {
    let state = new_state();
    let app = app(&state);
    let now = now_ms();

    // Near the sliding end: a request extends it to now + 7 days.
    let (cookie, csrf) = insert_session(&state, now - 6 * DAY_MS, now + 1000);
    let r = call(Method::POST, "/api/v1/ping")
        .cookie(&cookie)
        .csrf(&csrf)
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let id = cookie.strip_prefix("lh_session=").unwrap();
    let row = state.store.session(&tokens::hash(id)).unwrap().unwrap();
    assert!(row.expires_ms >= now + 7 * DAY_MS - 60_000);
    assert!(row.last_seen_ms >= now);

    // Near the absolute cap: extension stops at created + 30 days.
    let created = now - 29 * DAY_MS;
    let (cookie, csrf) = insert_session(&state, created, now + 1000);
    let r = call(Method::POST, "/api/v1/ping")
        .cookie(&cookie)
        .csrf(&csrf)
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let id = cookie.strip_prefix("lh_session=").unwrap();
    let row = state.store.session(&tokens::hash(id)).unwrap().unwrap();
    assert_eq!(row.expires_ms, created + 30 * DAY_MS);
}

#[tokio::test]
async fn malformed_json_400() {
    let state = new_state();
    let app = app(&state);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{not json"))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let b = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(v, json!({"error": "bad_request"}));
}

#[tokio::test]
async fn csrf_required_only_for_mutating_methods() {
    let state = new_state();
    let app = app(&state);
    let r = setup(&app, &state).await;
    let cookie = r.cookie();
    let csrf = r.csrf();

    let g = call(Method::GET, "/api/v1/ping")
        .cookie(&cookie)
        .send(&app)
        .await;
    assert_eq!(g.status, StatusCode::OK);

    for m in [Method::PUT, Method::PATCH, Method::DELETE, Method::POST] {
        let r = call(m.clone(), "/api/v1/ping")
            .cookie(&cookie)
            .send(&app)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{m}");
        assert_eq!(r.json, json!({"error": "csrf"}), "{m}");
        let ok = call(m.clone(), "/api/v1/ping")
            .cookie(&cookie)
            .csrf(&csrf)
            .send(&app)
            .await;
        assert_eq!(ok.status, StatusCode::OK, "{m}");
    }

    let anon = call(Method::GET, "/api/v1/ping").send(&app).await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn session_extractor_fails_closed_without_layer() {
    let state = new_state();
    let app = app(&state);
    let r = setup(&app, &state).await;
    let cookie = r.cookie();
    let csrf = r.csrf();
    for m in [Method::GET, Method::POST] {
        let u = call(m.clone(), "/api/v1/unlayered")
            .cookie(&cookie)
            .csrf(&csrf)
            .send(&app)
            .await;
        assert_eq!(u.status, StatusCode::UNAUTHORIZED, "{m}");
        assert_eq!(u.json, json!({"error": "unauthorized"}), "{m}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_setup_one_wins() {
    let state = new_state();
    let app = app(&state);
    let c = code(&state);
    let req = |user: &str, ip: [u8; 4]| {
        call(Method::POST, "/api/v1/setup")
            .ip(ip)
            .json(json!({"code": c, "username": user, "password": PASSWORD}))
    };
    let (a, b) = tokio::join!(
        req("alice", [10, 1, 0, 1]).send(&app),
        req("bob", [10, 1, 0, 2]).send(&app)
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
    let loser = if a.status == StatusCode::CONFLICT {
        &a
    } else {
        &b
    };
    assert_eq!(loser.json, json!({"error": "already_set_up"}));
    assert!(loser.headers.get(header::SET_COOKIE).is_none());
    let winner = if a.status == StatusCode::CREATED {
        "alice"
    } else {
        "bob"
    };
    assert_eq!(state.store.admin().unwrap().unwrap().username, winner);
    assert_eq!(state.current_setup_code(), None);
}

#[tokio::test]
async fn setup_code_cleared_when_admin_already_exists() {
    let state = new_state();
    let app = app(&state);
    let c = code(&state);
    // An admin appears behind the hub's back (e.g. a concurrent setup).
    state.store.create_admin("other", "$argon2id$x").unwrap();
    let r = call(Method::POST, "/api/v1/setup")
        .json(json!({"code": c, "username": "admin", "password": PASSWORD}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json, json!({"error": "already_set_up"}));
    assert_eq!(state.current_setup_code(), None);
}
