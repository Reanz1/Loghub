//! Auth for the public API: `Authorization: Bearer lht_…` tokens, or the
//! browser session (with CSRF on unsafe methods, as in [`require_session`]).
//!
//! Never log tokens here.
//!
//! [`require_session`]: super::require_session

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Mutex;

use axum::Json;
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, FromFnLayer, Next};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::scope::{self, Scope};
use super::session::{self, Session};
use super::{internal_in, rate_limited, unauthorized};
use crate::crypto::tokens;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, StoreError};

/// Minimum gap between `last_used_ms` writes for one token.
pub const TOUCH_EVERY_MS: i64 = 60_000;
/// `lht_` plus 43 base64url chars.
const TOKEN_LEN: usize = 47;

/// Who made an API request. [`require_api`] inserts it as a request
/// extension; extracting it without that layer fails closed with `401`.
#[derive(Clone)]
pub enum Principal {
    /// The browser session: every scope.
    Session(Session),
    Token {
        id: i64,
        scopes: Vec<Scope>,
    },
}

impl Principal {
    pub fn allows(&self, needed: Scope) -> bool {
        match self {
            Principal::Session(_) => true,
            Principal::Token { scopes, .. } => scope::allows(scopes, needed),
        }
    }
}

impl std::fmt::Debug for Principal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Principal::Session(_) => f.write_str("Principal::Session(<redacted>)"),
            Principal::Token { id, scopes } => f
                .debug_struct("Principal::Token")
                .field("id", id)
                .field("scopes", scopes)
                .finish(),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Principal {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Response> {
        parts
            .extensions
            .get::<Principal>()
            .cloned()
            .ok_or_else(unauthorized)
    }
}

/// Last `last_used_ms` write per token id, so a busy token writes at most
/// once per [`TOUCH_EVERY_MS`].
#[derive(Debug, Default)]
pub struct TokenTouches(Mutex<HashMap<i64, i64>>);

impl TokenTouches {
    /// True (and records `now`) if token `id` is due a touch.
    fn claim(&self, id: i64, now: i64) -> bool {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match m.get(&id) {
            Some(&last) if now - last < TOUCH_EVERY_MS => false,
            _ => {
                m.insert(id, now);
                true
            }
        }
    }
}

/// The token from `Authorization: Bearer <token>`, if that scheme is used.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, rest) = v.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim())
}

fn client_ip(req: &Request) -> IpAddr {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
}

fn internal(e: impl std::fmt::Display) -> Response {
    internal_in("api auth", e)
}

/// Middleware for public API routes. A bearer token must be valid (known,
/// not revoked, not expired), else `401 {"error":"unauthorized"}` and the
/// failure counts against the client IP in [`AppState::api_limiter`]. A
/// limited client gets `429` even with a valid token, so a hit cannot be
/// told apart. Only failures count, so parallel valid requests never trip
/// the limit (a parallel bad burst may overshoot it by its width). Without a bearer token the session rules of
/// [`require_session`](super::require_session) apply. Puts [`Principal`]
/// (and, for sessions, [`Session`]) in the request extensions.
pub async fn require_api(State(st): State<AppState>, mut req: Request, next: Next) -> Response {
    let Some(token) = bearer(req.headers()) else {
        return session_path(st, req, next).await;
    };
    let ip = client_ip(&req);
    if let Err(wait) = st.api_limiter.check(ip) {
        return rate_limited(wait);
    }
    let denied = || {
        st.api_limiter.fail(ip);
        unauthorized()
    };
    if !token.starts_with("lht_") || token.len() != TOKEN_LEN {
        return denied();
    }
    let hash = tokens::hash(token);
    let now = now_ms();
    let touches = st.api_touches.clone();
    let found = store::blocking(st.store.clone(), move |s| {
        let Some(row) = s.api_token_by_hash(&hash)? else {
            return Ok(None);
        };
        if row.revoked || row.expires_ms.is_some_and(|e| now >= e) {
            return Ok(None);
        }
        if touches.claim(row.id, now) {
            s.touch_api_token(row.id, now)?;
        }
        Ok::<_, StoreError>(Some(Principal::Token {
            id: row.id,
            scopes: row.scopes,
        }))
    })
    .await;
    let principal = match found {
        Ok(Some(p)) => p,
        Ok(None) => return denied(),
        Err(e) => return internal(e),
    };
    req.extensions_mut().insert(principal);
    next.run(req).await
}

async fn session_path(st: AppState, mut req: Request, next: Next) -> Response {
    let refresh = match session::authenticate(&st, &mut req).await {
        Ok(r) => r,
        Err(r) => return r,
    };
    if let Some(s) = req.extensions().get::<Session>().cloned() {
        req.extensions_mut().insert(Principal::Session(s));
    }
    session::with_refresh(next.run(req).await, refresh)
}

type NeedFuture = Pin<Box<dyn Future<Output = Response> + Send>>;
type NeedFn = fn(State<Scope>, Request, Next) -> NeedFuture;

/// Layer returned by [`need`].
pub type NeedLayer = FromFnLayer<NeedFn, Scope, (State<Scope>, Request)>;

/// Route layer requiring `scope`; sits inside [`require_api`]. A token
/// without it gets `403 {"error":"scope","needed":"<scope>"}`; sessions have
/// every scope; no [`Principal`] at all is `401`.
///
/// ```ignore
/// Router::new()
///     .route("/api/v1/summary", get(summary))
///     .route_layer(need(Scope::ReadMetrics))
///     .layer(middleware::from_fn_with_state(state, require_api))
/// ```
pub fn need(scope: Scope) -> NeedLayer {
    middleware::from_fn_with_state(scope, check_scope as NeedFn)
}

fn check_scope(State(needed): State<Scope>, req: Request, next: Next) -> NeedFuture {
    Box::pin(async move {
        match req.extensions().get::<Principal>() {
            None => unauthorized(),
            Some(p) if p.allows(needed) => next.run(req).await,
            Some(_) => (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "scope", "needed": needed.as_str() })),
            )
                .into_response(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn parses_bearer() {
        let mut h = HeaderMap::new();
        assert_eq!(bearer(&h), None);
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer lht_x"),
        );
        assert_eq!(bearer(&h), Some("lht_x"));
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("bearer  lht_y "),
        );
        assert_eq!(bearer(&h), Some("lht_y"));
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert_eq!(bearer(&h), None);
    }

    #[test]
    fn touch_claimed_once_per_minute() {
        let t = TokenTouches::default();
        assert!(t.claim(1, 1_000));
        assert!(!t.claim(1, 1_000 + TOUCH_EVERY_MS - 1));
        assert!(t.claim(2, 1_000));
        assert!(t.claim(1, 1_000 + TOUCH_EVERY_MS));
    }

    #[test]
    fn sessions_have_every_scope() {
        let s = Principal::Session(Session {
            csrf: String::new(),
            id_hash: [0; 32],
        });
        let t = Principal::Token {
            id: 1,
            scopes: vec![Scope::ReadMetrics],
        };
        for sc in [
            Scope::ReadMetrics,
            Scope::ReadLogs,
            Scope::ReadIntegrations,
            Scope::Admin,
        ] {
            assert!(s.allows(sc));
            assert_eq!(t.allows(sc), sc == Scope::ReadMetrics);
        }
    }
}
