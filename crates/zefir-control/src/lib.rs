//! # zefir-control
//!
//! The Control Plane: API, deploy webhooks, credentials, deploy history, alerts and
//! the embedded dashboard. It owns intent and history; agents own runtime truth.
//!
//! - [`app::ControlPlane`]: the use cases (projects, services, secrets, deploys,
//!   rollbacks, tokens, webhooks, crash recovery).
//! - [`http`]: the axum API, a thin layer over the use cases.
//! - [`agent::NodeAgent`]: the seam to a node's agent; [`agent::InProcessAgent`]
//!   embeds it (`--with-agent`, all-in-one mode).
//! - [`config`]: configuration from a TOML file and `ZEFIR_*` environment
//!   variables.

pub mod agent;
pub mod app;
pub mod config;
pub mod http;
pub mod tokens;
pub mod webhook;
