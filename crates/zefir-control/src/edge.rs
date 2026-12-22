//! The dashboard route: the Control Plane publishes its API and dashboard on
//! the host of `auth.public_url` through this node's Caddy (`[dashboard]
//! publish`, see `docs/dashboard.md#access-on-a-domain`).
//!
//! The route belongs to the Control Plane, not to the installer: it is
//! asserted at start and every [`DASHBOARD_ROUTE_INTERVAL`], so it comes back
//! after a Caddy restart (which starts from an empty configuration) or a
//! configuration reset. Its `@id`, [`DASHBOARD_ROUTE_ID`], is outside the
//! service route prefix, so the agent's reconciliation never removes it.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zefir_adapters::caddy::{CaddyGateway, HostRoute, RouteChange};
use zefir_domain::Hostname;
use zefir_domain::ports::ProxyError;

/// The `@id` of the dashboard route in Caddy.
pub const DASHBOARD_ROUTE_ID: &str = "zefir-dashboard";
/// `Strict-Transport-Security` sent by the route: browsers use HTTPS only for
/// a year (HTTP already redirects to HTTPS).
pub const HSTS: &str = "max-age=31536000";
/// How often the route is asserted.
pub const DASHBOARD_ROUTE_INTERVAL: Duration = Duration::from_secs(15);

/// Where the dashboard route is kept.
#[async_trait]
pub trait EdgeRoutes: Send + Sync {
    /// Makes `route` present and current, creating the managed server first
    /// when it is missing.
    async fn ensure_host_route(&self, route: &HostRoute) -> Result<RouteChange, ProxyError>;
}

#[async_trait]
impl EdgeRoutes for CaddyGateway {
    async fn ensure_host_route(&self, route: &HostRoute) -> Result<RouteChange, ProxyError> {
        CaddyGateway::ensure_host_route(self, route).await
    }
}

/// The route of the dashboard's `host` to `dial` (the proxy socket as Caddy
/// sees it), with HSTS.
#[must_use]
pub fn dashboard_route(host: Hostname, dial: &str) -> HostRoute {
    HostRoute {
        id: DASHBOARD_ROUTE_ID.to_owned(),
        hosts: vec![host],
        dial: dial.to_owned(),
        response_headers: vec![("Strict-Transport-Security".to_owned(), HSTS.to_owned())],
    }
}

/// Keeps the dashboard route in Caddy.
pub struct DashboardRoute {
    edge: Arc<dyn EdgeRoutes>,
    route: HostRoute,
}

impl std::fmt::Debug for DashboardRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DashboardRoute")
            .field("route", &self.route)
            .finish_non_exhaustive()
    }
}

impl DashboardRoute {
    /// Keeps `route` through `edge`.
    #[must_use]
    pub fn new(edge: Arc<dyn EdgeRoutes>, route: HostRoute) -> Self {
        Self { edge, route }
    }

    /// The route it keeps.
    #[must_use]
    pub fn route(&self) -> &HostRoute {
        &self.route
    }

    /// Asserts the route once.
    ///
    /// # Errors
    ///
    /// The gateway's [`ProxyError`] (Caddy unreachable or refusing).
    pub async fn reconcile(&self) -> Result<RouteChange, ProxyError> {
        let change = self.edge.ensure_host_route(&self.route).await?;
        if change != RouteChange::Unchanged {
            let host = self.route.hosts.first().map(Hostname::as_str);
            info!(host, ?change, "dashboard route set in Caddy");
        }
        Ok(change)
    }

    /// Asserts the route now and every `interval` until `shutdown`. Failures
    /// are logged and retried at the next tick.
    pub async fn run(self: Arc<Self>, interval: Duration, shutdown: CancellationToken) {
        let mut ticks = tokio::time::interval(interval);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failing = false;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = ticks.tick() => {
                    match self.reconcile().await {
                        Ok(_) => failing = false,
                        // One warning per outage, not one per tick.
                        Err(err) if !failing => {
                            failing = true;
                            warn!(error = %err, "cannot set the dashboard route in Caddy; retrying");
                        }
                        Err(_) => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A Caddy whose configuration can be wiped, like a restart does.
    #[derive(Default)]
    struct FakeEdge {
        routes: Mutex<Vec<HostRoute>>,
        down: Mutex<bool>,
    }

    impl FakeEdge {
        fn reset(&self) {
            self.routes.lock().unwrap().clear();
        }

        fn routes(&self) -> Vec<HostRoute> {
            self.routes.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl EdgeRoutes for FakeEdge {
        async fn ensure_host_route(&self, route: &HostRoute) -> Result<RouteChange, ProxyError> {
            if *self.down.lock().unwrap() {
                return Err(ProxyError::Unavailable("connection refused".into()));
            }
            let mut routes = self.routes.lock().unwrap();
            match routes.iter_mut().find(|r| r.id == route.id) {
                Some(current) if current == route => Ok(RouteChange::Unchanged),
                Some(current) => {
                    *current = route.clone();
                    Ok(RouteChange::Updated)
                }
                None => {
                    routes.push(route.clone());
                    Ok(RouteChange::Created)
                }
            }
        }
    }

    fn keeper(edge: &Arc<FakeEdge>) -> DashboardRoute {
        let route = dashboard_route(
            Hostname::new("zefir.example.com").unwrap(),
            "unix//run/zefir/control/http.sock",
        );
        DashboardRoute::new(edge.clone(), route)
    }

    #[test]
    fn the_route_has_hsts_and_an_id_outside_the_service_prefix() {
        let route = dashboard_route(
            Hostname::new("zefir.example.com").unwrap(),
            "unix//run/zefir/control/http.sock",
        );
        assert_eq!(route.id, "zefir-dashboard");
        assert!(!route.id.starts_with("zefir-svc-"));
        assert_eq!(route.dial, "unix//run/zefir/control/http.sock");
        assert_eq!(
            route.response_headers,
            [(
                "Strict-Transport-Security".to_owned(),
                "max-age=31536000".to_owned()
            )]
        );
    }

    #[tokio::test]
    async fn the_route_is_asserted_again_after_a_reset() {
        let edge = Arc::new(FakeEdge::default());
        let keeper = keeper(&edge);
        assert_eq!(keeper.reconcile().await.unwrap(), RouteChange::Created);
        assert_eq!(keeper.reconcile().await.unwrap(), RouteChange::Unchanged);
        assert_eq!(edge.routes(), [keeper.route().clone()]);

        // Caddy restarted: its configuration is empty.
        edge.reset();
        assert_eq!(keeper.reconcile().await.unwrap(), RouteChange::Created);
        assert_eq!(edge.routes(), [keeper.route().clone()]);

        // Someone changed it: it is put back.
        edge.routes.lock().unwrap()[0].dial = "127.0.0.1:1".into();
        assert_eq!(keeper.reconcile().await.unwrap(), RouteChange::Updated);
        assert_eq!(edge.routes(), [keeper.route().clone()]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_loop_retries_until_caddy_answers() {
        let edge = Arc::new(FakeEdge::default());
        *edge.down.lock().unwrap() = true;
        let shutdown = CancellationToken::new();
        let task =
            tokio::spawn(Arc::new(keeper(&edge)).run(DASHBOARD_ROUTE_INTERVAL, shutdown.clone()));
        tokio::time::sleep(DASHBOARD_ROUTE_INTERVAL / 2).await;
        assert!(edge.routes().is_empty(), "Caddy is down");

        *edge.down.lock().unwrap() = false;
        tokio::time::sleep(DASHBOARD_ROUTE_INTERVAL).await;
        assert_eq!(edge.routes().len(), 1, "set at the next tick");

        edge.reset();
        tokio::time::sleep(DASHBOARD_ROUTE_INTERVAL).await;
        assert_eq!(edge.routes().len(), 1, "healed at the next tick");

        shutdown.cancel();
        task.await.unwrap();
    }
}
