//! The route keeper: converges the proxy to the routes of this node's services.
//!
//! Caddy is a cache of the agent's state. A Caddy that starts from an empty
//! configuration (its `zefir-caddy-config` volume lost, a configuration loaded
//! over the Admin API, an old container without `--resume`, a manual `docker rm`)
//! would otherwise leave every service unrouted until each one is redeployed.
//!
//! A [`RouteKeeper`] checks the routes when the agent starts and every
//! [`ROUTE_CHECK_INTERVAL`]: one read of the managed routes
//! ([`ProxyGateway::list_routes`](zefir_domain::ports::ProxyGateway::list_routes)),
//! compared by the domain's [`plan_route_repairs`] with the route each service
//! should have ([`ServiceManager::desired_route`]: its live blue/green instance,
//! the `503` maintenance response when stopped, shed or never deployed, no route
//! when internal). Only the routes that differ are written.
//!
//! It never fights other writers:
//!
//! - services being deployed (or recovered) are skipped, and checked again at
//!   the next tick;
//! - a repair is applied under the node's route write lock, and only if no route
//!   write and no deployment touched the service since the check started
//!   ([`ServiceManager::repair_route`]);
//! - it only touches routes of the services it was given: routes outside the
//!   `zefir-svc-` prefix (the dashboard, the migration's nginx fallback) are not
//!   even listed, and a managed route of an unknown service is left alone.

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zefir_domain::ports::{RouteId, RouteTarget, Upstream};
use zefir_domain::routing::{RouteRepair, plan_route_repairs};

use crate::monitor::WorkloadSource;
use crate::{AgentError, ServiceDefinition, ServiceManager};

/// How often the routes are checked.
pub const ROUTE_CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// What one [`RouteKeeper::check`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteCheck {
    /// Repairs written to the proxy.
    pub repaired: Vec<RouteRepair>,
    /// Routes left for the next check: their service is being deployed, or its
    /// route was written while the check ran.
    pub skipped: Vec<RouteId>,
    /// Routes that could not be checked or repaired (logged).
    pub failed: Vec<RouteId>,
}

/// Keeps the proxy's service routes as the agent expects them.
pub struct RouteKeeper {
    manager: ServiceManager,
    workloads: Arc<dyn WorkloadSource>,
}

impl std::fmt::Debug for RouteKeeper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouteKeeper").finish_non_exhaustive()
    }
}

impl RouteKeeper {
    /// Keeps the routes of `workloads` (which must carry the shedder's `shed`
    /// flag, see [`crate::Shedder::workloads`]) through `manager`.
    #[must_use]
    pub fn new(manager: ServiceManager, workloads: Arc<dyn WorkloadSource>) -> Self {
        Self { manager, workloads }
    }

    /// Checks every route once and repairs the ones that drifted.
    ///
    /// # Errors
    ///
    /// When the services or the proxy's routes cannot be listed, or the proxy
    /// cannot be bootstrapped before creating a route. A single route that
    /// fails is reported in [`RouteCheck::failed`] instead.
    pub async fn check(&self) -> Result<RouteCheck, AgentError> {
        // Taken first: any route write or deployment after this point makes
        // the repairs of its service stale.
        let epochs = self.manager.route_epochs();
        let defs = self.workloads.services().await?;
        let observed = self.manager.proxy().list_routes().await?;

        let mut check = RouteCheck::default();
        let mut expected = Vec::new();
        let mut owners: HashMap<RouteId, &ServiceDefinition> = HashMap::new();
        for def in &defs {
            let Ok(id) = self.manager.route_id(def) else {
                continue;
            };
            if self.manager.is_deploying(def.service.id) {
                check.skipped.push(id);
                continue;
            }
            match self.manager.desired_route(def).await {
                Ok(route) => {
                    owners.insert(id, def);
                    expected.push(route);
                }
                Err(err) => {
                    warn!(service = %def.service.name, project = %def.project.name, error = %err, "cannot compute the expected route");
                    check.failed.push(id);
                }
            }
        }

        let repairs = plan_route_repairs(&expected, &observed);
        if repairs.iter().any(|r| matches!(r, RouteRepair::Create(_))) {
            // An empty Caddy has no managed server to add routes to.
            self.manager.proxy().bootstrap().await?;
        }
        for repair in repairs {
            let Some(def) = owners.get(repair.id()) else {
                continue;
            };
            match self
                .manager
                .repair_route(def.service.id, &epochs, &repair)
                .await
            {
                Ok(true) => {
                    info!(
                        service = %def.service.name,
                        project = %def.project.name,
                        route = %repair.id(),
                        repair = repair.as_str(),
                        target = %describe(&repair),
                        "service route repaired in the proxy"
                    );
                    check.repaired.push(repair);
                }
                Ok(false) => check.skipped.push(repair.id().clone()),
                Err(err) => {
                    warn!(service = %def.service.name, project = %def.project.name, route = %repair.id(), error = %err, "cannot repair the service route; retrying");
                    check.failed.push(repair.id().clone());
                }
            }
        }
        Ok(check)
    }

    /// Checks the routes now and every `interval` until `shutdown`. Failures
    /// are logged (once per outage) and retried at the next tick.
    pub async fn run(self: Arc<Self>, interval: Duration, shutdown: CancellationToken) {
        let mut ticks = tokio::time::interval(interval);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failing = false;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = ticks.tick() => {}
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                result = self.check() => match result {
                    Ok(_) => {
                        if failing {
                            info!("service routes can be checked again");
                        }
                        failing = false;
                    }
                    Err(err) if !failing => {
                        failing = true;
                        warn!(error = %err, "cannot check the service routes; retrying");
                    }
                    Err(_) => {}
                },
            }
        }
    }
}

/// Where a repaired route now sends requests, for logs.
fn describe(repair: &RouteRepair) -> String {
    match repair {
        RouteRepair::Create(route) | RouteRepair::Replace(route) => match &route.target {
            RouteTarget::Maintenance => "maintenance".to_owned(),
            RouteTarget::Upstreams(upstreams) => upstreams
                .iter()
                .map(Upstream::dial)
                .collect::<Vec<_>>()
                .join(","),
        },
        RouteRepair::Remove(_) => "none".to_owned(),
    }
}
