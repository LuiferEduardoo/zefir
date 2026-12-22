//! Read-only discovery of an existing Docker + nginx host, for the migration
//! (plan 0002, M6e).
//!
//! - [`DockerDiscovery`] implements [`zefir_domain::ports::ContainerDiscovery`]:
//!   it lists every container without Zefir's managed label and inspects it
//!   and its image (image, environment without the image's own variables,
//!   ports, mounts, networks, restart policy, labels, overrides).
//! - [`HostNginx`] and [`ContainerNginx`] implement
//!   [`zefir_domain::ports::NginxConfigSource`] with `nginx -T` on the host or
//!   `docker exec <container> nginx -T`.
//! - [`ProcHost`] implements [`zefir_domain::ports::HostInspector`] over
//!   `/proc`: the host's own addresses and its listening TCP sockets with
//!   their owning processes.
//! - [`nginx::parse`] turns that output into a
//!   [`zefir_domain::migration::NginxConfig`]; [`load`] does both.
//! - [`nginx::rewrite`] computes, purely, the new text of an nginx file for
//!   the migration's port hand-over (blocks rebound off ports 80/443 or
//!   commented out); writing it is the migration executor's job.
//!
//! Nothing here changes the host: no container is created, started, stopped or
//! relabeled, and no nginx file is written.

mod docker;
mod host;
pub mod nginx;
mod source;

pub use docker::DockerDiscovery;
pub use host::{ProcHost, TcpSocket, parse_fib_trie, parse_if_inet6, parse_tcp_listeners};
pub use nginx::{NginxParseError, parse};
pub use source::{ContainerNginx, HostNginx, load};
