//! The link between the Control Plane and the agent of a node.
//!
//! The Control Plane owns intent and history; the agent executes on its node. Use
//! cases talk to the agent only through [`NodeAgent`], so all-in-one mode (the agent
//! embedded in-process, [`InProcessAgent`]) and remote agents over gRPC (M6) are
//! interchangeable.

use std::sync::Arc;

use async_trait::async_trait;
use zefir_agent::monitor::{Monitor, ServiceHealth};
use zefir_agent::{AgentError, DeployRequest, Deployer, ServiceDefinition, ServiceManager};
use zefir_domain::Deployment;
use zefir_domain::monitor::{MetricSeries, MetricsQuery};

fn monitoring_disabled() -> AgentError {
    AgentError::Unavailable("monitoring is not running on this node".to_owned())
}

/// What the Control Plane can ask of a node's agent.
#[async_trait]
pub trait NodeAgent: Send + Sync {
    /// Runs a queued deployment to completion.
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError>;
    /// Cleans up a deployment interrupted by a restart.
    async fn recover(
        &self,
        deployment: Deployment,
        definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError>;
    /// Starts the live container of a service.
    async fn start(&self, definition: ServiceDefinition) -> Result<(), AgentError>;
    /// Stops the live container of a service (its domains answer 503).
    async fn stop(&self, definition: ServiceDefinition) -> Result<(), AgentError>;
    /// Restarts the live container of a service.
    async fn restart(&self, definition: ServiceDefinition) -> Result<(), AgentError>;
    /// Removes every container and the route of a service.
    async fn remove(&self, definition: ServiceDefinition) -> Result<(), AgentError>;
    /// Re-publishes the route of a service (after its domains changed).
    async fn sync_route(&self, definition: ServiceDefinition) -> Result<(), AgentError>;
    /// Metrics of the node or one of its services.
    async fn metrics(&self, _query: MetricsQuery) -> Result<MetricSeries, AgentError> {
        Err(monitoring_disabled())
    }
    /// The health of every monitored service on the node.
    async fn health(&self) -> Result<Vec<ServiceHealth>, AgentError> {
        Err(monitoring_disabled())
    }
}

/// The agent embedded in the Control Plane process (`--with-agent`).
#[derive(Debug, Clone)]
pub struct InProcessAgent {
    deployer: Deployer,
    manager: ServiceManager,
    monitor: Option<Arc<Monitor>>,
}

impl InProcessAgent {
    /// Wraps the agent use cases.
    #[must_use]
    pub fn new(deployer: Deployer, manager: ServiceManager) -> Self {
        Self {
            deployer,
            manager,
            monitor: None,
        }
    }

    /// Serves metrics and health from the node's monitor.
    #[must_use]
    pub fn with_monitor(mut self, monitor: Arc<Monitor>) -> Self {
        self.monitor = Some(monitor);
        self
    }
}

#[async_trait]
impl NodeAgent for InProcessAgent {
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        self.deployer.run(request).await
    }

    async fn recover(
        &self,
        deployment: Deployment,
        definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        self.deployer.recover(deployment, &definition).await
    }

    async fn start(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.manager.start_service(&definition).await
    }

    async fn stop(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.manager.stop_service(&definition).await
    }

    async fn restart(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.manager.restart_service(&definition).await
    }

    async fn remove(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.manager.remove_service(&definition).await
    }

    async fn sync_route(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.manager.sync_route(&definition).await
    }

    async fn metrics(&self, query: MetricsQuery) -> Result<MetricSeries, AgentError> {
        self.monitor
            .as_ref()
            .ok_or_else(monitoring_disabled)?
            .metrics(query)
            .await
    }

    async fn health(&self) -> Result<Vec<ServiceHealth>, AgentError> {
        Ok(self
            .monitor
            .as_ref()
            .ok_or_else(monitoring_disabled)?
            .health())
    }
}
