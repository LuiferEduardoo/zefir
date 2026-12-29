//! Compressing and hashing a dump on its way to its destination.

use std::io::{self, Write};

use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest as _, Sha256};

/// How many bytes of a dump are gathered before going to the blocking pool.
pub(super) const BATCH_BYTES: usize = 1 << 20;

/// Counts and hashes what goes through it.
pub(super) struct HashWriter<W> {
    pub(super) inner: W,
    size: u64,
    hash: Sha256,
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hash.update(&buf[..written]);
        self.size += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// What was stored: the writer, its size and its digest.
pub(super) struct Packed<W> {
    pub(super) inner: W,
    pub(super) size: u64,
    pub(super) sha256: String,
}

/// gzip, then SHA-256 of the compressed bytes, then `W`.
pub(super) struct Packer<W: Write>(GzEncoder<HashWriter<W>>);

impl<W: Write> Packer<W> {
    pub(super) fn new(inner: W) -> Self {
        // The fast level: a dump compresses well and the database waits.
        Self(GzEncoder::new(
            HashWriter {
                inner,
                size: 0,
                hash: Sha256::new(),
            },
            Compression::fast(),
        ))
    }

    pub(super) fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.write_all(bytes)
    }

    /// Where the compressed bytes went so far.
    pub(super) fn inner_mut(&mut self) -> &mut W {
        &mut self.0.get_mut().inner
    }

    pub(super) fn finish(self) -> io::Result<Packed<W>> {
        let writer = self.0.finish()?;
        Ok(Packed {
            inner: writer.inner,
            size: writer.size,
            sha256: hex::encode(writer.hash.finalize()),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;

    #[test]
    fn packs_hashes_and_counts_the_compressed_bytes() {
        let mut packer = Packer::new(Vec::new());
        packer.push(b"hello ").unwrap();
        packer.push(b"world").unwrap();
        let done = packer.finish().unwrap();
        assert_eq!(done.size, done.inner.len() as u64);
        assert_eq!(done.sha256, hex::encode(Sha256::digest(&done.inner)));
        let mut text = String::new();
        flate2::read::GzDecoder::new(done.inner.as_slice())
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "hello world");
    }
}
