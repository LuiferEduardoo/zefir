//! [`ProxyGateway`] implemented against the [Caddy Admin API](https://caddyserver.com/docs/api).
//!
//! Zefir owns one HTTP server in Caddy's JSON config (`apps.http.servers.zefir` by
//! default). Every service route carries an `@id` (`zefir-svc-<project>--<service>`,
//! plus `:1`, `:2`... when the service needs several Caddy routes). Its first
//! handler is either a `reverse_proxy` or the 503 maintenance `static_response`.
//!
//! | Operation | Admin API calls |
//! |---|---|
//! | bootstrap | `GET /config/` then `POST /load` (routes preserved) |
//! | upsert, remove, switch upstreams | `GET …/routes`, then `PATCH …/routes` |
//! | list (ids or routes) | `GET /config/apps/http/servers/<server>/routes` |
//!
//! The order of the routes decides which one answers, so a change never edits a
//! single route: it reads the whole list with its `Etag`, computes the new one
//! (the `order` module) and replaces it with `If-Match`, starting again when
//! someone else changed it meanwhile. That `PATCH` is a single atomic config
//! change: Caddy builds the new config, swaps it in, and lets in-flight requests
//! finish on the old upstreams. Nothing is sent when the list already is as
//! wanted.

mod config;
mod order;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{ETAG, HeaderValue, IF_MATCH};
use reqwest::{Client, Method, StatusCode};
use serde_json::Value;
use zefir_domain::ports::{ObservedRoute, ProxyError, ProxyGateway, ProxyRoute, RouteId, Upstream};

pub use self::config::{HostRoute, ServerSettings, TlsIssuer};

/// What [`CaddyGateway::upsert_host_route`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteChange {
    /// The route was already as wanted: nothing was sent.
    Unchanged,
    /// The route existed with other contents and was replaced.
    Updated,
    /// The route was missing and was added.
    Created,
}

/// How often a change of the route list is computed again after another writer
/// changed the list first.
const EDIT_ATTEMPTS: usize = 5;

/// Where the Caddy Admin API listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminEndpoint {
    /// A TCP address, for example `http://127.0.0.1:2019`.
    Http(String),
    /// A Unix domain socket (recommended in production: not reachable from containers).
    Unix(PathBuf),
}

/// Configuration of a [`CaddyGateway`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaddyConfig {
    /// How to reach the Admin API.
    pub admin: AdminEndpoint,
    /// The server and TLS settings to bootstrap.
    pub server: ServerSettings,
    /// Only routes whose `@id` starts with this prefix are listed and reconciled
    /// (see `ResourceNaming::route_prefix`).
    pub route_prefix: String,
    /// Timeout of each Admin API request.
    pub request_timeout: Duration,
}

impl CaddyConfig {
    /// A configuration with default server settings.
    #[must_use]
    pub fn new(admin: AdminEndpoint, route_prefix: impl Into<String>) -> Self {
        Self {
            admin,
            server: ServerSettings::default(),
            route_prefix: route_prefix.into(),
            request_timeout: Duration::from_secs(10),
        }
    }
}

/// A [`ProxyGateway`] that programs Caddy through its Admin API.
#[derive(Debug, Clone)]
pub struct CaddyGateway {
    client: Client,
    base_url: String,
    config: CaddyConfig,
}

impl CaddyGateway {
    /// Builds a gateway. No request is sent until the first call.
    ///
    /// # Errors
    ///
    /// Returns [`ProxyError::Unavailable`] if the HTTP client cannot be built.
    pub fn new(config: CaddyConfig) -> Result<Self, ProxyError> {
        let builder = Client::builder().timeout(config.request_timeout);
        let (builder, base_url) = match &config.admin {
            AdminEndpoint::Http(url) => (builder, url.trim_end_matches('/').to_owned()),
            // The host part is ignored when dialing a Unix socket; Caddy accepts any
            // Host header on socket listeners.
            AdminEndpoint::Unix(path) => (
                builder.unix_socket(path.clone()),
                "http://localhost".to_owned(),
            ),
        };
        let client = builder
            .build()
            .map_err(|e| ProxyError::Unavailable(e.to_string()))?;
        Ok(Self {
            client,
            base_url,
            config,
        })
    }

    /// The Admin API path of the managed server.
    fn server_path(&self) -> String {
        format!(
            "/config/apps/http/servers/{}",
            self.config.server.server_name
        )
    }

    /// Sends a request; returns the status and the parsed JSON body (`Null` if empty).
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Value), ProxyError> {
        let (status, value, _) = self.exchange(method, path, body, None).await?;
        Ok((status, value))
    }

    /// [`Self::request`] with an optional `If-Match`, returning the `Etag` too.
    async fn exchange(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        if_match: Option<&HeaderValue>,
    ) -> Result<(StatusCode, Value, Option<HeaderValue>), ProxyError> {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.base_url));
        if let Some(etag) = if_match {
            request = request.header(IF_MATCH, etag);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| ProxyError::Unavailable(e.to_string()))?;
        let status = response.status();
        let etag = response.headers().get(ETAG).cloned();
        let text = response
            .text()
            .await
            .map_err(|e| ProxyError::Unavailable(e.to_string()))?;
        if !status.is_success() {
            return Err(ProxyError::Rejected {
                status: status.as_u16(),
                message: caddy_error_message(&text),
            });
        }
        let value = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).map_err(|e| ProxyError::Rejected {
                status: status.as_u16(),
                message: format!("invalid JSON from Caddy: {e}"),
            })?
        };
        Ok((status, value, etag))
    }

    /// Like [`Self::request`], but maps "unknown object/path" errors to `None`.
    async fn get_optional(&self, path: &str) -> Result<Option<Value>, ProxyError> {
        match self.request(Method::GET, path, None).await {
            Ok((_, Value::Null)) => Ok(None),
            Ok((_, value)) => Ok(Some(value)),
            Err(e) if is_missing(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl CaddyGateway {
    /// Replaces the routes of the managed server with what `edit` returns for
    /// the current ones, atomically: when the list changed since it was read,
    /// `edit` runs again on the new one. Returns whether anything was sent.
    ///
    /// Fails with the Admin API's error (see [`is_missing`]) when there is no
    /// managed server, and with `412` when other writers win every attempt.
    async fn edit_routes(
        &self,
        edit: impl Fn(&[Value]) -> Result<Vec<Value>, ProxyError>,
    ) -> Result<bool, ProxyError> {
        let path = format!("{}/routes", self.server_path());
        let mut attempt = 1;
        loop {
            let (_, current, etag) = self.exchange(Method::GET, &path, None, None).await?;
            let current = current.as_array().map_or(&[][..], Vec::as_slice);
            let wanted = edit(current)?;
            if wanted == current {
                return Ok(false);
            }
            match self
                .exchange(
                    Method::PATCH,
                    &path,
                    Some(&Value::Array(wanted)),
                    etag.as_ref(),
                )
                .await
            {
                Ok(_) => return Ok(true),
                Err(ProxyError::Rejected { status: 412, .. }) if attempt < EDIT_ATTEMPTS => {
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// The routes of the managed server; none when there is no such server.
    async fn routes(&self) -> Result<Vec<Value>, ProxyError> {
        let routes = self
            .get_optional(&format!("{}/routes", self.server_path()))
            .await?;
        Ok(match routes {
            Some(Value::Array(routes)) => routes,
            _ => Vec::new(),
        })
    }

    /// Makes the route `id` forward `hosts` to `dial`, after the
    /// services' routes for exact hosts and before their wildcards; without
    /// hosts, removes it. Used by
    /// the migration from Docker + nginx: `id` must not start with the route
    /// prefix, so the agent never reconciles it away.
    ///
    /// # Errors
    ///
    /// Returns the Admin API's [`ProxyError`].
    pub async fn set_fallback(
        &self,
        id: &str,
        hosts: &[zefir_domain::Hostname],
        dial: &str,
    ) -> Result<(), ProxyError> {
        if hosts.is_empty() {
            return self.remove_fallback(id).await;
        }
        self.upsert_host_route(&HostRoute {
            id: id.to_owned(),
            hosts: hosts.to_vec(),
            dial: dial.to_owned(),
            response_headers: Vec::new(),
        })
        .await
        .map(|_| ())
    }

    /// Makes the Caddy route `route.id` match `route`: nothing is sent when it
    /// already does and the list is in order, it is replaced in place when it
    /// differs, and added when missing, always before the services' wildcard
    /// hosts so that none of them takes its hosts. The managed server must exist
    /// (see [`Self::ensure_host_route`]).
    ///
    /// # Errors
    ///
    /// Returns the Admin API's [`ProxyError`].
    pub async fn upsert_host_route(&self, route: &HostRoute) -> Result<RouteChange, ProxyError> {
        let body = config::host_route(route);
        let existed = AtomicBool::new(false);
        let changed = self
            .edit_routes(|routes| {
                let found = routes.iter().any(|r| r.get("@id") == body.get("@id"));
                existed.store(found, Ordering::Relaxed);
                Ok(order::with_host_route(
                    routes,
                    &self.config.route_prefix,
                    &body,
                ))
            })
            .await?;
        Ok(match (changed, existed.into_inner()) {
            (false, _) => RouteChange::Unchanged,
            (true, true) => RouteChange::Updated,
            (true, false) => RouteChange::Created,
        })
    }

    /// Like [`Self::upsert_host_route`], first bootstrapping the managed server
    /// when the route is missing (a restarted Caddy starts from an empty
    /// configuration). Cheap when nothing changed: two `GET`s.
    ///
    /// # Errors
    ///
    /// Returns the Admin API's [`ProxyError`].
    pub async fn ensure_host_route(&self, route: &HostRoute) -> Result<RouteChange, ProxyError> {
        if self
            .get_optional(&format!("/id/{}", route.id))
            .await?
            .is_none()
        {
            self.bootstrap().await?;
        }
        self.upsert_host_route(route).await
    }

    /// Removes the route `id`; a missing route is not an error.
    ///
    /// # Errors
    ///
    /// Returns the Admin API's [`ProxyError`].
    pub async fn remove_fallback(&self, id: &str) -> Result<(), ProxyError> {
        match self
            .request(Method::DELETE, &format!("/id/{id}"), None)
            .await
        {
            Err(e) if !is_missing(&e) => Err(e),
            _ => Ok(()),
        }
    }

    /// Returns `true` when a route of Zefir's (its `@id` starts with the
    /// route prefix) proxies `host`.
    ///
    /// # Errors
    ///
    /// Returns the Admin API's [`ProxyError`].
    pub async fn proxies_host(&self, host: &zefir_domain::Hostname) -> Result<bool, ProxyError> {
        Ok(config::proxies_host(
            &Value::Array(self.routes().await?),
            &self.config.route_prefix,
            host,
        ))
    }
}

/// Extracts `{"error": "..."}` from a Caddy error body.
fn caddy_error_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| body.trim().to_owned())
}

/// Caddy reports unknown `@id`s with `404`, and unknown config paths with `400`
/// or `404` depending on the operation.
fn is_missing(err: &ProxyError) -> bool {
    match err {
        ProxyError::Rejected { status: 404, .. } => true,
        ProxyError::Rejected {
            status: 400,
            message,
        } => {
            message.contains("unknown object ID")
                || message.contains("invalid traversal path")
                || message.contains("does not exist")
        }
        _ => false,
    }
}

#[async_trait]
impl ProxyGateway for CaddyGateway {
    async fn bootstrap(&self) -> Result<(), ProxyError> {
        let current = self.get_optional("/config/").await?.unwrap_or(Value::Null);
        let desired = config::base_config(&self.config.server, &current);
        if current == desired {
            return Ok(());
        }
        self.request(Method::POST, "/load", Some(&desired)).await?;
        Ok(())
    }

    async fn upsert_route(&self, route: &ProxyRoute) -> Result<(), ProxyError> {
        route.validate()?;
        if !route.id.as_str().starts_with(&self.config.route_prefix) {
            return Err(ProxyError::Invalid(zefir_domain::ValidationError::new(
                "route id",
                route.id.as_str(),
                format!("must start with `{}`", self.config.route_prefix),
            )));
        }
        self.edit_routes(|routes| {
            Ok(order::with_service(
                routes,
                &self.config.route_prefix,
                &route.id,
                config::routes(route),
            ))
        })
        .await
        .map(|_| ())
    }

    async fn remove_route(&self, id: &RouteId) -> Result<(), ProxyError> {
        let removed = self
            .edit_routes(|routes| {
                Ok(order::with_service(
                    routes,
                    &self.config.route_prefix,
                    id,
                    Vec::new(),
                ))
            })
            .await;
        match removed {
            Err(e) if !is_missing(&e) => Err(e),
            _ => Ok(()),
        }
    }

    async fn switch_upstreams(
        &self,
        id: &RouteId,
        upstreams: &[Upstream],
    ) -> Result<(), ProxyError> {
        if upstreams.is_empty() {
            return Err(ProxyError::Invalid(zefir_domain::ValidationError::new(
                "upstreams",
                id.as_str(),
                "at least one upstream is required",
            )));
        }
        let prefix = &self.config.route_prefix;
        let switched = self
            .edit_routes(|routes| {
                let mut parts: Vec<Value> = routes
                    .iter()
                    .filter(|r| order::owner(r, prefix).as_ref() == Some(id))
                    .cloned()
                    .collect();
                if parts.is_empty() {
                    return Err(ProxyError::RouteNotFound(id.clone()));
                }
                for part in &mut parts {
                    match part.pointer_mut("/handle/0") {
                        Some(handler) if handler["handler"] == "reverse_proxy" => {
                            handler["upstreams"] = config::upstreams(upstreams);
                        }
                        _ => {
                            return Err(ProxyError::Rejected {
                                status: 409,
                                message: format!("route `{id}` is not proxying (maintenance mode)"),
                            });
                        }
                    }
                }
                Ok(order::with_service(routes, prefix, id, parts))
            })
            .await;
        match switched {
            // No managed server, so no route either.
            Err(e) if is_missing(&e) => Err(ProxyError::RouteNotFound(id.clone())),
            other => other.map(|_| ()),
        }
    }

    async fn list_route_ids(&self) -> Result<Vec<RouteId>, ProxyError> {
        let ids: BTreeSet<RouteId> = self
            .routes()
            .await?
            .iter()
            .filter_map(|r| order::owner(r, &self.config.route_prefix))
            .collect();
        Ok(ids.into_iter().collect())
    }

    async fn list_routes(&self) -> Result<Vec<ObservedRoute>, ProxyError> {
        Ok(order::observe(
            &self.routes().await?,
            &self.config.route_prefix,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_missing_objects() {
        let rejected = |status, message: &str| ProxyError::Rejected {
            status,
            message: message.into(),
        };
        assert!(is_missing(&rejected(404, "unknown object ID 'x'")));
        assert!(is_missing(&rejected(400, "unknown object ID 'x'")));
        assert!(!is_missing(&rejected(400, "json: cannot unmarshal")));
        assert!(!is_missing(&ProxyError::Unavailable("down".into())));
    }

    #[test]
    fn extracts_caddy_error_messages() {
        assert_eq!(caddy_error_message(r#"{"error":"boom"}"#), "boom");
        assert_eq!(caddy_error_message(" plain \n"), "plain");
    }
}
