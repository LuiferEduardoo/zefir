//! # zefir-control
//!
//! The Control Plane: API, deploy webhooks, credentials, deploy history, alerts and
//! the embedded dashboard. It owns intent and history; agents own runtime truth.
//!
//! - [`app::ControlPlane`]: the use cases (projects, services, secrets, deploys,
//!   rollbacks, tokens, webhooks, crash recovery).
//! - [`http`]: the axum API, a thin layer over the use cases.
//! - [`agent::NodeAgent`]: the seam to a node's agent; [`agent::InProcessAgent`]
//!   embeds it (`--with-agent`, all-in-one mode) as a thin wrapper over
//!   [`zefir_agent::node::NodeOps`].
//! - [`monitoring::MonitoringHub`]: alert routing (dedupe, cooldown, rate limits,
//!   Telegram/Discord/Slack), node liveness and the live event bus; it is the
//!   in-process [`zefir_agent::monitor::ControlLink`].
//! - [`fleet`]: the gRPC side of remote agents: the `AgentService` server,
//!   [`fleet::RemoteAgent`] (a [`agent::NodeAgent`] over a node's session), the
//!   deployment progress sink and node liveness.
//! - [`grpc`]: the `[grpc]` listener serving [`fleet::FleetServer`] over mutual
//!   TLS, and the client-certificate [`fleet::Authenticate`].
//! - [`compose`]: reading the YAML of an imported Docker Compose file.
//! - [`config`]: configuration from a TOML file and `ZEFIR_*` environment
//!   variables.
//! - [`server`]: the listeners: plain HTTP or HTTPS (rustls), and the
//!   proxy-only Unix socket for Caddy.
//! - [`edge`]: the dashboard route in Caddy (`[dashboard] publish`).
//! - [`setup_token`]: the first-run setup token file, `<data_dir>/setup-token`.

pub mod agent;
pub mod app;
pub mod backups;
pub mod compose;
pub mod config;
pub mod edge;
pub mod fleet;
pub mod grpc;
pub mod http;
pub mod monitoring;
pub mod server;
pub mod setup_token;
pub mod templates;
pub mod tokens;
pub mod webhook;
