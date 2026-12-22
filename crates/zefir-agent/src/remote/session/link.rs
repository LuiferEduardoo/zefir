//! The monitor's link to the Control Plane over the session.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::{Notify, watch};
use tracing::warn;
use zefir_domain::monitor::MonitorEvent;
use zefir_domain::ports::{Clock, OutboxRepository, RepositoryError};
use zefir_domain::{NodeName, OutboxEntry, OutboxPayload, OutboxSeq, Timestamp};

use crate::monitor::{ControlLink, Heartbeat, MetricsSnapshot};
use crate::wire::NodeMetrics;

/// What the link hands to the session.
pub(super) struct Uplink {
    /// Woken after every outbox append, so the session flushes it.
    pub(super) appended: Notify,
    /// The latest metrics (lossy: only the newest one is kept).
    pub(super) metrics: watch::Sender<Option<NodeMetrics>>,
}

/// The [`ControlLink`] of a remote node, feeding its [`super::Session`].
///
/// - Monitor events are durable: they are appended to the outbox and reach the
///   Control Plane on this session or the next one.
/// - Metrics are lossy: only the latest snapshot is kept, in memory, and sent
///   while the session is connected.
/// - Heartbeats are ignored: the session sends its own (every
///   [`super::SessionConfig::heartbeat_interval`]), so a node without a monitor
///   still reports liveness.
///
/// Every outbox write of the node must go through [`Self::outbox`] (the
/// [`super::super::OutboxDeploymentRepository`] included), so the session
/// learns about new entries without polling.
#[derive(Clone)]
pub struct StreamLink {
    uplink: Arc<Uplink>,
    outbox: Arc<NotifyingOutbox>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for StreamLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamLink").finish_non_exhaustive()
    }
}

impl StreamLink {
    /// A link writing events into `outbox`, stamped with `clock`.
    #[must_use]
    pub fn new(outbox: Arc<dyn OutboxRepository>, clock: Arc<dyn Clock>) -> Self {
        let uplink = Arc::new(Uplink {
            appended: Notify::new(),
            metrics: watch::Sender::new(None),
        });
        Self {
            outbox: Arc::new(NotifyingOutbox {
                inner: outbox,
                uplink: Arc::clone(&uplink),
            }),
            uplink,
            clock,
        }
    }

    /// The node's outbox, waking the session after every append. Give it to
    /// every writer of the outbox.
    #[must_use]
    pub fn outbox(&self) -> Arc<dyn OutboxRepository> {
        Arc::clone(&self.outbox) as Arc<dyn OutboxRepository>
    }

    pub(super) fn uplink(&self) -> &Arc<Uplink> {
        &self.uplink
    }
}

#[async_trait]
impl ControlLink for StreamLink {
    async fn heartbeat(&self, _beat: Heartbeat) {
        // The session sends its own heartbeats.
    }

    async fn event(&self, _node: &NodeName, event: MonitorEvent) {
        if let Err(err) = self
            .outbox
            .append(&OutboxPayload::Monitor(event), self.clock.now())
            .await
        {
            warn!(error = %err, "could not write a monitor event to the outbox");
        }
    }

    async fn metrics(&self, snapshot: MetricsSnapshot) {
        self.uplink
            .metrics
            .send_replace(Some(NodeMetrics::from(snapshot)));
    }
}

/// An [`OutboxRepository`] that wakes the session after every append.
struct NotifyingOutbox {
    inner: Arc<dyn OutboxRepository>,
    uplink: Arc<Uplink>,
}

#[async_trait]
impl OutboxRepository for NotifyingOutbox {
    async fn append(
        &self,
        payload: &OutboxPayload,
        at: Timestamp,
    ) -> Result<OutboxSeq, RepositoryError> {
        let seq = self.inner.append(payload, at).await?;
        self.uplink.appended.notify_one();
        Ok(seq)
    }

    async fn head(&self) -> Result<OutboxSeq, RepositoryError> {
        self.inner.head().await
    }

    async fn pending(
        &self,
        after: OutboxSeq,
        limit: usize,
    ) -> Result<Vec<OutboxEntry>, RepositoryError> {
        self.inner.pending(after, limit).await
    }

    async fn ack(&self, up_to: OutboxSeq) -> Result<u64, RepositoryError> {
        self.inner.ack(up_to).await
    }

    async fn count(&self) -> Result<u64, RepositoryError> {
        self.inner.count().await
    }
}
