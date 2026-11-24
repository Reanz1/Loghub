//! HTTP API assembly. Browser routes sit behind [`require_session`]; public
//! API routes (bearer token or session) sit behind [`require_api`]; the
//! collector ingest socket authenticates with its own bearer token. Unknown
//! paths fall through to [`web`]. Every response carries the security
//! headers.

use axum::http::{HeaderValue, header};
use axum::response::Response;
use axum::{Router, middleware};

use crate::auth::{self, require_api, require_session};
use crate::state::AppState;
use crate::{ingest, live, web};

pub mod collectors;
pub mod cors;
pub mod dashboard;
pub mod logs;
pub mod openapi;
pub mod prometheus;
pub mod public;
pub mod settings;
pub mod snapshot;
pub mod stream;
pub mod tokens;

pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// Every hub route: auth, ingest, the session-protected API and live socket,
/// the public (bearer-or-session) API, and the web UI fallback.
pub fn router(state: AppState) -> Router {
    let protected = Router::new()
        .merge(collectors::router())
        .merge(settings::router())
        .merge(dashboard::router())
        .merge(live::router())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));
    // Token management: session or token, never CORS.
    let token_routes = Router::new()
        .merge(tokens::router())
        .layer(middleware::from_fn_with_state(state.clone(), require_api))
        .layer(middleware::map_response(no_store));
    // Read API for widgets: outermost CORS layer, so a preflight (which has
    // no Authorization header) is answered before `require_api`. Add new
    // widget-readable routes to this group.
    let public = Router::new()
        .merge(public::router())
        .merge(logs::router())
        .merge(stream::router())
        .merge(prometheus::router())
        .layer(middleware::from_fn_with_state(state.clone(), require_api))
        .layer(middleware::map_response(no_store))
        // The document holds no data: no auth, still CORS and no-store.
        .merge(openapi::router().layer(middleware::map_response(no_store)))
        .layer(middleware::from_fn_with_state(state.clone(), cors::cors));
    Router::new()
        .merge(auth::router())
        .merge(ingest::router())
        .merge(protected)
        .merge(token_routes)
        .merge(public)
        .merge(web::router())
        .layer(middleware::map_response(security_headers))
        .with_state(state)
}

/// `map_response` layer body: `Cache-Control: no-store`.
pub(crate) async fn no_store(mut res: Response) -> Response {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// `map_response` layer body: the security headers, on every response.
pub(crate) async fn security_headers(mut res: Response) -> Response {
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    res
}
