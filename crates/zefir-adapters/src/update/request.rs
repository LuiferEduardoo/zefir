//! The request file the services write for the privileged updater.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use zefir_domain::update::{Version, render_request};

/// Writes `version` to the request file `path` atomically: a temporary file in
/// the same directory, `fsync`, then a rename, so `zefir-updater.path` never
/// sees half a request. The file holds the version and nothing else.
///
/// # Errors
///
/// The directory is missing or not writable.
pub fn write_request(path: &Path, version: &Version) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let temp = dir.join(".request.tmp");
    let _ = std::fs::remove_file(&temp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o640)
        .open(&temp)?;
    file.write_all(render_request(version).as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn writes_only_the_version_and_replaces_an_older_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("request");
        write_request(&path, &Version::new(0, 3, 0)).unwrap();
        write_request(&path, &Version::new(0, 3, 1)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "0.3.1\n");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temporary file left"
        );
        assert!(
            write_request(&dir.path().join("missing/request"), &Version::new(0, 3, 0)).is_err()
        );
    }
}
