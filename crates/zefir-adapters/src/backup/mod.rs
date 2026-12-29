//! Stores of database backups (feature `backup`): the node's disk
//! ([`LocalStore`]) and S3-compatible buckets ([`S3Store`]), opened through
//! [`NodeBackupStores`].
//!
//! Dumps are gzipped and hashed on their way (on the blocking pool), so
//! memory use does not depend on their size. A backup becomes visible under
//! its key only once it is complete: a local file is written as `.partial`,
//! synced and renamed; an S3 object is a multipart upload completed at the end.
//!
//! Backups are not encrypted by Zefir: see `docs/backups.md`.

mod local;
mod pack;
mod s3;
mod verify;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use zefir_domain::backup::StorageTarget;
use zefir_domain::ports::{BackupStore, BackupStores, StoreError};

pub use self::local::LocalStore;
pub use self::s3::S3Store;

/// A backup is refused when less than this would be free.
pub const MIN_FREE_BYTES: u64 = 1 << 30;

/// A backup in progress is aborted when the free space falls under this.
pub const ABORT_FREE_BYTES: u64 = 512 << 20;

/// The directory of temporary copies, under the backups directory. Keys
/// cannot start with `.`, so it never collides with a backup.
const SPOOL_DIR: &str = ".restore";

/// Tells the free bytes of the filesystem holding a path.
type ReadFreeSpace = dyn Fn(&Path) -> io::Result<u64> + Send + Sync;

/// Guards the free space of the disk.
#[derive(Clone)]
struct FreeSpace(Arc<ReadFreeSpace>);

impl FreeSpace {
    fn system() -> Self {
        Self(Arc::new(|path| {
            let stat = rustix::fs::statvfs(path)?;
            Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
        }))
    }

    /// Fails unless at least `needed` bytes are free in `dir`.
    fn require(&self, dir: &Path, needed: u64) -> Result<(), StoreError> {
        let free = (self.0)(dir).map_err(|e| io_error("cannot read the free disk space", &e))?;
        if free < needed {
            return Err(StoreError::NoSpace(format!(
                "{} MiB free, {} MiB needed",
                free >> 20,
                needed.div_ceil(1 << 20)
            )));
        }
        Ok(())
    }
}

fn io_error(what: &str, err: &io::Error) -> StoreError {
    if err.kind() == io::ErrorKind::StorageFull {
        StoreError::NoSpace(what.to_owned())
    } else {
        StoreError::Io(format!("{what}: {err}"))
    }
}

/// Runs `f` on the blocking pool.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| StoreError::Io(format!("a storage task failed: {e}")))?
}

/// The destinations a node can reach: its own disk and any S3 bucket whose
/// credentials come with the job.
#[derive(Clone)]
pub struct NodeBackupStores {
    root: PathBuf,
    free: FreeSpace,
}

impl std::fmt::Debug for NodeBackupStores {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeBackupStores")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl NodeBackupStores {
    /// Stores local backups (and the temporary copies of a restore) under
    /// `root`, normally `<data_dir>/backups`. The directory is created when
    /// first needed.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            free: FreeSpace::system(),
        }
    }

    /// The local store.
    #[must_use]
    pub fn local(&self) -> LocalStore {
        LocalStore::new(self.root.clone(), self.free.clone())
    }
}

#[async_trait]
impl BackupStores for NodeBackupStores {
    fn open(&self, target: &StorageTarget) -> Result<Arc<dyn BackupStore>, StoreError> {
        Ok(match target {
            StorageTarget::Local => Arc::new(self.local()),
            StorageTarget::S3(access) => Arc::new(S3Store::new(
                access,
                self.root.join(SPOOL_DIR),
                self.free.clone(),
            )?),
        })
    }

    async fn clean_partial_files(&self) -> Result<(), StoreError> {
        let root = self.root.clone();
        blocking(move || local::clean(&root)).await
    }
}
