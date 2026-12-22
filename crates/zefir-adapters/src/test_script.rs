//! Fake executables for unit tests.
//!
//! Writing a script and then executing it races with every other test thread:
//! a `fork` elsewhere in the process inherits the script's write descriptor
//! until the child `exec`s, and executing the script in that window fails
//! with `ETXTBSY` ("Text file busy"). The script is therefore copied into
//! place by a `cp` child process, so this process never holds it open for
//! writing.

#![allow(clippy::unwrap_used)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

/// Writes `contents` to `path` as an executable (mode 0755) that can be run
/// right away, even while other test threads spawn processes.
pub(crate) fn write_executable(path: &Path, contents: &str) {
    let mut staging = path.as_os_str().to_owned();
    staging.push(".staging");
    std::fs::write(&staging, contents).unwrap();
    let status = Command::new("cp").arg(&staging).arg(path).status().unwrap();
    assert!(status.success(), "cp {} failed", path.display());
    std::fs::remove_file(&staging).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
