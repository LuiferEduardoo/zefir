//! The link between the Control Plane and the agent of a node.
//!
//! The Control Plane owns intent and history; the agent executes on its node. Use
//! cases talk to the agent only through [`NodeAgent`], so all-in-one mode (the agent
//! embedded in-process, [`InProcessAgent`]) and remote agents over gRPC (M6) are
//! interchangeable.

use async_trait::async_trait;
use zefir_agent::{AgentError, DeployRequest, Deployer, ServiceDefinition, ServiceManager};
use zefir_domain::Deployment;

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
}

/// The agent embedded in the Control Plane process (`--with-agent`).
#[derive(Debug, Clone)]
pub struct InProcessAgent {
    deployer: Deployer,
    manager: ServiceManager,
}

impl InProcessAgent {
    /// Wraps the agent use cases.
    #[must_use]
    pub fn new(deployer: Deployer, manager: ServiceManager) -> Self {
        Self { deployer, manager }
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
}
