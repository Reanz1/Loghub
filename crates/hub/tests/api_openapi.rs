//! The OpenAPI document lists every public route with its scope.

use std::sync::Arc;

use axum::Router;
use axum::http::Method;
use loghub_hub::state::AppState;
use loghub_hub::store::SqliteStore;
use serde_json::{Value, json};

mod common;

use common::{Req, Resp};

/// Every public route: path, method, required scope. Keep in step with the
/// groups in `api/mod.rs` (`public`, `token_routes`, and the `/settings/api`
/// route of `protected`); `openapi_routes_are_mounted` probes each one
/// against the real router.
const ROUTES: &[(&str, &str, &str)] = &[
    ("/api/v1/summary", "get", "read:metrics"),
    ("/api/v1/guests", "get", "read:metrics"),
    ("/api/v1/guests/{id}", "get", "read:metrics"),
    ("/api/v1/containers", "get", "read:metrics"),
    ("/api/v1/metrics/history", "get", "read:metrics"),
    ("/api/v1/metrics", "get", "read:metrics"),
    ("/api/v1/stream", "get", "read:metrics"),
    ("/api/v1/sources/{id}/logs", "get", "read:logs"),
    ("/api/v1/logs/search", "get", "read:logs"),
    ("/api/v1/tokens", "get", "admin"),
    ("/api/v1/tokens", "post", "admin"),
    ("/api/v1/tokens/{id}", "delete", "admin"),
    ("/api/v1/settings/api", "get", "session"),
    ("/api/v1/settings/api", "put", "session"),
];

const TAGS: &[&str] = &[
    "summary",
    "guests",
    "logs",
    "history",
    "stream",
    "prometheus",
    "tokens",
    "settings",
];

fn app() -> Router {
    let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
    loghub_hub::api::router(state)
}

async fn doc() -> Resp {
    Req::new(Method::GET, "/api/v1/openapi.json")
        .send(&app())
        .await
}

#[tokio::test]
async fn openapi_lists_every_public_route() {
    let r = doc().await;
    assert_eq!(r.status, 200, "{}", r.text);
    for (path, method, _) in ROUTES {
        let op = &r.json["paths"][path][method];
        assert!(op.is_object(), "missing {method} {path}");
        assert!(
            op["responses"]["200"].is_object()
                || op["responses"]["201"].is_object()
                || op["responses"]["204"].is_object(),
            "{method} {path} has no success response"
        );
        let tag = op["tags"][0].as_str().unwrap_or_default();
        assert!(TAGS.contains(&tag), "{method} {path}: bad tag {tag:?}");
    }
    let n: usize = r.json["paths"]
        .as_object()
        .unwrap()
        .values()
        .map(|p| p.as_object().unwrap().len())
        .sum();
    assert_eq!(n, ROUTES.len(), "document has undeclared operations");
}

#[tokio::test]
async fn openapi_operations_declare_scope() {
    let r = doc().await;
    for (path, method, scope) in ROUTES {
        let op = &r.json["paths"][path][method];
        assert_eq!(op["x-scope"], *scope, "{method} {path}");
        let d = op["description"].as_str().unwrap_or_default();
        assert!(
            d.contains(scope),
            "{method} {path}: description lacks scope"
        );
        let key = if *scope == "session" {
            "sessionAuth"
        } else {
            "bearerAuth"
        };
        assert_eq!(
            op["security"][0][key],
            Value::Array(vec![]),
            "{method} {path}"
        );
    }
    let stream = r.json["paths"]["/api/v1/stream"]["get"]["description"]
        .as_str()
        .unwrap();
    for ev in [
        "summary",
        "metrics",
        "inventory",
        "lines",
        "resync",
        ": ping",
    ] {
        assert!(stream.contains(ev), "stream description lacks {ev}");
    }
    let guests = r.json["paths"]["/api/v1/guests"]["get"]["description"]
        .as_str()
        .unwrap();
    assert!(guests.contains("standalone"));
    let tok = r.json["paths"]["/api/v1/tokens"]["get"]["description"]
        .as_str()
        .unwrap();
    assert!(tok.contains("session") && tok.contains("admin"));
}

#[tokio::test]
async fn openapi_is_valid_json_with_bearer_scheme() {
    let r = doc().await;
    assert_eq!(r.status, 200);
    assert!(r.json["openapi"].as_str().unwrap().starts_with("3.1"));
    assert_eq!(r.json["info"]["title"], "Loghub API");
    assert_eq!(r.json["info"]["version"], env!("CARGO_PKG_VERSION"));
    let s = &r.json["components"]["securitySchemes"]["bearerAuth"];
    assert_eq!(s["type"], "http");
    assert_eq!(s["scheme"], "bearer");
    assert_eq!(
        r.json["components"]["securitySchemes"]["sessionAuth"]["in"],
        "cookie"
    );
    assert!(r.json["components"]["schemas"]["SummaryView"].is_object());
    assert!(r.json["components"]["schemas"]["HostView"].is_object());
}

/// The path with `{id}` filled in.
fn concrete(path: &str) -> String {
    path.replace("{id}", "1")
}

/// Probes each route of ROUTES with a logged-in session (every scope, CSRF
/// header set), so the request passes auth and reaches the method router.
/// A path missing from the router gives the web fallback's 404 (no
/// `Cache-Control: no-store`); a method missing from the path gives 405.
/// Handler answers (200, 400, 404 for an unknown id) carry `no-store`.
/// Without auth a wrong method would be 401 (the auth layers wrap the 405
/// fallback), so the probe must be authenticated.
#[tokio::test]
async fn openapi_routes_are_mounted() {
    let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
    let (cookie, csrf) = common::seed_session(&state);
    let app = loghub_hub::api::router(state);
    let send = |m: Method, uri: String| {
        let req = Req::new(m, &uri)
            .cookie(&cookie)
            .csrf(&csrf)
            .json(json!({}));
        let app = app.clone();
        async move { req.send(&app).await }
    };
    for (path, method, _) in ROUTES {
        let m: Method = method.to_uppercase().parse().unwrap();
        let mut uri = concrete(path);
        if *path == "/api/v1/stream" {
            // A bad event name makes the handler answer 400 instead of streaming.
            uri.push_str("?events=bogus");
        }
        let r = send(m, uri).await;
        assert_ne!(r.status, 405, "{method} {path}: method not mounted");
        assert!(
            r.no_store(),
            "{method} {path}: not answered by a handler ({} {})",
            r.status,
            r.text
        );
    }
    // Controls: an unmounted path and an unmounted method are told apart.
    let miss = send(Method::GET, "/api/v1/nope".into()).await;
    assert_eq!(miss.status, 404);
    assert!(!miss.no_store(), "fallback 404 must differ from handlers");
    let wrong = send(Method::DELETE, "/api/v1/summary".into()).await;
    assert_eq!(wrong.status, 405);
}

#[tokio::test]
async fn openapi_needs_no_auth_and_follows_cors() {
    let state = AppState::for_tests(Arc::new(SqliteStore::memory().unwrap()));
    let app = loghub_hub::api::router(state.clone());
    let origin = "https://widget.example";
    // Default allow-list is empty: no CORS grant.
    let r = Req::new(Method::GET, "/api/v1/openapi.json")
        .header("origin", origin)
        .send(&app)
        .await;
    assert_eq!(r.status, 200);
    assert!(r.headers.get("access-control-allow-origin").is_none());

    let (cookie, csrf) = common::seed_session(&state);
    let r = Req::new(Method::PUT, "/api/v1/settings/api")
        .cookie(&cookie)
        .csrf(&csrf)
        .json(json!({"prometheus_enabled": true, "allowed_origins": [origin]}))
        .send(&app)
        .await;
    assert_eq!(r.status, 200, "{}", r.text);
    // No Authorization anywhere: the document is public and inside CORS.
    let r = Req::new(Method::GET, "/api/v1/openapi.json")
        .header("origin", origin)
        .send(&app)
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.headers.get("access-control-allow-origin").unwrap(),
        origin
    );
    let r = Req::new(Method::OPTIONS, "/api/v1/openapi.json")
        .header("origin", origin)
        .header("access-control-request-method", "GET")
        .send(&app)
        .await;
    assert_eq!(r.status, 204);
    assert_eq!(
        r.headers.get("access-control-allow-origin").unwrap(),
        origin
    );
}
