//! The HTTP client of the Control Plane API (`/api/v1`, see `docs/api.md`).
//!
//! Requests carry the API token as `Authorization: Bearer …`. Responses are
//! returned as raw JSON ([`serde_json::Value`]) so `--json` can print them
//! untouched; [`decode`] turns them into the typed shapes of [`crate::model`].
//! Error statuses become [`ApiError::Status`] with the server's
//! `{"error": "…"}` message.

use std::time::Duration;

use reqwest::{Method, StatusCode, Url, header};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// How long to wait for a TCP/TLS connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a non-streaming request may take in total.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Why a request failed.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// The configured server URL is not an absolute `http(s)` URL.
    #[error("invalid server URL {url:?}: {reason}")]
    InvalidUrl {
        /// The configured URL.
        url: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The server could not be reached, or the connection broke.
    #[error("cannot reach {url}: {message}")]
    Transport {
        /// The request URL.
        url: String,
        /// The underlying error (with its causes).
        message: String,
    },
    /// The server answered with an error status.
    #[error("{status} {reason}: {message}", reason = reason(*status))]
    Status {
        /// The HTTP status code.
        status: u16,
        /// The server's error message (or the status text).
        message: String,
        /// `Retry-After` in seconds, for `429`.
        retry_after: Option<u64>,
    },
    /// The response body is not the expected JSON.
    #[error("unexpected response from {url}: {message}")]
    Decode {
        /// The request URL.
        url: String,
        /// What could not be decoded.
        message: String,
    },
}

impl ApiError {
    /// The HTTP status, for [`ApiError::Status`].
    #[must_use]
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }
}

fn reason(status: u16) -> &'static str {
    StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("Error")
}

/// Formats an error with its chain of causes (`reqwest` hides the useful part,
/// such as "connection refused", in the sources).
fn chain(err: &dyn std::error::Error) -> String {
    let mut message = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = cause.source();
    }
    message
}

/// Decodes a raw JSON response into a typed shape.
///
/// # Errors
///
/// Returns [`ApiError::Decode`] when the JSON does not match `T`.
pub fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, ApiError> {
    T::deserialize(value).map_err(|e| ApiError::Decode {
        url: "the server".to_owned(),
        message: e.to_string(),
    })
}

/// A client bound to one Control Plane and token.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
    token: Option<String>,
}

impl Client {
    /// A client for the server at `url` (its base URL, without `/api/v1`).
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::InvalidUrl`] when `url` is not an absolute `http` or
    /// `https` URL, or [`ApiError::Transport`] when the TLS stack cannot be
    /// initialised.
    pub fn new(url: &str, token: Option<String>) -> Result<Self, ApiError> {
        let invalid = |reason: &str| ApiError::InvalidUrl {
            url: url.to_owned(),
            reason: reason.to_owned(),
        };
        let base = Url::parse(url.trim()).map_err(|e| invalid(&e.to_string()))?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err(invalid("the scheme must be http or https"));
        }
        if base.cannot_be_a_base() || base.host().is_none() {
            return Err(invalid("expected a URL like https://zefir.example.com"));
        }
        let http = reqwest::Client::builder()
            .user_agent(concat!("zefir-cli/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|e| ApiError::Transport {
                url: url.to_owned(),
                message: chain(&e),
            })?;
        Ok(Self { http, base, token })
    }

    /// The URL of an API path given as segments (each one percent-encoded):
    /// `["projects", "shop"]` → `<base>/api/v1/projects/shop`.
    #[must_use]
    pub fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        url.set_query(None);
        url.set_fragment(None);
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(["api", "v1"]).extend(segments);
        }
        url
    }

    fn request(&self, method: Method, segments: &[&str]) -> reqwest::RequestBuilder {
        let builder = self.http.request(method, self.url(segments));
        match &self.token {
            Some(token) => builder.bearer_auth(token),
            None => builder,
        }
    }

    /// `GET` a JSON resource.
    ///
    /// # Errors
    ///
    /// Returns an [`ApiError`] for transport failures, error statuses and
    /// non-JSON bodies.
    pub async fn get(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> Result<Value, ApiError> {
        let builder = self.request(Method::GET, segments).query(query);
        self.send(builder).await.map(|v| v.unwrap_or(Value::Null))
    }

    /// `POST` with a query string and an optional JSON body; `None` for an
    /// empty (`204`) response.
    ///
    /// # Errors
    ///
    /// Same as [`Client::get`].
    pub async fn post(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Option<Value>, ApiError> {
        let mut builder = self.request(Method::POST, segments).query(query);
        if let Some(body) = body {
            builder = builder.json(body);
        }
        self.send(builder).await
    }

    /// `PUT` a JSON body.
    ///
    /// # Errors
    ///
    /// Same as [`Client::get`].
    pub async fn put(&self, segments: &[&str], body: &Value) -> Result<Option<Value>, ApiError> {
        self.send(self.request(Method::PUT, segments).json(body))
            .await
    }

    /// `PATCH` a JSON body.
    ///
    /// # Errors
    ///
    /// Same as [`Client::get`].
    pub async fn patch(&self, segments: &[&str], body: &Value) -> Result<Option<Value>, ApiError> {
        self.send(self.request(Method::PATCH, segments).json(body))
            .await
    }

    /// `DELETE` a resource.
    ///
    /// # Errors
    ///
    /// Same as [`Client::get`].
    pub async fn delete(&self, segments: &[&str]) -> Result<Option<Value>, ApiError> {
        self.delete_with(segments, &[]).await
    }

    /// `DELETE` a resource with a query string.
    ///
    /// # Errors
    ///
    /// Same as [`Client::get`].
    pub async fn delete_with(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> Result<Option<Value>, ApiError> {
        self.send(self.request(Method::DELETE, segments).query(query))
            .await
    }

    /// Opens a Server-Sent Events stream (no overall timeout). The caller reads
    /// the body with [`reqwest::Response::bytes_stream`].
    ///
    /// # Errors
    ///
    /// Returns an [`ApiError`] for transport failures and error statuses.
    pub async fn stream(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> Result<reqwest::Response, ApiError> {
        let builder = self
            .request(Method::GET, segments)
            .query(query)
            .header(header::ACCEPT, "text/event-stream");
        let url = self.url(segments).to_string();
        let response = builder.send().await.map_err(|e| ApiError::Transport {
            url: url.clone(),
            message: chain(&e),
        })?;
        check_status(response).await
    }

    async fn send(&self, builder: reqwest::RequestBuilder) -> Result<Option<Value>, ApiError> {
        let builder = builder
            .timeout(REQUEST_TIMEOUT)
            .header(header::ACCEPT, "application/json");
        let (client, request) = builder.build_split();
        let request = request.map_err(|e| ApiError::Transport {
            url: self.base.to_string(),
            message: chain(&e),
        })?;
        let url = request.url().to_string();
        let response = client
            .execute(request)
            .await
            .map_err(|e| ApiError::Transport {
                url: url.clone(),
                message: chain(&e),
            })?;
        let response = check_status(response).await?;
        let bytes = response.bytes().await.map_err(|e| ApiError::Transport {
            url: url.clone(),
            message: chain(&e),
        })?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| ApiError::Decode {
                url,
                message: e.to_string(),
            })
    }
}

/// Turns an error status into [`ApiError::Status`], reading the server's
/// `{"error": "…"}` message.
async fn check_status(response: reqwest::Response) -> Result<reqwest::Response, ApiError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok());
    let body = response.bytes().await.unwrap_or_default();
    let message = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| reason(status.as_u16()).to_lowercase());
    let message = match retry_after {
        Some(secs) => format!("{message} (retry after {secs}s)"),
        None => message,
    };
    Err(ApiError::Status {
        status: status.as_u16(),
        message,
        retry_after,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_encoded_api_urls() {
        let client = Client::new("https://zefir.example.com", None).unwrap();
        assert_eq!(
            client
                .url(&["projects", "shop", "secrets", "A B/C"])
                .as_str(),
            "https://zefir.example.com/api/v1/projects/shop/secrets/A%20B%2FC"
        );
        let client = Client::new("http://host:8443/zefir/?x=1", None).unwrap();
        assert_eq!(
            client.url(&["health"]).as_str(),
            "http://host:8443/zefir/api/v1/health"
        );
    }

    #[test]
    fn rejects_unusable_urls() {
        for bad in ["zefir.example.com", "ftp://host", "mailto:a@b", ""] {
            assert!(
                matches!(Client::new(bad, None), Err(ApiError::InvalidUrl { .. })),
                "{bad:?} accepted"
            );
        }
    }

    #[test]
    fn formats_status_errors() {
        let err = ApiError::Status {
            status: 409,
            message: "a deployment is already running".into(),
            retry_after: None,
        };
        assert_eq!(
            err.to_string(),
            "409 Conflict: a deployment is already running"
        );
        assert_eq!(err.status(), Some(409));
    }
}
