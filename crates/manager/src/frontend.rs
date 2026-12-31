//! Serve the Vue SPA from assets embedded in the binary (rust-embed).
//! Optional disk override via `--frontend` / `BUZ_FRONTEND_DIR` for local UI work.
//!
//! Wire compression is the router's `CompressionLayer` (see main.rs); this
//! module only moves the embedded bytes into the response without an extra
//! heap copy.

use axum::{
    body::Body,
    http::{header, HeaderValue, Response, StatusCode, Uri},
    response::IntoResponse,
};
use rust_embed::Embed;
use tower_http::services::{ServeDir, ServeFile};

#[derive(Embed)]
#[folder = "../../dashboard/dist"]
#[prefix = ""]
struct EmbeddedAssets;

/// SPA fallback: try exact path, then `index.html`.
pub async fn embedded_handler(uri: Uri) -> impl IntoResponse {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };

    match EmbeddedAssets::get(path) {
        Some(file) => asset_response(path, &file),
        None => match EmbeddedAssets::get("index.html") {
            Some(file) => asset_response("index.html", &file),
            None => (StatusCode::NOT_FOUND, "frontend not embedded").into_response(),
        },
    }
}

/// Move embedded bytes into a body without an extra heap copy. Embedded
/// assets come back as `Cow::Borrowed` (a slice of the static binary) —
/// `Body::from` consumes it directly instead of the `to_vec()` heap copy
/// per request this used to pay.
fn asset_response(path: &str, file: &rust_embed::EmbeddedFile) -> Response<Body> {
    let mime = mime_guess::from_path(path)
        .first_or_octet_stream()
        .to_string();
    let mut res = Response::new(match &file.data {
        // Borrowed: a slice of the static binary — zero copy.
        std::borrow::Cow::Borrowed(bytes) => Body::from(*bytes),
        // Owned: the debug/disk-live path — one unavoidable copy.
        std::borrow::Cow::Owned(bytes) => Body::from(bytes.clone()),
    });
    *res.status_mut() = StatusCode::OK;
    if let Ok(v) = HeaderValue::from_str(&mime) {
        res.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    // Fingerprinted Vite assets under /assets/ are immutable; HTML should revalidate.
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    if let Ok(v) = HeaderValue::from_str(cache) {
        res.headers_mut().insert(header::CACHE_CONTROL, v);
    }
    res
}

/// Disk-based SPA (dev override) for `Router::fallback_service`.
///
/// Serves the same cache policy as [`embedded_handler`]: fingerprinted
/// `/assets/*` are immutable, everything else (notably `index.html`) must
/// revalidate. Without this the browser keeps a cached `index.html`, which
/// points at an old asset hash — the UI then looks stale after a rebuild even
/// though the server is serving the new bundle.
pub fn disk_fallback(frontend_dir: &str) -> axum::Router {
    let index_html = format!("{frontend_dir}/index.html");
    let serve = ServeDir::new(frontend_dir).fallback(ServeFile::new(index_html));
    axum::Router::new()
        .fallback_service(serve)
        .layer(axum::middleware::from_fn(cache_policy))
}

async fn cache_policy(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let immutable_asset = request.uri().path().starts_with("/assets/");
    let mut response = next.run(request).await;
    let value = if immutable_asset {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    response
}

pub fn embedded_file_count() -> usize {
    EmbeddedAssets::iter().count()
}
