//! The session of a remote node with the Control Plane: one long-lived
//! `AgentService.Connect` stream, re-dialed with backoff whenever it drops.
//!
//! On every connection the agent sends `Hello` (agent version, desired-state
//! revisions, outbox head) and waits for `Welcome`. Then, until the stream
//! drops:
//!
//! - the outbox is flushed from its oldest entry, and new entries follow as
//!   they are written; `Ack{up_to}` deletes them;
//! - a heartbeat goes out every [`SessionConfig::heartbeat_interval`], and the
//!   latest metrics of the [`StreamLink`] as they change;
//! - `DesiredSnapshot`s are applied to the desired state; a complete one also
//!   removes the services the node no longer runs;
//! - commands run on the [`CommandExecutor`] (at most once per id) and queries
//!   on [`NodeOps`]; each answers with a `Reply`;
//! - `OpenLogs`/`CloseLogs` start and stop log streams.
//!
//! # Priorities
//!
//! One writer feeds the stream. Replies, outbox entries, heartbeats and metrics
//! always go before log chunks (a biased `select!`), so a busy log stream never
//! delays a command's reply. Each log stream buffers a bounded amount of output
//! and drops its oldest lines on overflow; the next chunk reports how many
//! (`LogChunk.dropped`). Chunks carry at most [`MAX_LOG_CHUNK_BYTES`], and one
//! session serves at most [`MAX_LOG_STREAMS`] streams.
//!
//! # Disconnects
//!
//! Commands keep running when the stream drops: their reply is recorded by
//! the executor, a replay after the reconnect returns it, and deployments
//! reach the Control Plane through the outbox. Queries and log streams are
//! dropped with the session. Reconnects wait with a
//! [`Backoff`](zefir_domain::monitor::Backoff) (1 s doubling to 60 s by
//! default) shifted by a random jitter of up to ±20 %, and the backoff resets
//! once a session is welcomed.

mod link;
mod logs;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::Stream;
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tonic::transport::Channel;
use tracing::{debug, info, warn};
use zefir_domain::monitor::Backoff;
use zefir_domain::ports::{Clock, DesiredStateRepository, OutboxRepository};
use zefir_domain::{NodeId, OutboxSeq, ServiceId, ValidationError};

pub use link::StreamLink;
pub use logs::{MAX_LOG_CHUNK_BYTES, MAX_LOG_STREAMS};

use self::link::Uplink;
use self::logs::LogMux;
use super::{CommandExecutor, LocalWorkloads};
use crate::AgentError;
use crate::monitor::random_up_to;
use crate::node::NodeOps;
use crate::wire::proto::agent_service_client::AgentServiceClient;
use crate::wire::{
    AgentMessage, ControlMessage, Hello, IntoProto as _, OpenLogs, Query, QueryKind, Reply,
    ReplyResult, WireError, proto,
};

/// How many high-priority messages wait for the stream before their producers
/// wait too.
const PRIORITY_QUEUE: usize = 64;

/// Opens connections to the Control Plane.
///
/// The transport is the implementation's choice: mTLS over TCP for a real
/// node, an in-memory duplex in tests (see
/// [`tonic::transport::Endpoint::connect_with_connector`]).
#[async_trait]
pub trait Dial: Send + Sync {
    /// Connects; called again for every reconnect.
    ///
    /// # Errors
    ///
    /// [`SessionError::Dial`] when the Control Plane cannot be reached.
    async fn dial(&self) -> Result<Channel, SessionError>;
}

/// Why a session (or an attempt to open one) ended.
#[derive(Debug, Error)]
pub enum SessionError {
    /// The Control Plane could not be reached.
    #[error("cannot reach the control plane: {0}")]
    Dial(String),
    /// The stream failed or the Control Plane refused the session.
    #[error("stream failed: {0}")]
    Stream(Box<tonic::Status>),
    /// The Control Plane closed the stream.
    #[error("the control plane closed the stream")]
    Closed,
    /// The Control Plane broke the protocol (for example no `Welcome` first).
    #[error("protocol violation: {0}")]
    Protocol(String),
    /// A local failure (reading the desired state or the outbox).
    #[error(transparent)]
    Agent(#[from] AgentError),
}

impl From<tonic::Status> for SessionError {
    fn from(status: tonic::Status) -> Self {
        Self::Stream(Box::new(status))
    }
}

impl From<WireError> for SessionError {
    fn from(err: WireError) -> Self {
        Self::Protocol(err.to_string())
    }
}

/// Tunables of a [`Session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConfig {
    /// Reported in `Hello`.
    pub agent_version: String,
    /// Reported in `Hello`: what this agent can do beyond the base protocol
    /// (`self-update` when the node runs the updater units).
    pub capabilities: Vec<String>,
    /// Time between heartbeats.
    pub heartbeat_interval: Duration,
    /// First wait before a reconnect.
    pub reconnect_initial: Duration,
    /// Longest wait before a reconnect.
    pub reconnect_max: Duration,
    /// Outbox entries read per batch while flushing.
    pub outbox_batch: usize,
    /// Unsent output each log stream keeps before it drops its oldest lines
    /// (at least [`MAX_LOG_CHUNK_BYTES`]).
    pub log_buffer_bytes: usize,
    /// Time between prunings of the applied-command records
    /// ([`CommandExecutor::prune_periodically`]).
    pub prune_interval: Duration,
}

impl Default for SessionConfig {
    /// This crate's version, heartbeats every 5 s, reconnects from 1 s to 60 s,
    /// batches of 256 entries, 256 KiB per log stream and hourly pruning.
    fn default() -> Self {
        Self {
            agent_version: env!("CARGO_PKG_VERSION").to_owned(),
            capabilities: Vec::new(),
            heartbeat_interval: Duration::from_secs(5),
            reconnect_initial: Duration::from_secs(1),
            reconnect_max: Duration::from_secs(60),
            outbox_batch: 256,
            log_buffer_bytes: 256 * 1024,
            prune_interval: Duration::from_hours(1),
        }
    }
}

/// What a [`Session`] serves and reads.
#[derive(Clone)]
pub struct SessionPorts {
    /// Queries and log streams.
    pub ops: NodeOps,
    /// Commands, applied at most once per id.
    pub executor: Arc<CommandExecutor>,
    /// The node's desired state: revisions for `Hello`, `DesiredSnapshot`s,
    /// log stream targets.
    pub desired: Arc<dyn DesiredStateRepository>,
    /// Timestamps of heartbeats.
    pub clock: Arc<dyn Clock>,
}

/// Whether a [`Session`] is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    /// Not connected (dialing, waiting for `Welcome` or for a reconnect).
    Disconnected,
    /// Welcomed by the Control Plane.
    Connected {
        /// This node's id, as the Control Plane knows it.
        node_id: NodeId,
    },
}

/// The session of a remote node with the Control Plane (see the module docs).
pub struct Session {
    dial: Arc<dyn Dial>,
    link: StreamLink,
    ports: SessionPorts,
    workloads: LocalWorkloads,
    config: SessionConfig,
    status: watch::Sender<SessionStatus>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("config", &self.config)
            .field("status", &*self.status.borrow())
            .finish_non_exhaustive()
    }
}

impl Session {
    /// A session dialing with `dial`. `link` must be the [`StreamLink`] the
    /// node's monitor reports to, and its [`StreamLink::outbox`] the outbox
    /// every writer uses.
    #[must_use]
    pub fn new(
        dial: Arc<dyn Dial>,
        link: StreamLink,
        ports: SessionPorts,
        config: SessionConfig,
    ) -> Self {
        Self {
            dial,
            link,
            workloads: LocalWorkloads::new(Arc::clone(&ports.desired)),
            ports,
            config,
            status: watch::Sender::new(SessionStatus::Disconnected),
        }
    }

    /// Follows the connection status.
    #[must_use]
    pub fn status(&self) -> watch::Receiver<SessionStatus> {
        self.status.subscribe()
    }

    /// Keeps a session open until `shutdown`, reconnecting with backoff, and
    /// prunes the applied-command records every
    /// [`SessionConfig::prune_interval`] meanwhile.
    pub async fn run(&self, shutdown: CancellationToken) {
        tokio::join!(
            self.connect_loop(&shutdown),
            self.ports
                .executor
                .prune_periodically(self.config.prune_interval, shutdown.clone()),
        );
    }

    async fn connect_loop(&self, shutdown: &CancellationToken) {
        let mut backoff = Backoff::new(self.config.reconnect_initial, self.config.reconnect_max);
        loop {
            let mut welcomed = false;
            let outcome = tokio::select! {
                () = shutdown.cancelled() => return,
                outcome = self.connect_once(&mut welcomed) => outcome,
            };
            self.status.send_replace(SessionStatus::Disconnected);
            if welcomed {
                backoff.reset();
            }
            let wait = jittered(
                backoff.record_attempt(self.ports.clock.now()),
                random_up_to(u64::MAX - 1),
            );
            match outcome {
                Ok(()) => info!(retry_in = ?wait, "control plane session ended"),
                Err(err) => warn!(error = %err, retry_in = ?wait, "control plane session ended"),
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// Dials, says `Hello`, waits for `Welcome` (setting `welcomed`) and serves
    /// the stream until it drops.
    async fn connect_once(&self, welcomed: &mut bool) -> Result<(), SessionError> {
        let channel = self.dial.dial().await?;
        let hello = Hello {
            agent_version: self.config.agent_version.clone(),
            desired_revisions: self
                .ports
                .desired
                .revisions()
                .await
                .map_err(AgentError::from)?,
            outbox_head: self.link.outbox().head().await.map_err(AgentError::from)?,
            capabilities: self.config.capabilities.clone(),
        };
        let (priority, queue) = mpsc::channel(PRIORITY_QUEUE);
        let logs = Arc::new(LogMux::new(self.config.log_buffer_bytes));
        let ended = CancellationToken::new();
        let _end_writer = ended.clone().drop_guard();
        let _close_logs = CloseLogsOnDrop(Arc::clone(&logs));
        priority
            .send(AgentMessage::Hello(hello).into_proto())
            .await
            .map_err(|_| SessionError::Closed)?;

        let writer = Writer {
            priority: queue,
            logs: Arc::clone(&logs),
            ended: ended.clone(),
        };
        let mut inbound = AgentServiceClient::new(channel)
            .connect(writer.into_stream())
            .await?
            .into_inner();

        let welcome = match inbound.message().await?.map(ControlMessage::try_from) {
            Some(Ok(ControlMessage::Welcome(welcome))) => welcome,
            Some(Ok(other)) => {
                return Err(SessionError::Protocol(format!(
                    "expected `Welcome`, got {}",
                    message_name(&other)
                )));
            }
            Some(Err(err)) => return Err(err.into()),
            None => return Err(SessionError::Closed),
        };
        *welcomed = true;
        info!(node = %welcome.node_id, "connected to the control plane");
        self.ports
            .executor
            .set_control_version(welcome.control_version.clone());
        self.status.send_replace(SessionStatus::Connected {
            node_id: welcome.node_id,
        });

        let served = Served {
            session: self,
            priority,
            logs,
            tasks: JoinSet::new(),
        };
        served.serve(&mut inbound).await
    }
}

/// Closes the log streams of a session when it ends.
struct CloseLogsOnDrop(Arc<LogMux>);

impl Drop for CloseLogsOnDrop {
    fn drop(&mut self) {
        self.0.close_all();
    }
}

/// A welcomed session being served.
struct Served<'a> {
    session: &'a Session,
    priority: mpsc::Sender<proto::AgentMessage>,
    logs: Arc<LogMux>,
    /// Queries and log readers: aborted with the session.
    tasks: JoinSet<()>,
}

impl Served<'_> {
    async fn serve(
        mut self,
        inbound: &mut tonic::Streaming<proto::ControlMessage>,
    ) -> Result<(), SessionError> {
        let flush = flush_outbox(
            self.session.link.outbox(),
            Arc::clone(self.session.link.uplink()),
            self.session.config.outbox_batch,
            self.priority.clone(),
        );
        let beats = heartbeats(
            self.session.config.heartbeat_interval,
            Arc::clone(&self.session.ports.clock),
            self.priority.clone(),
        );
        let metrics = forward_metrics(
            self.session.link.uplink().metrics.subscribe(),
            self.priority.clone(),
        );
        tokio::select! {
            result = flush => result,
            result = beats => result,
            result = metrics => result,
            result = async {
                while let Some(message) = inbound.message().await? {
                    self.dispatch(message).await;
                }
                Err(SessionError::Closed)
            } => result,
        }
    }

    /// Handles one message of the Control Plane. A message that cannot be
    /// decoded is logged and skipped: without its id it cannot be answered.
    async fn dispatch(&mut self, message: proto::ControlMessage) {
        let message = match ControlMessage::try_from(message) {
            Ok(message) => message,
            Err(err) => {
                warn!(error = %err, "ignoring an invalid message from the control plane");
                return;
            }
        };
        match message {
            ControlMessage::Welcome(_) => debug!("ignoring a repeated `Welcome`"),
            ControlMessage::Ack { up_to } => self.ack(up_to).await,
            ControlMessage::DesiredSnapshot(snapshot) => {
                // A complete snapshot also removes the services this node no
                // longer runs (see `CommandExecutor::apply_snapshot`).
                if let Err(err) = self.session.ports.executor.apply_snapshot(&snapshot).await {
                    warn!(error = %err, "could not apply the desired state");
                }
            }
            ControlMessage::Command(command) => {
                // Detached: a command finishes (and records its reply) even if
                // the session drops meanwhile.
                let executor = Arc::clone(&self.session.ports.executor);
                let priority = self.priority.clone();
                tokio::spawn(async move {
                    let reply = executor.execute(command).await;
                    let message = proto::agent_message::Message::Reply(reply);
                    send_raw(
                        &priority,
                        proto::AgentMessage {
                            message: Some(message),
                        },
                    )
                    .await;
                });
            }
            ControlMessage::Query(query) => {
                let ops = self.session.ports.ops.clone();
                let priority = self.priority.clone();
                self.tasks.spawn(async move {
                    let reply = answer(&ops, query).await;
                    send(&priority, AgentMessage::Reply(reply)).await;
                });
            }
            ControlMessage::OpenLogs(open) => self.open_logs(open).await,
            ControlMessage::CloseLogs { stream_id } => self.logs.close(stream_id),
        }
    }

    async fn ack(&self, up_to: OutboxSeq) {
        match self.session.link.outbox().ack(up_to).await {
            Ok(deleted) => debug!(up_to = up_to.get(), deleted, "outbox acknowledged"),
            Err(err) => warn!(error = %err, "could not delete acknowledged outbox entries"),
        }
    }

    async fn open_logs(&mut self, open: OpenLogs) {
        let OpenLogs {
            stream_id,
            service_id,
            options,
        } = open;
        if let Err(refused) = self.logs.open(stream_id) {
            let error = refused.into_agent_error(stream_id);
            send(
                &self.priority,
                AgentMessage::LogEnd(crate::wire::LogEnd {
                    stream_id,
                    error: Some(error),
                }),
            )
            .await;
            return;
        }
        let logs = Arc::clone(&self.logs);
        let ops = self.session.ports.ops.clone();
        let workloads = self.session.workloads.clone();
        let reader = self.tasks.spawn(async move {
            let error = read_logs(&logs, stream_id, service_id, options, &ops, &workloads).await;
            logs.finish(stream_id, error);
        });
        self.logs.set_reader(stream_id, reader);
    }
}

/// Reads a service's output into its stream until the output ends; returns
/// the error that ended it, if any.
async fn read_logs(
    logs: &LogMux,
    stream_id: u64,
    service: ServiceId,
    options: zefir_domain::ports::LogOptions,
    ops: &NodeOps,
    workloads: &LocalWorkloads,
) -> Option<AgentError> {
    use futures_util::StreamExt as _;

    let definition = match workloads.definition(service).await {
        Ok(Some(definition)) => definition,
        Ok(None) => {
            return Some(AgentError::Invalid(ValidationError::new(
                "service",
                service.to_string(),
                "is not in this node's desired state",
            )));
        }
        Err(err) => return Some(err),
    };
    let mut lines = match ops.logs(definition, options).await {
        Ok(lines) => lines,
        Err(err) => return Some(err),
    };
    while let Some(line) = lines.next().await {
        match line {
            Ok(line) => {
                if !logs.push(stream_id, line) {
                    return None;
                }
            }
            Err(err) => return Some(err),
        }
    }
    None
}

/// Answers a query from the node's monitor or shedder.
async fn answer(ops: &NodeOps, query: Query) -> Reply {
    let result = match query.kind {
        QueryKind::Metrics(metrics) => ops.metrics(metrics).await.map(ReplyResult::MetricSeries),
        QueryKind::Health => ops.health().map(ReplyResult::Health),
        QueryKind::Shedding => ops.shedding().map(ReplyResult::ShedStatus),
    };
    Reply {
        request_id: query.request_id,
        result: result.unwrap_or_else(ReplyResult::Error),
    }
}

/// Queues a high-priority message; a closed session drops it.
async fn send(priority: &mpsc::Sender<proto::AgentMessage>, message: AgentMessage) {
    send_raw(priority, message.into_proto()).await;
}

async fn send_raw(priority: &mpsc::Sender<proto::AgentMessage>, message: proto::AgentMessage) {
    if priority.send(message).await.is_err() {
        debug!("session closed; dropping a message");
    }
}

/// Sends every outbox entry from the oldest one, then new entries as they are
/// written. Ends the session if the outbox cannot be read.
async fn flush_outbox(
    outbox: Arc<dyn OutboxRepository>,
    uplink: Arc<Uplink>,
    batch: usize,
    priority: mpsc::Sender<proto::AgentMessage>,
) -> Result<(), SessionError> {
    let mut sent = OutboxSeq::ZERO;
    loop {
        // Registered before reading, so an append in between is not missed.
        let appended = uplink.appended.notified();
        let entries = outbox
            .pending(sent, batch.max(1))
            .await
            .map_err(AgentError::from)?;
        if entries.is_empty() {
            appended.await;
            continue;
        }
        for entry in entries {
            sent = entry.seq;
            priority
                .send(AgentMessage::Outbox(entry).into_proto())
                .await
                .map_err(|_| SessionError::Closed)?;
        }
    }
}

/// Sends a heartbeat now and every `interval`.
async fn heartbeats(
    interval: Duration,
    clock: Arc<dyn Clock>,
    priority: mpsc::Sender<proto::AgentMessage>,
) -> Result<(), SessionError> {
    let mut ticks = tokio::time::interval(interval.max(Duration::from_millis(1)));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        priority
            .send(AgentMessage::Heartbeat { at: clock.now() }.into_proto())
            .await
            .map_err(|_| SessionError::Closed)?;
    }
}

/// Sends the latest metrics whenever they change (older unsent ones are
/// skipped).
async fn forward_metrics(
    mut metrics: watch::Receiver<Option<crate::wire::NodeMetrics>>,
    priority: mpsc::Sender<proto::AgentMessage>,
) -> Result<(), SessionError> {
    while metrics.changed().await.is_ok() {
        let latest = metrics.borrow_and_update().clone();
        if let Some(latest) = latest {
            priority
                .send(AgentMessage::Metrics(latest).into_proto())
                .await
                .map_err(|_| SessionError::Closed)?;
        }
    }
    // The link is gone: nothing more to forward, keep the session.
    std::future::pending().await
}

/// The single producer of the outbound stream: high-priority messages first,
/// then log output.
struct Writer {
    priority: mpsc::Receiver<proto::AgentMessage>,
    logs: Arc<LogMux>,
    ended: CancellationToken,
}

impl Writer {
    /// The next message to send; `None` ends the stream.
    async fn next(&mut self) -> Option<proto::AgentMessage> {
        loop {
            if self.ended.is_cancelled() {
                return None;
            }
            match self.priority.try_recv() {
                Ok(message) => return Some(message),
                Err(mpsc::error::TryRecvError::Disconnected) => return None,
                Err(mpsc::error::TryRecvError::Empty) => {}
            }
            if let Some(message) = self.logs.next_message() {
                return Some(message);
            }
            tokio::select! {
                biased;
                () = self.ended.cancelled() => return None,
                message = self.priority.recv() => return message,
                () = self.logs.ready() => {}
            }
        }
    }

    fn into_stream(self) -> impl Stream<Item = proto::AgentMessage> + Send + 'static {
        futures_util::stream::unfold(self, |mut writer| async move {
            writer.next().await.map(|message| (message, writer))
        })
    }
}

/// `wait` shifted by up to ±20 % (`random` picks where in that range).
fn jittered(wait: Duration, random: u64) -> Duration {
    let spread = u64::try_from(wait.as_millis() / 5).unwrap_or(u64::MAX / 4);
    let offset = random % spread.saturating_mul(2).saturating_add(1);
    wait.saturating_add(Duration::from_millis(offset))
        .saturating_sub(Duration::from_millis(spread))
}

/// The name of a message, for diagnostics.
fn message_name(message: &ControlMessage) -> &'static str {
    match message {
        ControlMessage::Welcome(_) => "Welcome",
        ControlMessage::Ack { .. } => "Ack",
        ControlMessage::DesiredSnapshot(_) => "DesiredSnapshot",
        ControlMessage::Command(_) => "Command",
        ControlMessage::Query(_) => "Query",
        ControlMessage::OpenLogs(_) => "OpenLogs",
        ControlMessage::CloseLogs { .. } => "CloseLogs",
    }
}
