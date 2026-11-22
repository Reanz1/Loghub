//! `GET /api/v1/openapi.json`: the OpenAPI 3.1 document of the public API.
//!
//! No auth: it describes routes and shapes, never data. The operations are
//! annotated next to their handlers; this module collects them and holds the
//! documentation-only wrapper types for bodies the handlers build with
//! `json!`.

use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi, ToSchema};

use super::dashboard::{CollectorView, HostView, MetricsView, SourceView};
use super::logs::{LineView, SearchLine};
use super::public::{
    CollectorCounts, ContainerCounts, ContainerView, GuestCounts, HistoryView, Peak, SummaryView,
};
use super::settings::ApiSettings;
use super::tokens::CreateBody;
use crate::state::AppState;

/// `{"error": "<code>"}`, the body of every error response.
#[derive(Serialize, ToSchema)]
#[allow(dead_code)]
pub(crate) struct ErrorBody {
    #[schema(example = "not_found")]
    error: String,
}

/// `GET /api/v1/guests`.
#[derive(Serialize, ToSchema)]
#[allow(dead_code)]
pub(crate) struct GuestsBody {
    guests: Vec<HostView>,
}

/// `GET /api/v1/containers`.
#[derive(Serialize, ToSchema)]
#[allow(dead_code)]
pub(crate) struct ContainersBody {
    containers: Vec<ContainerView>,
}

/// `GET /api/v1/sources/{id}/logs`.
#[derive(Serialize, ToSchema)]
#[allow(dead_code)]
pub(crate) struct LinesBody<'a> {
    lines: Vec<LineView<'a>>,
}

/// `GET /api/v1/logs/search`.
#[derive(Serialize, ToSchema)]
#[allow(dead_code)]
pub(crate) struct SearchBody<'a> {
    lines: Vec<SearchLine<'a>>,
}

/// One API token as listed. Never carries the secret.
#[derive(Serialize, ToSchema)]
#[allow(dead_code)]
pub(crate) struct TokenInfo {
    id: i64,
    name: String,
    /// Any of `read:metrics`, `read:logs`, `read:integrations`, `admin`.
    scopes: Vec<String>,
    created_ms: i64,
    expires_ms: Option<i64>,
    last_used_ms: Option<i64>,
    revoked: bool,
}

/// `GET /api/v1/tokens`.
#[derive(Serialize, ToSchema)]
#[allow(dead_code)]
pub(crate) struct TokensBody {
    tokens: Vec<TokenInfo>,
}

/// `POST /api/v1/tokens`: the only time the secret is returned.
#[derive(Serialize, ToSchema)]
#[allow(dead_code)]
pub(crate) struct CreatedToken {
    /// `lht_` followed by 43 base64url characters. Shown once.
    token: String,
    info: TokenInfo,
}

/// Adds the security schemes.
struct Security;

impl Modify for Security {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let c = openapi.components.get_or_insert_with(Default::default);
        c.add_security_scheme(
            "bearerAuth",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some(
                        "API token (`lht_...`) in `Authorization: Bearer <token>`. \
                         A browser session (cookie) is accepted too and holds every scope.",
                    ))
                    .build(),
            ),
        );
        c.add_security_scheme(
            "sessionAuth",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                crate::auth::session::COOKIE_NAME,
                "Browser session cookie; state-changing requests also need the \
                 `X-CSRF-Token` header.",
            ))),
        );
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Loghub API",
        description = "Read API for widgets, Home Assistant, Prometheus and dashboards. \
            Stored log lines are already masked. Scopes: `read:metrics`, `read:logs`, \
            `read:integrations`, `admin` (implies all others).",
        license(name = "MIT"),
    ),
    paths(
        super::public::summary_handler,
        super::public::guests,
        super::public::guest,
        super::public::containers,
        super::public::history,
        super::prometheus::metrics,
        super::stream::stream,
        super::logs::logs,
        super::logs::search,
        super::tokens::list,
        super::tokens::create,
        super::tokens::revoke,
        super::settings::get_api,
        super::settings::put_api,
    ),
    components(schemas(
        ErrorBody, GuestsBody, ContainersBody, LinesBody, SearchBody, TokenInfo, TokensBody,
        CreatedToken, CreateBody, ApiSettings, HostView, MetricsView, CollectorView, SourceView,
        SummaryView, GuestCounts, ContainerCounts, CollectorCounts, Peak, ContainerView,
        HistoryView, LineView, SearchLine,
    )),
    tags(
        (name = "summary", description = "Hub-wide counts and peaks."),
        (name = "guests", description = "Guests, hosts and their containers."),
        (name = "logs", description = "Stored log lines."),
        (name = "history", description = "Recent CPU/RAM points."),
        (name = "stream", description = "Server-sent events."),
        (name = "prometheus", description = "Prometheus text exposition."),
        (name = "tokens", description = "API token management (session or admin)."),
        (name = "settings", description = "API settings (browser session only)."),
    ),
    modifiers(&Security),
)]
struct ApiDoc;

/// The document, with the version of this build.
fn document() -> utoipa::openapi::OpenApi {
    let mut doc = ApiDoc::openapi();
    doc.info.version = env!("CARGO_PKG_VERSION").to_string();
    doc
}

/// Public route, no auth. Mount inside the CORS layer, outside `require_api`.
pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/openapi.json", get(|| async { Json(document()) }))
}
