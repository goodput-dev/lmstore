//! The web UI at `/ui/`: a single-page app embedded in the binary when the
//! `ui` feature is on (built from `ui/` with `npm --prefix ui run build`).
//! Without the feature, `/ui/` explains how to build it.
//!
//! The UI talks to the same server: `/api/auth/*` to sign in, `/api/*` for
//! projects and keys, `/query` for LMQL. Its files are public; the data is
//! not.

use axum::{
    body::Body,
    http::{header, StatusCode, Uri},
    response::{IntoResponse, Redirect, Response},
    routing::get,
    Router,
};

/// Whether `path` is a UI page or asset (served without credentials).
pub fn is_ui_path(path: &str) -> bool {
    path == "/" || path == "/ui" || path.starts_with("/ui/")
}

/// Routes for `/` (redirect) and `/ui/*`.
pub fn ui_router<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/", get(|| async { Redirect::temporary("/ui/") }))
        .route("/ui", get(|| async { Redirect::permanent("/ui/") }))
        .route("/ui/", get(serve))
        .route("/ui/*path", get(serve))
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" => "application/json",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(feature = "ui")]
#[derive(rust_embed::RustEmbed)]
#[folder = "../../ui/dist"]
struct Assets;

#[cfg(feature = "ui")]
fn asset(path: &str) -> Option<std::borrow::Cow<'static, [u8]>> {
    Assets::get(path).map(|f| f.data)
}

#[cfg(not(feature = "ui"))]
fn asset(_path: &str) -> Option<std::borrow::Cow<'static, [u8]>> {
    None
}

const NOT_BUILT: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>LMStore</title></head>
<body style="font-family: system-ui, sans-serif; background:#0f1115; color:#e6e8ee; padding:48px">
<h1>LMStore UI is not built into this binary</h1>
<p>Build it with:</p>
<pre style="background:#171a21; padding:12px; border-radius:6px">npm --prefix ui ci &amp;&amp; npm --prefix ui run build
cargo build --release -p lmql-cli --features ui</pre>
<p>The HTTP API (<code>/query</code>, <code>/api/*</code>) works without it.</p>
</body></html>"#;

async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches("/ui").trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    if let Some(data) = asset(path) {
        // Hashed bundle names can be cached for good; index.html must not be.
        let cache = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        return Response::builder()
            .header(header::CONTENT_TYPE, content_type(path))
            .header(header::CACHE_CONTROL, cache)
            .body(Body::from(data.into_owned()))
            .unwrap();
    }
    // Client-side routes (/ui/traces/abc) get the app; missing assets 404.
    let looks_like_file = path.rsplit('/').next().is_some_and(|f| f.contains('.'));
    if !looks_like_file {
        if let Some(data) = asset("index.html") {
            return Response::builder()
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-cache")
                .body(Body::from(data.into_owned()))
                .unwrap();
        }
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            NOT_BUILT,
        )
            .into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_paths() {
        assert!(is_ui_path("/"));
        assert!(is_ui_path("/ui"));
        assert!(is_ui_path("/ui/traces/abc"));
        assert!(!is_ui_path("/query"));
        assert!(!is_ui_path("/uix"));
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(
            content_type("assets/a-1.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type("x.unknown"), "application/octet-stream");
    }
}
