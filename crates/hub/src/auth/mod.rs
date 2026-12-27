//! Single-admin login, one-time setup code and browser sessions.
//!
//! Never log passwords, setup codes, session ids or CSRF tokens here.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body;
// boxing every error response would only add noise.
#![allow(clippy::result_large_err)]

use std::convert::Infallible;
use std::fmt::Display;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, FromRequest, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

use crate::state::AppState;
use crate::store;

pub mod api_auth;
pub mod origin;
pub mod ratelimit;
pub mod reset;
pub mod scope;
pub mod session;
pub mod setup;

pub use api_auth::{Principal, need, require_api};
pub use session::{Session, require_session};

pub const MIN_PASSWORD_CHARS: usize = 12;
/// Bounds the Argon2 input.
pub const MAX_PASSWORD_BYTES: usize = 1024;
pub const MAX_USERNAME_CHARS: usize = 64;

/// Argon2id (crate defaults) hash of a random password nobody knows. Verified
/// against when the username is wrong so timing does not reveal it.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$X4IzwK3qxsbVARS3dEad4A$k+oq5YAXu8+F/7qEi5aMsOwjeqtBzSMhj/ISoX8mv1Q";

/// Concurrent Argon2 jobs (19 MiB each); the rest queue.
static ARGON2_SLOTS: Semaphore = Semaphore::const_new(4);

/// Auth routes. Responses carry `Cache-Control: no-store`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/auth/state", get(auth_state))
        .route("/api/v1/setup", post(setup::setup))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/auth/forgot", post(reset::forgot))
        .route("/api/v1/auth/password", post(change_password))
        .layer(middleware::map_response(crate::api::no_store))
}

/// `{"error": code}` with `status`.
pub(crate) fn error(status: StatusCode, code: &'static str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

pub(crate) fn unauthorized() -> Response {
    error(StatusCode::UNAUTHORIZED, "unauthorized")
}

/// 500 for an unexpected failure. `e` must not contain secrets.
pub(crate) fn internal_in(area: &'static str, e: impl Display) -> Response {
    tracing::error!(error = %e, "{area}: internal error");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
}

fn internal(e: impl Display) -> Response {
    internal_in("auth", e)
}

pub(crate) fn rate_limited(wait: Duration) -> Response {
    let mut res = error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    res.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(wait.as_secs()));
    res
}

/// Constant-time string equality (length is not hidden).
pub(crate) fn ct_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Client address from `ConnectInfo<SocketAddr>`, else `0.0.0.0`.
#[derive(Clone, Copy, Debug)]
pub struct ClientIp(pub IpAddr);

impl ClientIp {
    /// The address recorded in `ext` by `ConnectInfo`, else `0.0.0.0`.
    pub(crate) fn from_extensions(ext: &axum::http::Extensions) -> Self {
        ClientIp(
            ext.get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0.ip())
                .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        )
    }
}

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        Ok(ClientIp::from_extensions(&parts.extensions))
    }
}

/// `Json<T>` whose rejections use the `{"error": ..}` body.
pub(crate) struct JsonBody<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for JsonBody<T> {
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Response> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(JsonBody(v)),
            Err(JsonRejection::MissingJsonContentType(_)) => {
                Err(error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required"))
            }
            Err(_) => Err(error(StatusCode::BAD_REQUEST, "bad_request")),
        }
    }
}

async fn argon2_job<R, F>(f: F) -> Result<R, Response>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    job_with_permit(&ARGON2_SLOTS, f).await
}

/// Runs `f` on the blocking pool while holding a permit of `slots`. The
/// permit moves into the job, so dropping the request (client disconnect)
/// cannot free it while Argon2 is still running.
async fn job_with_permit<R, F>(slots: &'static Semaphore, f: F) -> Result<R, Response>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let permit = slots.acquire().await.map_err(internal)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await
    .map_err(internal)
}

/// Argon2id PHC string with the crate defaults and a random salt.
pub(crate) async fn hash_password(password: String) -> Result<String, Response> {
    argon2_job(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|h| h.to_string())
    })
    .await?
    .map_err(internal)
}

/// `false` for a wrong password or an unparsable hash.
pub(crate) async fn verify_password(password: String, phc: String) -> Result<bool, Response> {
    argon2_job(move || {
        Argon2::default()
            .verify_password(password.as_bytes(), phc.as_str())
            .is_ok()
    })
    .await
}

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

async fn auth_state(State(st): State<AppState>, headers: HeaderMap) -> Result<Response, Response> {
    let admin = store::blocking(st.store.clone(), |s| s.admin())
        .await
        .map_err(internal)?;
    let found = session::lookup(&st, &headers).await?;
    let mut res = Json(json!({
        "setup_required": admin.is_none(),
        "logged_in": found.is_some(),
        "csrf": found.as_ref().map(|f| f.session.csrf.clone()),
        "must_change": found.as_ref().is_some_and(|f| f.session.must_change),
        // The name the password belongs to, for password managers.
        "username": found.as_ref().and(admin.as_ref()).map(|a| a.username.clone()),
    }))
    .into_response();
    if let Some(c) = found.and_then(|f| f.refresh_cookie) {
        res.headers_mut().insert(header::SET_COOKIE, c);
    }
    Ok(res)
}

async fn login(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    JsonBody(body): JsonBody<LoginBody>,
) -> Result<Response, Response> {
    let attempt = st.limiter.attempt(ip).map_err(rate_limited)?;
    if body.password.len() > MAX_PASSWORD_BYTES {
        st.limiter.forgive(attempt);
        return Err(error(StatusCode::UNPROCESSABLE_ENTITY, "password_too_long"));
    }
    let admin = match store::blocking(st.store.clone(), |s| s.admin()).await {
        Ok(a) => a,
        Err(e) => {
            st.limiter.forgive(attempt);
            return Err(internal(e));
        }
    };
    // Always two Argon2 verifies, whatever the username and whether or not a
    // temporary password is pending; the dummy hash stands in for a missing
    // one.
    let temporary = st.reset.pending(Instant::now());
    let username = body.username.trim();
    let (user_ok, phc) = match admin {
        Some(a) if ct_eq(&a.username, username) => (true, a.password_hash),
        _ => (false, DUMMY_HASH.to_string()),
    };
    let temporary_phc = match &temporary {
        Some(hash) if user_ok => hash.clone(),
        _ => DUMMY_HASH.to_string(),
    };
    let given = reset::normalize(&body.password);
    let verified = async {
        let real = verify_password(body.password, phc).await?;
        let temp = verify_password(given, temporary_phc).await?;
        Ok::<_, Response>((real, temp))
    };
    let (pw_ok, temp_ok) = match verified.await {
        Ok(ok) => ok,
        Err(r) => {
            st.limiter.forgive(attempt);
            return Err(r);
        }
    };
    let by_password = user_ok && pw_ok;
    // Consuming is atomic, so two logins cannot share a temporary password.
    let must_change = !by_password
        && user_ok
        && temp_ok
        && temporary.is_some_and(|hash| st.reset.consume(&hash, Instant::now()));
    if !(by_password || must_change) {
        return Err(error(StatusCode::UNAUTHORIZED, "invalid_credentials"));
    }
    // The owner knows the password after all.
    if by_password {
        st.reset.clear();
    }
    st.limiter.forgive(attempt);
    let (cookie, csrf) = session::start(&st, must_change).await?;
    Ok((
        StatusCode::OK,
        [(header::SET_COOKIE, cookie)],
        Json(json!({ "csrf": csrf, "must_change": must_change })),
    )
        .into_response())
}

#[derive(Deserialize)]
struct ChangePasswordBody {
    current: Option<String>,
    new: String,
}

/// Needs a session and its CSRF header. Signs out every session and answers
/// with a new one, as login does, plus how many API tokens stay usable. A
/// session opened with a temporary password needs no `current`. A wrong
/// `current` is `403`, not `401`: the session itself is fine.
async fn change_password(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    JsonBody(body): JsonBody<ChangePasswordBody>,
) -> Result<Response, Response> {
    let found = session::lookup(&st, &headers)
        .await?
        .ok_or_else(unauthorized)?;
    if !session::csrf_ok(&headers, &found.session) {
        return Err(error(StatusCode::FORBIDDEN, "csrf"));
    }
    setup::check_new_password(&body.new)?;
    if !found.session.must_change {
        let current = body.current.unwrap_or_default();
        if current.len() > MAX_PASSWORD_BYTES {
            return Err(error(StatusCode::UNPROCESSABLE_ENTITY, "password_too_long"));
        }
        let attempt = st.limiter.attempt(ip).map_err(rate_limited)?;
        let checked = async {
            let admin = store::blocking(st.store.clone(), |s| s.admin())
                .await
                .map_err(internal)?
                .ok_or_else(unauthorized)?;
            verify_password(current, admin.password_hash).await
        };
        match checked.await {
            Ok(true) => st.limiter.forgive(attempt),
            Ok(false) => return Err(error(StatusCode::FORBIDDEN, "wrong_password")),
            Err(r) => {
                st.limiter.forgive(attempt);
                return Err(r);
            }
        }
    }
    let hash = hash_password(body.new).await?;
    let old = found.session.id_hash;
    let (row, cookie, csrf) = session::fresh(&st, false);
    let now = row.created_ms;
    let tokens = store::blocking(st.store.clone(), move |s| {
        // API tokens are left alone (integrations use them); the UI says so.
        let tokens = s.list_api_tokens()?;
        let usable = tokens.iter().filter(|t| t.usable_at(now)).count();
        let changed = s.change_admin_password(&hash, &old, &row)?;
        Ok::<_, store::StoreError>(changed.then_some(usable))
    })
    .await
    .map_err(internal)?
    // Another change or a logout ended this session in the meantime.
    .ok_or_else(unauthorized)?;
    st.reset.clear();
    tracing::info!("admin password changed; other sessions signed out");
    Ok((
        StatusCode::OK,
        [(header::SET_COOKIE, cookie)],
        Json(json!({ "csrf": csrf, "api_tokens": tokens })),
    )
        .into_response())
}

/// Ends the current session if any. Idempotent; with a live session the
/// CSRF header is required.
async fn logout(State(st): State<AppState>, headers: HeaderMap) -> Result<Response, Response> {
    if let Some(found) = session::lookup(&st, &headers).await? {
        if !session::csrf_ok(&headers, &found.session) {
            return Err(error(StatusCode::FORBIDDEN, "csrf"));
        }
        let hash = found.session.id_hash;
        store::blocking(st.store.clone(), move |s| s.delete_session(&hash))
            .await
            .map_err(internal)?;
    }
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, session::clear_cookie())],
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use argon2::PasswordHash;

    #[test]
    fn dummy_hash_uses_crate_defaults() {
        let real = Argon2::default().hash_password(b"x").unwrap().to_string();
        let real = PasswordHash::new(&real).unwrap();
        let dummy = PasswordHash::new(DUMMY_HASH).unwrap();
        assert_eq!(dummy.algorithm, real.algorithm);
        assert_eq!(dummy.version, real.version);
        assert_eq!(dummy.params, real.params);
        assert_eq!(
            dummy.hash.unwrap().as_bytes().len(),
            real.hash.unwrap().as_bytes().len()
        );
        assert!(Argon2::default().verify_password(b"x", DUMMY_HASH).is_err());
    }

    #[tokio::test]
    async fn argon2_permit_held_until_job_ends_even_if_request_dropped() {
        static SLOTS: Semaphore = Semaphore::const_new(1);
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let task = tokio::spawn(job_with_permit(&SLOTS, move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        }));
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        // The client goes away: the handler future is dropped mid-job.
        task.abort();
        let _ = task.await;
        assert_eq!(SLOTS.available_permits(), 0, "permit freed while job runs");
        release_tx.send(()).unwrap();
        for _ in 0..500 {
            if SLOTS.available_permits() == 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("permit not returned after the job finished");
    }

    #[test]
    fn ct_eq_works() {
        assert!(ct_eq("abc", "abc"));
        assert!(!ct_eq("abc", "abd"));
        assert!(!ct_eq("abc", "ab"));
    }
}
