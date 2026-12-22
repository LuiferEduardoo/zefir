//! The first-run setup token as a file, `<data_dir>/setup-token`: the
//! installer and the operator read it (`sudo cat /var/lib/zefir/setup-token`)
//! instead of the server log, which members of `adm` and `systemd-journal`
//! can read.
//!
//! The file is written atomically with mode `0600` (owner: the Control
//! Plane's user) while no user exists, replaced at every start, and removed
//! once a user exists.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use crate::app::SetupTokenSink;

/// The file name under `data_dir`.
pub const SETUP_TOKEN_FILE: &str = "setup-token";
/// Its mode: readable by its owner (and root) only.
pub const SETUP_TOKEN_MODE: u32 = 0o600;

/// The setup token in a file.
#[derive(Debug, Clone)]
pub struct SetupTokenFile {
    path: PathBuf,
}

impl SetupTokenFile {
    /// The file `<data_dir>/setup-token`.
    #[must_use]
    pub fn in_data_dir(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(SETUP_TOKEN_FILE),
        }
    }

    /// Where the token is written.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, token: &str) -> io::Result<()> {
        let mut temporary = self.path.clone().into_os_string();
        temporary.push(".tmp");
        let temporary = PathBuf::from(temporary);
        // A leftover temporary file may have another mode: start afresh so
        // `mode` applies (it only does on creation).
        match fs::remove_file(&temporary) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(SETUP_TOKEN_MODE)
            .open(&temporary)?;
        // The process umask could only remove bits; make the mode exact.
        file.set_permissions(fs::Permissions::from_mode(SETUP_TOKEN_MODE))?;
        file.write_all(token.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &self.path)
    }
}

impl SetupTokenSink for SetupTokenFile {
    fn publish(&self, token: &str) -> Result<(), String> {
        self.write(token)
            .map_err(|err| format!("cannot write {}: {err}", self.path.display()))
    }

    fn clear(&self) -> Result<(), String> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("cannot remove {}: {err}", self.path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn writes_replaces_and_removes_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let file = SetupTokenFile::in_data_dir(dir.path());
        assert_eq!(file.path(), dir.path().join("setup-token"));

        file.publish("first").unwrap();
        assert_eq!(fs::read_to_string(file.path()).unwrap(), "first\n");
        assert_eq!(mode(file.path()), 0o600);

        // Replaced, even over a leftover temporary file with a loose mode.
        let leftover = dir.path().join("setup-token.tmp");
        fs::write(&leftover, "stale").unwrap();
        fs::set_permissions(&leftover, fs::Permissions::from_mode(0o644)).unwrap();
        file.publish("second").unwrap();
        assert_eq!(fs::read_to_string(file.path()).unwrap(), "second\n");
        assert_eq!(mode(file.path()), 0o600);
        assert!(!leftover.exists());

        file.clear().unwrap();
        assert!(!file.path().exists());
        file.clear().unwrap();
    }

    #[test]
    fn errors_name_the_file() {
        let file = SetupTokenFile::in_data_dir(Path::new("/nonexistent/zefir"));
        let err = file.publish("do-not-print-me").unwrap_err();
        assert!(err.contains("/nonexistent/zefir/setup-token"), "{err}");
        assert!(!err.contains("do-not-print-me"), "{err}");
    }
}
