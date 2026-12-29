//! Shared harness of the fleet tests: a Control Plane serving the
//! [`FleetServer`] and remote nodes running the real agent session, connected
//! through an in-memory "network" of `tokio::io::duplex` pipes (no sockets, no
//! Docker), plus the embedded agent for the contract suite.
//!
//! Databases are files in a temporary directory: a session that ends cancels
//! its pending queries, and sqlx discards a connection whose query was
//! cancelled, which for an in-memory pool is the whole database.
//!
//! Intervals are milliseconds and every wait is bounded by [`WAIT`], so a
//! regression fails instead of hanging.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_panics_doc,
    clippy::too_many_lines
)]

use std::io;
use std::num::NonZeroU16;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use hyper_util::rt::TokioIo;
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tonic::transport::server::Connected;
use tonic::transport::{Channel, Endpoint, Server, Uri};
use tonic::{Status, Streaming};
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteAlertChannelRepository, SqliteAlertRepository,
    SqliteAppliedCommandRepository, SqliteBackupDestinationRepository,
    SqliteBackupPolicyRepository, SqliteBackupRepository, SqliteDeploymentRepository,
    SqliteDesiredStateRepository, SqliteInstanceRepository, SqliteNodeRepository,
    SqliteOutboxRepository, SqlitePool, SqliteProjectRepository, SqliteReleaseRepository,
    SqliteServiceRepository,
};
use zefir_agent::node::NodeOps;
use zefir_agent::remote::{
    CommandExecutor, Dial, ExecutorPorts, MAX_LOG_CHUNK_BYTES, OutboxDeploymentRepository, Session,
    SessionConfig, SessionError, SessionPorts, StreamLink,
};
use zefir_agent::testing::{FakeProber, FakeProxy, FakeRuntime, OpLog};
use zefir_agent::wire::proto::agent_service_client::AgentServiceClient;
use zefir_agent::wire::proto::agent_service_server::AgentServiceServer;
use zefir_agent::wire::{AgentMessage, Hello, IntoProto as _, proto};
use zefir_agent::{
    DeployOptions, DeployPorts, DeployRequest, Deployer, PullPolicy, ServiceDefinition,
    ServiceManager,
};
use zefir_control::agent::{InProcessAgent, NodeAgent};
use zefir_control::backups::{BackupPorts, BackupSink};
use zefir_control::fleet::{
    Authenticate, DesiredSource, Enrollment, FleetConfig, FleetPorts, FleetServer, ProgressPorts,
    ProgressSink,
};
use zefir_control::monitoring::{HubOptions, HubPorts, MonitoringHub};
use zefir_domain::naming::ResourceNaming;
use zefir_domain::ports::{
    ManualClock, NodeRepository as _, Notifier, NotifyError, ObservedRoute, ProbeOutcome,
    ProbeTarget, Prober, ProjectRepository as _, ProxyError, ProxyGateway, ProxyRoute,
    ReleaseRepository as _, RouteId, SecretCipher as _, ServiceRepository as _, Upstream,
};
use zefir_domain::{
    ChannelConfig, DeployTrigger, Deployment, DeploymentId, DeploymentStatus, DomainId, EnvKey,
    Exposure, Hostname, ImageRef, Node, NodeId, NodeName, OutboxBound, OutboxSeq, ProbeSpec,
    Project, ProjectId, ProjectName, Release, ReleaseId, Secret, SecretId, SecretRef, SecretScope,
    SecretValue, Service, ServiceDomain, ServiceId, ServiceName, Timestamp,
};

/// The longest any single wait may take before the test fails.
pub const WAIT: Duration = Duration::from_secs(10);

/// The plaintext of the service's secret.
pub const SECRET: &str = "postgres://u:hunter2@db/app";

/// Waits until `condition` holds.
pub async fn eventually<F, Fut>(what: &str, mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    tokio::time::timeout(WAIT, async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

// --- The network -------------------------------------------------------------

/// The node a connection comes from: the transport identity the test
/// authenticator reads (mTLS certificates in production).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerNode(pub NodeId);

/// One end of a duplex pipe, tagged with the node that dialed it.
pub struct PeerIo {
    io: DuplexStream,
    node: NodeId,
}

impl Connected for PeerIo {
    type ConnectInfo = PeerNode;

    fn connect_info(&self) -> PeerNode {
        PeerNode(self.node)
    }
}

impl AsyncRead for PeerIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_read(cx, buf)
    }
}

impl AsyncWrite for PeerIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

/// Routes every dial to the Control Plane currently listening.
#[derive(Default)]
pub struct Network {
    listener: Mutex<Option<mpsc::UnboundedSender<PeerIo>>>,
}

impl Network {
    /// A channel to `node`'s Control Plane, over a fresh duplex pipe.
    pub async fn channel(self: &Arc<Self>, node: NodeId) -> Result<Channel, io::Error> {
        let network = Arc::clone(self);
        Endpoint::from_static("http://control-plane.test")
            .connect_with_connector(tower::service_fn(move |_: Uri| {
                let network = Arc::clone(&network);
                async move {
                    let (client, server) = tokio::io::duplex(64 * 1024);
                    let listener = network.listener.lock().unwrap().clone();
                    listener
                        .ok_or_else(|| io::Error::other("no control plane"))?
                        .send(PeerIo { io: server, node })
                        .map_err(|_| io::Error::other("the control plane is down"))?;
                    Ok::<_, io::Error>(TokioIo::new(client))
                }
            }))
            .await
            .map_err(io::Error::other)
    }

    fn listen(&self) -> mpsc::UnboundedReceiver<PeerIo> {
        let (sender, receiver) = mpsc::unbounded_channel();
        *self.listener.lock().unwrap() = Some(sender);
        receiver
    }
}

/// An agent's dial over the [`Network`].
struct NetworkDial {
    network: Arc<Network>,
    node: NodeId,
}

#[async_trait]
impl Dial for NetworkDial {
    async fn dial(&self) -> Result<Channel, SessionError> {
        self.network
            .channel(self.node)
            .await
            .map_err(|err| SessionError::Dial(err.to_string()))
    }
}

// --- The Control Plane -------------------------------------------------------

/// Identifies nodes by the [`PeerNode`] of their connection.
pub struct PeerAuthenticator;

#[async_trait]
impl Authenticate for PeerAuthenticator {
    async fn authenticate(&self, extensions: &tonic::Extensions) -> Result<NodeId, Status> {
        extensions
            .get::<PeerNode>()
            .map(|peer| peer.0)
            .ok_or_else(|| Status::unauthenticated("no peer identity"))
    }
}

/// Accepts every notification.
pub struct NullNotifier;

#[async_trait]
impl Notifier for NullNotifier {
    async fn send(
        &self,
        _channel: &ChannelConfig,
        _alert: &zefir_domain::Alert,
    ) -> Result<(), NotifyError> {
        Ok(())
    }
}

/// The backup repositories of `cp.db`.
pub fn backup_ports(pool: &SqlitePool) -> BackupPorts {
    BackupPorts {
        destinations: Arc::new(SqliteBackupDestinationRepository::new(pool.clone())),
        policies: Arc::new(SqliteBackupPolicyRepository::new(pool.clone())),
        records: Arc::new(SqliteBackupRepository::new(pool.clone())),
    }
}

/// Fleet tunables for tests: short timeouts, agents of version 1.x.
pub fn fleet_config() -> FleetConfig {
    FleetConfig {
        version: "1.0.0".to_owned(),
        hello_timeout: Duration::from_secs(2),
        idle_timeout: Duration::from_secs(5),
        query_timeout: Duration::from_secs(2),
        command_timeout: Duration::from_secs(8),
        deploy_timeout: Duration::from_secs(8),
    }
}

/// `cp.db` and the repositories the tests read.
#[derive(Clone)]
pub struct CpDb {
    pub pool: SqlitePool,
    pub deployments: Arc<SqliteDeploymentRepository>,
    pub releases: Arc<SqliteReleaseRepository>,
    pub nodes: Arc<SqliteNodeRepository>,
    /// The master key cipher.
    pub cipher: Arc<XChaChaCipher>,
    /// The node [`Self::queue`] records deployments on, like the Control
    /// Plane does (`None` for the embedded agent's tests: no node row).
    pub deploy_node: Option<NodeId>,
}

impl CpDb {
    /// A migrated `cp.db` in `dir`.
    pub async fn open(dir: &TempDir) -> Self {
        let pool = sqlite::open(&dir.path().join("cp.db"), Schema::Control, 4)
            .await
            .unwrap();
        Self {
            deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
            releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
            nodes: Arc::new(SqliteNodeRepository::new(pool.clone())),
            cipher: Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
            deploy_node: None,
            pool,
        }
    }

    /// Registers a node.
    pub async fn node(&self, name: &str) -> Node {
        let node = Node {
            id: NodeId::generate(),
            name: NodeName::new(name).unwrap(),
            tags: std::collections::BTreeSet::new(),
            created_at: Timestamp::EPOCH,
        };
        self.nodes.insert(&node).await.unwrap();
        node
    }

    /// Creates a public `api` service on port 8080 with a domain and a
    /// service-scoped `DATABASE_URL` secret sealed with the master key.
    pub async fn service(&self, name: &str) -> ServiceDefinition {
        let project = Project::new(
            ProjectId::generate(),
            ProjectName::new(format!("{name}-project")).unwrap(),
            Timestamp::EPOCH,
        );
        SqliteProjectRepository::new(self.pool.clone())
            .insert(&project)
            .await
            .unwrap();
        let mut service = Service::new(
            ServiceId::generate(),
            project.id,
            ServiceName::new(name).unwrap(),
            ImageRef::new("acme/api:1").unwrap(),
            Timestamp::from_millis(500),
        );
        service.exposure = Exposure::Public {
            port: NonZeroU16::new(8080).unwrap(),
        };
        let key = EnvKey::new("DATABASE_URL").unwrap();
        service.secrets = vec![SecretRef { key: key.clone() }];
        SqliteServiceRepository::new(self.pool.clone())
            .insert(&service)
            .await
            .unwrap();
        let scope = SecretScope::Service(service.id);
        let sealed = self
            .cipher
            .seal(&SecretValue::new(SECRET), &scope.associated_data(&key))
            .unwrap();
        let secret = Secret {
            id: SecretId::generate(),
            scope,
            key,
            sealed,
            created_at: Timestamp::EPOCH,
            updated_at: Timestamp::EPOCH,
        };
        let mut definition = ServiceDefinition::new(project, service).with_secrets([secret]);
        definition.domains = vec![ServiceDomain {
            id: DomainId::generate(),
            service_id: definition.service.id,
            hostname: Hostname::new(format!("{name}.example")).unwrap(),
            path: None,
            created_at: Timestamp::EPOCH,
        }];
        definition.validate().unwrap();
        definition
    }

    /// Queues a deployment of `image` like the Control Plane does: the release
    /// and the queued deployment are recorded first.
    pub async fn queue(&self, definition: &ServiceDefinition, image: &str) -> DeployRequest {
        use zefir_domain::ports::DeploymentRepository as _;
        let release = Release::new(
            ReleaseId::generate(),
            definition.service.id,
            ImageRef::new(image).unwrap(),
            Timestamp::from_millis(1_000),
        );
        self.releases.insert(&release).await.unwrap();
        let deployment = Deployment {
            id: DeploymentId::generate(),
            service_id: definition.service.id,
            release_id: release.id,
            node_id: self.deploy_node,
            rollout_id: None,
            status: DeploymentStatus::Queued,
            trigger: DeployTrigger::Manual,
            started_at: Timestamp::from_millis(1_000),
            finished_at: None,
            error: None,
        };
        self.deployments.insert(&deployment).await.unwrap();
        let mut definition = definition.clone();
        definition.service.image = release.image.clone();
        DeployRequest {
            deployment,
            release,
            definition,
            registry_auth: None,
        }
    }

    /// The status of a deployment in `cp.db`.
    pub async fn status(&self, id: DeploymentId) -> Option<DeploymentStatus> {
        use zefir_domain::ports::DeploymentRepository as _;
        self.deployments.get(id).await.unwrap().map(|d| d.status)
    }

    /// Waits until `cp.db` shows the deployment `status`.
    pub async fn wait_status(&self, id: DeploymentId, status: DeploymentStatus) {
        eventually(&format!("deployment {id} {status} in cp.db"), || async {
            self.status(id).await == Some(status)
        })
        .await;
    }
}

/// A running Control Plane: the fleet server over the [`Network`].
pub struct Cp {
    pub db: CpDb,
    pub fleet: Arc<FleetServer>,
    pub hub: Arc<MonitoringHub>,
    pub clock: Arc<ManualClock>,
    server: JoinHandle<()>,
}

impl Cp {
    /// Starts a Control Plane on `db` listening on `network`.
    pub fn start(
        db: &CpDb,
        network: &Network,
        config: FleetConfig,
        desired: Option<Arc<dyn DesiredSource>>,
    ) -> Self {
        let (fleet, hub, clock) =
            Self::fleet_server(db, config, desired, Arc::new(PeerAuthenticator));
        let incoming = futures_util::stream::unfold(network.listen(), |mut incoming| async move {
            incoming
                .recv()
                .await
                .map(|io| (Ok::<_, io::Error>(io), incoming))
        });
        let server = tokio::spawn({
            let service = AgentServiceServer::from_arc(fleet.clone());
            async move {
                let _ = Server::builder()
                    .add_service(service)
                    .serve_with_incoming(incoming)
                    .await;
            }
        });
        Self {
            db: db.clone(),
            fleet,
            hub,
            clock,
            server,
        }
    }

    /// The fleet server of a Control Plane on `db` identifying nodes with
    /// `authenticator`, its monitoring hub and its clock.
    pub fn fleet_server(
        db: &CpDb,
        config: FleetConfig,
        desired: Option<Arc<dyn DesiredSource>>,
        authenticator: Arc<dyn Authenticate>,
    ) -> (Arc<FleetServer>, Arc<MonitoringHub>, Arc<ManualClock>) {
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_000_000)));
        let (fleet, hub) =
            Self::fleet_server_with(db, config, desired, authenticator, None, clock.clone());
        (fleet, hub, clock)
    }

    /// Like [`Self::fleet_server`], serving `Enroll` and `RenewCertificate`
    /// with `enrollment`, on `clock`.
    pub fn fleet_server_with(
        db: &CpDb,
        config: FleetConfig,
        desired: Option<Arc<dyn DesiredSource>>,
        authenticator: Arc<dyn Authenticate>,
        enrollment: Option<Arc<dyn Enrollment>>,
        clock: Arc<ManualClock>,
    ) -> (Arc<FleetServer>, Arc<MonitoringHub>) {
        let hub = Arc::new(MonitoringHub::new(
            HubPorts {
                alerts: Arc::new(SqliteAlertRepository::new(db.pool.clone())),
                channels: Arc::new(SqliteAlertChannelRepository::new(db.pool.clone())),
                cipher: db.cipher.clone(),
                notifier: Arc::new(NullNotifier),
                clock: clock.clone(),
            },
            HubOptions::default(),
            CancellationToken::new(),
        ));
        let progress = ProgressSink::new(
            ProgressPorts {
                deployments: db.deployments.clone(),
                releases: db.releases.clone(),
                services: Arc::new(SqliteServiceRepository::new(db.pool.clone())),
                projects: Arc::new(SqliteProjectRepository::new(db.pool.clone())),
            },
            Some(hub.clone()),
        );
        let mut fleet = FleetServer::new(
            FleetPorts {
                authenticator,
                nodes: db.nodes.clone(),
                monitoring: hub.clone(),
                progress,
                backups: Some(BackupSink::new(
                    backup_ports(&db.pool),
                    Some(hub.clone()),
                    clock.clone(),
                )),
                desired,
                cipher: db.cipher.clone(),
                clock,
            },
            config,
        );
        if let Some(enrollment) = enrollment {
            fleet = fleet.with_enrollment(enrollment);
        }
        (Arc::new(fleet), hub)
    }

    /// Stops the Control Plane: every session closes and nothing is served
    /// until the next [`Self::start`] on the network.
    pub fn stop(self) {
        self.fleet.shutdown();
        self.server.abort();
    }
}

impl Drop for Cp {
    fn drop(&mut self) {
        self.fleet.shutdown();
        self.server.abort();
    }
}

// --- Gates ---------------------------------------------------------------------

/// Holds callers at a point of a fake until opened.
#[derive(Debug)]
pub struct Gate {
    closed: watch::Sender<bool>,
    waiting: watch::Sender<usize>,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            closed: watch::Sender::new(false),
            waiting: watch::Sender::new(0),
        }
    }
}

impl Gate {
    /// Holds every later caller.
    pub fn close(&self) {
        self.closed.send_replace(true);
    }

    /// Lets every caller through.
    pub fn open(&self) {
        self.closed.send_replace(false);
    }

    /// Waits here while the gate is closed.
    pub async fn pass(&self) {
        let mut closed = self.closed.subscribe();
        if !*closed.borrow_and_update() {
            return;
        }
        self.waiting.send_modify(|n| *n += 1);
        let _ = closed.wait_for(|closed| !*closed).await;
        self.waiting.send_modify(|n| *n -= 1);
    }

    /// Waits until a caller is held.
    pub async fn held(&self) {
        let mut waiting = self.waiting.subscribe();
        tokio::time::timeout(WAIT, waiting.wait_for(|n| *n > 0))
            .await
            .expect("timed out waiting for the gate")
            .unwrap();
    }
}

/// A [`FakeProxy`] whose route publications wait at a [`Gate`].
pub struct GatedProxy {
    pub inner: Arc<FakeProxy>,
    pub gate: Arc<Gate>,
}

#[async_trait]
impl ProxyGateway for GatedProxy {
    async fn bootstrap(&self) -> Result<(), ProxyError> {
        self.inner.bootstrap().await
    }

    async fn upsert_route(&self, route: &ProxyRoute) -> Result<(), ProxyError> {
        self.gate.pass().await;
        self.inner.upsert_route(route).await
    }

    async fn remove_route(&self, id: &RouteId) -> Result<(), ProxyError> {
        self.inner.remove_route(id).await
    }

    async fn switch_upstreams(
        &self,
        id: &RouteId,
        upstreams: &[Upstream],
    ) -> Result<(), ProxyError> {
        self.inner.switch_upstreams(id, upstreams).await
    }

    async fn list_route_ids(&self) -> Result<Vec<RouteId>, ProxyError> {
        self.inner.list_route_ids().await
    }

    async fn list_routes(&self) -> Result<Vec<ObservedRoute>, ProxyError> {
        self.inner.list_routes().await
    }
}

/// A [`FakeProber`] whose probes wait at a [`Gate`].
pub struct GatedProber {
    pub inner: Arc<FakeProber>,
    pub gate: Arc<Gate>,
}

#[async_trait]
impl Prober for GatedProber {
    async fn probe(&self, target: ProbeTarget, spec: &ProbeSpec) -> ProbeOutcome {
        self.gate.pass().await;
        self.inner.probe(target, spec).await
    }
}

// --- Nodes -------------------------------------------------------------------

fn deploy_options() -> DeployOptions {
    DeployOptions {
        pull_policy: PullPolicy::IfMissing,
        readiness_timeout: Duration::from_millis(300),
        probe_interval: Duration::from_millis(1),
        drain_delay: Duration::from_millis(1),
        retained_releases: 5,
    }
}

/// The runtime doubles of a node.
pub struct Fakes {
    pub ops: OpLog,
    pub runtime: Arc<FakeRuntime>,
    pub proxy: Arc<FakeProxy>,
    pub prober: Arc<FakeProber>,
    pub proxy_gate: Arc<Gate>,
    pub probe_gate: Arc<Gate>,
}

impl Fakes {
    fn new() -> Self {
        let ops = OpLog::default();
        let runtime = Arc::new(FakeRuntime::new(Arc::clone(&ops)));
        let proxy = Arc::new(FakeProxy::new(Arc::clone(&ops)));
        let prober = Arc::new(FakeProber::new(Arc::clone(&runtime)));
        Self {
            ops,
            runtime,
            proxy,
            prober,
            proxy_gate: Arc::default(),
            probe_gate: Arc::default(),
        }
    }

    fn gated_proxy(&self) -> Arc<GatedProxy> {
        Arc::new(GatedProxy {
            inner: self.proxy.clone(),
            gate: self.proxy_gate.clone(),
        })
    }

    fn gated_prober(&self) -> Arc<GatedProber> {
        Arc::new(GatedProber {
            inner: self.prober.clone(),
            gate: self.probe_gate.clone(),
        })
    }

    /// The side effects so far, drained.
    pub fn take_ops(&self) -> Vec<String> {
        std::mem::take(&mut *self.ops.lock().unwrap())
    }

    /// The names of the running containers.
    pub fn running(&self) -> Vec<String> {
        use zefir_domain::ports::ContainerState;
        self.runtime
            .state
            .lock()
            .unwrap()
            .containers
            .iter()
            .filter(|(_, c)| c.state == ContainerState::Running)
            .map(|(name, _)| name.clone())
            .collect()
    }
}

/// A remote node: the real agent session, executor and `agent.db` over the
/// runtime doubles.
pub struct RemoteNode {
    pub id: NodeId,
    pub fakes: Fakes,
    pub outbox: Arc<SqliteOutboxRepository>,
    pub applied: Arc<SqliteAppliedCommandRepository>,
    pub desired: Arc<SqliteDesiredStateRepository>,
    /// The node's `agent.db`.
    pub db: SqlitePool,
    pub session: Arc<Session>,
    shutdown: CancellationToken,
    _dir: TempDir,
}

impl RemoteNode {
    /// Starts the agent of `node`, dialing over `network`.
    pub async fn start(node: NodeId, network: &Arc<Network>) -> Self {
        Self::start_with_dial(
            node,
            Arc::new(NetworkDial {
                network: Arc::clone(network),
                node,
            }),
        )
        .await
    }

    /// Starts the agent of `node`, dialing with `dial`.
    pub async fn start_with_dial(node: NodeId, dial: Arc<dyn Dial>) -> Self {
        let dir = TempDir::new().unwrap();
        let db = sqlite::open(&dir.path().join("agent.db"), Schema::Agent, 1)
            .await
            .unwrap();
        let fakes = Fakes::new();
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(2_000)));
        let node_key = Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap()));
        let desired = Arc::new(SqliteDesiredStateRepository::new(
            db.clone(),
            node_key.clone(),
            clock.clone(),
        ));
        let applied = Arc::new(SqliteAppliedCommandRepository::new(db.clone()));
        let outbox = Arc::new(SqliteOutboxRepository::new(
            db.clone(),
            OutboxBound::default(),
        ));
        let releases = Arc::new(SqliteReleaseRepository::new(db.clone()));
        let link = StreamLink::new(outbox.clone(), clock.clone());
        let deployments = Arc::new(OutboxDeploymentRepository::new(
            Arc::new(SqliteDeploymentRepository::new(db.clone())),
            releases.clone(),
            link.outbox(),
            clock.clone(),
        ));
        let manager = ServiceManager::new(
            fakes.runtime.clone(),
            fakes.gated_proxy(),
            Arc::new(SqliteInstanceRepository::new(db.clone())),
            ResourceNaming::default(),
        );
        let deployer = Deployer::new(
            manager.clone(),
            DeployPorts {
                prober: fakes.gated_prober(),
                cipher: node_key,
                releases: releases.clone(),
                deployments: deployments.clone(),
                clock: clock.clone(),
            },
            deploy_options(),
        );
        let ops = NodeOps::new(deployer, manager);
        let executor = Arc::new(CommandExecutor::new(
            ops.clone(),
            ExecutorPorts {
                desired: desired.clone(),
                applied: applied.clone(),
                deployments,
                releases,
                clock: clock.clone(),
            },
        ));
        let session = Arc::new(Session::new(
            dial,
            link,
            SessionPorts {
                ops,
                executor,
                desired: desired.clone(),
                clock,
            },
            SessionConfig {
                agent_version: "1.2.3".to_owned(),
                capabilities: vec![zefir_domain::PATH_ROUTING_CAPABILITY.to_owned()],
                heartbeat_interval: Duration::from_millis(50),
                reconnect_initial: Duration::from_millis(1),
                reconnect_max: Duration::from_millis(5),
                outbox_batch: 16,
                log_buffer_bytes: MAX_LOG_CHUNK_BYTES,
                prune_interval: Duration::from_secs(3_600),
            },
        ));
        let shutdown = CancellationToken::new();
        tokio::spawn({
            let session = Arc::clone(&session);
            let shutdown = shutdown.clone();
            async move { session.run(shutdown).await }
        });
        Self {
            id: node,
            fakes,
            outbox,
            applied,
            desired,
            db,
            session,
            shutdown,
            _dir: dir,
        }
    }

    /// Stops the agent (its session ends).
    pub fn stop(&self) {
        self.shutdown.cancel();
    }

    /// How many outbox entries wait for an acknowledgement.
    pub async fn unacknowledged(&self) -> usize {
        use zefir_domain::ports::OutboxRepository as _;
        self.outbox
            .pending(OutboxSeq::ZERO, 1_000)
            .await
            .unwrap()
            .len()
    }
}

impl Drop for RemoteNode {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// A Control Plane with one connected remote node.
pub struct Fleet {
    pub network: Arc<Network>,
    pub cp: Cp,
    pub node: Node,
    pub remote: RemoteNode,
    _dir: TempDir,
}

impl Fleet {
    /// Starts a Control Plane and one node, and waits until it is connected.
    pub async fn start() -> Self {
        Self::start_with(fleet_config(), None).await
    }

    /// [`Self::start`] with `config` and a desired-state source.
    pub async fn start_with(config: FleetConfig, desired: Option<Arc<dyn DesiredSource>>) -> Self {
        let dir = TempDir::new().unwrap();
        let network = Arc::new(Network::default());
        let mut db = CpDb::open(&dir).await;
        let node = db.node("edge-1").await;
        db.deploy_node = Some(node.id);
        let cp = Cp::start(&db, &network, config, desired);
        let remote = RemoteNode::start(node.id, &network).await;
        let fleet = Self {
            network,
            cp,
            node,
            remote,
            _dir: dir,
        };
        fleet.connected().await;
        fleet
    }

    /// Waits until the node holds a session.
    pub async fn connected(&self) {
        eventually("the node to connect", || async {
            self.cp.fleet.is_connected(self.node.id)
        })
        .await;
    }

    /// The node's [`RemoteAgent`](zefir_control::fleet::RemoteAgent).
    pub fn agent(&self) -> zefir_control::fleet::RemoteAgent {
        self.cp.fleet.agent(self.node.id, self.node.name.clone())
    }

    /// Restarts the Control Plane on the same `cp.db`.
    pub fn restart_cp(&mut self) {
        let next = Cp::start(&self.cp.db, &self.network, fleet_config(), None);
        let previous = std::mem::replace(&mut self.cp, next);
        previous.stop();
    }
}

// --- The contract subjects ---------------------------------------------------

/// A [`NodeAgent`] under test, its node's doubles and the Control Plane's
/// database.
pub struct Subject {
    pub agent: Arc<dyn NodeAgent>,
    pub fakes: Fakes,
    pub db: CpDb,
    _keep: Box<dyn std::any::Any + Send>,
}

/// The embedded agent: the deployer writes `cp.db` directly.
pub async fn in_process() -> Subject {
    let dir = TempDir::new().unwrap();
    let db = CpDb::open(&dir).await;
    let fakes = Fakes::new();
    let instances = sqlite::open(&dir.path().join("agent.db"), Schema::Agent, 1)
        .await
        .unwrap();
    let manager = ServiceManager::new(
        fakes.runtime.clone(),
        fakes.gated_proxy(),
        Arc::new(SqliteInstanceRepository::new(instances)),
        ResourceNaming::default(),
    );
    let deployer = Deployer::new(
        manager.clone(),
        DeployPorts {
            prober: fakes.gated_prober(),
            cipher: db.cipher.clone(),
            releases: db.releases.clone(),
            deployments: db.deployments.clone(),
            clock: Arc::new(ManualClock::new(Timestamp::from_millis(2_000))),
        },
        deploy_options(),
    );
    Subject {
        agent: Arc::new(InProcessAgent::new(NodeOps::new(deployer, manager))),
        fakes,
        db,
        _keep: Box::new(dir),
    }
}

/// A remote agent over a session with the real agent.
pub async fn remote() -> Subject {
    let mut fleet = Fleet::start().await;
    let fakes = std::mem::replace(&mut fleet.remote.fakes, Fakes::new());
    Subject {
        agent: Arc::new(fleet.agent()),
        fakes,
        db: fleet.cp.db.clone(),
        _keep: Box::new(fleet),
    }
}

// --- A scripted agent ------------------------------------------------------------

/// A raw `Connect` stream driven by the test instead of the agent session.
pub struct ScriptedAgent {
    pub outbound: mpsc::UnboundedSender<proto::AgentMessage>,
    pub inbound: Streaming<proto::ControlMessage>,
}

impl ScriptedAgent {
    /// Connects as `node`, says `Hello` with `version` and returns the stream,
    /// or the status the Control Plane refused it with.
    pub async fn connect(
        network: &Arc<Network>,
        node: NodeId,
        version: &str,
    ) -> Result<Self, Status> {
        Self::connect_with(network, node, version, &[]).await
    }

    /// [`Self::connect`] advertising `capabilities` in `Hello`.
    pub async fn connect_with(
        network: &Arc<Network>,
        node: NodeId,
        version: &str,
        capabilities: &[&str],
    ) -> Result<Self, Status> {
        let channel = network.channel(node).await.unwrap();
        let (outbound, queue) = mpsc::unbounded_channel();
        outbound
            .send(
                AgentMessage::Hello(Hello {
                    agent_version: version.to_owned(),
                    desired_revisions: Vec::new(),
                    outbox_head: OutboxSeq::ZERO,
                    capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
                })
                .into_proto(),
            )
            .unwrap();
        let stream = futures_util::stream::unfold(queue, |mut queue| async move {
            queue.recv().await.map(|message| (message, queue))
        });
        let inbound = AgentServiceClient::new(channel)
            .connect(stream)
            .await?
            .into_inner();
        Ok(Self { outbound, inbound })
    }

    /// The next message of the Control Plane.
    pub async fn recv(&mut self) -> zefir_agent::wire::ControlMessage {
        let message = tokio::time::timeout(WAIT, self.inbound.message())
            .await
            .expect("timed out waiting for the control plane")
            .expect("stream failed")
            .expect("the control plane closed the stream");
        zefir_agent::wire::ControlMessage::try_from(message).unwrap()
    }

    /// Sends a message.
    pub fn send(&self, message: AgentMessage) {
        self.outbound.send(message.into_proto()).unwrap();
    }
}
