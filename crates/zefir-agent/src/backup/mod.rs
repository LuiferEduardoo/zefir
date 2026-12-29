//! Database backups and restores of this node.
//!
//! [`BackupRunner`] accepts jobs, records them in the agent database and runs
//! them one at a time: it executes the engine's own tools inside the service's
//! container (see `engine`) and streams the dump to or from a
//! [`BackupStore`](zefir_domain::ports::BackupStore). Every change of a job is
//! reported to the Control Plane through a [`BackupReporter`].
//!
//! A job and a deployment of the same service exclude each other, and a
//! service with a running job is neither shed nor restarted by the health
//! checks (see [`ServiceManager::has_job`]).
//!
//! After a crash, [`BackupRunner::recover`] fails the jobs that were running,
//! and the temporary databases or uploads they left are removed as soon as
//! their service or destination can be reached.
//!
//! See `docs/backups.md`.

mod engine;
mod job;

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zefir_domain::ServiceId;
use zefir_domain::backup::{
    BackupJob, DatabaseAccess, DeleteBackup, DestinationRef, JobKind, JobPhase, RestoreBackup,
    RunBackup, StorageTarget,
};
use zefir_domain::ports::{
    BackupJobRecord, BackupJobRepository, BackupStores, Clock, ContainerExec, SecretCipher,
};

use self::job::Job;
use crate::monitor::WorkloadSource;
use crate::{AgentError, ServiceDefinition, ServiceManager};

/// How often leftovers of earlier jobs are looked for while idle.
const CLEANUP_INTERVAL: Duration = Duration::from_mins(1);

/// How often jobs that are not over are reported again, so the Control Plane
/// can tell a long job from a lost one.
const REPORT_INTERVAL: Duration = Duration::from_hours(1);

/// How long finished jobs are remembered.
const JOB_RETENTION: Duration = Duration::from_hours(7 * 24);

/// How often a waiting job checks whether its service is free.
const BUSY_POLL: Duration = Duration::from_secs(2);

/// How many times a report is tried.
const REPORT_ATTEMPTS: u32 = 5;

/// Where the changes of a job go: the outbox of a remote agent, or the
/// Control Plane's own history on the local node.
#[async_trait]
pub trait BackupReporter: Send + Sync {
    /// Records the state of a job.
    ///
    /// # Errors
    ///
    /// When it could not be recorded; it is tried again.
    async fn report(&self, job: &BackupJob) -> Result<(), AgentError>;
}

/// What a [`BackupRunner`] needs.
#[derive(Clone)]
pub struct BackupPorts {
    /// Runs the engine's tools.
    pub exec: Arc<dyn ContainerExec>,
    /// Opens destinations.
    pub stores: Arc<dyn BackupStores>,
    /// The node's record of its jobs.
    pub jobs: Arc<dyn BackupJobRepository>,
    /// Where changes are reported.
    pub reporter: Arc<dyn BackupReporter>,
    /// Opens the service's sealed password.
    pub cipher: Arc<dyn SecretCipher>,
    /// The services of this node, to clean up after a crash.
    pub workloads: Arc<dyn WorkloadSource>,
    /// Timestamps.
    pub clock: Arc<dyn Clock>,
}

/// What a job must do.
#[derive(Debug)]
enum Request {
    Run(RunBackup),
    Restore(RestoreBackup),
}

impl Request {
    fn access(&self) -> &DatabaseAccess {
        match self {
            Self::Run(run) => &run.access,
            Self::Restore(restore) => &restore.access,
        }
    }

    fn target(&self) -> &StorageTarget {
        match self {
            Self::Run(run) => &run.target,
            Self::Restore(restore) => &restore.source,
        }
    }
}

/// An accepted job with everything it needs. Credentials of the destination
/// live only here, in memory.
#[derive(Debug)]
struct Task {
    definition: ServiceDefinition,
    record: BackupJobRecord,
    request: Request,
}

/// Runs the backup jobs of this node, one at a time and in order.
pub struct BackupRunner {
    manager: ServiceManager,
    ports: BackupPorts,
    queue: mpsc::UnboundedSender<Task>,
    accepted: Mutex<Option<mpsc::UnboundedReceiver<Task>>>,
}

impl std::fmt::Debug for BackupRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupRunner").finish_non_exhaustive()
    }
}

impl BackupRunner {
    /// Wires a runner. Call [`Self::recover`] once before the first job, and
    /// keep [`Self::run`] running.
    #[must_use]
    pub fn new(manager: ServiceManager, ports: BackupPorts) -> Self {
        let (queue, accepted) = mpsc::unbounded_channel();
        Self {
            manager,
            ports,
            queue,
            accepted: Mutex::new(Some(accepted)),
        }
    }

    /// Accepts a backup and returns at once. A job that is already known is
    /// not started again.
    ///
    /// # Errors
    ///
    /// An invalid request, or a failure to record the job.
    pub async fn back_up(
        &self,
        definition: ServiceDefinition,
        run: RunBackup,
    ) -> Result<(), AgentError> {
        self.accept(definition, run.id, JobKind::Backup, Request::Run(run))
            .await
    }

    /// Accepts a restore and returns at once. A job that is already known is
    /// not started again.
    ///
    /// # Errors
    ///
    /// An invalid request, or a failure to record the job.
    pub async fn restore(
        &self,
        definition: ServiceDefinition,
        restore: RestoreBackup,
    ) -> Result<(), AgentError> {
        restore.object.validate()?;
        self.accept(
            definition,
            restore.id,
            JobKind::Restore,
            Request::Restore(restore),
        )
        .await
    }

    /// Deletes one stored backup; a missing one is a success.
    ///
    /// # Errors
    ///
    /// The destination's error.
    pub async fn delete(&self, delete: DeleteBackup) -> Result<(), AgentError> {
        let store = self.ports.stores.open(&delete.target).map_err(step)?;
        store.delete(&delete.key).await.map_err(step)
    }

    async fn accept(
        &self,
        definition: ServiceDefinition,
        id: zefir_domain::BackupId,
        kind: JobKind,
        request: Request,
    ) -> Result<(), AgentError> {
        definition.validate()?;
        request.access().validate_for(&definition.service)?;
        let record = BackupJobRecord {
            job: BackupJob::queued(id, definition.service.id, kind, self.ports.clock.now()),
            access: request.access().clone(),
            destination: request.target().destination(),
            upload: None,
            needs_cleanup: false,
        };
        if !self.ports.jobs.insert(&record).await? {
            info!(job = %id, "backup job already known");
            return Ok(());
        }
        self.report(&record.job).await;
        self.queue
            .send(Task {
                definition,
                record,
                request,
            })
            .map_err(|_| AgentError::Unavailable("backups are not running on this node".to_owned()))
    }

    /// Fails the jobs a crash or a restart interrupted and removes the partial
    /// files they left. Call once at startup, before any job is accepted;
    /// returns how many jobs were failed.
    ///
    /// # Errors
    ///
    /// When the jobs of this node cannot be read.
    pub async fn recover(&self) -> Result<usize, AgentError> {
        if let Err(err) = self.ports.stores.clean_partial_files().await {
            warn!(error = %err, "could not remove partial backup files");
        }
        let interrupted = self.ports.jobs.unfinished().await?;
        let count = interrupted.len();
        for mut record in interrupted {
            let reason = interruption(&record);
            warn!(job = %record.job.id, reason, "backup job interrupted");
            record.job.fail(reason, self.ports.clock.now());
            self.ports.jobs.update(&record).await?;
            self.report(&record.job).await;
        }
        Ok(count)
    }

    /// Runs accepted jobs until `shutdown`. A second call returns at once.
    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        let accepted = self
            .accepted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(mut accepted) = accepted else {
            return;
        };
        let work = async {
            // Before the first job: an interrupted restore may have left its
            // database closed.
            self.tidy().await;
            let mut idle =
                tokio::time::interval_at(Instant::now() + CLEANUP_INTERVAL, CLEANUP_INTERVAL);
            idle.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    task = accepted.recv() => match task {
                        Some(task) => self.perform_reporting(task).await,
                        None => return,
                    },
                    _ = idle.tick() => self.tidy().await,
                }
            }
        };
        tokio::select! {
            () = shutdown.cancelled() => {}
            () = work => {}
        }
    }

    /// Performs a job, reporting every unfinished one from time to time.
    async fn perform_reporting(&self, task: Task) {
        let mut performing = std::pin::pin!(self.perform(task));
        let mut reports =
            tokio::time::interval_at(Instant::now() + REPORT_INTERVAL, REPORT_INTERVAL);
        loop {
            tokio::select! {
                () = &mut performing => return,
                _ = reports.tick() => match self.ports.jobs.unfinished().await {
                    Ok(jobs) => {
                        for record in jobs {
                            self.report(&record.job).await;
                        }
                    }
                    Err(err) => warn!(error = %err, "could not read the backup jobs"),
                },
            }
        }
    }

    async fn perform(&self, task: Task) {
        let service = task.definition.service.id;
        let _busy = loop {
            // A deployment replaces the container: wait for it.
            if let Some(guard) = self.manager.try_begin_job(service) {
                break guard;
            }
            tokio::time::sleep(BUSY_POLL).await;
        };
        self.discard_stale_uploads(task.request.target()).await;
        let id = task.record.job.id;
        info!(job = %id, service = %task.definition.service.name, kind = task.record.job.kind.as_str(), "backup job started");
        let mut job = Job::new(self, task.definition, task.record);
        let outcome = job.execute(&task.request).await;
        let mut record = job.into_record();
        let now = self.ports.clock.now();
        match outcome {
            Ok(()) => {
                info!(job = %id, "backup job succeeded");
                record.job.succeed(now);
            }
            Err(reason) => {
                warn!(job = %id, reason, "backup job failed");
                record.job.fail(reason, now);
            }
        }
        if let Err(err) = self.ports.jobs.update(&record).await {
            warn!(job = %id, error = %err, "could not record the end of a backup job");
        }
        self.report(&record.job).await;
    }

    /// Reports a job, trying again for a while. A lost report is repaired by
    /// the next one; without any, the Control Plane fails the job by itself.
    async fn report(&self, job: &BackupJob) {
        let mut wait = Duration::from_millis(200);
        for attempt in 1..=REPORT_ATTEMPTS {
            match self.ports.reporter.report(job).await {
                Ok(()) => return,
                Err(err) => {
                    warn!(job = %job.id, attempt, error = %err, "could not report a backup job");
                }
            }
            if attempt < REPORT_ATTEMPTS {
                tokio::time::sleep(wait).await;
                wait *= 4;
            }
        }
    }

    /// Aborts the uploads earlier jobs left in this destination: only now does
    /// the node hold its credentials.
    async fn discard_stale_uploads(&self, target: &StorageTarget) {
        if target.destination() == DestinationRef::Local {
            return;
        }
        let discard = async {
            let stale = self.ports.jobs.stale_uploads(target.destination()).await?;
            for upload in stale {
                let store = self.ports.stores.open(target).map_err(step)?;
                store
                    .abort_upload(&upload.key, &upload.upload_id)
                    .await
                    .map_err(step)?;
                self.ports.jobs.forget_upload(upload.job).await?;
                info!(job = %upload.job, key = %upload.key, "discarded an interrupted upload");
            }
            Ok::<_, AgentError>(())
        };
        if let Err(err) = discard.await {
            warn!(error = %err, "could not discard interrupted uploads");
        }
    }

    /// Removes the temporary databases of earlier jobs whose service answers
    /// now, and forgets old jobs.
    async fn tidy(&self) {
        let outcome = async {
            for record in self.ports.jobs.needing_cleanup().await? {
                self.clean_up(record).await?;
            }
            let before = self.ports.clock.now().saturating_sub(JOB_RETENTION);
            self.ports.jobs.prune(before).await?;
            Ok::<_, AgentError>(())
        };
        if let Err(err) = outcome.await {
            warn!(error = %err, "could not tidy up after backup jobs");
        }
    }

    async fn clean_up(&self, record: BackupJobRecord) -> Result<(), AgentError> {
        let id = record.job.id;
        let definition = self.definition(record.job.service_id).await?;
        let mut record = match definition {
            Some(definition) => {
                let Some(_busy) = self.manager.try_begin_job(definition.service.id) else {
                    return Ok(());
                };
                let mut job = Job::new(self, definition, record);
                if let Err(reason) = job.finish_swap().await {
                    warn!(job = %id, reason, "could not remove the temporary databases of a restore yet");
                    return Ok(());
                }
                job.into_record()
            }
            // The service left this node, and its container with it.
            None => record,
        };
        record.needs_cleanup = false;
        self.ports.jobs.update(&record).await?;
        info!(job = %id, "cleaned up after an interrupted restore");
        Ok(())
    }

    async fn definition(
        &self,
        service: ServiceId,
    ) -> Result<Option<ServiceDefinition>, AgentError> {
        let services = self.ports.workloads.services().await?;
        Ok(services.into_iter().find(|d| d.service.id == service))
    }
}

fn step(err: impl std::fmt::Display) -> AgentError {
    AgentError::Step(err.to_string())
}

/// Why an interrupted job failed, and in what state the database is.
fn interruption(record: &BackupJobRecord) -> String {
    use zefir_domain::backup::DatabaseEngine::{Mariadb, Mongodb, Mysql, Postgres};
    let base = "the agent restarted during this job";
    let state = match (record.job.phase, record.access.engine) {
        (Some(JobPhase::Restoring), Postgres) => "the database was not touched",
        (Some(JobPhase::Swapping), _) => "the database is either as it was or completely restored",
        (Some(JobPhase::Restoring), Mysql | Mariadb) => {
            return format!(
                "{base}; the database is incomplete: {}",
                safety_note(&record.job)
            );
        }
        (Some(JobPhase::Restoring), Mongodb) => {
            return format!(
                "{base}; some collections may be replaced and others not: {}",
                safety_note(&record.job)
            );
        }
        _ if record.job.kind == JobKind::Restore => "nothing was restored",
        _ => return base.to_owned(),
    };
    format!("{base}; {state}")
}

/// Where the previous contents of a damaged database are.
fn safety_note(job: &BackupJob) -> String {
    match &job.safety {
        Some(safety) => format!("restore the safety backup {}", safety.id),
        None => "no safety backup was made".to_owned(),
    }
}
