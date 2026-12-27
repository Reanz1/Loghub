//! Browser sessions: `lh_session` cookie, SHA-256 storage, sliding expiry and
//! CSRF checks.

use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

use super::{ct_eq, error, internal, unauthorized};
use crate::crypto::tokens;
use crate::now_ms;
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

/// An authenticated admin session. Only [`require_session`] produces one:
/// extracting it on a route without that layer always fails closed with
/// `401 {"error":"unauthorized"}`.
#[derive(Clone)]
pub struct Session {
    pub csrf: String,
    /// Signed in with a temporary password; see [`authenticate`].
    pub must_change: bool,
    pub(crate) id_hash: [u8; 32],
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Session(<redacted>)")
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Session {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Response> {
        parts
            .extensions
            .get::<Session>()
            .cloned()
            .ok_or_else(unauthorized)
    }
}

/// The `Cookie` headers alone, kept to re-check a session while a socket or
/// stream stays open.
pub(crate) fn cookies_of(headers: &HeaderMap) -> HeaderMap {
    let mut cookies = HeaderMap::new();
    for v in headers.get_all(header::COOKIE) {
        cookies.append(header::COOKIE, v.clone());
    }
    cookies
}

/// True while the session in `cookies` is still valid (logout, expiry).
/// Store errors count as valid. Goes through [`lookup`], which also slides
/// or deletes the session.
pub(crate) async fn still_valid(st: &AppState, cookies: &HeaderMap) -> bool {
    !matches!(lookup(st, cookies).await, Ok(None))
}

/// A valid session, plus a renewed cookie when its expiry slid forward.
pub(crate) struct Found {
    pub session: Session,
    pub refresh_cookie: Option<HeaderValue>,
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

/// A new session row, its Set-Cookie value and its CSRF token; the caller
/// stores the row. A `must_change` session lives only as long as a temporary
/// password and never slides.
pub(crate) fn fresh(st: &AppState, must_change: bool) -> (SessionRow, HeaderValue, String) {
    let (id, id_hash) = tokens::new_session_id();
    let csrf = tokens::new_session_id().0;
    let now = now_ms();
    let life = if must_change {
        i64::try_from(st.reset.ttl().as_millis()).unwrap_or(SLIDING_MS)
    } else {
        SLIDING_MS
    };
    let row = SessionRow {
        id_hash,
        csrf: csrf.clone(),
        created_ms: now,
        expires_ms: now.saturating_add(life),
        last_seen_ms: now,
        must_change,
    };
    (row, cookie_value(&id), csrf)
}

/// Creates a session; returns its Set-Cookie value and CSRF token.
pub(crate) async fn start(
    st: &AppState,
    must_change: bool,
) -> Result<(HeaderValue, String), Response> {
    let (row, cookie, csrf) = fresh(st, must_change);
    store::blocking(st.store.clone(), move |s| s.create_session(&row))
        .await
        .map_err(internal)?;
    Ok((cookie, csrf))
}

/// Finds the request's session. Expired sessions are deleted; live ones
/// slide to `now + 7 days`, never past `created + 30 days`; `must_change`
/// ones keep their first expiry.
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
        let touch = !row.must_change && now - row.last_seen_ms >= TOUCH_EVERY_MS;
        if touch {
            s.touch_session(&id_hash, now, (now + SLIDING_MS).min(cap))?;
        }
        Ok::<_, store::StoreError>(Some((row.csrf, row.must_change, touch)))
    })
    .await
    .map_err(internal)?;
    Ok(res.map(|(csrf, must_change, touched)| Found {
        session: Session {
            csrf,
            must_change,
            id_hash,
        },
        refresh_cookie: touched.then(|| cookie_value(id)),
    }))
}

/// Session check shared by [`require_session`] and
/// [`require_api`](super::require_api): `401 {"error":"unauthorized"}`
/// without a valid session; for methods other than GET/HEAD/OPTIONS, `403
/// {"error":"csrf"}` unless `X-CSRF-Token` matches; `403
/// {"error":"password_change_required"}` for a session that must change its
/// password first (the auth routes use [`lookup`] and so stay open). Puts [`Session`] in the
/// request extensions and returns the renewed cookie, if any, for
/// [`with_refresh`].
pub(crate) async fn authenticate(
    st: &AppState,
    req: &mut Request,
) -> Result<Option<HeaderValue>, Response> {
    let found = lookup(st, req.headers()).await?.ok_or_else(unauthorized)?;
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe && !csrf_ok(req.headers(), &found.session) {
        return Err(error(StatusCode::FORBIDDEN, "csrf"));
    }
    if found.session.must_change {
        return Err(error(StatusCode::FORBIDDEN, "password_change_required"));
    }
    req.extensions_mut().insert(found.session);
    Ok(found.refresh_cookie)
}

/// Adds the renewed session cookie unless the handler set a cookie itself.
pub(crate) fn with_refresh(mut res: Response, refresh: Option<HeaderValue>) -> Response {
    if let Some(c) = refresh
        && !res.headers().contains_key(header::SET_COOKIE)
    {
        res.headers_mut().insert(header::SET_COOKIE, c);
    }
    res
}

/// Middleware for protected routes; see [`authenticate`] for the rules.
pub async fn require_session(State(st): State<AppState>, mut req: Request, next: Next) -> Response {
    match authenticate(&st, &mut req).await {
        Ok(refresh) => with_refresh(next.run(req).await, refresh),
        Err(r) => r,
    }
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
