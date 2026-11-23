//! `GET /api/v1/openapi.json`: the OpenAPI 3.1 document of the public API.
//!
//! No auth: it describes routes and shapes, never data. The operations are
//! annotated next to their handlers; this module collects them and holds the
//! documentation-only wrapper types for bodies the handlers build with
//! `json!`.

use std::sync::OnceLock;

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

/// The document, with the version of this build. Built once.
fn document() -> &'static utoipa::openapi::OpenApi {
    static DOC: OnceLock<utoipa::openapi::OpenApi> = OnceLock::new();
    DOC.get_or_init(|| {
        let mut doc = ApiDoc::openapi();
        doc.info.version = env!("CARGO_PKG_VERSION").to_string();
        doc
    })
}

/// Public route, no auth. Mount inside the CORS layer, outside `require_api`.
pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/openapi.json", get(|| async { Json(document()) }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use loghub_proto::{Level, SourceKind, SourceState, Stream};
    use serde::Serialize;
    use serde_json::Value;

    use super::*;

    fn doc_keys(name: &str) -> BTreeSet<String> {
        let doc = serde_json::to_value(document()).unwrap();
        let schemas = &doc["components"]["schemas"];
        let s = &schemas[name];
        let mut keys: BTreeSet<String> = s["properties"]
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        // `#[serde(flatten)]` documents as allOf: a `$ref` plus an object.
        for part in s["allOf"].as_array().into_iter().flatten() {
            if let Some(r) = part["$ref"].as_str() {
                keys.extend(doc_keys(r.rsplit('/').next().unwrap()));
            }
            keys.extend(
                part["properties"]
                    .as_object()
                    .into_iter()
                    .flat_map(|o| o.keys().cloned()),
            );
        }
        keys
    }

    fn json_keys(v: &impl Serialize) -> BTreeSet<String> {
        match serde_json::to_value(v).unwrap() {
            Value::Object(o) => o.keys().cloned().collect(),
            other => panic!("not an object: {other}"),
        }
    }

    fn metrics() -> MetricsView {
        MetricsView {
            cpu_pct: 1.0,
            mem_pct: 2.0,
            origin: "collector",
            ts_ms: 3,
            stale: false,
            cpu_docker_pct: 4.0,
        }
    }

    fn source() -> SourceView {
        SourceView {
            id: 1,
            name: "web".into(),
            stack: Some("s".into()),
            state: SourceState::Running,
            logs_available: true,
            metrics: Some(metrics()),
            errors_1h: 0,
            key: "docker:web".into(),
            kind: SourceKind::Container,
            unavailable_reason: Some("x".into()),
        }
    }

    #[test]
    fn schemas_match_serialized_json() {
        let host = HostView {
            id: "h".into(),
            name: "pve1".into(),
            kind: "qemu".into(),
            node: Some("pve1".into()),
            vmid: Some(100),
            status: Some("running".into()),
            removed: false,
            metrics: Some(metrics()),
            collector: Some(CollectorView {
                id: "c".into(),
                online: true,
                version: Some("1".into()),
                cipher: Some("x".into()),
            }),
            sources: vec![source()],
            color_tag: Some("red".into()),
        };
        let line = LineView {
            id: 1,
            ts_ms: 2,
            level: Level::Info,
            stream: Stream::Stdout,
            text: "hi",
        };
        let summary = SummaryView {
            guests: GuestCounts {
                total: 0,
                running: 0,
                stopped: 0,
                removed: 0,
            },
            containers: ContainerCounts {
                total: 0,
                running: 0,
                down: 0,
            },
            collectors: CollectorCounts {
                online: 0,
                offline: 0,
            },
            cpu_max: Some(Peak {
                pct: 1.0,
                name: "a".into(),
            }),
            mem_max: None,
            errors_1h: 0,
            down: vec![],
            ts_ms: 0,
        };
        let container = ContainerView {
            source: source(),
            guest: "g".into(),
            guest_id: "h".into(),
        };
        assert_eq!(json_keys(&host), doc_keys("HostView"));
        assert_eq!(json_keys(&host.metrics), doc_keys("MetricsView"));
        assert_eq!(json_keys(&host.sources[0]), doc_keys("SourceView"));
        assert_eq!(json_keys(&line), doc_keys("LineView"));
        assert_eq!(json_keys(&summary), doc_keys("SummaryView"));
        assert_eq!(json_keys(&container), doc_keys("ContainerView"));
        // Serde-skipped fields stay out of the document.
        for (schema, skipped) in [
            ("HostView", "color_tag"),
            ("MetricsView", "cpu_docker_pct"),
            ("SourceView", "key"),
            ("SourceView", "kind"),
            ("SourceView", "unavailable_reason"),
        ] {
            assert!(!doc_keys(schema).contains(skipped), "{schema}.{skipped}");
        }
    }
}
