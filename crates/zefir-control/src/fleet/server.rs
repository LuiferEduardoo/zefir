//! [`FleetServer`]: the tonic `AgentService` the Control Plane exposes to remote
//! agents.

use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::Stream;
use thiserror::Error;
use tokio::sync::mpsc;
use tonic::{Request, Response, Status, Streaming};
use tracing::{debug, info, warn};
use zefir_agent::monitor::{ControlLink, Heartbeat};
use zefir_agent::wire::proto::agent_service_server::AgentService;
use zefir_agent::wire::{AgentMessage, ControlMessage, Hello, Welcome, proto};
use zefir_domain::ports::{Clock, NodeRepository, RepositoryError, SecretCipher};
use zefir_domain::{
    DesiredSnapshot, EnrollClaim, NodeId, NodeName, NodeRecord, NodeTag, OutboxPayload,
};
use zeroize::Zeroizing;

use super::AgentSession;
use super::link::{NodeLink, Sessions};
use super::{
    Authenticate, DesiredSource, Enrollment, EnrollmentRequest, FleetConfig, ProgressSink,
    RemoteAgent, major,
};
use crate::backups::BackupSink;
use zefir_domain::update::Version;

/// What a [`FleetServer`] needs.
#[derive(Clone)]
pub struct FleetPorts {
    /// Identifies the node behind each stream.
    pub authenticator: Arc<dyn Authenticate>,
    /// Node records and liveness (`nodes`).
    pub nodes: Arc<dyn NodeRepository>,
    /// Receives heartbeats, metrics and monitor events (the
    /// [`MonitoringHub`](crate::monitoring::MonitoringHub)).
    pub monitoring: Arc<dyn ControlLink>,
    /// Records deployment snapshots.
    pub progress: ProgressSink,
    /// Records backup jobs; `None` drops their reports.
    pub backups: Option<BackupSink>,
    /// The desired state sent after each `Welcome`; `None` sends none.
    pub desired: Option<Arc<dyn DesiredSource>>,
    /// Opens sealed secrets for the [`RemoteAgent`]s.
    pub cipher: Arc<dyn SecretCipher>,
    /// Liveness timestamps and command deadlines.
    pub clock: Arc<dyn Clock>,
}

/// The response stream of `Connect`.
type ControlStream = Pin<Box<dyn Stream<Item = Result<proto::ControlMessage, Status>> + Send>>;

/// Serves `AgentService` to remote agents and hands out the [`RemoteAgent`]s
/// that reach them (see the [module docs](super)).
///
/// Mount it with `AgentServiceServer::from_arc` and keep the `Arc` to create
/// agents. `Enroll` and `RenewCertificate` answer `UNIMPLEMENTED` unless an
/// [`Enrollment`] is attached ([`Self::with_enrollment`]). `Enroll` needs no
/// client certificate; `RenewCertificate` and `Connect` are authenticated by
/// one.
pub struct FleetServer {
    ports: FleetPorts,
    config: FleetConfig,
    sessions: Arc<Sessions>,
    enrollment: Option<Arc<dyn Enrollment>>,
}

impl std::fmt::Debug for FleetServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetServer")
            .field("config", &self.config)
            .field("sessions", &self.sessions.all().len())
            .finish_non_exhaustive()
    }
}

impl FleetServer {
    /// A server with no session yet.
    #[must_use]
    pub fn new(ports: FleetPorts, config: FleetConfig) -> Self {
        Self {
            ports,
            config,
            sessions: Arc::new(Sessions::default()),
            enrollment: None,
        }
    }

    /// Serves `Enroll` and `RenewCertificate` with `enrollment`.
    #[must_use]
    pub fn with_enrollment(mut self, enrollment: Arc<dyn Enrollment>) -> Self {
        self.enrollment = Some(enrollment);
        self
    }

    /// Sends the desired state of `desired` after each `Welcome` (replaces
    /// [`FleetPorts::desired`]).
    #[must_use]
    pub fn with_desired(mut self, desired: Arc<dyn DesiredSource>) -> Self {
        self.ports.desired = Some(desired);
        self
    }

    /// Sends `snapshot` to `node` now, if it holds a session (an offline node
    /// gets a fresh one after its next `Welcome`). Returns whether it was
    /// queued on a session.
    #[must_use = "whether the snapshot was queued on a session"]
    pub fn push_desired(&self, node: NodeId, snapshot: DesiredSnapshot) -> bool {
        self.sessions
            .get(node)
            .is_some_and(|link| link.send(ControlMessage::DesiredSnapshot(snapshot)))
    }

    fn enrollment(&self) -> Result<&Arc<dyn Enrollment>, Status> {
        self.enrollment
            .as_ref()
            .ok_or_else(|| Status::unimplemented("enrollment is not enabled on this control plane"))
    }

    /// Refuses an agent of another major version than the Control Plane's.
    fn check_version(&self, agent_version: &str) -> Result<(), Status> {
        let ours = major(&self.config.version);
        if ours.is_none() || major(agent_version) != ours {
            return Err(Status::failed_precondition(format!(
                "agent version {agent_version} is incompatible with control plane version {}",
                self.config.version
            )));
        }
        Ok(())
    }

    /// The agent of `node` (whose name appears in errors). It works whenever
    /// the node holds a session.
    #[must_use]
    pub fn agent(&self, node: NodeId, name: NodeName) -> RemoteAgent {
        RemoteAgent::new(
            node,
            name,
            Arc::clone(&self.sessions),
            Arc::clone(&self.ports.cipher),
            Arc::clone(&self.ports.clock),
            self.config.clone(),
        )
    }

    /// What the agent of `node` said in the `Hello` of its open session, if
    /// it holds one.
    #[must_use]
    pub fn session(&self, node: NodeId) -> Option<AgentSession> {
        self.sessions.get(node).map(|link| link.agent().clone())
    }

    /// Whether `node` holds a session right now.
    #[must_use]
    pub fn is_connected(&self, node: NodeId) -> bool {
        self.sessions.get(node).is_some()
    }

    /// Closes the session of `node`, if any (revocation; the agent reconnects
    /// unless it is refused). Returns whether one was open.
    #[must_use = "whether a session was open"]
    pub fn disconnect(&self, node: NodeId) -> bool {
        self.sessions.get(node).is_some_and(|link| {
            link.close();
            true
        })
    }

    /// Closes every session (server shutdown).
    pub fn shutdown(&self) {
        for link in self.sessions.all() {
            link.close();
        }
    }

    /// Authenticates the stream's node and checks it may connect: known, not
    /// revoked and not the local node.
    async fn admit(&self, extensions: &tonic::Extensions) -> Result<NodeRecord, Status> {
        let id = self.ports.authenticator.authenticate(extensions).await?;
        let record = self
            .ports
            .nodes
            .get(id)
            .await
            .map_err(|err| internal(&err))?
            .ok_or_else(|| Status::permission_denied("unknown node"))?;
        if record.status.is_revoked() {
            return Err(Status::permission_denied("node revoked"));
        }
        if record.local {
            // Its agent is embedded in the Control Plane: a stream claiming to
            // be it is an impostor or a misconfiguration.
            return Err(Status::permission_denied(
                "the local node does not connect over gRPC",
            ));
        }
        Ok(record)
    }

    /// Reads `Hello` and checks the agent's version.
    async fn hello(&self, inbound: &mut Streaming<proto::AgentMessage>) -> Result<Hello, Status> {
        let first = tokio::time::timeout(self.config.hello_timeout, inbound.message())
            .await
            .map_err(|_| Status::deadline_exceeded("no `Hello` in time"))??
            .ok_or_else(|| Status::cancelled("the agent closed the stream before `Hello`"))?;
        let hello = match AgentMessage::try_from(first) {
            Ok(AgentMessage::Hello(hello)) => hello,
            Ok(_) => {
                return Err(Status::invalid_argument(
                    "the first message must be `Hello`",
                ));
            }
            Err(err) => return Err(Status::invalid_argument(err.to_string())),
        };
        self.check_version(&hello.agent_version)?;
        Ok(hello)
    }

    /// Serves an admitted stream until it ends, then marks the node offline
    /// (unless a newer session replaced it).
    async fn serve(
        ports: FleetPorts,
        config: FleetConfig,
        sessions: Arc<Sessions>,
        link: Arc<NodeLink>,
        mut inbound: Streaming<proto::AgentMessage>,
    ) {
        let session = Session {
            ports: &ports,
            link: &link,
        };
        let ended = loop {
            let next = tokio::select! {
                () = link.closed().cancelled() => break Ok(()),
                next = tokio::time::timeout(config.idle_timeout, inbound.message()) => next,
            };
            let message = match next {
                Err(_) => break Err(SessionEnd::Idle),
                Ok(Err(status)) => break Err(SessionEnd::Stream(Box::new(status))),
                Ok(Ok(None)) => break Ok(()),
                Ok(Ok(Some(message))) => message,
            };
            if let Err(end) = session.handle(message).await {
                break Err(end);
            }
        };
        link.close();
        match &ended {
            Ok(()) => info!(node = %link.name(), "agent session ended"),
            Err(err) => warn!(node = %link.name(), error = %err, "agent session ended"),
        }
        let _liveness = sessions.liveness().await;
        if sessions.unregister(&link)
            && let Err(err) = ports.nodes.record_disconnected(link.node()).await
        {
            warn!(node = %link.name(), error = %err, "cannot record that the node went offline");
        }
    }
}

/// Why a session was closed by the Control Plane or its transport.
#[derive(Debug, Error)]
enum SessionEnd {
    #[error("no message within the idle timeout")]
    Idle,
    #[error("stream failed: {0}")]
    Stream(Box<Status>),
    #[error("cannot record a deployment snapshot: {0}")]
    Storage(RepositoryError),
    #[error("the node was revoked")]
    Revoked,
}

/// One admitted session being served.
struct Session<'a> {
    ports: &'a FleetPorts,
    link: &'a NodeLink,
}

impl Session<'_> {
    async fn handle(&self, message: proto::AgentMessage) -> Result<(), SessionEnd> {
        let message = match AgentMessage::try_from(message) {
            Ok(message) => message,
            Err(err) => {
                warn!(node = %self.link.name(), error = %err, "ignoring an invalid message from an agent");
                return Ok(());
            }
        };
        match message {
            AgentMessage::Hello(_) => {
                debug!(node = %self.link.name(), "ignoring a repeated `Hello`");
            }
            AgentMessage::Heartbeat { .. } => self.heartbeat().await?,
            AgentMessage::Metrics(metrics) => {
                self.ports
                    .monitoring
                    .metrics(metrics.into_snapshot(self.link.name().clone()))
                    .await;
            }
            AgentMessage::Outbox(entry) => {
                let seq = entry.seq;
                match entry.payload {
                    OutboxPayload::Monitor(event) => {
                        self.ports.monitoring.event(self.link.name(), event).await;
                    }
                    OutboxPayload::Deployment(snapshot) => {
                        self.ports
                            .progress
                            .apply(self.link.node(), self.link.name(), snapshot)
                            .await
                            .map_err(SessionEnd::Storage)?;
                    }
                    OutboxPayload::BackupJob(job) => {
                        if let Some(backups) = &self.ports.backups {
                            backups
                                .apply(Some(self.link.node()), self.link.name(), &job)
                                .await
                                .map_err(SessionEnd::Storage)?;
                        }
                    }
                }
                self.link.send(ControlMessage::Ack { up_to: seq });
            }
            AgentMessage::Reply(reply) => self.link.resolve(reply),
            AgentMessage::LogChunk(chunk) => self.link.log_chunk(chunk),
            AgentMessage::LogEnd(end) => self.link.log_end(end),
        }
        Ok(())
    }

    /// Liveness, on the Control Plane clock (the agent's may be skewed). Ends
    /// the session of a node revoked since it connected (for example from the
    /// command line of another process).
    async fn heartbeat(&self) -> Result<(), SessionEnd> {
        let now = self.ports.clock.now();
        match self.ports.nodes.record_seen(self.link.node(), now).await {
            Ok(status) if status.is_revoked() => return Err(SessionEnd::Revoked),
            Ok(_) => {}
            Err(err) => {
                warn!(node = %self.link.name(), error = %err, "cannot record a heartbeat");
            }
        }
        self.ports
            .monitoring
            .heartbeat(Heartbeat {
                node: self.link.name().clone(),
                at: now,
            })
            .await;
        Ok(())
    }
}

/// The name and tags an `Enroll` request asks for (an empty name lets the
/// token decide).
fn claim(name: &str, tags: &[String]) -> Result<EnrollClaim, Status> {
    let invalid = |err: zefir_domain::ValidationError| Status::invalid_argument(err.to_string());
    let node_name = match name.trim() {
        "" => None,
        name => Some(NodeName::new(name).map_err(invalid)?),
    };
    let tags = tags
        .iter()
        .map(|tag| NodeTag::new(tag.as_str()).map_err(invalid))
        .collect::<Result<_, _>>()?;
    Ok(EnrollClaim { node_name, tags })
}

fn internal(err: &RepositoryError) -> Status {
    warn!(error = %err, "cannot admit an agent session");
    Status::internal("cannot read the node")
}

#[async_trait]
impl AgentService for FleetServer {
    async fn enroll(
        &self,
        request: Request<proto::EnrollRequest>,
    ) -> Result<Response<proto::EnrollResponse>, Status> {
        let enrollment = self.enrollment()?;
        let peer = self.ports.authenticator.peer(request.extensions());
        let mut request = request.into_inner();
        // Moved, not copied: the token's only buffer is zeroed on drop.
        let token = Zeroizing::new(std::mem::take(&mut request.token));
        self.check_version(&request.agent_version)?;
        let claim = claim(&request.name, &request.tags)?;
        let enrolled = enrollment
            .enroll(EnrollmentRequest {
                token,
                claim,
                csr_pem: request.csr_pem,
                agent_version: request.agent_version,
                peer,
            })
            .await?;
        Ok(Response::new(proto::EnrollResponse {
            node_id: enrolled.node.id.to_string(),
            node_name: enrolled.node.name.as_str().to_owned(),
            certificate_pem: enrolled.certificate.pem,
            ca_certificate_pem: enrolled.ca_certificate_pem,
            not_after: enrolled.certificate.validity.not_after.as_millis(),
        }))
    }

    async fn renew_certificate(
        &self,
        request: Request<proto::RenewRequest>,
    ) -> Result<Response<proto::RenewResponse>, Status> {
        let enrollment = self.enrollment()?;
        let peer = self.ports.authenticator.peer(request.extensions());
        let record = self.admit(request.extensions()).await?;
        let issued = enrollment
            .renew(&record, &request.into_inner().csr_pem, peer)
            .await?;
        Ok(Response::new(proto::RenewResponse {
            not_after: issued.validity.not_after.as_millis(),
            certificate_pem: issued.pem,
        }))
    }

    type ConnectStream = ControlStream;

    async fn connect(
        &self,
        request: Request<Streaming<proto::AgentMessage>>,
    ) -> Result<Response<ControlStream>, Status> {
        let record = self.admit(request.extensions()).await?;
        let mut inbound = request.into_inner();
        let hello = self.hello(&mut inbound).await?;
        let node = record.node;
        if let Err(err) = self
            .ports
            .nodes
            .record_version(node.id, &hello.agent_version)
            .await
        {
            warn!(node = %node.name, error = %err, "cannot record the agent version");
        }

        let now = self.ports.clock.now();
        let (outbound, queue) = mpsc::unbounded_channel();
        let link = Arc::new(NodeLink::new(
            node.id,
            node.name.clone(),
            AgentSession {
                version: hello.agent_version.clone(),
                capabilities: hello.capabilities.clone(),
            },
            outbound,
        ));
        // `Welcome` (and the desired state) go first: nothing else can reach
        // the link before it is registered below.
        link.send(ControlMessage::Welcome(Welcome {
            node_id: node.id,
            server_time: now,
            control_version: Version::parse(&self.config.version).ok(),
        }));
        if let Some(desired) = &self.ports.desired {
            match desired.snapshot(node.id).await {
                Ok(Some(snapshot)) => {
                    let paths = snapshot
                        .services
                        .iter()
                        .flat_map(|service| &service.spec.domains)
                        .filter(|domain| domain.path.is_some())
                        .count();
                    if paths > 0 && !link.agent().can_route_paths() {
                        warn!(node = %node.name, paths, "the agent is too old to serve domains with a path: they are not served there until it is updated");
                    }
                    link.send(ControlMessage::DesiredSnapshot(snapshot));
                }
                Ok(None) => {}
                Err(err) => {
                    warn!(node = %node.name, error = %err, "cannot build the desired state");
                }
            }
        }
        {
            let _liveness = self.sessions.liveness().await;
            let status = self
                .ports
                .nodes
                .record_seen(node.id, now)
                .await
                .map_err(|err| internal(&err))?;
            if status.is_revoked() {
                return Err(Status::permission_denied("node revoked"));
            }
            if let Some(replaced) = self.sessions.register(Arc::clone(&link)) {
                info!(node = %node.name, "a new session replaces the open one");
                replaced.close();
            }
        }
        info!(
            node = %node.name,
            agent_version = %hello.agent_version,
            outbox_head = hello.outbox_head.get(),
            "agent connected"
        );
        self.ports
            .monitoring
            .heartbeat(Heartbeat {
                node: node.name.clone(),
                at: now,
            })
            .await;

        tokio::spawn(Self::serve(
            self.ports.clone(),
            self.config.clone(),
            Arc::clone(&self.sessions),
            Arc::clone(&link),
            inbound,
        ));

        let closed = link.closed().clone();
        let stream =
            futures_util::stream::unfold((queue, closed), |(mut queue, closed)| async move {
                let message = tokio::select! {
                    biased;
                    () = closed.cancelled() => None,
                    message = queue.recv() => message,
                };
                message.map(|message| (Ok(message), (queue, closed)))
            });
        Ok(Response::new(Box::pin(stream)))
    }
}
