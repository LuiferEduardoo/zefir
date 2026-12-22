//! Persistence ports for a remote agent's autonomy (agent side, `agent.db`): the
//! cached desired state, the outbox and the record of applied commands.

use async_trait::async_trait;

use super::RepositoryError;
use crate::{
    AppliedCommand, CachedService, CommandId, DesiredSnapshot, OutboxEntry, OutboxPayload,
    OutboxSeq, ServiceId, Timestamp,
};

/// Stores the agent's outbox.
///
/// Implementations are bounded by an [`crate::OutboxBound`]: [`Self::append`] first
/// drops the entries chosen by [`crate::OutboxBound::evictions`] when the outbox is
/// full, in the same transaction as the insert.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait OutboxRepository: Send + Sync {
    /// Appends an entry and returns its sequence number, greater than every
    /// sequence number assigned before (even after they were acknowledged).
    async fn append(
        &self,
        payload: &OutboxPayload,
        at: Timestamp,
    ) -> Result<OutboxSeq, RepositoryError>;
    /// The highest sequence number ever assigned ([`OutboxSeq::ZERO`] if none).
    async fn head(&self) -> Result<OutboxSeq, RepositoryError>;
    /// At most `limit` stored entries with a sequence number above `after`, in
    /// ascending order.
    async fn pending(
        &self,
        after: OutboxSeq,
        limit: usize,
    ) -> Result<Vec<OutboxEntry>, RepositoryError>;
    /// Deletes every entry up to and including `up_to` (the Control Plane
    /// acknowledged them); returns how many were deleted.
    async fn ack(&self, up_to: OutboxSeq) -> Result<u64, RepositoryError>;
    /// Number of stored entries.
    async fn count(&self) -> Result<u64, RepositoryError>;
}

/// Remembers the commands an agent applied, so a replayed [`CommandId`] returns the
/// stored outcome instead of running again.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait AppliedCommandRepository: Send + Sync {
    /// Records an applied command. Returns `false` (and keeps the stored record)
    /// if the id was already recorded.
    async fn record(&self, command: &AppliedCommand) -> Result<bool, RepositoryError>;
    /// The stored record of a command, if it was applied.
    async fn get(&self, id: CommandId) -> Result<Option<AppliedCommand>, RepositoryError>;
    /// Forgets commands applied before `before` (see
    /// [`AppliedCommand::prune_cutoff`]); returns how many were removed.
    async fn prune(&self, before: Timestamp) -> Result<u64, RepositoryError>;
}

/// Stores the desired state of this node: one record per service (definition and
/// revision) and its secrets, sealed with the node key.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait DesiredStateRepository: Send + Sync {
    /// Applies a snapshot atomically: every listed service replaces the stored
    /// definition and secrets of the same service, and a complete snapshot also
    /// drops the services given by [`DesiredSnapshot::removals`].
    ///
    /// Implementations seal every plaintext secret with the node key before
    /// persisting it, and never log it.
    async fn apply(&self, snapshot: &DesiredSnapshot) -> Result<(), RepositoryError>;
    /// Every stored service, ordered by project and service name.
    async fn list(&self) -> Result<Vec<CachedService>, RepositoryError>;
    /// One stored service.
    async fn get(&self, service: ServiceId) -> Result<Option<CachedService>, RepositoryError>;
    /// The revision of every stored service (reported in `Hello`), ordered by id.
    async fn revisions(&self) -> Result<Vec<(ServiceId, i64)>, RepositoryError>;
    /// Drops a service and its secrets; returns `false` if it was not stored.
    async fn remove(&self, service: ServiceId) -> Result<bool, RepositoryError>;
}
