//! Tests of the session against a scripted fake Control Plane: a real tonic
//! server and client over `tokio::io::duplex` (no network), the in-memory node
//! of the `remote` tests and a [`ManualClock`](zefir_domain::ports::ManualClock).
//!
//! Intervals are milliseconds and every wait is on a message or a condition,
//! bounded by [`WAIT`] so a regression fails instead of hanging.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::Stream;
use hyper_util::rt::TokioIo;
use tempfile::TempDir;
use tokio::io::DuplexStream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tonic::transport::{Channel, Endpoint, Server, Uri};
use tonic::{Request, Response, Status, Streaming};
use zefir_adapters::sqlite::{self, Schema};
use zefir_domain::monitor::{MonitorEvent, ServiceRef};
use zefir_domain::ports::{
    AppliedCommandRepository as _, Clock as _, DesiredStateRepository as _, LogLine, LogOptions,
    LogStream, OutboxRepository as _,
};
use zefir_domain::{
    AppliedCommand, CommandId, DeploymentStatus, DesiredSnapshot, NodeId, NodeName, OutboxPayload,
    OutboxSeq, Timestamp,
};

use super::logs::{LogMux, OpenError};
use super::{
    Dial, MAX_LOG_CHUNK_BYTES, MAX_LOG_STREAMS, Session, SessionConfig, SessionError, SessionPorts,
    SessionStatus, Writer, jittered,
};
use crate::monitor::ControlLink as _;
use crate::remote::tests::{Node, deploy_command, node_on, plain, project};
use crate::wire::proto::agent_service_server::{AgentService, AgentServiceServer};
use crate::wire::{
    AgentMessage, ControlMessage, FromProto as _, Hello, IntoProto as _, LogChunk, LogEnd,
    NodeMetrics, OpenLogs, Query, QueryKind, ReplyResult, RequestId, Welcome, proto,
};
use crate::{AgentError, monitor::MetricsSnapshot};

/// The longest any single wait may take before the test fails.
const WAIT: Duration = Duration::from_secs(10);

// --- The scripted Control Plane ----------------------------------------------

/// One `Connect` stream, as the fake Control Plane sees it.
struct CpSession {
    inbound: Streaming<proto::AgentMessage>,
    outbound: mpsc::UnboundedSender<Result<proto::ControlMessage, Status>>,
}

impl CpSession {
    /// The next message from the agent.
    async fn recv(&mut self) -> AgentMessage {
        let message = tokio::time::timeout(WAIT, self.inbound.message())
            .await
            .expect("timed out waiting for the agent")
            .expect("stream failed")
            .expect("the agent closed the stream");
        AgentMessage::from_proto(message).unwrap()
    }

    /// The next message that is not a heartbeat or metrics.
    async fn recv_durable(&mut self) -> AgentMessage {
        loop {
            match self.recv().await {
                AgentMessage::Heartbeat { .. } | AgentMessage::Metrics(_) => {}
                other => return other,
            }
        }
    }

    /// The next reply, skipping everything else.
    async fn reply(&mut self) -> crate::wire::Reply {
        loop {
            if let AgentMessage::Reply(reply) = self.recv().await {
                return reply;
            }
        }
    }

    /// The next outbox entry, skipping everything else.
    async fn outbox(&mut self) -> zefir_domain::OutboxEntry {
        loop {
            if let AgentMessage::Outbox(entry) = self.recv().await {
                return entry;
            }
        }
    }

    fn send(&self, message: ControlMessage) {
        self.outbound.send(Ok(message.into_proto())).unwrap();
    }

    /// Reads `Hello`, answers `Welcome` and returns the `Hello`.
    async fn welcome(&mut self, node_id: NodeId) -> Hello {
        let AgentMessage::Hello(hello) = self.recv().await else {
            panic!("the first message must be `Hello`");
        };
        self.send(ControlMessage::Welcome(Welcome {
            node_id,
            server_time: Timestamp::from_millis(42),
            control_version: None,
        }));
        hello
    }

    /// Sends a query and waits for its reply: every message sent before it has
    /// been handled by then (the agent dispatches in order).
    async fn round_trip(&mut self) -> ReplyResult {
        let request_id = RequestId::generate();
        self.send(ControlMessage::Query(Query {
            request_id,
            kind: QueryKind::Shedding,
        }));
        let reply = self.reply().await;
        assert_eq!(reply.request_id, request_id);
        reply.result
    }
}

/// Hands every `Connect` stream to the test.
struct FakeCp {
    sessions: mpsc::UnboundedSender<CpSession>,
}

type ControlStream = Pin<Box<dyn Stream<Item = Result<proto::ControlMessage, Status>> + Send>>;

#[async_trait]
impl AgentService for FakeCp {
    async fn enroll(
        &self,
        _request: Request<proto::EnrollRequest>,
    ) -> Result<Response<proto::EnrollResponse>, Status> {
        Err(Status::unimplemented("enroll"))
    }

    async fn renew_certificate(
        &self,
        _request: Request<proto::RenewRequest>,
    ) -> Result<Response<proto::RenewResponse>, Status> {
        Err(Status::unimplemented("renew"))
    }

    type ConnectStream = ControlStream;

    async fn connect(
        &self,
        request: Request<Streaming<proto::AgentMessage>>,
    ) -> Result<Response<ControlStream>, Status> {
        let (outbound, queue) = mpsc::unbounded_channel();
        self.sessions
            .send(CpSession {
                inbound: request.into_inner(),
                outbound,
            })
            .map_err(|_| Status::unavailable("test over"))?;
        let stream = futures_util::stream::unfold(queue, |mut queue| async move {
            queue.recv().await.map(|message| (message, queue))
        });
        Ok(Response::new(Box::pin(stream)))
    }
}

/// Dials the fake Control Plane over an in-memory duplex; the first `fail`
/// dials are refused.
struct DuplexDial {
    connections: mpsc::UnboundedSender<DuplexStream>,
    fail: AtomicUsize,
    dials: AtomicUsize,
}

#[async_trait]
impl Dial for DuplexDial {
    async fn dial(&self) -> Result<Channel, SessionError> {
        self.dials.fetch_add(1, Ordering::SeqCst);
        // Dials are sequential: a plain load-then-store is enough here.
        let fail = self.fail.load(Ordering::SeqCst);
        if fail > 0 {
            self.fail.store(fail - 1, Ordering::SeqCst);
            return Err(SessionError::Dial("connection refused".to_owned()));
        }
        let connections = self.connections.clone();
        Endpoint::from_static("http://control-plane.test")
            .connect_with_connector(tower::service_fn(move |_: Uri| {
                let connections = connections.clone();
                async move {
                    let (client, server) = tokio::io::duplex(64 * 1024);
                    connections
                        .send(server)
                        .map_err(|_| io::Error::other("control plane is down"))?;
                    Ok::<_, io::Error>(TokioIo::new(client))
                }
            }))
            .await
            .map_err(|err| SessionError::Dial(err.to_string()))
    }
}

/// A node, its running session and the fake Control Plane it dials.
struct Harness {
    node: Node,
    session: Arc<Session>,
    dial: Arc<DuplexDial>,
    sessions: mpsc::UnboundedReceiver<CpSession>,
    shutdown: CancellationToken,
    run: Option<tokio::task::JoinHandle<()>>,
    node_id: NodeId,
    _dir: TempDir,
}

impl Harness {
    /// The next `Connect` stream.
    async fn accept(&mut self) -> CpSession {
        tokio::time::timeout(WAIT, self.sessions.recv())
            .await
            .expect("timed out waiting for the agent to connect")
            .expect("the control plane stopped")
    }

    /// Accepts the next stream and welcomes it.
    async fn connected(&mut self) -> (CpSession, Hello) {
        let mut cp = self.accept().await;
        let hello = cp.welcome(self.node_id).await;
        (cp, hello)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

fn config() -> SessionConfig {
    SessionConfig {
        agent_version: "1.2.3".to_owned(),
        capabilities: vec!["self-update".to_owned()],
        heartbeat_interval: Duration::from_secs(3_600),
        reconnect_initial: Duration::from_millis(1),
        reconnect_max: Duration::from_millis(5),
        outbox_batch: 2,
        log_buffer_bytes: MAX_LOG_CHUNK_BYTES,
        prune_interval: Duration::from_secs(3_600),
    }
}

/// Starts the fake Control Plane and a session of `node`; the first
/// `fail_dials` dials are refused.
fn harness_with(config: SessionConfig, fail_dials: usize, (node, dir): (Node, TempDir)) -> Harness {
    let (connections, incoming) = mpsc::unbounded_channel::<DuplexStream>();
    let (sessions_tx, sessions) = mpsc::unbounded_channel();
    let incoming = futures_util::stream::unfold(incoming, |mut incoming| async move {
        incoming
            .recv()
            .await
            .map(|io| (Ok::<_, io::Error>(io), incoming))
    });
    tokio::spawn(
        Server::builder()
            .add_service(AgentServiceServer::new(FakeCp {
                sessions: sessions_tx,
            }))
            .serve_with_incoming(incoming),
    );

    let dial = Arc::new(DuplexDial {
        connections,
        fail: AtomicUsize::new(fail_dials),
        dials: AtomicUsize::new(0),
    });
    let session = Arc::new(Session::new(
        dial.clone(),
        node.link.clone(),
        SessionPorts {
            ops: node.ops.clone(),
            executor: Arc::new(node.restarted_executor()),
            desired: node.desired.clone(),
            clock: node.clock.clone(),
        },
        config,
    ));
    let shutdown = CancellationToken::new();
    let running = Arc::clone(&session);
    let token = shutdown.clone();
    let run = tokio::spawn(async move { running.run(token).await });
    Harness {
        node,
        session,
        dial,
        sessions,
        shutdown,
        run: Some(run),
        node_id: NodeId::generate(),
        _dir: dir,
    }
}

/// A node on a file `agent.db` in a temporary directory.
///
/// Not an in-memory database: a session that ends cancels its pending queries,
/// and sqlx discards a connection whose query was cancelled; the only
/// connection of an in-memory pool is the whole database. One connection keeps
/// the database accesses of a test in a deterministic order.
async fn node() -> (Node, TempDir) {
    let dir = TempDir::new().unwrap();
    let db = sqlite::open(&dir.path().join("agent.db"), Schema::Agent, 1)
        .await
        .unwrap();
    (node_on(db), dir)
}

async fn harness() -> Harness {
    harness_with(config(), 0, node().await)
}

/// Waits until `condition` holds.
async fn eventually<F, Fut>(mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    tokio::time::timeout(WAIT, async {
        while !condition().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("condition never held");
}

fn edge() -> NodeName {
    NodeName::new("edge").unwrap()
}

fn event(at: i64) -> MonitorEvent {
    let definition = plain(&project("shop"), "api");
    MonitorEvent::CrashLoopRecovered {
        service: ServiceRef {
            id: definition.service.id,
            project: definition.project.name,
            name: definition.service.name,
        },
        at: Timestamp::from_millis(at),
    }
}

fn line(message: &str) -> LogLine {
    LogLine {
        stream: LogStream::Stdout,
        message: message.to_owned(),
        at: None,
    }
}

// --- Hello and Welcome ---------------------------------------------------------

#[tokio::test]
async fn hello_reports_the_version_desired_revisions_and_outbox_head() {
    let (n, dir) = node().await;
    let definition = plain(&project("shop"), "api");
    let id = definition.service.id;
    n.desired
        .apply(&DesiredSnapshot {
            services: vec![definition.into_desired(500)],
            complete: false,
        })
        .await
        .unwrap();
    n.link.event(&edge(), event(1)).await;
    n.link.event(&edge(), event(2)).await;
    let mut h = harness_with(config(), 0, (n, dir));
    let mut status = h.session.status();
    assert_eq!(*status.borrow(), SessionStatus::Disconnected);

    let (_cp, hello) = h.connected().await;

    assert_eq!(hello.agent_version, "1.2.3");
    assert_eq!(hello.desired_revisions, vec![(id, 500)]);
    assert_eq!(hello.outbox_head, OutboxSeq::new(2));
    let connected = SessionStatus::Connected { node_id: h.node_id };
    tokio::time::timeout(WAIT, status.wait_for(|s| *s == connected))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn nothing_but_hello_is_sent_before_welcome() {
    let mut h = harness().await;
    h.node.link.event(&edge(), event(1)).await;
    let mut cp = h.accept().await;

    assert!(matches!(cp.recv().await, AgentMessage::Hello(_)));
    // Without `Welcome`, the outbox stays unsent: the next message only comes
    // once the session is welcomed.
    let next = tokio::time::timeout(Duration::from_millis(50), cp.inbound.message()).await;
    assert!(next.is_err(), "nothing may follow `Hello` before `Welcome`");
    cp.send(ControlMessage::Welcome(Welcome {
        node_id: h.node_id,
        server_time: Timestamp::EPOCH,
        control_version: None,
    }));
    assert_eq!(cp.outbox().await.seq, OutboxSeq::new(1));
}

// --- Outbox --------------------------------------------------------------------

#[tokio::test]
async fn the_outbox_is_flushed_after_welcome_and_deleted_on_ack() {
    let (n, dir) = node().await;
    for at in 1..=3 {
        n.link.event(&edge(), event(at)).await;
    }
    let mut h = harness_with(config(), 0, (n, dir));
    let (mut cp, _) = h.connected().await;

    // Three entries in batches of two, in order.
    let mut seqs = Vec::new();
    for _ in 0..3 {
        let entry = cp.outbox().await;
        assert!(matches!(entry.payload, OutboxPayload::Monitor(_)));
        seqs.push(entry.seq.get());
    }
    assert_eq!(seqs, [1, 2, 3]);

    // A new entry follows as soon as it is written.
    h.node.link.event(&edge(), event(4)).await;
    assert_eq!(cp.outbox().await.seq, OutboxSeq::new(4));

    cp.send(ControlMessage::Ack {
        up_to: OutboxSeq::new(3),
    });
    cp.round_trip().await;
    let left = h.node.outbox.pending(OutboxSeq::ZERO, 10).await.unwrap();
    assert_eq!(
        left.iter().map(|e| e.seq.get()).collect::<Vec<_>>(),
        [4],
        "only acknowledged entries are deleted"
    );
    cp.send(ControlMessage::Ack {
        up_to: OutboxSeq::new(4),
    });
    cp.round_trip().await;
    assert_eq!(h.node.outbox.count().await.unwrap(), 0);
}

#[tokio::test]
async fn deployment_snapshots_reach_the_control_plane_through_the_outbox() {
    let mut h = harness().await;
    let (mut cp, _) = h.connected().await;
    let (deploy, deployment) = deploy_command(&plain(&project("shop"), "api"), "acme/api:1");
    cp.send(ControlMessage::Command(deploy));

    loop {
        let entry = cp.outbox().await;
        let OutboxPayload::Deployment(snapshot) = entry.payload else {
            continue;
        };
        assert_eq!(snapshot.deployment.id, deployment.id);
        if snapshot.deployment.status == DeploymentStatus::Succeeded {
            break;
        }
    }
}

// --- Commands, queries and desired state ---------------------------------------

#[tokio::test]
async fn commands_are_dispatched_and_answered_with_their_id() {
    let mut h = harness().await;
    let (mut cp, _) = h.connected().await;
    let (deploy, deployment) = deploy_command(&plain(&project("shop"), "api"), "acme/api:1");
    let id = deploy.id;
    cp.send(ControlMessage::Command(deploy));

    let reply = cp.reply().await;
    assert_eq!(reply.request_id, RequestId::from(id));
    let ReplyResult::Deployment(done) = reply.result else {
        panic!("expected a deployment, got {:?}", reply.result);
    };
    assert_eq!(done.id, deployment.id);
    assert_eq!(done.status, DeploymentStatus::Succeeded, "{done:?}");
    assert!(h.node.applied.get(id).await.unwrap().is_some());
}

#[tokio::test]
async fn a_replayed_command_is_executed_once_even_across_reconnects() {
    let mut h = harness().await;
    let (mut cp, _) = h.connected().await;
    let (deploy, _) = deploy_command(&plain(&project("shop"), "api"), "acme/api:1");
    cp.send(ControlMessage::Command(deploy.clone()));
    let first = cp.reply().await;
    let created = h.node.take_ops();
    assert!(created.iter().any(|op| op.starts_with("create ")));

    cp.send(ControlMessage::Command(deploy.clone()));
    let again = cp.reply().await;
    assert_eq!(format!("{again:?}"), format!("{first:?}"));

    drop(cp);
    let (mut cp, _) = h.connected().await;
    cp.send(ControlMessage::Command(deploy));
    let after_reconnect = cp.reply().await;
    assert_eq!(format!("{after_reconnect:?}"), format!("{first:?}"));
    assert_eq!(h.node.take_ops(), Vec::<String>::new(), "nothing ran again");
}

#[tokio::test]
async fn queries_are_answered_from_the_node() {
    let mut h = harness().await;
    let (mut cp, _) = h.connected().await;

    // This node runs without a shedder: the query fails, as a reply.
    match cp.round_trip().await {
        ReplyResult::Error(AgentError::Unavailable(message)) => {
            assert!(message.contains("shedding"), "{message}");
        }
        other => panic!("expected an error, got {other:?}"),
    }
}

#[tokio::test]
async fn desired_snapshots_are_applied() {
    let mut h = harness().await;
    let (mut cp, _) = h.connected().await;
    let definition = plain(&project("shop"), "api");
    let id = definition.service.id;
    cp.send(ControlMessage::DesiredSnapshot(DesiredSnapshot {
        services: vec![definition.into_desired(700)],
        complete: true,
    }));
    cp.round_trip().await;

    assert_eq!(h.node.desired.revisions().await.unwrap(), vec![(id, 700)]);
}

// --- Heartbeats and metrics ----------------------------------------------------

#[tokio::test]
async fn heartbeats_are_sent_periodically_with_the_node_clock() {
    let mut h = harness_with(
        SessionConfig {
            heartbeat_interval: Duration::from_millis(5),
            ..config()
        },
        0,
        node().await,
    );
    let (mut cp, _) = h.connected().await;

    for _ in 0..3 {
        let AgentMessage::Heartbeat { at } = cp.recv().await else {
            panic!("only heartbeats are due");
        };
        assert_eq!(at, h.node.clock.now());
    }
}

#[tokio::test]
async fn the_latest_metrics_are_forwarded() {
    let mut h = harness().await;
    let (mut cp, _) = h.connected().await;
    cp.round_trip().await;
    h.node
        .link
        .metrics(MetricsSnapshot {
            node: edge(),
            at: Timestamp::from_millis(77),
            host: None,
            services: Vec::new(),
        })
        .await;

    loop {
        if let AgentMessage::Metrics(metrics) = cp.recv().await {
            assert_eq!(
                metrics,
                NodeMetrics {
                    at: Timestamp::from_millis(77),
                    host: None,
                    services: Vec::new(),
                }
            );
            break;
        }
    }
}

// --- Log streams ---------------------------------------------------------------

#[tokio::test]
async fn a_log_stream_sends_its_lines_then_ends() {
    let mut h = harness().await;
    let (mut cp, _) = h.connected().await;
    let (deploy, _) = deploy_command(&plain(&project("shop"), "api"), "acme/api:1");
    cp.send(ControlMessage::Command(deploy));
    let ReplyResult::Deployment(done) = cp.reply().await.result else {
        panic!("deploy failed");
    };
    {
        let mut state = h.node.runtime.state.lock().unwrap();
        let names: Vec<String> = state.containers.keys().cloned().collect();
        for name in names {
            state
                .logs
                .insert(name, vec![line("one"), line("two"), line("three")]);
        }
    }

    cp.send(ControlMessage::OpenLogs(OpenLogs {
        stream_id: 7,
        service_id: done.service_id,
        options: LogOptions::default(),
    }));
    let mut lines = Vec::new();
    loop {
        match cp.recv_durable().await {
            AgentMessage::LogChunk(chunk) => {
                assert_eq!(chunk.stream_id, 7);
                assert_eq!(chunk.dropped, 0);
                lines.extend(chunk.lines.into_iter().map(|l| l.message));
            }
            AgentMessage::LogEnd(LogEnd { stream_id, error }) => {
                assert_eq!(stream_id, 7);
                assert!(error.is_none(), "{error:?}");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(lines, ["one", "two", "three"]);
}

#[tokio::test]
async fn a_log_stream_of_an_unknown_service_ends_with_an_error() {
    let mut h = harness().await;
    let (mut cp, _) = h.connected().await;
    cp.send(ControlMessage::OpenLogs(OpenLogs {
        stream_id: 1,
        service_id: zefir_domain::ServiceId::generate(),
        options: LogOptions::default(),
    }));

    let AgentMessage::LogEnd(end) = cp.recv_durable().await else {
        panic!("expected `LogEnd`");
    };
    assert_eq!(end.stream_id, 1);
    assert!(matches!(end.error, Some(AgentError::Invalid(_))), "{end:?}");
}

#[test]
fn at_most_max_log_streams_are_open_at_once() {
    let mux = LogMux::new(0);
    for id in 0..MAX_LOG_STREAMS as u64 {
        mux.open(id).unwrap();
    }
    assert!(matches!(
        mux.open(MAX_LOG_STREAMS as u64),
        Err(OpenError::TooMany)
    ));
    let refused = OpenError::TooMany.into_agent_error(99);
    assert!(matches!(refused, AgentError::Unavailable(_)));

    // A closed stream frees its slot.
    mux.close(0);
    mux.open(MAX_LOG_STREAMS as u64).unwrap();
    assert_eq!(mux.len(), MAX_LOG_STREAMS);
}

#[test]
fn reusing_a_stream_id_closes_both() {
    let mux = LogMux::new(0);
    mux.open(3).unwrap();
    assert!(mux.push(3, line("a")));
    assert!(matches!(mux.open(3), Err(OpenError::Duplicate)));
    assert_eq!(mux.len(), 0);
    assert!(
        !mux.push(3, line("b")),
        "the reader of a closed stream stops"
    );
}

/// Decodes a log message of the mux.
fn log_message(message: proto::AgentMessage) -> AgentMessage {
    AgentMessage::from_proto(message).unwrap()
}

#[test]
fn an_overflowing_stream_drops_its_oldest_lines_and_reports_them() {
    let mux = LogMux::new(0);
    mux.open(1).unwrap();
    let big = "x".repeat(20 * 1024);
    for _ in 0..5 {
        assert!(mux.push(1, line(&big)));
    }
    // Only three 20 KiB lines fit in 64 KiB: the two oldest were dropped.
    let AgentMessage::LogChunk(LogChunk { lines, dropped, .. }) =
        log_message(mux.next_message().unwrap())
    else {
        panic!("expected a chunk");
    };
    assert_eq!(dropped, 2, "the lagged marker");
    assert_eq!(lines.len(), 3);
    assert!(mux.next_message().is_none());

    // The marker is reported once.
    assert!(mux.push(1, line("after")));
    let AgentMessage::LogChunk(chunk) = log_message(mux.next_message().unwrap()) else {
        panic!("expected a chunk");
    };
    assert_eq!(chunk.dropped, 0);
    assert_eq!(chunk.lines[0].message, "after");
}

#[test]
fn chunks_stay_within_the_size_limit() {
    let mux = LogMux::new(8 * MAX_LOG_CHUNK_BYTES);
    mux.open(1).unwrap();
    let line_of_1k = "y".repeat(1024);
    for _ in 0..200 {
        mux.push(1, line(&line_of_1k));
    }
    // A single line longer than a chunk is truncated.
    mux.push(1, line(&"é".repeat(MAX_LOG_CHUNK_BYTES)));
    mux.finish(1, None);

    let mut total = 0;
    let mut chunks = 0;
    loop {
        match log_message(mux.next_message().unwrap()) {
            AgentMessage::LogChunk(chunk) => {
                let size: usize = chunk.lines.iter().map(|l| l.message.len() + 16).sum();
                assert!(size <= MAX_LOG_CHUNK_BYTES, "{size}");
                total += chunk.lines.len();
                chunks += 1;
            }
            AgentMessage::LogEnd(end) => {
                assert!(end.error.is_none());
                break;
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(total, 201);
    assert!(chunks >= 4, "{chunks}");
    assert!(mux.next_message().is_none());
    assert_eq!(
        mux.len(),
        0,
        "an ended stream is removed after its `LogEnd`"
    );
}

#[test]
fn streams_are_served_in_turn() {
    let mux = LogMux::new(4 * MAX_LOG_CHUNK_BYTES);
    mux.open(1).unwrap();
    mux.open(2).unwrap();
    let big = "z".repeat(40 * 1024);
    mux.push(1, line(&big));
    mux.push(1, line(&big));
    mux.push(2, line("small"));

    let order: Vec<u64> = std::iter::from_fn(|| mux.next_message())
        .map(|message| match log_message(message) {
            AgentMessage::LogChunk(chunk) => chunk.stream_id,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(order, [1, 2, 1], "a busy stream does not starve the others");
}

#[test]
fn closing_a_stream_discards_its_output_without_an_end() {
    let mux = LogMux::new(0);
    mux.open(1).unwrap();
    mux.push(1, line("a"));
    mux.close(1);
    assert!(mux.next_message().is_none());
}

#[tokio::test]
async fn the_writer_sends_priority_messages_before_log_chunks() {
    let (priority, queue) = mpsc::channel(8);
    let logs = Arc::new(LogMux::new(0));
    let ended = CancellationToken::new();
    let mut writer = Writer {
        priority: queue,
        logs: Arc::clone(&logs),
        ended: ended.clone(),
    };
    logs.open(1).unwrap();
    logs.push(1, line("log"));
    let beat = AgentMessage::Heartbeat {
        at: Timestamp::from_millis(5),
    };
    priority.send(beat.into_proto()).await.unwrap();

    assert!(matches!(
        log_message(writer.next().await.unwrap()),
        AgentMessage::Heartbeat { .. }
    ));
    assert!(matches!(
        log_message(writer.next().await.unwrap()),
        AgentMessage::LogChunk(_)
    ));

    // Waiting for output: a log line wakes the writer.
    let woken = tokio::spawn(async move {
        let next = writer.next().await;
        (writer, next)
    });
    tokio::task::yield_now().await;
    logs.push(1, line("later"));
    let (mut writer, next) = woken.await.unwrap();
    assert!(matches!(
        log_message(next.unwrap()),
        AgentMessage::LogChunk(_)
    ));

    ended.cancel();
    assert!(
        writer.next().await.is_none(),
        "the stream ends with the session"
    );
}

// --- Reconnects ----------------------------------------------------------------

#[tokio::test]
async fn the_session_reconnects_after_a_disconnect_and_resends_unacked_entries() {
    let (n, dir) = node().await;
    n.link.event(&edge(), event(1)).await;
    let mut h = harness_with(config(), 0, (n, dir));
    let mut status = h.session.status();
    let (mut cp, _) = h.connected().await;
    assert_eq!(cp.outbox().await.seq, OutboxSeq::new(1));

    drop(cp);
    tokio::time::timeout(WAIT, status.wait_for(|s| *s == SessionStatus::Disconnected))
        .await
        .unwrap()
        .unwrap();

    let (mut cp, hello) = h.connected().await;
    assert_eq!(hello.outbox_head, OutboxSeq::new(1));
    assert_eq!(
        cp.outbox().await.seq,
        OutboxSeq::new(1),
        "unacknowledged entries are sent again"
    );
    assert_eq!(h.dial.dials.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn dial_failures_are_retried_with_backoff() {
    let mut h = harness_with(config(), 3, node().await);
    let (_cp, _) = h.connected().await;
    assert_eq!(h.dial.dials.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn a_session_refused_before_welcome_is_retried() {
    let mut h = harness().await;
    let mut cp = h.accept().await;
    assert!(matches!(cp.recv().await, AgentMessage::Hello(_)));
    cp.outbound
        .send(Err(Status::failed_precondition(
            "agent major version 1 refused",
        )))
        .unwrap();

    let (_cp, _) = h.connected().await;
    assert_eq!(h.dial.dials.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn shutdown_stops_the_session() {
    let mut h = harness().await;
    let (_cp, _) = h.connected().await;
    h.shutdown.cancel();
    let run = h.run.take().unwrap();
    tokio::time::timeout(WAIT, run).await.unwrap().unwrap();
}

#[test]
fn reconnect_waits_are_jittered_by_at_most_a_fifth() {
    let wait = Duration::from_secs(10);
    assert_eq!(jittered(wait, 0), Duration::from_secs(8));
    assert_eq!(jittered(wait, 2_000), wait);
    assert_eq!(jittered(wait, 4_000), Duration::from_secs(12));
    for random in [1, 777, 3_999, u64::MAX] {
        let jittered = jittered(wait, random);
        assert!(jittered >= Duration::from_secs(8) && jittered <= Duration::from_secs(12));
    }
    assert_eq!(jittered(Duration::ZERO, 5), Duration::ZERO);
}

// --- Pruning -------------------------------------------------------------------

#[tokio::test]
async fn the_session_prunes_old_applied_commands() {
    let (n, dir) = node().await;
    let old = AppliedCommand {
        id: CommandId::generate(),
        kind: "start".to_owned(),
        outcome: Vec::new(),
        applied_at: n.clock.now(),
    };
    n.applied.record(&old).await.unwrap();
    n.clock
        .advance(AppliedCommand::RETENTION + Duration::from_secs(1));
    let h = harness_with(config(), 0, (n, dir));

    let applied = h.node.applied.clone();
    eventually(|| {
        let applied = applied.clone();
        async move { applied.get(old.id).await.unwrap().is_none() }
    })
    .await;
}
