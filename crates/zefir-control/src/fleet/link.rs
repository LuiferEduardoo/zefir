//! The open sessions of the fleet: one [`NodeLink`] per connected node.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;
use tracing::debug;
use zefir_agent::AgentError;
use zefir_agent::wire::{
    ControlMessage, IntoProto as _, LogChunk, LogEnd, OpenLogs, Reply, ReplyResult, RequestId,
    proto,
};
use zefir_domain::ports::{LogLine, LogOptions};
use zefir_domain::{NodeId, NodeName, ServiceId};

use super::AgentSession;

/// Log chunks buffered per stream for a slow reader; beyond that, chunks are
/// dropped and counted, so a slow reader never blocks the session.
const LOG_BUFFER_CHUNKS: usize = 64;

/// What a log stream receives.
#[derive(Debug)]
pub(super) enum LogEvent {
    /// Lines, after `dropped` lines that were lost.
    Lines {
        /// Lines, in order.
        lines: Vec<LogLine>,
        /// Lines lost right before these (on the node or here).
        dropped: u64,
    },
    /// The stream ended, with the error that ended it.
    End(Option<AgentError>),
}

/// A log stream being received.
struct LogSlot {
    events: mpsc::Sender<LogEvent>,
    /// Lines dropped because the reader lagged, reported with the next chunk.
    lost: u64,
}

/// The session of one connected node: sends control messages and routes the
/// agent's replies and log output to whoever waits for them.
///
/// Closing a link (its stream ended or a newer session replaced it) drops every
/// waiter: pending requests see a closed channel and log streams end.
pub(super) struct NodeLink {
    node: NodeId,
    name: NodeName,
    /// What the agent said in its `Hello`.
    agent: AgentSession,
    outbound: mpsc::UnboundedSender<proto::ControlMessage>,
    pending: Mutex<HashMap<RequestId, oneshot::Sender<ReplyResult>>>,
    logs: Mutex<HashMap<u64, LogSlot>>,
    next_stream: AtomicU64,
    closed: CancellationToken,
}

impl std::fmt::Debug for NodeLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeLink")
            .field("node", &self.node)
            .field("name", &self.name)
            .field("closed", &self.closed.is_cancelled())
            .finish_non_exhaustive()
    }
}

impl NodeLink {
    pub(super) fn new(
        node: NodeId,
        name: NodeName,
        agent: AgentSession,
        outbound: mpsc::UnboundedSender<proto::ControlMessage>,
    ) -> Self {
        Self {
            node,
            name,
            agent,
            outbound,
            pending: Mutex::new(HashMap::new()),
            logs: Mutex::new(HashMap::new()),
            next_stream: AtomicU64::new(1),
            closed: CancellationToken::new(),
        }
    }

    pub(super) const fn node(&self) -> NodeId {
        self.node
    }

    pub(super) const fn name(&self) -> &NodeName {
        &self.name
    }

    /// What the agent said in its `Hello`.
    pub(super) const fn agent(&self) -> &AgentSession {
        &self.agent
    }

    /// Cancelled when the link closes.
    pub(super) fn closed(&self) -> &CancellationToken {
        &self.closed
    }

    /// Queues a message for the agent; `false` once the link is closed.
    pub(super) fn send(&self, message: ControlMessage) -> bool {
        !self.closed.is_cancelled() && self.outbound.send(message.into_proto()).is_ok()
    }

    /// Sends a command or query and returns where its reply arrives. The
    /// receiver fails if the link closes first.
    ///
    /// # Errors
    ///
    /// The link is closed.
    pub(super) fn request(
        &self,
        id: RequestId,
        message: ControlMessage,
    ) -> Result<oneshot::Receiver<ReplyResult>, Closed> {
        let (reply, receiver) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            // Checked under the lock `close` drains, so no waiter is left behind.
            if self.closed.is_cancelled() {
                return Err(Closed);
            }
            pending.insert(id, reply);
        }
        if self.send(message) {
            Ok(receiver)
        } else {
            self.forget(id);
            Err(Closed)
        }
    }

    /// Stops waiting for a reply (its caller gave up).
    pub(super) fn forget(&self, id: RequestId) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    }

    /// Hands a reply to its waiter.
    pub(super) fn resolve(&self, reply: Reply) {
        let waiter = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&reply.request_id);
        if let Some(waiter) = waiter {
            // The caller may have given up meanwhile.
            let _ = waiter.send(reply.result);
        } else {
            debug!(node = %self.name, request = %reply.request_id, "reply nobody waits for");
        }
    }

    /// Opens a log stream of `service`.
    ///
    /// # Errors
    ///
    /// The link is closed.
    pub(super) fn open_logs(
        &self,
        service: ServiceId,
        options: LogOptions,
    ) -> Result<(u64, mpsc::Receiver<LogEvent>), Closed> {
        let stream_id = self.next_stream.fetch_add(1, Ordering::Relaxed);
        let (events, receiver) = mpsc::channel(LOG_BUFFER_CHUNKS);
        {
            let mut logs = self.logs.lock().unwrap_or_else(PoisonError::into_inner);
            if self.closed.is_cancelled() {
                return Err(Closed);
            }
            logs.insert(stream_id, LogSlot { events, lost: 0 });
        }
        let open = ControlMessage::OpenLogs(OpenLogs {
            stream_id,
            service_id: service,
            options,
        });
        if self.send(open) {
            Ok((stream_id, receiver))
        } else {
            self.remove_logs(stream_id);
            Err(Closed)
        }
    }

    /// Stops a log stream whose reader went away.
    pub(super) fn close_logs(&self, stream_id: u64) {
        if self.remove_logs(stream_id) {
            self.send(ControlMessage::CloseLogs { stream_id });
        }
    }

    fn remove_logs(&self, stream_id: u64) -> bool {
        self.logs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&stream_id)
            .is_some()
    }

    /// Routes log output to its reader; a full buffer drops the chunk (its
    /// lines are reported as dropped with the next one).
    pub(super) fn log_chunk(&self, chunk: LogChunk) {
        let mut logs = self.logs.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(slot) = logs.get_mut(&chunk.stream_id) else {
            return;
        };
        let count = u64::try_from(chunk.lines.len()).unwrap_or(u64::MAX);
        let event = LogEvent::Lines {
            lines: chunk.lines,
            dropped: chunk.dropped.saturating_add(slot.lost),
        };
        match slot.events.try_send(event) {
            Ok(()) => slot.lost = 0,
            Err(mpsc::error::TrySendError::Full(LogEvent::Lines { dropped, .. })) => {
                slot.lost = dropped.saturating_add(count);
            }
            Err(_) => {
                // The reader is gone; it closes the stream itself.
            }
        }
    }

    /// Ends a log stream.
    pub(super) fn log_end(&self, end: LogEnd) {
        let slot = self
            .logs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&end.stream_id);
        if let Some(slot) = slot {
            // A full buffer loses the end: the reader then sees the stream
            // closed, which also ends it.
            let _ = slot.events.try_send(LogEvent::End(end.error));
        }
    }

    /// Closes the link: every pending request and log stream is dropped.
    pub(super) fn close(&self) {
        self.closed.cancel();
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.logs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// The link is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Closed;

/// The open session of every connected node.
#[derive(Debug)]
pub(super) struct Sessions {
    links: Mutex<HashMap<NodeId, Arc<NodeLink>>>,
    /// Bumped whenever a session opens.
    opened: watch::Sender<u64>,
    /// Serializes "register + write online" with "unregister + write
    /// offline", so a closing session never writes a node offline after its
    /// replacement wrote it online.
    liveness: tokio::sync::Mutex<()>,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            links: Mutex::new(HashMap::new()),
            opened: watch::Sender::new(0),
            liveness: tokio::sync::Mutex::new(()),
        }
    }
}

impl Sessions {
    /// The node's open session (a closed one waiting to be unregistered does
    /// not count).
    pub(super) fn get(&self, node: NodeId) -> Option<Arc<NodeLink>> {
        self.links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&node)
            .filter(|link| !link.closed.is_cancelled())
            .cloned()
    }

    /// Held while a session opens or closes, around its liveness write.
    pub(super) async fn liveness(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.liveness.lock().await
    }

    /// Makes `link` its node's session; returns the session it replaces.
    pub(super) fn register(&self, link: Arc<NodeLink>) -> Option<Arc<NodeLink>> {
        let replaced = self
            .links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(link.node(), link);
        self.opened
            .send_modify(|count| *count = count.wrapping_add(1));
        replaced
    }

    /// Forgets `link` if it is still its node's session; `false` when a newer
    /// session replaced it.
    pub(super) fn unregister(&self, link: &Arc<NodeLink>) -> bool {
        let mut links = self.links.lock().unwrap_or_else(PoisonError::into_inner);
        if links
            .get(&link.node())
            .is_some_and(|current| Arc::ptr_eq(current, link))
        {
            links.remove(&link.node());
            true
        } else {
            false
        }
    }

    /// Every open session.
    pub(super) fn all(&self) -> Vec<Arc<NodeLink>> {
        self.links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// Notified whenever a session opens.
    pub(super) fn subscribe(&self) -> watch::Receiver<u64> {
        self.opened.subscribe()
    }
}
