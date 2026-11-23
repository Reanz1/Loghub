//! `GET /api/v1/sources/{id}/logs?before=<id>&limit=<n>&since=&until=&q=&level=`:
//! stored lines of one source, oldest first, for the initial fill and
//! scroll-back. An unknown source is `404 {"error":"not_found"}`.
//!
//! `GET /api/v1/logs/search?q=&level=&since=&until=&source=1,2&limit=`:
//! the same filters across sources, lines carry source and guest names.
//! Both need scope `read:logs`. `level` is a minimum severity (`error`,
//! `warn`, `info`, `debug`); `unknown` lines match only without it.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;

use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use loghub_proto::{Level, Stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};

use super::openapi::{ErrorBody, LinesBody, SearchBody};

use crate::auth::scope::Scope;
use crate::auth::{error, internal_in, need};
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, LogQuery, SourceId, StoredLine};

pub const DEFAULT_LIMIT: u32 = 200;
pub const MAX_LIMIT: u32 = 1000;
/// Longest `q`, in characters; longer is `400 bad_request`.
pub const MAX_Q_CHARS: usize = 256;
/// Most ids in `source`; more is `400 bad_request`.
pub const MAX_SEARCH_SOURCES: usize = 100;

/// Log routes. Mount in the public group, which adds `no-store`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/sources/{id}/logs", get(logs))
        .route("/api/v1/logs/search", get(search))
        .route_layer(need(Scope::ReadLogs))
}

/// A stored line as sent to the browser (REST and live socket).
#[derive(Serialize, ToSchema)]
pub(crate) struct LineView<'a> {
    pub id: i64,
    pub ts_ms: i64,
    /// `error`, `warn`, `info`, `debug` or `unknown`.
    #[schema(value_type = String, example = "info")]
    pub level: Level,
    /// `stdout`, `stderr`, `journal` or `file`.
    #[schema(value_type = String, example = "stdout")]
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

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct LogsQuery {
    /// Only lines with an id below this one (scroll-back cursor).
    before: Option<i64>,
    /// Lines to return, clamped to 1..=1000. Default 200.
    limit: Option<i64>,
    /// Earliest line time, ms since the epoch.
    since: Option<i64>,
    /// Latest line time, ms since the epoch.
    until: Option<i64>,
    /// Text the line must contain, at most 256 characters.
    q: Option<String>,
    /// Minimum severity: `error`, `warn`, `info` or `debug`.
    level: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct SearchQuery {
    /// Lines to return, clamped to 1..=1000. Default 200.
    limit: Option<i64>,
    /// Earliest line time, ms since the epoch.
    since: Option<i64>,
    /// Latest line time, ms since the epoch.
    until: Option<i64>,
    /// Text the line must contain, at most 256 characters.
    q: Option<String>,
    /// Minimum severity: `error`, `warn`, `info` or `debug`.
    level: Option<String>,
    /// Comma-separated source ids, at most 100. Default: all sources.
    source: Option<String>,
}

fn clamp_limit(l: Option<i64>) -> u32 {
    l.map_or(DEFAULT_LIMIT, |l| l.clamp(1, i64::from(MAX_LIMIT)) as u32)
}

fn parse_level(s: Option<&str>) -> Result<Option<Level>, Response> {
    match s {
        None | Some("") => Ok(None),
        Some("error") => Ok(Some(Level::Error)),
        Some("warn") => Ok(Some(Level::Warn)),
        Some("info") => Ok(Some(Level::Info)),
        Some("debug") => Ok(Some(Level::Debug)),
        Some(_) => Err(bad_request()),
    }
}

fn bad_request() -> Response {
    error(StatusCode::BAD_REQUEST, "bad_request")
}

fn parse_sources(s: &str) -> Result<Vec<SourceId>, Response> {
    let ids = s
        .split(',')
        .map(|p| p.trim().parse::<i64>().map(SourceId))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| bad_request())?;
    if ids.len() > MAX_SEARCH_SOURCES {
        return Err(bad_request());
    }
    Ok(ids)
}

fn check_range(since: Option<i64>, until: Option<i64>) -> Result<(), Response> {
    match (since, until) {
        (Some(a), Some(b)) if a > b => Err(error(StatusCode::BAD_REQUEST, "invalid_range")),
        _ => Ok(()),
    }
}

/// The store query for the validated request parameters.
fn log_query(
    sources: Option<Vec<SourceId>>,
    (since_ms, until_ms): (Option<i64>, Option<i64>),
    q: Option<String>,
    level: Option<&str>,
    before_id: Option<i64>,
    limit: Option<i64>,
) -> Result<LogQuery, Response> {
    if q.as_ref().is_some_and(|q| q.chars().count() > MAX_Q_CHARS) {
        return Err(bad_request());
    }
    Ok(LogQuery {
        sources,
        since_ms,
        until_ms,
        q: q.filter(|s| !s.is_empty()),
        min_level: parse_level(level)?,
        before_id,
        limit: clamp_limit(limit),
    })
}

#[utoipa::path(
    get,
    path = "/api/v1/sources/{id}/logs",
    tag = "logs",
    description = "Stored (masked) lines of one source, oldest first. Required scope: read:logs.",
    params(("id" = i64, Path, description = "Source id as listed by `/containers`."), LogsQuery),
    responses(
        (status = 200, description = "OK.", body = LinesBody),
        (status = 400, description = "Bad query: unknown level, `q` over 256 characters, `since` after `until`.", body = ErrorBody), (status = 404, description = "Unknown source.", body = ErrorBody), (status = 401, description = "Missing, invalid, expired or revoked credential.", body = ErrorBody), (status = 403, description = "Credential lacks the required scope.", body = ErrorBody)
    ),
    security(("bearerAuth" = [])),
    extensions(("x-scope" = json!("read:logs"))),
)]
async fn logs(
    State(st): State<AppState>,
    id: Result<Path<i64>, PathRejection>,
    q: Result<Query<LogsQuery>, QueryRejection>,
) -> Result<Response, Response> {
    let Ok(Path(id)) = id else {
        return Err(error(StatusCode::NOT_FOUND, "not_found"));
    };
    let Ok(Query(q)) = q else {
        return Err(bad_request());
    };
    check_range(q.since, q.until)?;
    let sid = SourceId(id);
    let query = log_query(
        Some(vec![sid]),
        (q.since, q.until),
        q.q,
        q.level.as_deref(),
        q.before,
        q.limit,
    )?;
    let lines = store::blocking(st.store.clone(), move |s| {
        if !s.source_exists(sid)? {
            return Ok(None);
        }
        s.query_logs(&query).map(Some)
    })
    .await
    .map_err(|e| internal_in("logs api", e))?
    .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found"))?;
    let view: Vec<LineView<'_>> = lines.iter().map(|(_, l)| LineView::from(l)).collect();
    Ok(Json(json!({ "lines": view })).into_response())
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SearchLine<'a> {
    source_id: i64,
    source: &'a str,
    guest: &'a str,
    #[serde(flatten)]
    line: LineView<'a>,
}

#[utoipa::path(
    get,
    path = "/api/v1/logs/search",
    tag = "logs",
    description = "The same filters across sources; each line carries source and guest names. Required scope: read:logs.",
    params(SearchQuery),
    responses(
        (status = 200, description = "OK.", body = SearchBody),
        (status = 400, description = "Bad query: unknown level, `q` over 256 characters, bad source list or more than 100 sources, `since` after `until`.", body = ErrorBody), (status = 401, description = "Missing, invalid, expired or revoked credential.", body = ErrorBody), (status = 403, description = "Credential lacks the required scope.", body = ErrorBody)
    ),
    security(("bearerAuth" = [])),
    extensions(("x-scope" = json!("read:logs"))),
)]
async fn search(
    State(st): State<AppState>,
    q: Result<Query<SearchQuery>, QueryRejection>,
) -> Result<Response, Response> {
    let Ok(Query(q)) = q else {
        return Err(bad_request());
    };
    check_range(q.since, q.until)?;
    let sources = match q.source.as_deref() {
        None | Some("") => None,
        Some(s) => Some(parse_sources(s)?),
    };
    let query = log_query(
        sources,
        (q.since, q.until),
        q.q,
        q.level.as_deref(),
        None,
        q.limit,
    )?;
    let lines = store::blocking(st.store.clone(), move |s| s.query_logs(&query))
        .await
        .map_err(|e| internal_in("logs api", e))?;
    let mut names: HashMap<i64, (String, String)> = HashMap::new();
    if !lines.is_empty() {
        let hosts = super::dashboard::spawn_snapshot(st, now_ms(), false)
            .await
            .map_err(|e| internal_in("logs api", e))?;
        for h in hosts {
            for s in h.sources {
                names.insert(s.id, (s.name, h.name.clone()));
            }
        }
    }
    let view: Vec<SearchLine<'_>> = lines
        .iter()
        .map(|(sid, l)| {
            let (source, guest) = names
                .get(&sid.0)
                .map_or(("", ""), |(s, g)| (s.as_str(), g.as_str()));
            SearchLine {
                source_id: sid.0,
                source,
                guest,
                line: LineView::from(l),
            }
        })
        .collect();
    Ok(Json(json!({ "lines": view })).into_response())
}
