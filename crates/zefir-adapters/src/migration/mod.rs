//! Host operations of the migration from Docker + nginx (plan 0002, M6e).
//!
//! Unlike [`crate::discovery`], these change the host, and only when the
//! migration executor (`zefir install`, `zefir migrate`) asks:
//!
//! - [`DockerHost`]: `docker inspect` (kept in the backup), stop, start and
//!   remove the containers being migrated (never their volumes), their
//!   restart policy, the edge network's gateway, and `docker exec` for an
//!   nginx container.
//! - [`HostNginxControl`] and [`ContainerNginxControl`]: read and write
//!   nginx's files, `nginx -t`, reload, stop and start nginx, on the host
//!   (`systemctl` when systemd runs it) or in its container.
//!
//! Every operation names what it touches; the caller decides what that is
//! (only containers the operator selected, only nginx's own files).

mod docker;
mod nginx;

use thiserror::Error;

pub use docker::{DockerHost, ExecOutput, InspectedContainer};
pub use nginx::{ContainerNginxControl, HostNginxControl, NGINX_DROP_IN};

/// A host operation failed; the message says which and why.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct HostError(pub String);

impl HostError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// The last lines of a command's error output, for an error message.
pub(crate) fn tail(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(3)..].join(" / ")
}
