//! The embedded dashboard: the `SvelteKit` single-page application built into
//! `web/build` (`npm run build` in `web/`) and compiled into the binary.
//!
//! - `GET`/`HEAD` of a file of the build serves it with its content type and an
//!   `ETag`; hashed assets under `/_app/immutable/` are cached forever, everything
//!   else is revalidated (`no-cache`).
//! - Any other `GET`/`HEAD` path outside `/api/` that does not look like a file
//!   serves `index.html`, so client-side routes survive a reload.
//! - Unknown `/api/…` paths and missing files answer `404` with a JSON error.
//! - HTML responses carry a strict Content-Security-Policy (scripts only from the
//!   server plus the SHA-256 of the inline bootstrap script of `index.html`) and
//!   forbid framing.
//!
//! Building the dashboard is optional: without `web/build` (for example in CI
//! without Node.js) `cargo build` still succeeds and `/` answers a placeholder
//! page explaining how to build it.

use std::borrow::Cow;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rust_embed::RustEmbed;
use serde_json::json;
use sha2::{Digest, Sha256};

/// The build output of `web/`, embedded at compile time. Missing is allowed: the
/// binary then serves [`PLACEHOLDER`].
#[derive(RustEmbed)]
#[folder = "$CARGO_MANIFEST_DIR/../../web/build"]
#[allow_missing = true]
struct WebBuild;

/// Served at every dashboard path when the dashboard was not built.
const PLACEHOLDER: &str = "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<title>Zefir</title></head><body><h1>Zefir</h1><p>The dashboard was not built into this \
binary. Run <code>npm ci &amp;&amp; npm run build</code> in <code>web/</code>, then rebuild \
<code>zefir-control</code>. The API is available under <code>/api/v1</code>.</p></body></html>\n";

const INDEX: &str = "index.html";
const IMMUTABLE_PREFIX: &str = "_app/immutable/";
const CACHE_IMMUTABLE: &str = "public, max-age=31536000, immutable";
const CACHE_REVALIDATE: &str = "no-cache";

/// A file of the dashboard build.
#[derive(Debug, Clone)]
pub struct Asset {
    /// The file contents.
    pub data: Cow<'static, [u8]>,
    /// SHA-256 of the contents, used as a strong `ETag`.
    pub sha256: [u8; 32],
}

impl Asset {
    /// An asset from in-memory bytes (tests, custom sources).
    #[must_use]
    pub fn new(data: impl Into<Cow<'static, [u8]>>) -> Self {
        let data = data.into();
        let sha256 = Sha256::digest(&data).into();
        Self { data, sha256 }
    }
}

/// Where dashboard files come from.
pub trait AssetSource: Send + Sync + 'static {
    /// The file at `path` (relative, without a leading `/`), if any.
    fn get(&self, path: &str) -> Option<Asset>;
}

/// The files embedded from `web/build`.
#[derive(Debug, Clone, Copy, Default)]
pub struct EmbeddedAssets;

impl AssetSource for EmbeddedAssets {
    fn get(&self, path: &str) -> Option<Asset> {
        WebBuild::get(path).map(|file| Asset {
            sha256: file.metadata.sha256_hash(),
            data: file.data,
        })
    }
}

/// Serves the dashboard from an [`AssetSource`].
#[derive(Clone)]
pub struct Dashboard {
    source: Arc<dyn AssetSource>,
    csp: HeaderValue,
}

impl std::fmt::Debug for Dashboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dashboard")
            .field("csp", &self.csp)
            .finish_non_exhaustive()
    }
}

impl Dashboard {
    /// The dashboard embedded in the binary.
    #[must_use]
    pub fn embedded() -> Self {
        Self::new(EmbeddedAssets)
    }

    /// A dashboard served from `source`. The Content-Security-Policy is derived
    /// from its `index.html` once, here.
    #[must_use]
    pub fn new(source: impl AssetSource) -> Self {
        let hashes = source
            .get(INDEX)
            .map(|index| inline_script_hashes(&String::from_utf8_lossy(&index.data)))
            .unwrap_or_default();
        Self {
            source: Arc::new(source),
            csp: content_security_policy(&hashes),
        }
    }

    /// Whether a built dashboard is available (its `index.html` exists).
    #[must_use]
    pub fn is_built(&self) -> bool {
        self.source.get(INDEX).is_some()
    }

    /// The router fallback: every request no API route matched.
    #[must_use]
    pub fn handle(&self, request: &Request) -> Response {
        self.respond(request.method(), request.uri().path(), request.headers())
    }

    fn respond(&self, method: &Method, path: &str, headers: &HeaderMap) -> Response {
        if path == "/api" || path.starts_with("/api/") {
            return not_found();
        }
        if method != Method::GET && method != Method::HEAD {
            return (
                StatusCode::METHOD_NOT_ALLOWED,
                [(header::ALLOW, "GET, HEAD")],
                axum::Json(json!({ "error": "method not allowed" })),
            )
                .into_response();
        }
        let relative = path.trim_start_matches('/');
        if !relative.is_empty() && relative != INDEX {
            if let Some(asset) = self.source.get(relative) {
                let cache = if relative.starts_with(IMMUTABLE_PREFIX) {
                    CACHE_IMMUTABLE
                } else {
                    CACHE_REVALIDATE
                };
                return self.file(relative, &asset, cache, headers);
            }
            if looks_like_file(relative) {
                return not_found();
            }
        }
        if let Some(index) = self.source.get(INDEX) {
            return self.file(INDEX, &index, CACHE_REVALIDATE, headers);
        }
        let mut response = (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::response::Html(PLACEHOLDER),
        )
            .into_response();
        self.html_headers(response.headers_mut(), CACHE_REVALIDATE);
        response
    }

    fn file(&self, path: &str, asset: &Asset, cache: &str, headers: &HeaderMap) -> Response {
        let etag = format!("\"{}\"", hex::encode(asset.sha256));
        let fresh = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(',')
                    .any(|tag| tag.trim() == etag || tag.trim() == "*")
            });
        let mut response = if fresh {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            Response::new(Body::from(asset.data.clone().into_owned()))
        };
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        let is_html = mime.essence_str() == "text/html";
        let out = response.headers_mut();
        if !fresh {
            let content_type =
                if mime.type_() == "text" || mime.essence_str() == "application/javascript" {
                    format!("{}; charset=utf-8", mime.essence_str())
                } else {
                    mime.essence_str().to_owned()
                };
            if let Ok(value) = HeaderValue::from_str(&content_type) {
                out.insert(header::CONTENT_TYPE, value);
            }
        }
        if let Ok(value) = HeaderValue::from_str(&etag) {
            out.insert(header::ETAG, value);
        }
        if is_html {
            self.html_headers(out, cache);
        } else {
            set_common_headers(out, cache);
        }
        response
    }

    fn html_headers(&self, out: &mut HeaderMap, cache: &str) {
        set_common_headers(out, cache);
        out.insert(header::CONTENT_SECURITY_POLICY, self.csp.clone());
        out.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        out.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        );
    }
}

fn set_common_headers(out: &mut HeaderMap, cache: &str) {
    if let Ok(value) = HeaderValue::from_str(cache) {
        out.insert(header::CACHE_CONTROL, value);
    }
    out.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        axum::Json(json!({ "error": "not found" })),
    )
        .into_response()
}

/// A path whose last segment has an extension (`app.js`, `favicon.svg`): a
/// missing file, not a client-side route.
fn looks_like_file(path: &str) -> bool {
    path.starts_with("_app/")
        || path
            .rsplit('/')
            .next()
            .is_some_and(|name| name.contains('.'))
}

/// Base64 SHA-256 hashes of the inline `<script>` elements (those without
/// `src`) of an HTML document, for `script-src`.
#[must_use]
pub fn inline_script_hashes(html: &str) -> Vec<String> {
    let mut hashes = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("<script") {
        let after = &rest[start..];
        let Some(open_end) = after.find('>') else {
            break;
        };
        let open_tag = &after[..open_end];
        let body_and_rest = &after[open_end + 1..];
        let Some(close) = body_and_rest.find("</script>") else {
            break;
        };
        if !open_tag.contains("src=") {
            let body = &body_and_rest[..close];
            hashes.push(STANDARD.encode(Sha256::digest(body.as_bytes())));
        }
        rest = &body_and_rest[close + "</script>".len()..];
    }
    hashes
}

/// The policy of dashboard pages. Styles allow `'unsafe-inline'` because Svelte
/// and the page shell set `style` attributes; scripts do not.
fn content_security_policy(script_hashes: &[String]) -> HeaderValue {
    let scripts = script_hashes.iter().fold(String::new(), |mut out, h| {
        out.push_str(" 'sha256-");
        out.push_str(h);
        out.push('\'');
        out
    });
    let policy = format!(
        "default-src 'self'; script-src 'self'{scripts}; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; \
         base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    );
    HeaderValue::from_str(&policy).unwrap_or_else(|_| {
        HeaderValue::from_static(
            "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
        )
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    struct Files(HashMap<&'static str, &'static str>);

    impl AssetSource for Files {
        fn get(&self, path: &str) -> Option<Asset> {
            self.0.get(path).map(|s| Asset::new(s.as_bytes()))
        }
    }

    const INDEX_HTML: &str = "<html><head><script type=\"module\" src=\"/_app/x.js\"></script>\
        </head><body><script>\n\tstart();\n</script></body></html>";

    fn built() -> Dashboard {
        Dashboard::new(Files(HashMap::from([
            ("index.html", INDEX_HTML),
            ("favicon.svg", "<svg/>"),
            ("_app/immutable/entry/app.Ab12.js", "export {}"),
            ("_app/version.json", "{}"),
        ])))
    }

    fn get(d: &Dashboard, path: &str) -> Response {
        d.respond(&Method::GET, path, &HeaderMap::new())
    }

    fn header(r: &Response, name: header::HeaderName) -> &str {
        r.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    }

    async fn body(r: Response) -> String {
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn serves_index_for_client_routes() {
        let d = built();
        for path in [
            "/",
            "/projects/shop/services/api",
            "/settings/tokens",
            "/index.html",
        ] {
            let r = get(&d, path);
            assert_eq!(r.status(), StatusCode::OK, "{path}");
            assert_eq!(header(&r, header::CONTENT_TYPE), "text/html; charset=utf-8");
            assert_eq!(header(&r, header::CACHE_CONTROL), "no-cache");
            assert_eq!(body(r).await, INDEX_HTML);
        }
    }

    #[tokio::test]
    async fn serves_assets_with_types_and_cache_headers() {
        let d = built();
        let r = get(&d, "/_app/immutable/entry/app.Ab12.js");
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(
            header(&r, header::CONTENT_TYPE),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(header(&r, header::CACHE_CONTROL), CACHE_IMMUTABLE);
        assert_eq!(header(&r, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
        assert_eq!(body(r).await, "export {}");

        let r = get(&d, "/favicon.svg");
        assert_eq!(header(&r, header::CONTENT_TYPE), "image/svg+xml");
        assert_eq!(header(&r, header::CACHE_CONTROL), "no-cache");

        let r = get(&d, "/_app/version.json");
        assert_eq!(header(&r, header::CONTENT_TYPE), "application/json");
        assert_eq!(header(&r, header::CACHE_CONTROL), "no-cache");
    }

    #[tokio::test]
    async fn missing_files_and_api_paths_are_json_404s() {
        let d = built();
        for path in [
            "/_app/immutable/gone.js",
            "/robots.txt",
            "/api/v1/nope",
            "/api",
        ] {
            let r = get(&d, path);
            assert_eq!(r.status(), StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body(r).await, r#"{"error":"not found"}"#);
        }
    }

    #[tokio::test]
    async fn only_get_and_head_are_served() {
        let d = built();
        let r = d.respond(&Method::POST, "/settings", &HeaderMap::new());
        assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(header(&r, header::ALLOW), "GET, HEAD");
        let r = d.respond(&Method::HEAD, "/", &HeaderMap::new());
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[test]
    fn html_carries_a_csp_with_the_inline_script_hash() {
        let d = built();
        let r = get(&d, "/");
        let expected = STANDARD.encode(Sha256::digest(b"\n\tstart();\n"));
        let csp = header(&r, header::CONTENT_SECURITY_POLICY);
        assert!(
            csp.contains(&format!("script-src 'self' 'sha256-{expected}';")),
            "{csp}"
        );
        assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
        assert!(!csp.contains("unsafe-eval"), "{csp}");
        assert_eq!(header(&r, header::X_FRAME_OPTIONS), "DENY");
        assert_eq!(header(&r, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    }

    #[test]
    fn hashes_only_inline_scripts() {
        let hashes = inline_script_hashes(INDEX_HTML);
        assert_eq!(hashes.len(), 1);
        assert_eq!(
            inline_script_hashes("<p>no scripts</p>"),
            Vec::<String>::new()
        );
        assert_eq!(
            inline_script_hashes("<script>unterminated"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn revalidation_answers_304() {
        let d = built();
        let first = get(&d, "/favicon.svg");
        let etag = header(&first, header::ETAG).to_owned();
        assert!(etag.starts_with('"'), "{etag}");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&etag).unwrap_or(HeaderValue::from_static("")),
        );
        let r = d.respond(&Method::GET, "/favicon.svg", &headers);
        assert_eq!(r.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(header(&r, header::ETAG), etag);
    }

    #[tokio::test]
    async fn without_a_build_every_page_is_a_placeholder() {
        let d = Dashboard::new(Files(HashMap::new()));
        assert!(!d.is_built());
        let r = get(&d, "/alerts");
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(header(&r, header::CONTENT_TYPE).starts_with("text/html"));
        assert!(header(&r, header::CONTENT_SECURITY_POLICY).contains("script-src 'self';"));
        assert!(body(r).await.contains("npm run build"));
        assert_eq!(get(&d, "/api/v1/x").status(), StatusCode::NOT_FOUND);
    }
}
