//! Static web UI hosting with safe path resolution and SPA fallback.

use std::path::{Component, Path, PathBuf};

use axum::{
    body::Body,
    extract::State,
    http::{HeaderValue, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};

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
    let cache_control = if is_fallback
        || file_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, "index.html" | "manifest.webmanifest" | "sw.js"))
    {
        "no-store"
    } else {
        "public, max-age=3600"
    };

    let body = if request.method() == Method::HEAD {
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
        HeaderValue::from_static("strict-origin-when-cross-origin"),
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
