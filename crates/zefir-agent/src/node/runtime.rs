//! Wiring of a node's agent to the real adapters: Docker, Caddy, `/proc`, the
//! network prober and the agent database.

use std::path::Path;
use std::sync::Arc;

use thiserror::Error;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::info;
use zefir_adapters::caddy::CaddyGateway;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::docker::DockerRuntime;
use zefir_adapters::host::ProcHostMetrics;
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, DatabaseError, Schema, SqliteInstanceRepository, SqliteMetricRollupRepository,
    SqlitePool, SqliteShedStateRepository,
};
use zefir_domain::ValidationError;
use zefir_domain::ports::{
    DeploymentRepository, ProxyError, ProxyGateway as _, ReleaseRepository, RuntimeError,
    SecretCipher,
};

use super::{NodeConfig, NodeConfigError, NodeOps};
use crate::monitor::{ControlLink, Monitor, MonitorPorts, WorkloadSource};
use crate::routes::{ROUTE_CHECK_INTERVAL, RouteKeeper};
use crate::shedding::ShedderPorts;
use crate::{AgentError, DeployPorts, Deployer, ServiceManager, Shedder};

/// Size of the agent database's connection pool.
pub const AGENT_DB_CONNECTIONS: u32 = 4;

/// A node's agent could not be wired.
#[derive(Debug, Error)]
pub enum NodeError {
    /// The node configuration is invalid.
    #[error(transparent)]
    Config(#[from] NodeConfigError),
    /// A configured value is invalid.
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    /// The Docker client could not be created.
    #[error(transparent)]
    Runtime(RuntimeError),
    /// The Docker daemon did not answer.
    #[error("cannot reach the Docker daemon")]
    DockerUnreachable(#[source] RuntimeError),
    /// The Caddy client could not be created.
    #[error(transparent)]
    Proxy(ProxyError),
    /// The Caddy Admin API did not answer.
    #[error("cannot reach the Caddy Admin API")]
    CaddyUnreachable(#[source] ProxyError),
    /// The agent database could not be opened or migrated.
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// The readiness prober could not be created.
    #[error(transparent)]
    Prober(Box<dyn std::error::Error + Send + Sync>),
    /// The persisted shedding state could not be loaded.
    #[error("cannot load the shedding state")]
    Shedding(#[source] AgentError),
}

/// What a node's agent gets from its Control Plane: where its workloads come
/// from, where it reports, and the deployment history it writes.
#[derive(Clone)]
pub struct NodeLinks {
    /// The services of this node.
    pub workloads: Arc<dyn WorkloadSource>,
    /// Where the monitor and the shedder report.
    pub link: Arc<dyn ControlLink>,
    /// Opens sealed secrets while building container environments.
    pub cipher: Arc<dyn SecretCipher>,
    /// Release history.
    pub releases: Arc<dyn ReleaseRepository>,
    /// Deployment state and events.
    pub deployments: Arc<dyn DeploymentRepository>,
}

/// A node's agent, wired: its [`NodeOps`] and the background parts that
/// [`NodeRuntime::spawn`] starts.
#[derive(Debug)]
pub struct NodeRuntime {
    ops: NodeOps,
    monitor: Arc<Monitor>,
    shedder: Arc<Shedder>,
    routes: Arc<RouteKeeper>,
}

impl NodeRuntime {
    /// Wires the agent of this node: connects to Docker and the Caddy Admin API
    /// (failing fast when either is unreachable), opens the agent database at
    /// `agent_db`, resumes the shedding state and builds the monitor.
    ///
    /// # Errors
    ///
    /// Any [`NodeError`].
    pub async fn build(
        config: &NodeConfig,
        agent_db: &Path,
        links: NodeLinks,
    ) -> Result<Self, NodeError> {
        // Fail on the configuration before opening anything.
        config.naming()?;
        let agent_db = sqlite::open(agent_db, Schema::Agent, AGENT_DB_CONNECTIONS).await?;
        Self::build_on(config, agent_db, links).await
    }

    /// Like [`Self::build`], on an already opened and migrated agent database
    /// (a remote agent shares it with its outbox and desired state).
    ///
    /// # Errors
    ///
    /// Any [`NodeError`].
    pub async fn build_on(
        config: &NodeConfig,
        agent_db: SqlitePool,
        links: NodeLinks,
    ) -> Result<Self, NodeError> {
        let naming = config.naming()?;
        let runtime = DockerRuntime::connect_local()
            .map_err(NodeError::Runtime)?
            .with_bind_policy(config.bind_policy());
        runtime.ping().await.map_err(NodeError::DockerUnreachable)?;

        let gateway = CaddyGateway::new(config.caddy_config()?).map_err(NodeError::Proxy)?;
        gateway
            .bootstrap()
            .await
            .map_err(NodeError::CaddyUnreachable)?;

        let manager = ServiceManager::new(
            Arc::new(runtime),
            Arc::new(gateway),
            Arc::new(SqliteInstanceRepository::new(agent_db.clone())),
            naming,
        );
        let prober = Arc::new(NetworkProber::new().map_err(|e| NodeError::Prober(Box::new(e)))?);
        let deployer = Deployer::new(
            manager.clone(),
            DeployPorts {
                prober: prober.clone(),
                cipher: links.cipher,
                releases: links.releases,
                deployments: links.deployments,
                clock: Arc::new(SystemClock),
            },
            config.deploy_options(),
        );
        let shedder = Arc::new(
            Shedder::load(
                manager.clone(),
                ShedderPorts {
                    workloads: links.workloads.clone(),
                    link: links.link.clone(),
                    store: Arc::new(SqliteShedStateRepository::new(agent_db.clone())),
                    clock: Arc::new(SystemClock),
                },
                config.name()?,
                config.shed_policy(),
            )
            .await
            .map_err(NodeError::Shedding)?,
        );
        // Shed services keep their maintenance route.
        let routes = Arc::new(RouteKeeper::new(
            manager.clone(),
            shedder.workloads(links.workloads.clone()),
        ));
        let monitor = Arc::new(Monitor::new(
            manager.clone(),
            MonitorPorts {
                metrics: Arc::new(ProcHostMetrics::new(
                    config.monitoring.proc_root.clone(),
                    config.monitoring.disk_mounts.clone(),
                    Arc::new(SystemClock),
                )),
                prober,
                rollups: Arc::new(SqliteMetricRollupRepository::new(agent_db)),
                clock: Arc::new(SystemClock),
                // Shed services are hidden from health checks and auto-restart.
                workloads: shedder.workloads(links.workloads),
                link: links.link,
            },
            config.monitor_options()?,
        ));
        let ops = NodeOps::new(deployer, manager)
            .with_monitor(Arc::clone(&monitor))
            .with_shedder(Arc::clone(&shedder));
        Ok(Self {
            ops,
            monitor,
            shedder,
            routes,
        })
    }

    /// The node's operations.
    #[must_use]
    pub fn ops(&self) -> &NodeOps {
        &self.ops
    }

    /// The node's monitor.
    #[must_use]
    pub fn monitor(&self) -> &Arc<Monitor> {
        &self.monitor
    }

    /// The node's shedder.
    #[must_use]
    pub fn shedder(&self) -> &Arc<Shedder> {
        &self.shedder
    }

    /// The node's route keeper.
    #[must_use]
    pub fn routes(&self) -> &Arc<RouteKeeper> {
        &self.routes
    }

    /// Starts the monitoring loops, the shedder and the route keeper on `tasks`
    /// until `shutdown`.
    pub fn spawn(&self, tasks: &mut JoinSet<()>, shutdown: &CancellationToken) {
        self.monitor.spawn(tasks, shutdown);
        tasks.spawn(Arc::clone(&self.routes).run(ROUTE_CHECK_INTERVAL, shutdown.clone()));
        tasks.spawn(Arc::clone(&self.shedder).run(self.monitor.samples(), shutdown.clone()));
        info!(
            enabled = self.shedder.status().policy.enabled,
            "priority shedding started"
        );
    }
}
