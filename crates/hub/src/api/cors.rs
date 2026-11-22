//! CORS for the public read API, from the `api.allowed_origins` setting
//! (cached in [`AppState::api_settings`]; a change applies at once).
//!
//! An allowed `Origin` gets `Access-Control-Allow-Origin` and `Vary:
//! Origin`; a preflight `OPTIONS` from it is answered `204` before
//! authentication, since a preflight carries no `Authorization` header.
//! Credentials are never allowed: widgets use bearer tokens. Any other
//! origin is handled as if this layer were absent.

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

use super::settings::load_api;
use crate::state::AppState;

async fn allowed_origin(st: &AppState, headers: &HeaderMap) -> Option<HeaderValue> {
    let origin = headers.get(header::ORIGIN)?.clone();
    let wanted = origin.to_str().ok()?;
    match load_api(st).await {
        Ok(api) if api.allowed_origins.iter().any(|o| o == wanted) => Some(origin),
        Ok(_) => None,
        Err(e) => {
            tracing::warn!(error = %e, "cors: cannot read api settings");
            None
        }
    }
}

/// `from_fn_with_state` body. Apply it outside `require_api`.
pub(crate) async fn cors(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let Some(origin) = allowed_origin(&st, req.headers()).await else {
        return next.run(req).await;
    };
    let preflight = req.method() == Method::OPTIONS
        && req
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
    let mut res = if preflight {
        let mut res = Response::new(axum::body::Body::empty());
        *res.status_mut() = StatusCode::NO_CONTENT;
        let h = res.headers_mut();
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Authorization"),
        );
        h.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("600"),
        );
        res
    } else {
        next.run(req).await
    };
    let h = res.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    h.append(header::VARY, HeaderValue::from_static("Origin"));
    res
}
