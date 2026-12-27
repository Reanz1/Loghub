//! `/api/v1/settings/notifications`: the ntfy/Gotify target and a test send.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use super::{internal, unprocessable, write};
use crate::auth::JsonBody;
use crate::notify::send::{Message, Sender};
use crate::notify::{self, Input, NotifyConfig, SETTING};
use crate::state::AppState;
use crate::store;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/settings/notifications",
            get(get_notifications).put(put_notifications),
        )
        .route(
            "/api/v1/settings/notifications/test",
            post(test_notifications),
        )
}

async fn load(st: &AppState) -> Result<NotifyConfig, Response> {
    store::blocking(st.store.clone(), |s| notify::stored(s))
        .await
        .map_err(internal)
}

/// Everything but the token.
fn view(c: &NotifyConfig) -> serde_json::Value {
    json!({
        "enabled": c.enabled,
        "service": c.service,
        "url": c.url,
        "topic": c.topic,
        "token_set": c.token_sealed.is_some(),
        "fingerprint": c.fingerprint.map(|f| f.to_string()),
        "quiet_secs": c.quiet_secs,
        "os_updates": c.os_updates,
        "container_updates": c.container_updates,
    })
}

async fn get_notifications(State(st): State<AppState>) -> Result<Response, Response> {
    Ok(Json(view(&load(&st).await?)).into_response())
}

#[derive(Deserialize)]
struct PutBody {
    #[serde(flatten)]
    input: Input,
    /// Blank or omitted keeps the stored token.
    token: Option<String>,
    /// Forgets the stored token.
    #[serde(default)]
    clear_token: bool,
}

async fn put_notifications(
    State(st): State<AppState>,
    JsonBody(body): JsonBody<PutBody>,
) -> Result<Response, Response> {
    let stored = load(&st).await?;
    let cfg = notify::update(
        &stored,
        body.input,
        body.token.as_deref(),
        body.clear_token,
        &st.secrets,
    )
    .map_err(unprocessable)?;
    let value = serde_json::to_value(&cfg).map_err(internal)?;
    write(&st, SETTING, value).await?;
    tracing::info!(
        enabled = cfg.enabled,
        service = cfg.service.name(),
        "notification settings saved"
    );
    Ok(Json(view(&cfg)).into_response())
}

/// Sends one test message with the saved settings (also while disabled).
/// One attempt, so the button answers quickly.
async fn test_notifications(State(st): State<AppState>) -> Result<Response, Response> {
    let cfg = load(&st).await?;
    if !cfg.complete() {
        return Err(unprocessable("notify_not_configured"));
    }
    let token = cfg
        .open_token(&st.secrets)
        .map_err(|_| unprocessable("notify_token_unreadable"))?;
    let message = Message {
        title: "Loghub test".into(),
        body: "Notifications from Loghub work.".into(),
        errors: false,
        containers: false,
    };
    match Sender::new(&cfg, token)
        .single_attempt()
        .send(&message)
        .await
    {
        Ok(()) => Ok(Json(json!({ "ok": true })).into_response()),
        // The code names the status or error kind only.
        Err(e) => {
            Err((StatusCode::BAD_GATEWAY, Json(json!({ "error": e.code() }))).into_response())
        }
    }
}
