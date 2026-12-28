//! Backups on the node's own disk.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use zefir_domain::backup::{BackupKey, StoredObject};
use zefir_domain::ports::{BackupStore, BackupUpload, StoreError, VerifiedBackup};

use super::pack::{BATCH_BYTES, Packer};
use super::verify::{self, VerifiedFile};
use super::{ABORT_FREE_BYTES, FreeSpace, MIN_FREE_BYTES, SPOOL_DIR, blocking, io_error};

const PARTIAL: &str = "partial";

/// How many bytes are written between two checks of the free space.
const SPACE_CHECK_BYTES: usize = 64 << 20;

/// Creates `dir` and its parents, readable by their owner only.
pub(super) fn create_private_dir(dir: &Path) -> Result<(), StoreError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| io_error("cannot create the backups directory", &e))
}

/// Creates `path`, which must not exist, readable by its owner only.
pub(super) fn create_private_file(path: &Path) -> Result<File, StoreError> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| io_error("cannot create the backup file", &e))
}

/// Removes a file; a missing one is a success.
fn remove(path: &Path) -> Result<(), StoreError> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(io_error("cannot delete the backup", &e))
        }
        _ => Ok(()),
    }
}

/// Removes every partial file under `root` and every temporary copy.
pub(super) fn clean(root: &Path) -> Result<(), StoreError> {
    let failed = |e: io::Error| io_error("cannot clean the backups directory", &e);
    let spool = root.join(SPOOL_DIR);
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(failed(e)),
        };
        for entry in entries {
            let entry = entry.map_err(failed)?;
            let path = entry.path();
            // Never follows a symbolic link.
            let kind = entry.file_type().map_err(failed)?;
            if kind.is_dir() {
                pending.push(path);
            } else if dir == spool || path.extension().is_some_and(|e| e == PARTIAL) {
                fs::remove_file(&path).map_err(failed)?;
            }
        }
    }
    Ok(())
}

/// A [`BackupStore`] on the node's own disk. Directories are `0700` and files
/// `0600`; a file with its final name is complete.
#[derive(Clone)]
pub struct LocalStore {
    root: PathBuf,
    free: FreeSpace,
}

impl std::fmt::Debug for LocalStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalStore")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl LocalStore {
    pub(super) fn new(root: PathBuf, free: FreeSpace) -> Self {
        Self { root, free }
    }

    fn path(&self, key: &BackupKey) -> PathBuf {
        self.root.join(key.as_str())
    }
}

struct Writing {
    packer: Packer<File>,
    since_check: usize,
    free: FreeSpace,
    partial: PathBuf,
}

impl Writing {
    fn push(&mut self, batch: &[u8]) -> Result<(), StoreError> {
        self.packer
            .push(batch)
            .map_err(|e| io_error("cannot write the backup", &e))?;
        self.since_check += batch.len();
        if self.since_check >= SPACE_CHECK_BYTES {
            self.since_check = 0;
            self.free.require(&self.partial, ABORT_FREE_BYTES)?;
        }
        Ok(())
    }
}

struct LocalUpload {
    key: BackupKey,
    path: PathBuf,
    partial: PathBuf,
    batch: Vec<u8>,
    /// `None` after a failure.
    writing: Option<Writing>,
}

impl LocalUpload {
    async fn flush(&mut self) -> Result<(), StoreError> {
        let batch = std::mem::take(&mut self.batch);
        let mut writing = self.writing.take().ok_or_else(broken)?;
        self.writing = Some(
            blocking(move || {
                writing.push(&batch)?;
                Ok(writing)
            })
            .await?,
        );
        Ok(())
    }
}

fn broken() -> StoreError {
    StoreError::Io("the backup already failed".to_owned())
}

#[async_trait]
impl BackupUpload for LocalUpload {
    fn upload_id(&self) -> Option<String> {
        None
    }

    async fn write(&mut self, chunk: Vec<u8>) -> Result<(), StoreError> {
        self.batch.extend_from_slice(&chunk);
        if self.batch.len() >= BATCH_BYTES {
            self.flush().await?;
        }
        Ok(())
    }

    async fn commit(mut self: Box<Self>) -> Result<StoredObject, StoreError> {
        let done = match self.flush().await {
            Ok(()) => match self.writing.take() {
                Some(writing) => {
                    let (partial, path) = (self.partial.clone(), self.path.clone());
                    blocking(move || {
                        let failed = |e: io::Error| io_error("cannot finish the backup", &e);
                        let packed = writing.packer.finish().map_err(failed)?;
                        packed.inner.sync_all().map_err(failed)?;
                        fs::rename(&partial, &path).map_err(failed)?;
                        if let Some(dir) = path.parent() {
                            File::open(dir).and_then(|d| d.sync_all()).map_err(failed)?;
                        }
                        Ok((packed.size, packed.sha256))
                    })
                    .await
                }
                None => Err(broken()),
            },
            Err(err) => Err(err),
        };
        match done {
            Ok((size, sha256)) => Ok(StoredObject {
                key: self.key.clone(),
                size,
                sha256,
            }),
            Err(err) => {
                let _ = self.abort().await;
                Err(err)
            }
        }
    }

    async fn abort(self: Box<Self>) -> Result<(), StoreError> {
        let partial = self.partial.clone();
        drop(self);
        blocking(move || remove(&partial)).await
    }
}

#[async_trait]
impl BackupStore for LocalStore {
    async fn begin(
        &self,
        key: &BackupKey,
        previous_size: Option<u64>,
    ) -> Result<Box<dyn BackupUpload>, StoreError> {
        let path = self.path(key);
        let partial = PathBuf::from(format!("{}.{PARTIAL}", path.display()));
        let needed = MIN_FREE_BYTES.max(previous_size.unwrap_or(0).saturating_mul(2));
        let (root, free) = (self.root.clone(), self.free.clone());
        let (target, file) = (path.clone(), partial.clone());
        let writing = blocking(move || {
            create_private_dir(target.parent().unwrap_or(&root))?;
            free.require(&root, needed)?;
            Ok(Writing {
                packer: Packer::new(create_private_file(&file)?),
                since_check: 0,
                free,
                partial: file,
            })
        })
        .await?;
        Ok(Box::new(LocalUpload {
            key: key.clone(),
            path,
            partial,
            batch: Vec::new(),
            writing: Some(writing),
        }))
    }

    async fn fetch(&self, object: &StoredObject) -> Result<Box<dyn VerifiedBackup>, StoreError> {
        let (path, object) = (self.path(&object.key), object.clone());
        blocking(move || {
            verify::check(&path, &object)?;
            Ok(Box::new(VerifiedFile::InPlace(path)) as Box<dyn VerifiedBackup>)
        })
        .await
    }

    async fn delete(&self, key: &BackupKey) -> Result<(), StoreError> {
        let path = self.path(key);
        blocking(move || remove(&path)).await
    }

    async fn abort_upload(&self, _key: &BackupKey, _upload_id: &str) -> Result<(), StoreError> {
        // Partial files are removed at startup (`clean`).
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use futures_util::TryStreamExt as _;
    use sha2::Digest as _;
    use tempfile::TempDir;

    use super::*;

    const GIB: u64 = 1 << 30;

    fn store(free: u64) -> (TempDir, LocalStore, Arc<AtomicU64>) {
        let dir = TempDir::new().unwrap();
        let bytes = Arc::new(AtomicU64::new(free));
        let shared = Arc::clone(&bytes);
        let space = FreeSpace(Arc::new(move |_| Ok(shared.load(Ordering::SeqCst))));
        let store = LocalStore::new(dir.path().join("backups"), space);
        (dir, store, bytes)
    }

    fn key(name: &str) -> BackupKey {
        BackupKey::new(format!("shop/db/app/{name}.gz")).unwrap()
    }

    async fn put(store: &LocalStore, key: &BackupKey, data: &[u8]) -> StoredObject {
        let mut upload = store.begin(key, None).await.unwrap();
        for chunk in data.chunks(300_000) {
            upload.write(chunk.to_vec()).await.unwrap();
        }
        upload.commit().await.unwrap()
    }

    fn data() -> Vec<u8> {
        (0..3_000_000_u32)
            .flat_map(|i| {
                (i.wrapping_mul(2_654_435_761) >> 24)
                    .to_le_bytes()
                    .into_iter()
                    .take(1)
            })
            .collect()
    }

    async fn read(backup: &dyn VerifiedBackup) -> Vec<u8> {
        backup.read().try_concat().await.unwrap()
    }

    fn files(root: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut dirs = vec![root.to_owned()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                if entry.path().is_dir() {
                    dirs.push(entry.path());
                } else {
                    found.push(entry.file_name().into_string().unwrap());
                }
            }
        }
        found.sort();
        found
    }

    #[tokio::test]
    async fn a_backup_round_trips_and_is_private() {
        let (_dir, store, _) = store(2 * GIB);
        let object = put(&store, &key("a"), &data()).await;
        object.validate().unwrap();
        let path = store.path(&object.key);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(mode(&store.root), 0o700);
        let backup = store.fetch(&object).await.unwrap();
        assert_eq!(read(backup.as_ref()).await, data());

        store.delete(&object.key).await.unwrap();
        store.delete(&object.key).await.unwrap();
        assert!(matches!(
            store.fetch(&object).await.err(),
            Some(StoreError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn nothing_is_visible_before_the_commit_nor_after_an_abort() {
        let (_dir, store, _) = store(2 * GIB);
        let mut upload = store.begin(&key("a"), None).await.unwrap();
        assert_eq!(upload.upload_id(), None);
        upload.write(vec![1; 2 * BATCH_BYTES]).await.unwrap();
        assert_eq!(files(&store.root), ["a.gz.partial"]);
        upload.abort().await.unwrap();
        assert_eq!(files(&store.root), [""; 0]);
    }

    #[tokio::test]
    async fn damaged_files_are_refused_before_a_restore() {
        let (_dir, store, _) = store(2 * GIB);
        let object = put(&store, &key("a"), &data()).await;
        let path = store.path(&object.key);
        let good = fs::read(&path).unwrap();

        let mut flipped = good.clone();
        flipped[good.len() / 2] ^= 1;
        fs::write(&path, &flipped).unwrap();
        let err = store.fetch(&object).await.err().unwrap();
        assert!(err.to_string().contains("SHA-256"), "{err}");

        fs::write(&path, &good[..good.len() - 1]).unwrap();
        let err = store.fetch(&object).await.err().unwrap();
        assert!(err.to_string().contains("bytes instead of"), "{err}");

        // The right digest of something that is not gzip.
        let plain = StoredObject {
            size: 8,
            sha256: hex::encode(sha2::Sha256::digest(b"not gzip")),
            ..object
        };
        fs::write(&path, b"not gzip").unwrap();
        let err = store.fetch(&plain).await.err().unwrap();
        assert!(err.to_string().contains("decompressed"), "{err}");
    }

    #[tokio::test]
    async fn the_disk_is_guarded() {
        let (_dir, store, free) = store(GIB - 1);
        let err = store.begin(&key("a"), None).await.err().unwrap();
        assert!(matches!(err, StoreError::NoSpace(_)), "{err}");
        assert_eq!(files(&store.root), [""; 0]);

        free.store(3 * GIB, Ordering::SeqCst);
        let err = store.begin(&key("a"), Some(2 * GIB)).await.err().unwrap();
        assert!(err.to_string().contains("4096 MiB needed"), "{err}");

        // Space runs out while writing.
        let mut upload = store.begin(&key("a"), Some(GIB)).await.unwrap();
        free.store(ABORT_FREE_BYTES - 1, Ordering::SeqCst);
        upload.write(vec![0; SPACE_CHECK_BYTES - 1]).await.unwrap();
        let err = upload.write(vec![0; BATCH_BYTES]).await.unwrap_err();
        assert!(matches!(err, StoreError::NoSpace(_)), "{err}");
        assert!(upload.write(vec![0; BATCH_BYTES]).await.is_err());
        assert!(upload.commit().await.is_err());
        assert_eq!(files(&store.root), [""; 0]);
    }

    #[tokio::test]
    async fn startup_removes_partial_files_only() {
        let (_dir, store, _) = store(2 * GIB);
        let object = put(&store, &key("good"), b"x").await;
        let mut lost = store.begin(&key("lost"), None).await.unwrap();
        lost.write(vec![1; BATCH_BYTES]).await.unwrap();
        drop(lost);
        let spool = store.root.join(SPOOL_DIR);
        create_private_dir(&spool).unwrap();
        fs::write(spool.join("copy"), "x").unwrap();
        assert_eq!(files(&store.root), ["copy", "good.gz", "lost.gz.partial"]);
        clean(&store.root).unwrap();
        assert_eq!(files(&store.root), ["good.gz"]);
        store.fetch(&object).await.unwrap();
        // Nothing to clean yet.
        clean(&store.root.join("missing")).unwrap();
    }
}
