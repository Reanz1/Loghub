//! `GET /api/v1/sources/{id}/logs?before=<id>&limit=<n>`: stored lines of one
//! source, oldest first, for the initial fill and scroll-back. An unknown
//! source is `404 {"error":"not_found"}`.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router, middleware};
use loghub_proto::{Level, Stream};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::auth::error;
use crate::state::AppState;
use crate::store::{self, SourceId, StoredLine};

pub const DEFAULT_LIMIT: u32 = 200;
pub const MAX_LIMIT: u32 = 1000;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/sources/{id}/logs", get(logs))
        .layer(middleware::map_response(super::no_store))
}

/// A stored line as sent to the browser (REST and live socket).
#[derive(Serialize)]
pub(crate) struct LineView<'a> {
    pub id: i64,
    pub ts_ms: i64,
    pub level: Level,
    pub stream: Stream,
    pub text: &'a str,
}

impl<'a> From<&'a StoredLine> for LineView<'a> {
    fn from(l: &'a StoredLine) -> Self {
        LineView {
            id: l.id,
            ts_ms: l.ts_ms,
            level: l.level,
            stream: l.stream,
            text: &l.text,
        }
    }
}

#[derive(Deserialize)]
struct LogsQuery {
    before: Option<i64>,
    limit: Option<i64>,
}

async fn logs(
    State(st): State<AppState>,
    id: Result<Path<i64>, PathRejection>,
    q: Result<Query<LogsQuery>, QueryRejection>,
) -> Result<Response, Response> {
    let Ok(Path(id)) = id else {
        return Err(error(StatusCode::NOT_FOUND, "not_found"));
    };
    let Ok(Query(q)) = q else {
        return Err(error(StatusCode::BAD_REQUEST, "bad_request"));
    };
    let limit = q
        .limit
        .map_or(DEFAULT_LIMIT, |l| l.clamp(1, i64::from(MAX_LIMIT)) as u32);
    let sid = SourceId(id);
    let lines = store::blocking(st.store.clone(), move |s| {
        if !s.source_exists(sid)? {
            return Ok(None);
        }
        s.logs_before(sid, q.before, limit).map(Some)
    })
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "logs api: internal error");
        error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
    })?
    .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found"))?;
    let view: Vec<LineView<'_>> = lines.iter().map(LineView::from).collect();
    Ok(Json(json!({ "lines": view })).into_response())
}
