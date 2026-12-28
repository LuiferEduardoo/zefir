//! Storing dumps, and the agent's record of its backup jobs.

use std::sync::Arc;

use async_trait::async_trait;
use thiserror::Error;

use super::{BoxStream, RepositoryError};
use crate::backup::{
    BackupDestination, BackupJob, BackupKey, BackupPolicy, BackupRecord, DatabaseAccess,
    DestinationRef, JobStatus, StorageTarget, StoredObject,
};
use crate::{
    BackupDestinationId, BackupId, BackupPolicyId, ProjectName, ServiceId, ServiceName, Timestamp,
};

/// Chunks of bytes, in order. An error ends the stream: what came before it is
/// incomplete.
pub type ByteStream = BoxStream<'static, Result<Vec<u8>, StoreError>>;

/// A storage failure. Messages never hold credentials or signed URLs.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StoreError {
    /// The object does not exist.
    #[error("the backup `{0}` does not exist in its destination")]
    NotFound(BackupKey),
    /// The disk has no room.
    #[error("not enough disk space: {0}")]
    NoSpace(String),
    /// The stored bytes are not the ones recorded.
    #[error("the stored backup is damaged: {0}")]
    Damaged(String),
    /// The dump is larger than the destination can take.
    #[error("the backup is too large: {0}")]
    TooLarge(String),
    /// The destination refused the request (credentials, permissions, bucket).
    #[error("the destination refused the request: {0}")]
    Refused(String),
    /// The destination could not be reached or failed.
    #[error("the destination is unavailable: {0}")]
    Unavailable(String),
    /// Reading or writing a file failed.
    #[error("storage error: {0}")]
    Io(String),
}

/// A backup being written. Nothing is visible under its key until
/// [`Self::commit`]; dropping it without committing leaves garbage that
/// [`Self::abort`], or the recovery of the store, removes.
#[async_trait]
pub trait BackupUpload: Send {
    /// The id the destination gave to the upload, if it needs one to abort it
    /// later (S3 multipart uploads).
    fn upload_id(&self) -> Option<String>;
    /// Appends bytes of the dump (uncompressed).
    ///
    /// # Errors
    ///
    /// The upload can only be aborted after an error.
    async fn write(&mut self, chunk: Vec<u8>) -> Result<(), StoreError>;
    /// Finishes the upload and makes it visible. Call it only once the dump is
    /// known to be good.
    ///
    /// # Errors
    ///
    /// Nothing is stored after an error.
    async fn commit(self: Box<Self>) -> Result<StoredObject, StoreError>;
    /// Discards what was written.
    ///
    /// # Errors
    ///
    /// When it stays in the destination (see [`BackupStore::abort_upload`]).
    async fn abort(self: Box<Self>) -> Result<(), StoreError>;
}

/// A stored backup whose size, digest and compression were checked.
pub trait VerifiedBackup: Send + Sync {
    /// The bytes of the dump (uncompressed).
    fn read(&self) -> ByteStream;
}

/// One destination.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait BackupStore: Send + Sync {
    /// Starts writing a backup. `previous_size`, the size of the last good
    /// one, helps to refuse early when the disk has no room.
    async fn begin(
        &self,
        key: &BackupKey,
        previous_size: Option<u64>,
    ) -> Result<Box<dyn BackupUpload>, StoreError>;
    /// Reads a stored backup in full, checking its size, SHA-256 and
    /// compression, and returns it ready to be restored. A copy it had to
    /// make is removed when the result is dropped.
    async fn fetch(&self, object: &StoredObject) -> Result<Box<dyn VerifiedBackup>, StoreError>;
    /// Deletes a stored backup; a missing one is a success.
    async fn delete(&self, key: &BackupKey) -> Result<(), StoreError>;
    /// Discards an upload a crash left behind; a missing one is a success.
    async fn abort_upload(&self, key: &BackupKey, upload_id: &str) -> Result<(), StoreError>;
}

/// Opens destinations.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait BackupStores: Send + Sync {
    /// The store of a destination.
    ///
    /// # Errors
    ///
    /// When the destination is not usable (nothing is contacted yet).
    fn open(&self, target: &StorageTarget) -> Result<Arc<dyn BackupStore>, StoreError>;
    /// Removes the partial files a crash left on this node. Call it at
    /// startup, before any job.
    async fn clean_partial_files(&self) -> Result<(), StoreError>;
}

/// What an agent remembers of a job, so a crash leaves no garbage. It never
/// holds credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupJobRecord {
    /// The job as reported.
    pub job: BackupJob,
    /// The database it works on.
    pub access: DatabaseAccess,
    /// Where it writes or reads.
    pub destination: DestinationRef,
    /// The object being written, if the destination needs `upload_id` to
    /// discard it.
    pub upload: Option<(BackupKey, String)>,
    /// `true` while temporary databases of a restore may exist.
    pub needs_cleanup: bool,
}

/// An upload a crash or a failure left in its destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleUpload {
    /// The job that started it.
    pub job: BackupId,
    /// The object that was being written.
    pub key: BackupKey,
    /// The destination's id of the upload.
    pub upload_id: String,
}

/// Stores the backup jobs of a node (agent side).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait BackupJobRepository: Send + Sync {
    /// Records a new job. Returns `false`, changing nothing, when its id is
    /// already known.
    async fn insert(&self, record: &BackupJobRecord) -> Result<bool, RepositoryError>;
    /// Replaces the stored record of a job.
    async fn update(&self, record: &BackupJobRecord) -> Result<(), RepositoryError>;
    /// Loads a job.
    async fn get(&self, id: BackupId) -> Result<Option<BackupJobRecord>, RepositoryError>;
    /// The jobs that are not over, oldest first.
    async fn unfinished(&self) -> Result<Vec<BackupJobRecord>, RepositoryError>;
    /// The jobs that are over and may have left temporary databases.
    async fn needing_cleanup(&self) -> Result<Vec<BackupJobRecord>, RepositoryError>;
    /// The uploads to `destination` of jobs that are over.
    async fn stale_uploads(
        &self,
        destination: DestinationRef,
    ) -> Result<Vec<StaleUpload>, RepositoryError>;
    /// Forgets the upload of a job, once it was discarded.
    async fn forget_upload(&self, job: BackupId) -> Result<(), RepositoryError>;
    /// Forgets the jobs that ended before `before` and left nothing behind;
    /// returns how many.
    async fn prune(&self, before: Timestamp) -> Result<u64, RepositoryError>;
}

/// Stores the [`BackupDestination`]s (their secret keys sealed).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait BackupDestinationRepository: Send + Sync {
    /// Records a new destination.
    async fn insert(&self, destination: &BackupDestination) -> Result<(), RepositoryError>;
    /// Replaces a destination.
    async fn update(&self, destination: &BackupDestination) -> Result<(), RepositoryError>;
    /// Loads a destination.
    async fn get(
        &self,
        id: BackupDestinationId,
    ) -> Result<Option<BackupDestination>, RepositoryError>;
    /// Every destination, by name.
    async fn list(&self) -> Result<Vec<BackupDestination>, RepositoryError>;
    /// Whether a recorded backup is (or is being) stored there.
    async fn holds_backups(&self, id: BackupDestinationId) -> Result<bool, RepositoryError>;
    /// Deletes a destination no policy writes to and that holds no recorded
    /// backup; returns `false`, changing nothing, otherwise.
    async fn delete_unused(&self, id: BackupDestinationId) -> Result<bool, RepositoryError>;
}

/// Stores the [`BackupPolicy`]s. They are deleted with their service.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait BackupPolicyRepository: Send + Sync {
    /// Records a new policy.
    async fn insert(&self, policy: &BackupPolicy) -> Result<(), RepositoryError>;
    /// Replaces a policy.
    async fn update(&self, policy: &BackupPolicy) -> Result<(), RepositoryError>;
    /// Loads a policy.
    async fn get(&self, id: BackupPolicyId) -> Result<Option<BackupPolicy>, RepositoryError>;
    /// The policies of a service, oldest first.
    async fn list_by_service(
        &self,
        service: ServiceId,
    ) -> Result<Vec<BackupPolicy>, RepositoryError>;
    /// The policies whose next run is at or before `now`, earliest first.
    async fn due(&self, now: Timestamp) -> Result<Vec<BackupPolicy>, RepositoryError>;
    /// Records the next run of a policy, unless it was changed since it was
    /// read (`policy.next_run_at` is the value read).
    async fn reschedule(
        &self,
        policy: &BackupPolicy,
        next: Option<Timestamp>,
    ) -> Result<(), RepositoryError>;
    /// Deletes a policy; returns `false` if there was none.
    async fn delete(&self, id: BackupPolicyId) -> Result<bool, RepositoryError>;
}

/// Which backups [`BackupRepository::list`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupQuery {
    /// Only those of the services of this project.
    pub project: Option<ProjectName>,
    /// Only those of services with this name.
    pub service: Option<ServiceName>,
    /// At most this many.
    pub limit: u32,
}

/// A job that is not over, and when the node last spoke of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveBackup {
    /// The job.
    pub record: BackupRecord,
    /// The last report, or when the job was created.
    pub last_report: Timestamp,
}

/// Stores the history of backups and restores ([`BackupRecord`]s). It outlives
/// the services, policies and nodes it names.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait BackupRepository: Send + Sync {
    /// Records a new job. Returns `false`, changing nothing, when it is active
    /// and another job of its service is active on the same node, or when its
    /// id is already known.
    async fn insert(&self, record: &BackupRecord) -> Result<bool, RepositoryError>;
    /// Loads a job.
    async fn get(&self, id: BackupId) -> Result<Option<BackupRecord>, RepositoryError>;
    /// Jobs, newest first.
    async fn list(&self, query: &BackupQuery) -> Result<Vec<BackupRecord>, RepositoryError>;
    /// The jobs that are not over, oldest first.
    async fn active(&self) -> Result<Vec<ActiveBackup>, RepositoryError>;
    /// Records the progress of a job: status, phase, object, error and times.
    /// Returns `false`, changing nothing, unless its stored status is
    /// `expected`.
    async fn progress(
        &self,
        record: &BackupRecord,
        expected: JobStatus,
        now: Timestamp,
    ) -> Result<bool, RepositoryError>;
    /// Records that the node accepted a job.
    async fn mark_dispatched(&self, id: BackupId, now: Timestamp) -> Result<(), RepositoryError>;
    /// The successful backups of a policy that are not being deleted, newest
    /// first.
    async fn successes(&self, policy: BackupPolicyId)
    -> Result<Vec<BackupRecord>, RepositoryError>;
    /// Asks for the deletion of a job and its object (kept if already asked).
    async fn request_delete(&self, id: BackupId, now: Timestamp) -> Result<(), RepositoryError>;
    /// The jobs whose deletion was asked for, oldest request first.
    async fn pending_deletes(&self) -> Result<Vec<BackupRecord>, RepositoryError>;
    /// Records why the last attempt to delete an object failed.
    async fn set_delete_error(&self, id: BackupId, error: &str) -> Result<(), RepositoryError>;
    /// Forgets a job; returns `false` if there was none.
    async fn delete(&self, id: BackupId) -> Result<bool, RepositoryError>;
}
