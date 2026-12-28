//! Checking a stored backup in full before it is restored, and reading it.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use futures_util::{StreamExt as _, stream};
use sha2::{Digest as _, Sha256};
use tokio::sync::mpsc;
use zefir_domain::backup::StoredObject;
use zefir_domain::ports::{ByteStream, StoreError, VerifiedBackup};

use super::io_error;

const CHUNK_BYTES: usize = 128 * 1024;

/// Chunks read ahead of the database.
const READ_AHEAD: usize = 4;

/// Hashes what is read through it.
struct HashReader<R> {
    inner: R,
    hash: Sha256,
}

impl<R: Read> Read for HashReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.hash.update(&buf[..read]);
        Ok(read)
    }
}

/// Checks the size, the SHA-256 and the compression of `path`.
pub(super) fn check(path: &Path, object: &StoredObject) -> Result<(), StoreError> {
    let file = File::open(path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            StoreError::NotFound(object.key.clone())
        } else {
            io_error("cannot open the backup", &e)
        }
    })?;
    let size = file
        .metadata()
        .map_err(|e| io_error("cannot read the backup", &e))?
        .len();
    if size != object.size {
        return Err(StoreError::Damaged(format!(
            "it has {size} bytes instead of {}",
            object.size
        )));
    }
    let mut reader = HashReader {
        inner: BufReader::with_capacity(CHUNK_BYTES, file),
        hash: Sha256::new(),
    };
    // Unpack first, remembering its result: a wrong digest is the better
    // explanation of a broken stream.
    let unpacked = {
        let mut decoder = GzDecoder::new(&mut reader);
        io::copy(&mut decoder, &mut io::sink())
    };
    io::copy(&mut reader, &mut io::sink()).map_err(|e| io_error("cannot read the backup", &e))?;
    if hex::encode(reader.hash.finalize()) != object.sha256 {
        return Err(StoreError::Damaged("its SHA-256 does not match".to_owned()));
    }
    unpacked.map_err(|e| StoreError::Damaged(format!("it cannot be decompressed: {e}")))?;
    Ok(())
}

/// A file removed when dropped.
#[derive(Debug)]
pub(super) struct TempFile(pub(super) PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A checked file on this node.
#[derive(Debug)]
pub(super) enum VerifiedFile {
    /// The stored backup itself.
    InPlace(PathBuf),
    /// A downloaded copy.
    Copy(TempFile),
}

impl VerifiedBackup for VerifiedFile {
    fn read(&self) -> ByteStream {
        let path = match self {
            Self::InPlace(path) => path.clone(),
            Self::Copy(file) => file.0.clone(),
        };
        let (tx, rx) = mpsc::channel(READ_AHEAD);
        tokio::task::spawn_blocking(move || {
            let failed = |e: io::Error| io_error("cannot read the backup", &e);
            let mut decoder = match File::open(&path) {
                Ok(file) => GzDecoder::new(BufReader::with_capacity(CHUNK_BYTES, file)),
                Err(err) => {
                    let _ = tx.blocking_send(Err(failed(err)));
                    return;
                }
            };
            loop {
                let mut chunk = vec![0; CHUNK_BYTES];
                let item = match decoder.read(&mut chunk) {
                    Ok(0) => return,
                    Ok(read) => {
                        chunk.truncate(read);
                        Ok(chunk)
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => Err(failed(err)),
                };
                let ended = item.is_err();
                // A closed channel means nobody reads any more.
                if tx.blocking_send(item).is_err() || ended {
                    return;
                }
            }
        });
        stream::unfold(rx, |mut rx| async move { Some((rx.recv().await?, rx)) }).boxed()
    }
}
