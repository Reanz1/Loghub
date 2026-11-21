//! Settings API. Proxmox part: connection settings and a connectivity test.
//!
//! The token secret is write-only: it is sealed before it is stored and no
//! response ever contains it.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::fmt::Display;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use loghub_tls::Fingerprint;
use serde::Deserialize;
use serde_json::json;
use url::Url;

use crate::auth::{JsonBody, error};
use crate::proxmox::{CONFIG_SETTING, ProxmoxConfig, client::ProxmoxClient};
use crate::state::AppState;
use crate::store;

const MAX_URL_BYTES: usize = 512;
const MAX_TOKEN_ID_BYTES: usize = 128;
const MAX_SECRET_BYTES: usize = 512;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/settings/proxmox",
            get(get_proxmox).put(put_proxmox),
        )
        .route("/api/v1/settings/proxmox/test", post(test_proxmox))
        .layer(middleware::map_response(super::no_store))
}

fn internal(e: impl Display) -> Response {
    tracing::error!(error = %e, "settings api: internal error");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
}

fn unprocessable(code: &'static str) -> Response {
    error(StatusCode::UNPROCESSABLE_ENTITY, code)
}

/// `https://` URL without credentials. Path, query and fragment are dropped:
/// the client always requests `/api2/json/...` on the origin.
fn parse_base_url(raw: &str) -> Result<Url, Response> {
    let bad = || unprocessable("bad_url");
    if raw.len() > MAX_URL_BYTES {
        return Err(bad());
    }
    let mut url = Url::parse(raw.trim()).map_err(|_| bad())?;
    if url.scheme() != "https"
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(bad());
    }
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// `user@realm!name`: three non-empty parts without `@`, `!`, whitespace.
fn valid_token_id(s: &str) -> bool {
    let part_ok = |p: &str| {
        !p.is_empty()
            && !p
                .chars()
                .any(|c| c == '@' || c == '!' || c.is_whitespace() || c.is_control())
    };
    if s.len() > MAX_TOKEN_ID_BYTES {
        return false;
    }
    let Some((user, rest)) = s.split_once('@') else {
        return false;
    };
    let Some((realm, name)) = rest.split_once('!') else {
        return false;
    };
    part_ok(user) && part_ok(realm) && part_ok(name)
}

fn parse_token_id(raw: &str) -> Result<String, Response> {
    let id = raw.trim();
    if valid_token_id(id) {
        Ok(id.to_string())
    } else {
        Err(unprocessable("bad_token_id"))
    }
}

/// A new secret from the request: trimmed, `None` when empty or omitted.
fn parse_secret(raw: Option<String>) -> Result<Option<String>, Response> {
    let Some(raw) = raw else { return Ok(None) };
    let s = raw.trim();
    if s.is_empty() {
        return Ok(None);
    }
    if s.len() > MAX_SECRET_BYTES || s.chars().any(char::is_control) {
        return Err(unprocessable("bad_token_secret"));
    }
    Ok(Some(s.to_string()))
}

async fn load(st: &AppState) -> Result<Option<ProxmoxConfig>, Response> {
    let v = store::blocking(st.store.clone(), |s| s.get_setting(CONFIG_SETTING))
        .await
        .map_err(internal)?;
    match v {
        None => Ok(None),
        Some(v) => match ProxmoxConfig::from_json(&v) {
            Some(c) => Ok(Some(c)),
            None => {
                // Treat as absent so the owner can overwrite it.
                tracing::warn!("stored proxmox settings are malformed");
                Ok(None)
            }
        },
    }
}

fn view(cfg: Option<&ProxmoxConfig>) -> serde_json::Value {
    match cfg {
        Some(c) => json!({
            "base_url": c.base_url.as_str(),
            "token_id": c.token_id,
            "token_secret_set": !c.token_secret_sealed.is_empty(),
            "fingerprint": c.fingerprint.map(|f| f.to_string()),
        }),
        None => json!({
            "base_url": null,
            "token_id": null,
            "token_secret_set": false,
            "fingerprint": null,
        }),
    }
}

async fn get_proxmox(State(st): State<AppState>) -> Result<Response, Response> {
    let cfg = load(&st).await?;
    Ok(Json(view(cfg.as_ref())).into_response())
}

#[derive(Deserialize)]
struct PutBody {
    base_url: String,
    token_id: String,
    token_secret: Option<String>,
    fingerprint: Option<String>,
}

async fn put_proxmox(
    State(st): State<AppState>,
    JsonBody(body): JsonBody<PutBody>,
) -> Result<Response, Response> {
    let base_url = parse_base_url(&body.base_url)?;
    let token_id = parse_token_id(&body.token_id)?;
    let new_secret = parse_secret(body.token_secret)?;
    let fingerprint = match body.fingerprint.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) => Some(
            s.parse::<Fingerprint>()
                .map_err(|_| unprocessable("bad_fingerprint"))?,
        ),
    };
    let stored = load(&st).await?;
    let sealed = match new_secret {
        Some(secret) => st.secrets.seal(secret.as_bytes()),
        // Keep the stored secret only for the server it was entered for.
        None => match stored {
            Some(c) if c.base_url == base_url && !c.token_secret_sealed.is_empty() => {
                c.token_secret_sealed
            }
            _ => return Err(unprocessable("token_secret_required")),
        },
    };
    let cfg = ProxmoxConfig {
        base_url,
        token_id,
        token_secret_sealed: sealed,
        fingerprint,
    };
    let value = cfg.to_json();
    store::blocking(st.store.clone(), move |s| {
        s.set_setting(CONFIG_SETTING, &value)
    })
    .await
    .map_err(internal)?;
    tracing::info!(
        base_url = %cfg.base_url,
        pinned = cfg.fingerprint.is_some(),
        "proxmox settings saved"
    );
    Ok(Json(view(Some(&cfg))).into_response())
}

#[derive(Deserialize)]
struct TestBody {
    base_url: String,
    token_id: String,
    token_secret: Option<String>,
}

/// Tries a connection with the given settings. Saves nothing. The stored
/// secret and pin are used only when `base_url` equals the stored one.
async fn test_proxmox(
    State(st): State<AppState>,
    JsonBody(body): JsonBody<TestBody>,
) -> Result<Response, Response> {
    let base_url = parse_base_url(&body.base_url)?;
    let token_id = parse_token_id(&body.token_id)?;
    let new_secret = parse_secret(body.token_secret)?;
    let stored = load(&st).await?.filter(|c| c.base_url == base_url);
    let pin = stored.as_ref().and_then(|c| c.fingerprint);
    let secret = match (new_secret, &stored) {
        (Some(s), _) => s,
        (None, Some(c)) => match c.open_secret(&st.secrets) {
            Ok(s) => s,
            Err(e) => {
                return Ok(Json(json!({
                    "ok": false, "fingerprint_seen": null,
                    "guests_found": null, "error": e.to_string(),
                }))
                .into_response());
            }
        },
        (None, None) => return Err(unprocessable("token_secret_required")),
    };
    let client = ProxmoxClient::new(base_url, token_id, secret, pin);
    let result = client.list_resources().await;
    let seen = client.seen_fingerprint().map(|f| f.to_string());
    let out = match result {
        Ok(guests) => json!({
            "ok": true, "fingerprint_seen": seen,
            "guests_found": guests.len(), "error": null,
        }),
        Err(e) => json!({
            "ok": false, "fingerprint_seen": seen,
            "guests_found": null, "error": e.to_string(),
        }),
    };
    Ok(Json(out).into_response())
}
