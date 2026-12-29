//! What nodes report about their backup jobs, recorded in `cp.db`.
//!
//! The [`BackupSink`] receives the jobs of remote nodes through their outbox
//! and those of the embedded agent through [`LocalBackupReporter`]. It is also
//! where the Control Plane gives up on a job, so a failure raises exactly one
//! alert whoever notices it.

use std::sync::Arc;

use async_trait::async_trait;
use tracing::{info, warn};
use zefir_agent::AgentError;
use zefir_agent::backup::BackupReporter;
use zefir_domain::backup::{
    BackupDestination, BackupJob, BackupKind, BackupRecord, JobStatus, expired,
};
use zefir_domain::ports::{
    BackupDestinationRepository, BackupPolicyRepository, BackupRepository, Clock, RepositoryError,
};
use zefir_domain::{Alert, NodeId, NodeName};

use crate::monitoring::MonitoringHub;

/// The `cp.db` repositories of the backups.
#[derive(Clone)]
pub struct BackupPorts {
    /// S3-compatible destinations.
    pub destinations: Arc<dyn BackupDestinationRepository>,
    /// Policies and their schedule.
    pub policies: Arc<dyn BackupPolicyRepository>,
    /// The history of backups and restores.
    pub records: Arc<dyn BackupRepository>,
}

/// Records the progress of backup jobs, applies the retention of a policy after
/// each new success, and raises an alert when a job fails.
#[derive(Clone)]
pub struct BackupSink {
    ports: BackupPorts,
    hub: Option<Arc<MonitoringHub>>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for BackupSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupSink")
            .field("alerts", &self.hub.is_some())
            .finish_non_exhaustive()
    }
}

impl BackupSink {
    /// Records jobs through `ports`; failures raise alerts through `hub`.
    #[must_use]
    pub fn new(ports: BackupPorts, hub: Option<Arc<MonitoringHub>>, clock: Arc<dyn Clock>) -> Self {
        Self { ports, hub, clock }
    }

    /// Records a job reported by the node named `name`. `node` is `None` for
    /// the embedded agent, which only knows the jobs of this process.
    ///
    /// Reports may be repeated or late: one that brings no news changes
    /// nothing, and one of a job the Control Plane does not know, or gave to
    /// another node, is logged and dropped.
    ///
    /// # Errors
    ///
    /// Only storage failures: the report must be sent again.
    pub async fn apply(
        &self,
        node: Option<NodeId>,
        name: &NodeName,
        job: &BackupJob,
    ) -> Result<(), RepositoryError> {
        match self.record(node, name, job).await {
            Err(err @ RepositoryError::Backend(_)) => Err(err),
            Err(err) => {
                warn!(node = %name, job = %job.id, error = %err, "rejected a backup report");
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    async fn record(
        &self,
        node: Option<NodeId>,
        name: &NodeName,
        job: &BackupJob,
    ) -> Result<(), RepositoryError> {
        loop {
            let Some(stored) = self.ports.records.get(job.id).await? else {
                info!(node = %name, job = %job.id, "report of a forgotten backup job");
                return Ok(());
            };
            if node.is_some_and(|node| node != stored.node_id)
                || job.service_id != stored.service_id
                || job.kind != stored.kind.job()
            {
                warn!(node = %name, job = %job.id, "report of a backup job of another node or service");
                return Ok(());
            }
            let mut record = stored.clone();
            if !record.apply(job) {
                return Ok(());
            }
            let now = self.clock.now();
            record.dispatched_at.get_or_insert(now);
            // Before the restore's own state: a report is acknowledged only
            // when both are stored, and a repeated one finds it already there.
            if let Some(safety) = record.safety_record(job)
                && self.ports.records.insert(&safety).await?
            {
                info!(backup = %safety.id, restore = %job.id, "safety backup recorded");
                self.announce(&safety, name);
            }
            if !self
                .ports
                .records
                .progress(&record, stored.status, now)
                .await?
            {
                // Changed since it was read (given up, or another report).
                continue;
            }
            self.announce(&record, name);
            if record.status == JobStatus::Succeeded {
                info!(node = %name, job = %record.id, kind = %record.kind, "backup job succeeded");
                self.expire(&record).await;
            } else if record.status == JobStatus::Failed && !stored.status.is_terminal() {
                self.alert(&record, Some(name)).await;
            }
            return Ok(());
        }
    }

    /// After a new success of a policy, asks for the deletion of the backups
    /// beyond the ones it keeps. A failure is repaired by the next success.
    async fn expire(&self, record: &BackupRecord) {
        let (BackupKind::Scheduled, Some(policy)) = (record.kind, record.policy_id) else {
            return;
        };
        let expire = async {
            let Some(policy) = self.ports.policies.get(policy).await? else {
                return Ok(());
            };
            let successes = self.ports.records.successes(policy.id).await?;
            for id in expired(&successes, policy.keep) {
                self.ports
                    .records
                    .request_delete(id, self.clock.now())
                    .await?;
            }
            Ok::<_, RepositoryError>(())
        };
        if let Err(err) = expire.await {
            warn!(policy = %policy, error = %err, "cannot apply the retention of a backup policy");
        }
    }

    /// Fails a job the Control Plane gives up on, and raises its alert.
    /// Returns the failed record, or `None` when the job changed since
    /// `record` was read.
    ///
    /// # Errors
    ///
    /// A storage failure.
    pub async fn fail(
        &self,
        record: &BackupRecord,
        name: Option<&NodeName>,
        reason: &str,
    ) -> Result<Option<BackupRecord>, RepositoryError> {
        let now = self.clock.now();
        let mut failed = record.clone();
        failed.fail(reason, now);
        if !self
            .ports
            .records
            .progress(&failed, record.status, now)
            .await?
        {
            return Ok(None);
        }
        warn!(job = %record.id, reason, "backup job failed");
        self.failed(&failed, name).await;
        Ok(Some(failed))
    }

    /// Announces a job already recorded as failed and raises its alert.
    pub async fn failed(&self, record: &BackupRecord, name: Option<&NodeName>) {
        if let Some(name) = name {
            self.announce(record, name);
        }
        self.alert(record, name).await;
    }

    /// Tells live clients that a job changed.
    pub fn announce(&self, record: &BackupRecord, name: &NodeName) {
        if let Some(hub) = &self.hub {
            hub.backup_changed(name, record);
        }
    }

    async fn alert(&self, record: &BackupRecord, name: Option<&NodeName>) {
        if let Some(hub) = &self.hub {
            hub.raise(Alert::backup_failed(name, record, self.clock.now()))
                .await;
        }
    }
}

/// The [`BackupReporter`] of the embedded agent: straight into `cp.db`.
#[derive(Debug, Clone)]
pub struct LocalBackupReporter {
    sink: BackupSink,
    name: NodeName,
}

impl LocalBackupReporter {
    /// Reports the jobs of the local node, named `name`.
    #[must_use]
    pub fn new(sink: BackupSink, name: NodeName) -> Self {
        Self { sink, name }
    }
}

#[async_trait]
impl BackupReporter for LocalBackupReporter {
    async fn report(&self, job: &BackupJob) -> Result<(), AgentError> {
        Ok(self.sink.apply(None, &self.name, job).await?)
    }
}

/// The name shown for the destination of a backup: the node's disk, a
/// configured destination, or one deleted since.
#[must_use]
pub fn destination_name(
    destination: zefir_domain::backup::DestinationRef,
    known: &[BackupDestination],
) -> Option<String> {
    let id = destination.s3_id()?;
    known
        .iter()
        .find(|d| d.id == id)
        .map(|d| d.name.to_string())
}
