//! # zefir-agent
//!
//! The per-server agent. It owns the runtime truth of a node: it talks to Docker,
//! Caddy and `/proc`, applies desired state, and keeps working on its own when the
//! Control Plane is unreachable.
//!
//! This crate is the application layer: use cases written against the ports of
//! `zefir-domain`, wired to concrete adapters by the binary (or by the Control Plane
//! in all-in-one mode).

pub mod services;

pub use services::{AgentError, PullPolicy, ServiceDefinition, ServiceManager};
