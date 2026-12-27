//! Settings API: Proxmox connection settings and a connectivity test,
//! appearance, notifications, and the collector encryption strength.
//!
//! The Proxmox token secret and the notification token are write-only: they
//! are sealed before they are stored and no response ever contains them.

// Handlers return `Result<_, Response>` so `?` yields the JSON error body.
#![allow(clippy::result_large_err)]

use std::fmt::Display;
use std::sync::{Arc, RwLock};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use loghub_tls::{Fingerprint, Strength};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;
use utoipa::ToSchema;

use super::openapi::ErrorBody;
use crate::auth::{JsonBody, error, internal_in};
use crate::ingest::LiveEvent;
use crate::proxmox::{
    CONFIG_SETTING, ProxmoxConfig, STATUS_SETTING, client::ProxmoxClient, poller,
};
use crate::state::AppState;
use crate::store::{self, Origin};

mod notifications;

const MAX_URL_BYTES: usize = 512;
const MAX_TOKEN_ID_BYTES: usize = 128;
const MAX_SECRET_BYTES: usize = 512;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/settings/proxmox",
            get(get_proxmox).put(put_proxmox).delete(delete_proxmox),
        )
        .route("/api/v1/settings/proxmox/test", post(test_proxmox))
        .route(
            "/api/v1/settings/appearance",
            get(get_appearance).put(put_appearance),
        )
        .route(
            "/api/v1/settings/security/strength",
            get(get_strength).put(put_strength),
        )
        .route("/api/v1/settings/api", get(get_api).put(put_api))
        .merge(notifications::router())
        .layer(middleware::map_response(super::no_store))
}

fn internal(e: impl Display) -> Response {
    internal_in("settings api", e)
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

async fn read(st: &AppState, key: &'static str) -> Result<Option<serde_json::Value>, Response> {
    store::blocking(st.store.clone(), move |s| s.get_setting(key))
        .await
        .map_err(internal)
}

async fn write(st: &AppState, key: &'static str, value: serde_json::Value) -> Result<(), Response> {
    store::blocking(st.store.clone(), move |s| s.set_setting(key, &value))
        .await
        .map_err(internal)
}

async fn load(st: &AppState) -> Result<Option<ProxmoxConfig>, Response> {
    match read(st, CONFIG_SETTING).await? {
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

/// `view` plus `status`: the last poll outcome (`{ok, last_error,
/// last_ok_ms}`), or `null` before the first poll.
async fn view_with_status(
    st: &AppState,
    cfg: Option<&ProxmoxConfig>,
) -> Result<serde_json::Value, Response> {
    let status = read(st, STATUS_SETTING).await?;
    let mut v = view(cfg);
    v["status"] = status.unwrap_or(serde_json::Value::Null);
    Ok(v)
}

async fn get_proxmox(State(st): State<AppState>) -> Result<Response, Response> {
    let cfg = load(&st).await?;
    Ok(Json(view_with_status(&st, cfg.as_ref()).await?).into_response())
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
    write(&st, CONFIG_SETTING, cfg.to_json()).await?;
    tracing::info!(
        base_url = %cfg.base_url,
        pinned = cfg.fingerprint.is_some(),
        "proxmox settings saved"
    );
    Ok(Json(view_with_status(&st, Some(&cfg)).await?).into_response())
}

/// Forgets the Proxmox connection: deletes the settings, the guest hosts
/// without a collector and every Proxmox metric. Guests with a collector
/// stay as standalone hosts. Safe to repeat.
async fn delete_proxmox(State(st): State<AppState>) -> Result<Response, Response> {
    let out = {
        // Waits for a poll that is applying its result, and keeps the next
        // one from applying a result fetched with the old settings.
        let _guard = poller::APPLY_LOCK.lock().await;
        store::blocking(st.store.clone(), |s| {
            s.disconnect_proxmox(&[CONFIG_SETTING, STATUS_SETTING])
        })
        .await
        .map_err(internal)?
    };
    st.history.clear_origin(Origin::Proxmox);
    st.publish(LiveEvent::InventoryChanged);
    tracing::info!(
        removed = out.hosts_removed,
        detached = out.hosts_detached,
        "proxmox disconnected"
    );
    Ok(Json(out).into_response())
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
                return Ok(
                    Json(test_result(false, None, None, Some(e.to_string()))).into_response()
                );
            }
        },
        (None, None) => return Err(unprocessable("token_secret_required")),
    };
    let client = ProxmoxClient::new(base_url, token_id, secret, pin);
    let result = client.list_resources().await;
    let seen = client.seen_fingerprint().map(|f| f.to_string());
    let out = match result {
        Ok(guests) => test_result(true, seen, Some(guests.len()), None),
        Err(e) => test_result(false, seen, None, Some(e.to_string())),
    };
    Ok(Json(out).into_response())
}

/// The body of a Proxmox connection test.
fn test_result(
    ok: bool,
    seen: Option<String>,
    guests: Option<usize>,
    error: Option<String>,
) -> serde_json::Value {
    json!({
        "ok": ok, "fingerprint_seen": seen,
        "guests_found": guests, "error": error,
    })
}

// ---------------------------------------------------------------------------
// Appearance

/// Setting holding [`Appearance`].
pub const APPEARANCE_SETTING: &str = "appearance";
const STYLES: [&str; 2] = ["papercraft", "minimal"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Appearance {
    pub style: String,
    pub reduce_motion: bool,
    /// Keep stopped guests and containers off the board.
    #[serde(default = "yes")]
    pub hide_stopped: bool,
    /// Guest trays start folded shut.
    #[serde(default = "yes")]
    pub trays_closed: bool,
}

/// Serde default for the board options: on, also for values stored by a
/// hub that did not know them yet.
fn yes() -> bool {
    true
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance {
            style: "papercraft".into(),
            reduce_motion: false,
            hide_stopped: true,
            trays_closed: true,
        }
    }
}

async fn get_appearance(State(st): State<AppState>) -> Result<Response, Response> {
    let v = read(&st, APPEARANCE_SETTING).await?;
    let a = v
        .and_then(|v| serde_json::from_value::<Appearance>(v).ok())
        .filter(|a| STYLES.contains(&a.style.as_str()))
        .unwrap_or_default();
    Ok(Json(a).into_response())
}

async fn put_appearance(
    State(st): State<AppState>,
    JsonBody(a): JsonBody<Appearance>,
) -> Result<Response, Response> {
    if !STYLES.contains(&a.style.as_str()) {
        return Err(unprocessable("bad_request"));
    }
    let value = serde_json::to_value(&a).map_err(internal)?;
    write(&st, APPEARANCE_SETTING, value).await?;
    Ok(Json(a).into_response())
}

// ---------------------------------------------------------------------------
// Collector encryption strength

/// Setting holding the [`Strength`] as a JSON string.
pub const STRENGTH_SETTING: &str = "tls_strength";

/// The stored strength; `Auto` when unset or unreadable.
pub fn stored_strength(store: &dyn store::Store) -> store::Result<Strength> {
    Ok(match store.get_setting(STRENGTH_SETTING)? {
        None => Strength::Auto,
        Some(v) => serde_json::from_value(v).unwrap_or_else(|_| {
            tracing::warn!("stored tls_strength is malformed; using auto");
            Strength::Auto
        }),
    })
}

#[derive(Serialize, Deserialize)]
struct StrengthBody {
    strength: Strength,
}

async fn get_strength(State(st): State<AppState>) -> Result<Response, Response> {
    let strength = store::blocking(st.store.clone(), |s| stored_strength(s))
        .await
        .map_err(internal)?;
    Ok(Json(StrengthBody { strength }).into_response())
}

/// Serialises strength changes: build, store, reload and kick run as one.
static STRENGTH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Builds the TLS config for the new strength first; only if that works the
/// strength is stored, the server's config reloaded for new handshakes and
/// every collector connection closed so they reconnect with it.
async fn put_strength(
    State(st): State<AppState>,
    JsonBody(raw): JsonBody<serde_json::Value>,
) -> Result<Response, Response> {
    let StrengthBody { strength } =
        serde_json::from_value(raw).map_err(|_| unprocessable("bad_request"))?;
    let value = serde_json::to_value(strength).map_err(internal)?;
    let _guard = STRENGTH_LOCK.lock().await;
    let config = match &st.server_tls {
        Some(tls) => Some(tls.build(strength).map_err(internal)?),
        None => None,
    };
    write(&st, STRENGTH_SETTING, value).await?;
    if let (Some(tls), Some(config)) = (&st.server_tls, config) {
        tls.reload(config);
    }
    st.registry.kick_all();
    tracing::info!(?strength, "collector encryption strength changed");
    Ok(Json(StrengthBody { strength }).into_response())
}

// ---------------------------------------------------------------------------
// Public API: Prometheus switch and widget CORS origins

/// Setting holding [`ApiSettings`] as one JSON object.
pub const API_SETTING: &str = "api";
const MAX_ORIGINS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApiSettings {
    pub prometheus_enabled: bool,
    /// Normalised `scheme://host[:port]` origins allowed to call the public
    /// API from a browser.
    pub allowed_origins: Vec<String>,
}

impl Default for ApiSettings {
    fn default() -> Self {
        ApiSettings {
            prometheus_enabled: true,
            allowed_origins: Vec::new(),
        }
    }
}

/// The stored API settings; defaults when unset or unreadable.
pub fn stored_api(store: &dyn store::Store) -> store::Result<ApiSettings> {
    Ok(match store.get_setting(API_SETTING)? {
        None => ApiSettings::default(),
        Some(v) => serde_json::from_value(v).unwrap_or_else(|_| {
            tracing::warn!("stored api settings are malformed; using defaults");
            ApiSettings::default()
        }),
    })
}

/// The API settings in memory, so CORS and Prometheus do not read the
/// store per request. Loaded on first use; [`put_api`] replaces it, so a
/// change applies at once.
#[derive(Debug, Default)]
pub struct ApiSettingsCache(RwLock<Option<Arc<ApiSettings>>>);

impl ApiSettingsCache {
    fn get(&self) -> Option<Arc<ApiSettings>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, v: Arc<ApiSettings>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Some(v);
    }

    /// Stores `v` unless something (a racing `PUT`) already did.
    fn fill(&self, v: Arc<ApiSettings>) -> Arc<ApiSettings> {
        self.0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert(v)
            .clone()
    }
}

/// The API settings: cached, else [`stored_api`] off the async threads.
/// A store error is not cached.
pub(crate) async fn load_api(st: &AppState) -> store::Result<Arc<ApiSettings>> {
    if let Some(v) = st.api_settings.get() {
        return Ok(v);
    }
    let v = store::blocking(st.store.clone(), |s| stored_api(s)).await?;
    Ok(st.api_settings.fill(Arc::new(v)))
}

/// `scheme://host[:port]` with scheme http or https and nothing else.
/// Returns the normalised form (lower-case host, default port dropped).
fn parse_origin(raw: &str) -> Option<String> {
    let (scheme, rest) = raw.split_once("://")?;
    if !matches!(scheme, "http" | "https")
        || rest.is_empty()
        || rest.contains(['/', '?', '#', '@', '\\'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    url.host_str().filter(|h| !h.is_empty())?;
    Some(url.origin().ascii_serialization())
}

#[utoipa::path(
    get,
    path = "/api/v1/settings/api",
    tag = "settings",
    description = "Browser session only; API tokens are not accepted. Reads the public API settings. Required: session.",
    responses(
        (status = 200, description = "OK.", body = ApiSettings),
        (status = 401, description = "No valid session.", body = ErrorBody)
    ),
    security(("sessionAuth" = [])),
    extensions(("x-scope" = json!("session"))),
)]
async fn get_api(State(st): State<AppState>) -> Result<Response, Response> {
    Ok(Json(&*load_api(&st).await.map_err(internal)?).into_response())
}

#[utoipa::path(
    put,
    path = "/api/v1/settings/api",
    tag = "settings",
    description = "Browser session only; API tokens are not accepted. Replaces the public API settings (Prometheus switch, allowed widget origins). Origins are normalised and de-duplicated. Required: session, with the CSRF header.",
    request_body = ApiSettings,
    responses(
        (status = 200, description = "The stored settings.", body = ApiSettings),
        (status = 400, description = "invalid_origin: not a `scheme://host[:port]` origin, or more than 32.", body = ErrorBody), (status = 401, description = "No valid session.", body = ErrorBody), (status = 403, description = "Missing or wrong CSRF token (state-changing requests).", body = ErrorBody)
    ),
    security(("sessionAuth" = [])),
    extensions(("x-scope" = json!("session"))),
)]
async fn put_api(
    State(st): State<AppState>,
    JsonBody(body): JsonBody<ApiSettings>,
) -> Result<Response, Response> {
    let invalid = || error(StatusCode::BAD_REQUEST, "invalid_origin");
    if body.allowed_origins.len() > MAX_ORIGINS {
        return Err(invalid());
    }
    let mut origins: Vec<String> = Vec::new();
    for raw in &body.allowed_origins {
        let o = parse_origin(raw).ok_or_else(invalid)?;
        if !origins.contains(&o) {
            origins.push(o);
        }
    }
    let new = ApiSettings {
        prometheus_enabled: body.prometheus_enabled,
        allowed_origins: origins,
    };
    let value = serde_json::to_value(&new).map_err(internal)?;
    write(&st, API_SETTING, value).await?;
    let new = Arc::new(new);
    st.api_settings.set(new.clone());
    Ok(Json(&*new).into_response())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Request, header};
    use tower::ServiceExt;

    use super::*;
    use crate::crypto::tls::{ServerTls, load_or_create};
    use crate::store::SqliteStore;

    #[tokio::test]
    async fn strength_not_stored_when_tls_config_cannot_be_built() {
        let dir = crate::crypto::test_dir("strength");
        let cert = load_or_create(&dir).unwrap();
        let mut st = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
        st.server_tls = Some(Arc::new(ServerTls::with_broken_key_for_tests(&cert)));
        let app = router().with_state(st.clone());
        let req = Request::put("/api/v1/settings/security/strength")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"strength":"aes128"}"#))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(st.store.get_setting(STRENGTH_SETTING).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
