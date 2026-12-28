//! Wiring of a node's agent to the real adapters: Docker, Caddy, `/proc`, the
//! network prober and the agent database.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zefir_adapters::backup::NodeBackupStores;
use zefir_adapters::caddy::CaddyGateway;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::docker::DockerRuntime;
use zefir_adapters::host::ProcHostMetrics;
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, DatabaseError, Schema, SqliteBackupJobRepository, SqliteInstanceRepository,
    SqliteMetricRollupRepository, SqlitePool, SqliteShedStateRepository,
};
use zefir_domain::ValidationError;
use zefir_domain::ports::{
    DeploymentRepository, ProxyError, ProxyGateway, ReleaseRepository, RuntimeError, SecretCipher,
};

use super::{NodeConfig, NodeConfigError, NodeOps};
use crate::backup::{BackupPorts, BackupReporter, BackupRunner};
use crate::monitor::{ControlLink, Monitor, MonitorPorts, WorkloadSource};
use crate::routes::{ROUTE_CHECK_INTERVAL, RouteKeeper};
use crate::shedding::ShedderPorts;
use crate::{AgentError, DeployPorts, Deployer, ServiceManager, Shedder};

/// Size of the agent database's connection pool.
pub const AGENT_DB_CONNECTIONS: u32 = 4;

/// First wait before trying the Caddy Admin API again at startup.
pub const CADDY_RETRY_MIN: Duration = Duration::from_secs(1);

/// Longest wait between two attempts to reach the Caddy Admin API at startup.
pub const CADDY_RETRY_MAX: Duration = Duration::from_secs(30);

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
    /// The backup jobs a restart interrupted could not be read.
    #[error("cannot recover the backup jobs")]
    Backups(#[source] AgentError),
}

/// Where a node keeps and reports its database backups.
#[derive(Clone)]
pub struct NodeBackups {
    /// The directory of the backups kept on the node.
    pub dir: PathBuf,
    /// Where the jobs are reported.
    pub reporter: Arc<dyn BackupReporter>,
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
    /// Database backups; `None` refuses them on this node.
    pub backups: Option<NodeBackups>,
}

/// A node's agent, wired: its [`NodeOps`] and the background parts that
/// [`NodeRuntime::spawn`] starts.
#[derive(Debug)]
pub struct NodeRuntime {
    ops: NodeOps,
    monitor: Arc<Monitor>,
    shedder: Arc<Shedder>,
    routes: Arc<RouteKeeper>,
    backups: Option<Arc<BackupRunner>>,
}

impl NodeRuntime {
    /// Wires the agent of this node: connects to Docker (failing fast when it
    /// is unreachable) and the Caddy Admin API (waiting for it, see
    /// [`bootstrap_proxy`]), opens the agent database at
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
        bootstrap_proxy(&gateway).await?;

        let manager = ServiceManager::new(
            Arc::new(runtime.clone()),
            Arc::new(gateway),
            Arc::new(SqliteInstanceRepository::new(agent_db.clone())),
            naming,
        );
        let prober = Arc::new(NetworkProber::new().map_err(|e| NodeError::Prober(Box::new(e)))?);
        let deployer = Deployer::new(
            manager.clone(),
            DeployPorts {
                prober: prober.clone(),
                cipher: Arc::clone(&links.cipher),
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
        let backups = match links.backups {
            Some(backups) => {
                let runner = BackupRunner::new(
                    manager.clone(),
                    BackupPorts {
                        exec: Arc::new(runtime),
                        stores: Arc::new(NodeBackupStores::new(backups.dir)),
                        jobs: Arc::new(SqliteBackupJobRepository::new(agent_db.clone())),
                        reporter: backups.reporter,
                        cipher: links.cipher,
                        workloads: links.workloads.clone(),
                        clock: Arc::new(SystemClock),
                    },
                );
                let interrupted = runner.recover().await.map_err(NodeError::Backups)?;
                if interrupted > 0 {
                    info!(count = interrupted, "failed interrupted backup jobs");
                }
                Some(Arc::new(runner))
            }
            None => None,
        };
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
        let mut ops = NodeOps::new(deployer, manager)
            .with_monitor(Arc::clone(&monitor))
            .with_shedder(Arc::clone(&shedder));
        if let Some(backups) = &backups {
            ops = ops.with_backups(Arc::clone(backups));
        }
        Ok(Self {
            ops,
            monitor,
            shedder,
            routes,
            backups,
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

    /// Starts the monitoring loops, the shedder, the route keeper and the backup
    /// runner on `tasks` until `shutdown`.
    pub fn spawn(&self, tasks: &mut JoinSet<()>, shutdown: &CancellationToken) {
        self.monitor.spawn(tasks, shutdown);
        tasks.spawn(Arc::clone(&self.routes).run(ROUTE_CHECK_INTERVAL, shutdown.clone()));
        tasks.spawn(Arc::clone(&self.shedder).run(self.monitor.samples(), shutdown.clone()));
        if let Some(backups) = &self.backups {
            tasks.spawn(Arc::clone(backups).run(shutdown.clone()));
        }
        info!(
            enabled = self.shedder.status().policy.enabled,
            "priority shedding started"
        );
    }
}

/// Installs the proxy's base configuration, waiting for the proxy while it is
/// unavailable: the Caddy container may be restarting, or still starting at
/// boot (Docker restarts `zefir-caddy` independently of systemd). Each failed
/// attempt logs a warning, then the wait doubles from [`CADDY_RETRY_MIN`] up
/// to [`CADDY_RETRY_MAX`]; there is no attempt limit, since the node cannot
/// run without its proxy and exiting would only make systemd start it again.
///
/// The wait needs no cancellation token: it happens before the binaries
/// install their signal handlers, so `SIGTERM` and Ctrl-C still end the
/// process with their default action, and nothing has started yet.
///
/// # Errors
///
/// [`NodeError::CaddyUnreachable`] for any error other than
/// [`ProxyError::Unavailable`] (a rejected or invalid configuration does not
/// get better by waiting).
pub async fn bootstrap_proxy(proxy: &dyn ProxyGateway) -> Result<(), NodeError> {
    let mut delay = CADDY_RETRY_MIN;
    let mut attempt: u32 = 1;
    loop {
        match proxy.bootstrap().await {
            Ok(()) => {
                if attempt > 1 {
                    info!(attempts = attempt, "the Caddy Admin API answers");
                }
                return Ok(());
            }
            Err(ProxyError::Unavailable(reason)) => {
                warn!(
                    attempt,
                    retry_in_secs = delay.as_secs(),
                    %reason,
                    "cannot reach the Caddy Admin API, retrying: is the `zefir-caddy` container running? (docker ps --filter name=zefir-caddy)"
                );
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(CADDY_RETRY_MAX);
                attempt = attempt.saturating_add(1);
            }
            Err(error) => return Err(NodeError::CaddyUnreachable(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use tokio::time::Instant;
    use zefir_domain::ports::MockProxyGateway;

    use super::*;

    /// A proxy unavailable for `failures` attempts, then up.
    fn proxy_up_after(failures: usize) -> MockProxyGateway {
        let mut proxy = MockProxyGateway::new();
        let mut seq = mockall::Sequence::new();
        proxy
            .expect_bootstrap()
            .times(failures)
            .in_sequence(&mut seq)
            .returning(|| Err(ProxyError::Unavailable("connection refused".into())));
        proxy
            .expect_bootstrap()
            .times(1)
            .in_sequence(&mut seq)
            .returning(|| Ok(()));
        proxy
    }

    #[tokio::test(start_paused = true)]
    async fn bootstraps_at_once_when_the_proxy_answers() {
        let start = Instant::now();
        bootstrap_proxy(&proxy_up_after(0)).await.unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn waits_for_an_unavailable_proxy_with_a_capped_backoff() {
        let start = Instant::now();
        bootstrap_proxy(&proxy_up_after(2)).await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(1 + 2));

        // 1, 2, 4, 8, 16, then capped at 30.
        let start = Instant::now();
        bootstrap_proxy(&proxy_up_after(7)).await.unwrap();
        assert_eq!(
            start.elapsed(),
            Duration::from_secs(1 + 2 + 4 + 8 + 16 + 30 + 30)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_rejected_bootstrap_fails_without_waiting() {
        let mut proxy = MockProxyGateway::new();
        proxy.expect_bootstrap().times(1).returning(|| {
            Err(ProxyError::Rejected {
                status: 400,
                message: "bad config".into(),
            })
        });
        let start = Instant::now();
        let error = bootstrap_proxy(&proxy).await.unwrap_err();
        assert!(matches!(
            error,
            NodeError::CaddyUnreachable(ProxyError::Rejected { status: 400, .. })
        ));
        assert_eq!(start.elapsed(), Duration::ZERO);
    }
}
