//! Static and compile-time embedded web UI hosting with strict CSP headers and SPA fallback.

use std::path::{Component, Path, PathBuf};

use axum::{
    body::Body,
    extract::State,
    http::{HeaderValue, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use sha2::{Digest as _, Sha256};

include!(concat!(env!("OUT_DIR"), "/embedded_web.rs"));

/// Shared state for serving a built static frontend directory (such as `apps/web/dist`).
#[derive(Clone, Debug)]
pub struct StaticWebDir {
    root: PathBuf,
}

impl StaticWebDir {
    /// Validates and canonicalizes `root` before serving files.
    pub fn open(root: &Path) -> Result<Self, std::io::Error> {
        let canonical = std::fs::canonicalize(root)?;
        if !canonical.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                "web directory is not a directory",
            ));
        }
        Ok(Self { root: canonical })
    }

    /// Resolves a URL request path into a file inside `root`, returning `(path, is_spa_fallback)`.
    async fn resolve(&self, uri_path: &str) -> Option<(PathBuf, bool)> {
        let trimmed = uri_path.trim_start_matches('/');
        if trimmed.is_empty() {
            return self.resolve_index().await.map(|path| (path, true));
        }

        let mut relative = PathBuf::new();
        for segment in trimmed.split('/') {
            if segment.is_empty() || segment == "." {
                continue;
            }
            if segment == ".." || segment.contains('\0') || segment.contains('\\') {
                return None;
            }
            relative.push(segment);
        }
        if relative.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return None;
        }

        let candidate = self.root.join(&relative);
        if let Some(canonical) = self.verify_contained_file(&candidate).await {
            return Some((canonical, false));
        }

        // Fall back to `index.html` for client-side SPA routes without a file extension.
        if !trimmed.contains('.') {
            return self.resolve_index().await.map(|path| (path, true));
        }
        None
    }

    async fn resolve_index(&self) -> Option<PathBuf> {
        let index = self.root.join("index.html");
        self.verify_contained_file(&index).await
    }

    async fn verify_contained_file(&self, candidate: &Path) -> Option<PathBuf> {
        let canonical = tokio::fs::canonicalize(candidate).await.ok()?;
        if !canonical.starts_with(&self.root) {
            return None;
        }
        let meta = tokio::fs::metadata(&canonical).await.ok()?;
        meta.is_file().then_some(canonical)
    }
}

/// Axum fallback handler for serving static web assets and SPA routes.
pub async fn serve_static_web(State(web): State<StaticWebDir>, request: Request<Body>) -> Response {
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = request.uri().path();
    if path.starts_with("/v1/") || path == "/v1" || path.starts_with("/.well-known/") {
        return StatusCode::NOT_FOUND.into_response();
    }

    let Some((file_path, is_fallback)) = web.resolve(path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let Ok(bytes) = tokio::fs::read(&file_path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let content_type = mime_for_path(&file_path);
    let cache_control = cache_control_for_url(path, is_fallback);
    build_web_response(request.method(), bytes, content_type, cache_control)
}

/// Axum fallback handler for serving compile-time embedded Web Console assets
/// (or a hot-swapped `<web_bundle_dir>/current` bundle when present).
pub async fn serve_embedded_web(
    State(web_bundle_dir): State<Option<PathBuf>>,
    request: Request<Body>,
) -> Response {
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = request.uri().path();
    if path.starts_with("/v1/") || path == "/v1" || path.starts_with("/.well-known/") {
        return StatusCode::NOT_FOUND.into_response();
    }

    if let Some(bundle_root) = web_bundle_dir.or_else(|| {
        std::env::var("GESANG_WEB_BUNDLE_DIR")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }) {
        let current = bundle_root.join("current");
        if current.join("index.html").is_file()
            && let Ok(static_dir) = StaticWebDir::open(&current)
        {
            return serve_static_web(State(static_dir), request).await;
        }
    }

    let lookup = if path == "/" || path.is_empty() {
        "/index.html"
    } else {
        path
    };
    if let Some((_, content_type, bytes)) = EMBEDDED_WEB_ASSETS
        .iter()
        .find(|(asset_path, _, _)| *asset_path == lookup)
    {
        let cache_control = cache_control_for_url(lookup, false);
        return build_web_response(
            request.method(),
            bytes.to_vec(),
            content_type,
            cache_control,
        );
    }

    // SPA fallback for extensionless client-side routes.
    if !lookup.trim_start_matches('/').contains('.')
        && let Some((_, content_type, bytes)) = EMBEDDED_WEB_ASSETS
            .iter()
            .find(|(asset_path, _, _)| *asset_path == "/index.html")
    {
        return build_web_response(request.method(), bytes.to_vec(), content_type, "no-store");
    }

    StatusCode::NOT_FOUND.into_response()
}

/// Returns a deterministic 16-hex-char build ID for a runtime `--web-dir` directory.
#[must_use]
pub fn compute_dir_ui_build_id(root: &Path) -> String {
    let index = root.join("index.html");
    let Ok(bytes) = std::fs::read(&index) else {
        return "dir-unknown".to_owned();
    };
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn cache_control_for_url(url_path: &str, is_fallback: bool) -> &'static str {
    if is_fallback
        || matches!(
            url_path,
            "/" | "/index.html" | "/theme-init.js" | "/manifest.webmanifest" | "/sw.js"
        )
    {
        "no-store"
    } else if url_path.starts_with("/assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    }
}

fn build_web_response(
    method: &Method,
    bytes: Vec<u8>,
    content_type: &'static str,
    cache_control: &'static str,
) -> Response {
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };

    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), geolocation=(), microphone=()"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self' http://127.0.0.1:* http://localhost:* https:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
        ),
    );
    response
}

fn mime_for_path(path: &Path) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("webmanifest") => "application/manifest+json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn resolve_rejects_symlink_escape_for_root_index_and_assets() {
        let base = std::env::temp_dir().join(format!("gesang-web-test-{}", uuid::Uuid::new_v4()));
        let web_root = base.join("web");
        let outside = base.join("outside.txt");
        std::fs::create_dir_all(&web_root).unwrap();
        std::fs::write(&outside, b"secret").unwrap();
        std::os::unix::fs::symlink(&outside, web_root.join("index.html")).unwrap();
        std::os::unix::fs::symlink(&outside, web_root.join("leak.txt")).unwrap();

        let dir = StaticWebDir::open(&web_root).unwrap();
        assert!(dir.resolve("/").await.is_none());
        assert!(dir.resolve("/workspace").await.is_none());
        assert!(dir.resolve("/leak.txt").await.is_none());
        assert!(dir.resolve("/../outside.txt").await.is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn serve_static_web_sets_security_headers_and_handles_spa_fallback() {
        let base = std::env::temp_dir().join(format!("gesang-web-hdr-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("index.html"), b"<html><body>ok</body></html>").unwrap();

        let dir = StaticWebDir::open(&base).unwrap();
        let req = Request::builder()
            .method(Method::GET)
            .uri("/fleet")
            .body(Body::empty())
            .unwrap();
        let resp = serve_static_web(State(dir.clone()), req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(
            resp.headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            resp.headers()
                .get(header::X_FRAME_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("DENY")
        );
        assert_eq!(
            resp.headers()
                .get("cross-origin-resource-policy")
                .and_then(|v| v.to_str().ok()),
            Some("same-origin")
        );
        assert!(resp.headers().contains_key(header::CONTENT_SECURITY_POLICY));

        let api_req = Request::builder()
            .method(Method::GET)
            .uri("/v1/unknown")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            serve_static_web(State(dir.clone()), api_req).await.status(),
            StatusCode::NOT_FOUND
        );

        let missing_js = Request::builder()
            .method(Method::GET)
            .uri("/assets/missing.js")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            serve_static_web(State(dir), missing_js).await.status(),
            StatusCode::NOT_FOUND
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
