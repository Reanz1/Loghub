//! "Forgot password", the forced change after it, and changing the password.

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::http::{Method, StatusCode, header};
use loghub_hub::auth::reset::PasswordReset;
use loghub_hub::state::AppState;
use loghub_hub::store::SqliteStore;
use loghub_mask::{BlockState, Masker};
use serde_json::{Value, json};

mod common;

use common::{Req, Resp};

const PASSWORD: &str = "correct horse battery";
const NEW_PASSWORD: &str = "staple battery horse";

/// Everything the hub logs in this test binary, formatted as `main` does it.
/// Global, so tests tell their lines apart by client IP.
fn logs() -> Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = buf.clone();
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || Sink(sink.clone()))
            .init();
        buf
    })
    .clone()
}

struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The reset lines logged for requests from `ip`.
fn reset_lines(ip: [u8; 4]) -> Vec<String> {
    let needle = format!("from {}.{}.{}.{}:", ip[0], ip[1], ip[2], ip[3]);
    String::from_utf8(logs().lock().unwrap().clone())
        .unwrap()
        .lines()
        .filter(|l| l.contains(&needle))
        .map(str::to_string)
        .collect()
}

fn temporary_in(line: &str) -> String {
    let rest = line.split("temporary password: ").nth(1).expect("password");
    rest.split_whitespace().next().unwrap().to_string()
}

/// A hub with an admin account and the given temporary-password timing.
async fn hub(ttl: Duration, cooldown: Duration) -> (AppState, Router) {
    logs();
    let mut state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
    state.reset = Arc::new(PasswordReset::new(ttl, cooldown));
    let app = loghub_hub::api::router(state.clone());
    let code = state.current_setup_code().unwrap();
    let r = Req::new(Method::POST, "/api/v1/setup")
        .json(json!({"code": code, "username": "admin", "password": PASSWORD}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    (state, app)
}

async fn default_hub() -> (AppState, Router) {
    hub(Duration::from_secs(900), Duration::from_secs(60)).await
}

async fn forgot(app: &Router, ip: [u8; 4]) -> Resp {
    Req::new(Method::POST, "/api/v1/auth/forgot")
        .ip(ip)
        .json(json!({}))
        .send(app)
        .await
}

/// Asks for a temporary password and reads it from the log.
async fn temporary(app: &Router, ip: [u8; 4]) -> String {
    assert_eq!(forgot(app, ip).await.status, StatusCode::OK);
    temporary_in(reset_lines(ip).last().expect("logged"))
}

async fn login(app: &Router, password: &str, ip: [u8; 4]) -> Resp {
    Req::new(Method::POST, "/api/v1/auth/login")
        .ip(ip)
        .json(json!({"username": "admin", "password": password}))
        .send(app)
        .await
}

/// `(cookie, csrf)` of a successful login.
fn session(r: &Resp) -> (String, String) {
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.json);
    let cookie = r.headers[header::SET_COOKIE].to_str().unwrap();
    (
        cookie.split(';').next().unwrap().to_string(),
        r.json["csrf"].as_str().unwrap().to_string(),
    )
}

async fn change(app: &Router, s: &(String, String), body: Value) -> Resp {
    Req::new(Method::POST, "/api/v1/auth/password")
        .cookie(&s.0)
        .csrf(&s.1)
        .json(body)
        .send(app)
        .await
}

async fn state_of(app: &Router, s: &(String, String)) -> Value {
    Req::new(Method::GET, "/api/v1/auth/state")
        .cookie(&s.0)
        .send(app)
        .await
        .json
}

#[tokio::test]
async fn forgot_logs_a_password_the_masker_redacts() {
    let (_state, app) = default_hub().await;
    let ip = [192, 0, 2, 10];
    let r = forgot(&app, ip).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json, json!({"ok": true}));
    assert!(r.no_store());

    let lines = reset_lines(ip);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("WARN"));
    let code = temporary_in(&lines[0]);
    assert_eq!(code.len(), 14, "{code}");

    // The hub's own log is shipped back into Loghub: the stored line must not
    // hold the password, nor any group of it.
    let masked = Masker::builtin()
        .mask(&mut BlockState::default(), &lines[0])
        .into_owned();
    assert!(!masked.contains(&code), "{masked}");
    for group in code.split('-') {
        assert!(!masked.contains(group), "{masked}");
    }
    assert!(masked.contains("temporary password: ••••••"), "{masked}");
}

#[tokio::test]
async fn forgot_cooldown_issues_nothing_new() {
    let (_state, app) = default_hub().await;
    let first = temporary(&app, [192, 0, 2, 11]).await;
    let other = [192, 0, 2, 12];
    let r = forgot(&app, other).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json, json!({"ok": true}));
    assert!(reset_lines(other).is_empty());
    // The first one still works.
    let r = login(&app, &first, [192, 0, 2, 13]).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn forgot_is_rate_limited_per_ip() {
    let (_state, app) = default_hub().await;
    let ip = [192, 0, 2, 14];
    for _ in 0..5 {
        assert_eq!(forgot(&app, ip).await.status, StatusCode::OK);
    }
    let r = forgot(&app, ip).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers.contains_key(header::RETRY_AFTER));
}

#[tokio::test]
async fn forgot_before_setup_issues_nothing() {
    logs();
    let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
    let app = loghub_hub::api::router(state);
    let ip = [192, 0, 2, 15];
    assert_eq!(forgot(&app, ip).await.status, StatusCode::OK);
    assert!(reset_lines(ip).is_empty());
}

#[tokio::test]
async fn temporary_password_works_once_and_keeps_the_real_one() {
    let (_state, app) = default_hub().await;
    let code = temporary(&app, [192, 0, 2, 20]).await;

    // Asking changes nothing for the real password.
    let real = login(&app, PASSWORD, [192, 0, 2, 21]).await;
    assert_eq!(real.json["must_change"], false);

    // Like the setup code, it may be typed in lowercase with stray spaces.
    let typed = format!(" {} ", code.to_lowercase());
    let r = login(&app, &typed, [192, 0, 2, 22]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["must_change"], true);
    let s = session(&r);
    let st = state_of(&app, &s).await;
    assert_eq!(st["must_change"], true);
    assert_eq!(st["username"], "admin");

    let again = login(&app, &code, [192, 0, 2, 23]).await;
    assert_eq!(again.status, StatusCode::UNAUTHORIZED);
    let real = login(&app, PASSWORD, [192, 0, 2, 24]).await;
    assert_eq!(real.status, StatusCode::OK);
}

#[tokio::test]
async fn temporary_password_is_only_for_the_admin() {
    let (_state, app) = default_hub().await;
    let code = temporary(&app, [192, 0, 2, 25]).await;
    let r = Req::new(Method::POST, "/api/v1/auth/login")
        .json(json!({"username": "root", "password": code}))
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // A wrong username does not use it up.
    assert_eq!(
        login(&app, &code, [192, 0, 2, 26]).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn temporary_password_expires() {
    let (_state, app) = hub(Duration::ZERO, Duration::ZERO).await;
    let code = temporary(&app, [192, 0, 2, 30]).await;
    let r = login(&app, &code, [192, 0, 2, 31]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_new_request_replaces_the_old_password() {
    let (_state, app) = hub(Duration::from_secs(900), Duration::ZERO).await;
    let old = temporary(&app, [192, 0, 2, 32]).await;
    let new = temporary(&app, [192, 0, 2, 33]).await;
    let r = login(&app, &old, [192, 0, 2, 34]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = login(&app, &new, [192, 0, 2, 35]).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn must_change_blocks_everything_but_changing_it() {
    let (_state, app) = default_hub().await;
    let code = temporary(&app, [192, 0, 2, 40]).await;
    let s = session(&login(&app, &code, [192, 0, 2, 41]).await);

    // One session-only route, one bearer-or-session route, token management
    // and the live socket.
    for (method, uri) in [
        (Method::GET, "/api/v1/dashboard"),
        (Method::GET, "/api/v1/settings/security/strength"),
        (Method::PUT, "/api/v1/settings/security/strength"),
        (Method::GET, "/api/v1/summary"),
        (Method::GET, "/api/v1/tokens"),
        (Method::POST, "/api/v1/tokens"),
        (Method::GET, "/api/v1/live"),
    ] {
        let r = Req::new(method.clone(), uri)
            .cookie(&s.0)
            .csrf(&s.1)
            .json(json!({}))
            .send(&app)
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{method} {uri}");
        assert_eq!(r.json["error"], "password_change_required", "{uri}");
    }

    // No `current` needed.
    let r = change(&app, &s, json!({"new": NEW_PASSWORD})).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.json);
    assert_eq!(state_of(&app, &s).await["must_change"], false);
    let r = Req::new(Method::GET, "/api/v1/dashboard")
        .cookie(&s.0)
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    // And from here on `current` is needed again.
    let r = change(&app, &s, json!({"new": PASSWORD})).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json["error"], "wrong_password");
}

#[tokio::test]
async fn must_change_can_log_out() {
    let (_state, app) = default_hub().await;
    let code = temporary(&app, [192, 0, 2, 42]).await;
    let s = session(&login(&app, &code, [192, 0, 2, 43]).await);
    let r = Req::new(Method::POST, "/api/v1/auth/logout")
        .cookie(&s.0)
        .csrf(&s.1)
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(state_of(&app, &s).await["logged_in"], false);
}

#[tokio::test]
async fn change_password_replaces_it_and_signs_out_the_others() {
    let (_state, app) = default_hub().await;
    let mine = session(&login(&app, PASSWORD, [192, 0, 2, 50]).await);
    let theirs = session(&login(&app, PASSWORD, [192, 0, 2, 51]).await);
    let code = temporary(&app, [192, 0, 2, 52]).await;

    for (body, status, error) in [
        (json!({"new": NEW_PASSWORD}), 403, "wrong_password"),
        (
            json!({"current": "wrong", "new": NEW_PASSWORD}),
            403,
            "wrong_password",
        ),
        (
            json!({"current": PASSWORD, "new": "too short"}),
            422,
            "password_too_short",
        ),
        (
            json!({"current": PASSWORD, "new": "x".repeat(1025)}),
            422,
            "password_too_long",
        ),
    ] {
        let r = change(&app, &mine, body).await;
        assert_eq!(r.status.as_u16(), status);
        assert_eq!(r.json["error"], error);
    }
    assert_eq!(state_of(&app, &theirs).await["logged_in"], true);

    let body = json!({"current": PASSWORD, "new": NEW_PASSWORD});
    let r = change(&app, &mine, body).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.json);
    assert_eq!(state_of(&app, &mine).await["logged_in"], true);
    assert_eq!(state_of(&app, &theirs).await["logged_in"], false);

    let old = login(&app, PASSWORD, [192, 0, 2, 53]).await;
    assert_eq!(old.status, StatusCode::UNAUTHORIZED);
    // A pending temporary password does not outlive the change.
    let temp = login(&app, &code, [192, 0, 2, 54]).await;
    assert_eq!(temp.status, StatusCode::UNAUTHORIZED);
    let new = login(&app, NEW_PASSWORD, [192, 0, 2, 55]).await;
    assert_eq!(new.status, StatusCode::OK);
}

#[tokio::test]
async fn change_password_needs_session_and_csrf_and_limits_guesses() {
    let (_state, app) = default_hub().await;
    let s = session(&login(&app, PASSWORD, [192, 0, 2, 60]).await);
    let body = json!({"current": "wrong", "new": NEW_PASSWORD});

    let r = Req::new(Method::POST, "/api/v1/auth/password")
        .json(body.clone())
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = Req::new(Method::POST, "/api/v1/auth/password")
        .cookie(&s.0)
        .json(body.clone())
        .send(&app)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.json["error"], "csrf");

    for _ in 0..5 {
        assert_eq!(
            change(&app, &s, body.clone()).await.status,
            StatusCode::FORBIDDEN
        );
    }
    let right = json!({"current": PASSWORD, "new": NEW_PASSWORD});
    let r = change(&app, &s, right).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
}
