//! Storing dumps, and the agent's record of its backup jobs.

use std::sync::Arc;

use async_trait::async_trait;
use thiserror::Error;

use super::{BoxStream, RepositoryError};
use crate::backup::{
    BackupJob, BackupKey, DatabaseAccess, DestinationRef, StorageTarget, StoredObject,
};
use crate::{BackupId, Timestamp};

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
