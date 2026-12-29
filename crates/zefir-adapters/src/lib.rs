//! # zefir-adapters
//!
//! Implementations of the ports defined in `zefir-domain`: Docker (bollard), the Caddy
//! Admin API (reqwest), SQLite (sqlx), secret encryption (XChaCha20-Poly1305), host metrics
//! (`/proc`, `statvfs`), notifiers (Telegram, Discord, Slack, external heartbeat) and the
//! mutual TLS material of the agent ↔ Control Plane gRPC link (rustls), the fleet's
//! internal CA (rcgen), the read-only discovery of a Docker + nginx host for the
//! migration, the host operations of that migration (Docker, nginx), and the
//! self-update's release feed and verified downloads, and the GitHub App client and
//! image builder of services built from GitHub (plan 0009), and the stores of database
//! backups (the node's disk and S3-compatible buckets, plan 0011).
//!
//! Adapters are thin translators between domain types and external systems. They hold
//! no business rules. Each adapter lives behind a cargo feature of the same name so
//! that binaries only compile what they use.

#[cfg(feature = "backup")]
pub mod backup;
#[cfg(feature = "caddy")]
pub mod caddy;
pub mod clock;
#[cfg(feature = "crypto")]
pub mod crypto;
#[cfg(feature = "discovery")]
pub mod discovery;
#[cfg(feature = "docker")]
pub mod docker;
#[cfg(feature = "github")]
pub mod github;
#[cfg(feature = "host")]
pub mod host;
#[cfg(feature = "migration")]
pub mod migration;
#[cfg(feature = "notify")]
pub mod notify;
#[cfg(feature = "pki")]
pub mod pki;
#[cfg(feature = "probe")]
pub mod probe;
#[cfg(feature = "sqlite")]
pub mod sqlite;
#[cfg(all(test, any(feature = "discovery", feature = "migration")))]
mod test_script;
#[cfg(feature = "test-support")]
pub mod test_support;
#[cfg(feature = "tls")]
pub mod tls;
#[cfg(feature = "update")]
pub mod update;
