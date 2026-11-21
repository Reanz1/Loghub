//! HTTP API assembly. Browser routes sit behind [`require_session`]; the
//! collector ingest socket authenticates with its own bearer token.

use axum::http::{HeaderValue, header};
use axum::response::Response;
use axum::{Router, middleware};

use crate::auth::{self, require_session};
use crate::ingest;
use crate::state::AppState;

pub mod collectors;
pub mod settings;

/// Every hub route: auth, ingest and the session-protected API.
pub fn router(state: AppState) -> Router {
    let protected = Router::new()
        .merge(collectors::router())
        .merge(settings::router())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));
    Router::new()
        .merge(auth::router())
        .merge(ingest::router())
        .merge(protected)
        .with_state(state)
}

/// `map_response` layer body: `Cache-Control: no-store`.
pub(crate) async fn no_store(mut res: Response) -> Response {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}
