//! Browser sessions: `lh_session` cookie, SHA-256 storage, sliding expiry and
//! CSRF checks.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

use super::{ct_eq, error, internal, unauthorized};
use crate::crypto::tokens;
use crate::state::AppState;
use crate::store::{self, SessionRow};

pub const COOKIE_NAME: &str = "lh_session";
pub const CSRF_HEADER: &str = "x-csrf-token";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Sliding lifetime, renewed on use.
pub const SLIDING_MS: i64 = 7 * DAY_MS;
/// Hard cap from creation.
pub const ABSOLUTE_MS: i64 = 30 * DAY_MS;
/// Minimum gap between touches, to avoid a DB write on every request.
const TOUCH_EVERY_MS: i64 = 60_000;

/// An authenticated admin session. Extract it in handlers behind
/// [`require_session`]; used without that layer it only authenticates and
/// does not check CSRF.
#[derive(Clone)]
pub struct Session {
    pub csrf: String,
    pub(crate) id_hash: [u8; 32],
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Session(<redacted>)")
    }
}

impl FromRequestParts<AppState> for Session {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Response> {
        if let Some(s) = parts.extensions.get::<Session>() {
            return Ok(s.clone());
        }
        match lookup(st, &parts.headers).await? {
            Some(f) => Ok(f.session),
            None => Err(unauthorized()),
        }
    }
}

/// A valid session, plus a renewed cookie when its expiry slid forward.
pub(crate) struct Found {
    pub session: Session,
    pub refresh_cookie: Option<HeaderValue>,
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn cookie_value(id: &str) -> HeaderValue {
    // Session ids are base64url, always a valid header value.
    HeaderValue::from_str(&format!(
        "{COOKIE_NAME}={id}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=604800"
    ))
    .expect("base64url cookie")
}

pub(crate) fn clear_cookie() -> HeaderValue {
    HeaderValue::from_static("lh_session=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0")
}

/// The first `lh_session` value in the Cookie header(s).
fn cookie_id(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE_NAME)
        .map(|(_, value)| value)
        .filter(|v| !v.is_empty())
}

pub(crate) fn csrf_ok(headers: &HeaderMap, session: &Session) -> bool {
    headers
        .get(CSRF_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| ct_eq(v, &session.csrf))
}

/// Creates a session; returns its Set-Cookie value and CSRF token.
pub(crate) async fn start(st: &AppState) -> Result<(HeaderValue, String), Response> {
    let (id, id_hash) = tokens::new_session_id();
    let csrf = tokens::new_session_id().0;
    let now = now_ms();
    let row = SessionRow {
        id_hash,
        csrf: csrf.clone(),
        created_ms: now,
        expires_ms: now + SLIDING_MS,
        last_seen_ms: now,
    };
    store::blocking(st.store.clone(), move |s| s.create_session(&row))
        .await
        .map_err(internal)?;
    Ok((cookie_value(&id), csrf))
}

/// Finds the request's session. Expired sessions are deleted; live ones
/// slide to `now + 7 days`, never past `created + 30 days`.
pub(crate) async fn lookup(st: &AppState, headers: &HeaderMap) -> Result<Option<Found>, Response> {
    let Some(id) = cookie_id(headers) else {
        return Ok(None);
    };
    let id_hash = tokens::hash(id);
    let now = now_ms();
    let res = store::blocking(st.store.clone(), move |s| {
        let Some(row) = s.session(&id_hash)? else {
            return Ok(None);
        };
        let cap = row.created_ms.saturating_add(ABSOLUTE_MS);
        if now >= row.expires_ms || now >= cap {
            s.delete_session(&id_hash)?;
            return Ok(None);
        }
        let touch = now - row.last_seen_ms >= TOUCH_EVERY_MS;
        if touch {
            s.touch_session(&id_hash, now, (now + SLIDING_MS).min(cap))?;
        }
        Ok::<_, store::StoreError>(Some((row.csrf, touch)))
    })
    .await
    .map_err(internal)?;
    Ok(res.map(|(csrf, touched)| Found {
        session: Session { csrf, id_hash },
        refresh_cookie: touched.then(|| cookie_value(id)),
    }))
}

/// Middleware for protected routes: `401 {"error":"unauthorized"}` without a
/// valid session; for methods other than GET/HEAD/OPTIONS, `403
/// {"error":"csrf"}` unless `X-CSRF-Token` matches. Puts [`Session`] in the
/// request extensions.
pub async fn require_session(State(st): State<AppState>, mut req: Request, next: Next) -> Response {
    let found = match lookup(&st, req.headers()).await {
        Ok(Some(f)) => f,
        Ok(None) => return unauthorized(),
        Err(r) => return r,
    };
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe && !csrf_ok(req.headers(), &found.session) {
        return error(StatusCode::FORBIDDEN, "csrf");
    }
    req.extensions_mut().insert(found.session);
    let mut res = next.run(req).await;
    if let Some(c) = found.refresh_cookie
        && !res.headers().contains_key(header::SET_COOKIE)
    {
        res.headers_mut().insert(header::SET_COOKIE, c);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cookie_header() {
        let mut h = HeaderMap::new();
        h.append(
            header::COOKIE,
            HeaderValue::from_static("a=1; lh_session=abc; b=2"),
        );
        assert_eq!(cookie_id(&h), Some("abc"));
        let mut h = HeaderMap::new();
        h.append(header::COOKIE, HeaderValue::from_static("x=1"));
        h.append(header::COOKIE, HeaderValue::from_static("lh_session=def"));
        assert_eq!(cookie_id(&h), Some("def"));
        let mut h = HeaderMap::new();
        h.append(header::COOKIE, HeaderValue::from_static("lh_session="));
        assert_eq!(cookie_id(&h), None);
        assert_eq!(cookie_id(&HeaderMap::new()), None);
    }
}
