//! Route convergence: what must change in the proxy so that it holds the routes
//! the agent's services should have.
//!
//! The proxy is a cache of the agent's state (see
//! [`ProxyGateway`](crate::ports::ProxyGateway)): a proxy that restarted empty,
//! or whose configuration was replaced, must get its service routes back without
//! a redeploy. [`plan_route_repairs`] compares the routes the agent expects with
//! the ones it observes and returns only the writes that are needed, so a
//! periodic check costs one read when nothing drifted.
//!
//! Only routes the agent has an expectation for are ever touched: an observed
//! route of an unknown service is left alone (its service may be missing from a
//! partial list), and so is every route outside the managed prefix, which the
//! gateway never lists.

use std::collections::{BTreeMap, BTreeSet};

use crate::ports::{ObservedRoute, ProxyRoute, RouteId};

/// The route one service should have in the proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedRoute {
    /// The service is routed exactly like this (to its live instance, or to the
    /// `503` maintenance response).
    Present(ProxyRoute),
    /// The service has no route (internal, or public without domains).
    Absent(RouteId),
}

impl ExpectedRoute {
    /// The id of the route.
    #[must_use]
    pub fn id(&self) -> &RouteId {
        match self {
            Self::Present(route) => &route.id,
            Self::Absent(id) => id,
        }
    }
}

/// One write that brings a route back to what is expected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteRepair {
    /// The route is missing: create it.
    Create(ProxyRoute),
    /// The route exists with other contents: replace it.
    Replace(ProxyRoute),
    /// The route exists but the service should have none: remove it.
    Remove(RouteId),
}

impl RouteRepair {
    /// The id of the repaired route.
    #[must_use]
    pub fn id(&self) -> &RouteId {
        match self {
            Self::Create(route) | Self::Replace(route) => &route.id,
            Self::Remove(id) => id,
        }
    }

    /// Stable name of the repair, for logs.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Create(_) => "create",
            Self::Replace(_) => "replace",
            Self::Remove(_) => "remove",
        }
    }
}

/// The writes that make `observed` match `expected`, in the order of
/// `expected`.
///
/// - an expected route that is missing is created, one with other contents
///   (including contents the gateway did not recognize) is replaced, and an
///   identical one is left alone;
/// - a route that should be absent is removed when observed;
/// - observed routes without an expectation are never touched;
/// - when two expectations share an id, the first one wins.
#[must_use]
pub fn plan_route_repairs(
    expected: &[ExpectedRoute],
    observed: &[ObservedRoute],
) -> Vec<RouteRepair> {
    let observed: BTreeMap<&RouteId, Option<&ProxyRoute>> =
        observed.iter().map(|o| (&o.id, o.route.as_ref())).collect();
    let mut seen = BTreeSet::new();
    let mut repairs = Vec::new();
    for expectation in expected {
        if !seen.insert(expectation.id()) {
            continue;
        }
        let current = observed.get(expectation.id());
        let repair = match (expectation, current) {
            (ExpectedRoute::Present(route), None) => Some(RouteRepair::Create(route.clone())),
            (ExpectedRoute::Present(route), Some(Some(current))) if *current == route => None,
            (ExpectedRoute::Present(route), Some(_)) => Some(RouteRepair::Replace(route.clone())),
            (ExpectedRoute::Absent(id), Some(_)) => Some(RouteRepair::Remove(id.clone())),
            (ExpectedRoute::Absent(_), None) => None,
        };
        repairs.extend(repair);
    }
    repairs
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod proptests;
