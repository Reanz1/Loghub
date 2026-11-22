//! API token management (`admin` scope; sessions allowed).
//!
//! The secret is returned once, by `POST /api/v1/tokens`; only its SHA-256
//! is stored. Never log tokens here.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::fmt::Display;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::scope::Scope;
use crate::auth::{JsonBody, error, internal_in, need};
use crate::crypto::tokens;
use crate::now_ms;
use crate::state::AppState;
use crate::store::{self, ApiTokenRow};

/// Longest token name, in chars, after trimming.
pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_EXPIRES_IN_DAYS: i64 = 3650;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Token routes. Mount behind [`require_api`](crate::auth::require_api).
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/tokens", get(list).post(create))
        .route("/api/v1/tokens/{id}", delete(revoke))
        .route_layer(need(Scope::Admin))
}

fn internal(e: impl Display) -> Response {
    internal_in("tokens api", e)
}

fn bad(code: &'static str) -> Response {
    error(StatusCode::BAD_REQUEST, code)
}

fn info(r: &ApiTokenRow) -> Value {
    json!({
        "id": r.id,
        "name": r.name,
        "scopes": r.scopes,
        "created_ms": r.created_ms,
        "expires_ms": r.expires_ms,
        "last_used_ms": r.last_used_ms,
        "revoked": r.revoked,
    })
}

#[derive(Deserialize)]
struct CreateBody {
    name: String,
    scopes: Vec<String>,
    expires_in_days: Option<i64>,
}

/// Parsed scopes in request order, without duplicates.
fn parse_scopes(raw: &[String]) -> Result<Vec<Scope>, Response> {
    let mut out = Vec::new();
    for s in raw {
        let sc: Scope = s.parse().map_err(|_| bad("invalid_scope"))?;
        if !out.contains(&sc) {
            out.push(sc);
        }
    }
    if out.is_empty() {
        return Err(bad("invalid_scope"));
    }
    Ok(out)
}

async fn list(State(st): State<AppState>) -> Result<Response, Response> {
    let rows = store::blocking(st.store.clone(), |s| s.list_api_tokens())
        .await
        .map_err(internal)?;
    let tokens: Vec<Value> = rows.iter().map(info).collect();
    Ok(Json(json!({ "tokens": tokens })).into_response())
}

async fn create(
    State(st): State<AppState>,
    JsonBody(body): JsonBody<CreateBody>,
) -> Result<Response, Response> {
    let name = body.name.trim().to_string();
    let n = name.chars().count();
    if n == 0 || n > MAX_NAME_CHARS {
        return Err(bad("invalid_name"));
    }
    let scopes = parse_scopes(&body.scopes)?;
    let now = now_ms();
    let expires_ms = match body.expires_in_days {
        None => None,
        Some(d) if (1..=MAX_EXPIRES_IN_DAYS).contains(&d) => Some(now + d * DAY_MS),
        Some(_) => return Err(bad("invalid_expiry")),
    };
    let (token, hash) = tokens::new_api_token();
    let (n, sc) = (name.clone(), scopes.clone());
    let id = store::blocking(st.store.clone(), move |s| {
        s.create_api_token(&n, &hash, &sc, expires_ms, now)
    })
    .await
    .map_err(internal)?;
    tracing::info!(token_id = id, "api token created");
    let row = ApiTokenRow {
        id,
        name,
        scopes,
        created_ms: now,
        expires_ms,
        last_used_ms: None,
        revoked: false,
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({ "token": token, "info": info(&row) })),
    )
        .into_response())
}

async fn revoke(State(st): State<AppState>, Path(id): Path<String>) -> Result<Response, Response> {
    let not_found = || error(StatusCode::NOT_FOUND, "not_found");
    let id: i64 = id.parse().map_err(|_| not_found())?;
    let changed = store::blocking(st.store.clone(), move |s| s.revoke_api_token(id))
        .await
        .map_err(internal)?;
    if !changed {
        return Err(not_found());
    }
    tracing::info!(token_id = id, "api token revoked");
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn scopes_deduped_in_order() {
        assert_eq!(
            parse_scopes(&strs(&["read:logs", "admin", "read:logs"])).unwrap(),
            vec![Scope::ReadLogs, Scope::Admin]
        );
        assert!(parse_scopes(&[]).is_err());
        assert!(parse_scopes(&strs(&["read:logs", "nope"])).is_err());
    }
}
