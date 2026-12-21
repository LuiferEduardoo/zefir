//! # zefir-agent
//!
//! The per-server agent. It owns the runtime truth of a node: it talks to Docker,
//! Caddy and `/proc`, applies desired state, and keeps working on its own when the
//! Control Plane is unreachable.
