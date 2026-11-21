//! The embedded web UI (`web/dist`, built by Vite) and the fallback for
//! unknown paths: `/api/*` gets a JSON 404, anything else the SPA's
//! `index.html`. Without a built UI a plain page says how to build it.

use axum::Router;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

use crate::auth::error;
use crate::state::AppState;

/// Release builds embed the files; debug builds read them from disk at
/// runtime. A missing `web/dist` yields an empty set, not a build failure.
#[derive(RustEmbed)]
#[folder = "../../web/dist"]
#[allow_missing = true]
struct Assets;

pub const NOT_BUILT: &str = "Loghub UI not built. Run: cd web && npm ci && npm run build\n";
const INDEX: &str = "index.html";
const NO_CACHE: &str = "no-cache";
/// Vite puts content-hashed files under `assets/`.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// A router with only the fallback; merge it last.
pub fn router() -> Router<AppState> {
    Router::new().fallback(fallback)
}

fn content_type(path: &str) -> &'static str {
    let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
    match ext.to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// Only plain relative paths: no `..`, empty or hidden segments, no
/// backslashes or percent escapes.
fn safe_path(path: &str) -> Option<&str> {
    let p = path.strip_prefix('/')?;
    if p.is_empty() {
        return Some(INDEX);
    }
    let ok = !p.contains(['\\', '%', '\0'])
        && p.split('/')
            .all(|seg| !seg.is_empty() && !seg.starts_with('.'));
    ok.then_some(p)
}

fn file(path: &str) -> Option<Response> {
    let f = Assets::get(path)?;
    let cache = if path.starts_with("assets/") {
        IMMUTABLE
    } else {
        NO_CACHE
    };
    Some(
        (
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static(content_type(path)),
                ),
                (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
            ],
            f.data.into_owned(),
        )
            .into_response(),
    )
}

async fn fallback(method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return error(StatusCode::NOT_FOUND, "not_found");
    }
    if method != Method::GET && method != Method::HEAD {
        return error(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
    }
    if let Some(res) = safe_path(path).and_then(file) {
        return res;
    }
    // A missing hashed asset must not turn into HTML.
    if path.starts_with("/assets/") {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    }
    // Unknown path: the SPA routes it client-side.
    file(INDEX).unwrap_or_else(|| {
        (
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; charset=utf-8"),
                ),
                (header::CACHE_CONTROL, HeaderValue::from_static(NO_CACHE)),
            ],
            NOT_BUILT,
        )
            .into_response()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_rules() {
        assert_eq!(safe_path("/"), Some(INDEX));
        assert_eq!(safe_path("/assets/app-1a2b.js"), Some("assets/app-1a2b.js"));
        assert_eq!(safe_path("/../Cargo.toml"), None);
        assert_eq!(safe_path("/a/../../b"), None);
        assert_eq!(safe_path("/a//b"), None);
        assert_eq!(safe_path("/.env"), None);
        assert_eq!(safe_path("/a%2e%2e/b"), None);
        assert_eq!(safe_path("/a\\b"), None);
        assert_eq!(safe_path("x"), None);
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(
            content_type("assets/x.JS"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type("f.woff2"), "font/woff2");
        assert_eq!(content_type("noext"), "application/octet-stream");
    }
}
