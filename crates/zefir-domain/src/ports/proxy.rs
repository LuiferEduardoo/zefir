//! The reverse proxy port (implemented against the Caddy Admin API).

use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU16;

use async_trait::async_trait;
use thiserror::Error;

use crate::{RouteMatch, ValidationError};

/// The stable identifier of a route in the proxy (Caddy's `@id`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RouteId(String);

impl RouteId {
    /// Validates and wraps a route id (1-128 lowercase letters, digits, `-`).
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] for empty, overlong or non `[a-z0-9-]` ids, which
    /// keeps ids safe to embed in Admin API paths.
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid {
            return Err(ValidationError::new(
                "route id",
                value,
                "must be 1-128 lowercase letters, digits and '-'",
            ));
        }
        Ok(Self(value))
    }

    /// Returns the id as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RouteId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A backend address the proxy forwards to (a container name on the edge network).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Upstream {
    /// Host name or IP address reachable from the proxy.
    pub host: String,
    /// Port.
    pub port: NonZeroU16,
}

impl Upstream {
    /// Creates an upstream.
    #[must_use]
    pub fn new(host: impl Into<String>, port: NonZeroU16) -> Self {
        Self {
            host: host.into(),
            port,
        }
    }

    /// The `host:port` dial address.
    #[must_use]
    pub fn dial(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// What a route does with matching requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteTarget {
    /// Reverse-proxy to these upstreams (at least one).
    Upstreams(Vec<Upstream>),
    /// Answer `503 Service Unavailable` (service stopped or shed).
    Maintenance,
}

/// The route to a service: everything its domains match goes to its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyRoute {
    /// Stable route id.
    pub id: RouteId,
    /// What the route matches (at least one), most specific first (see
    /// [`Self::new`]).
    pub matches: Vec<RouteMatch>,
    /// What to do with matching requests.
    pub target: RouteTarget,
}

impl ProxyRoute {
    /// A route with its matches (or whole hosts) in the order they are compared
    /// and written, so two routes that match the same are equal.
    #[must_use]
    pub fn new<M: Into<RouteMatch>>(
        id: RouteId,
        matches: impl IntoIterator<Item = M>,
        target: RouteTarget,
    ) -> Self {
        let mut matches: Vec<RouteMatch> = matches.into_iter().map(Into::into).collect();
        matches.sort();
        Self {
            id,
            matches,
            target,
        }
    }

    /// Checks the route is routable.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if there are no matches, repeated ones, or an
    /// empty upstream list.
    pub fn validate(&self) -> Result<(), ValidationError> {
        let err = |reason: &str| {
            Err(ValidationError::new(
                "proxy route",
                self.id.as_str(),
                reason,
            ))
        };
        if self.matches.is_empty() {
            return err("must match at least one host");
        }
        if self.matches.iter().collect::<BTreeSet<_>>().len() != self.matches.len() {
            return err("hosts and paths must be unique");
        }
        if matches!(&self.target, RouteTarget::Upstreams(u) if u.is_empty()) {
            return err("must have at least one upstream");
        }
        Ok(())
    }
}

/// A managed route as found in the proxy (its id starts with the route prefix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedRoute {
    /// The route's id.
    pub id: RouteId,
    /// The route, when its contents are exactly what [`ProxyGateway::upsert_route`]
    /// writes, where it writes them; `None` when they are anything else (edited
    /// by hand, written in another form, or standing behind a less specific
    /// route).
    pub route: Option<ProxyRoute>,
}

/// Outcome of [`ProxyGateway::reconcile`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Routes created or replaced.
    pub upserted: Vec<RouteId>,
    /// Stale routes removed.
    pub removed: Vec<RouteId>,
}

/// A proxy failure.
#[derive(Debug, Error)]
pub enum ProxyError {
    /// The route does not exist.
    #[error("route `{0}` not found")]
    RouteNotFound(RouteId),
    /// The route or configuration is invalid.
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    /// The proxy rejected the request.
    #[error("proxy rejected the request ({status}): {message}")]
    Rejected {
        /// HTTP status returned by the proxy.
        status: u16,
        /// Error message returned by the proxy.
        message: String,
    },
    /// The proxy could not be reached.
    #[error("proxy unavailable: {0}")]
    Unavailable(String),
}

/// Programs the edge reverse proxy.
///
/// The proxy is a cache of the agent's desired state: every operation is idempotent
/// and [`ProxyGateway::reconcile`] can rebuild the routing table from scratch.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ProxyGateway: Send + Sync {
    /// Installs the base configuration (listeners, TLS automation) if it is missing.
    /// Existing routes are preserved.
    async fn bootstrap(&self) -> Result<(), ProxyError>;

    /// Creates or replaces a route.
    async fn upsert_route(&self, route: &ProxyRoute) -> Result<(), ProxyError>;

    /// Removes a route. Removing a missing route succeeds.
    async fn remove_route(&self, id: &RouteId) -> Result<(), ProxyError>;

    /// Atomically replaces the upstreams of an existing proxying route. In-flight
    /// requests finish on the previous upstreams.
    ///
    /// Fails with [`ProxyError::RouteNotFound`] if the route does not exist, and with
    /// [`ProxyError::Rejected`] if it is in maintenance mode.
    async fn switch_upstreams(
        &self,
        id: &RouteId,
        upstreams: &[Upstream],
    ) -> Result<(), ProxyError>;

    /// Lists the ids of the routes managed by this gateway.
    async fn list_route_ids(&self) -> Result<Vec<RouteId>, ProxyError>;

    /// Lists the routes managed by this gateway with their contents, sorted by
    /// id. A proxy without the managed server (an empty configuration) has no
    /// routes.
    async fn list_routes(&self) -> Result<Vec<ObservedRoute>, ProxyError>;

    /// Makes the proxy match `desired` exactly: upserts every desired route and
    /// removes managed routes that are not desired.
    async fn reconcile(&self, desired: &[ProxyRoute]) -> Result<ReconcileReport, ProxyError> {
        for route in desired {
            route.validate()?;
        }
        let wanted: BTreeSet<&RouteId> = desired.iter().map(|r| &r.id).collect();
        let mut report = ReconcileReport::default();
        for id in self.list_route_ids().await? {
            if !wanted.contains(&id) {
                self.remove_route(&id).await?;
                report.removed.push(id);
            }
        }
        for route in desired {
            self.upsert_route(route).await?;
            report.upserted.push(route.id.clone());
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(matches: &[&str], target: RouteTarget) -> ProxyRoute {
        ProxyRoute::new(
            RouteId::new("zefir-svc-shop--api").unwrap(),
            matches.iter().map(|m| m.parse::<RouteMatch>().unwrap()),
            target,
        )
    }

    #[test]
    fn route_ids_are_path_safe() {
        assert!(RouteId::new("zefir-svc-a--b").is_ok());
        for bad in ["", "a/b", "A", "a b", "a..b"] {
            assert!(RouteId::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn matches_have_one_order() {
        let route = route(&["*.a.com", "a.com", "b.com/api"], RouteTarget::Maintenance);
        let printed: Vec<String> = route.matches.iter().map(ToString::to_string).collect();
        assert_eq!(printed, ["b.com/api", "a.com", "*.a.com"]);
    }

    #[test]
    fn route_validation() {
        let up = Upstream::new("zefir-shop--api", NonZeroU16::new(80).unwrap());
        assert_eq!(up.dial(), "zefir-shop--api:80");
        assert!(
            route(&["a.example.com"], RouteTarget::Upstreams(vec![up]))
                .validate()
                .is_ok()
        );
        assert!(
            route(&["a.example.com"], RouteTarget::Maintenance)
                .validate()
                .is_ok()
        );
        assert!(route(&[], RouteTarget::Maintenance).validate().is_err());
        assert!(
            route(
                &["a.example.com", "A.example.com"],
                RouteTarget::Maintenance
            )
            .validate()
            .is_err()
        );
        assert!(
            route(
                &["a.example.com", "a.example.com/api"],
                RouteTarget::Maintenance
            )
            .validate()
            .is_ok()
        );
        assert!(
            route(&["a.example.com"], RouteTarget::Upstreams(vec![]))
                .validate()
                .is_err()
        );
    }
}
