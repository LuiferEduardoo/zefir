//! # zefir-proto
//!
//! The Agent <-> Control Plane protocol.
//!
//! This crate is a placeholder for now. It will hold the tonic/prost generated
//! `AgentService` (a single bidirectional stream carrying commands from the Control
//! Plane and heartbeats, metrics, events and log chunks from agents) once
//! multi-server support lands (milestone M6). Until then, the Control Plane talks to
//! its embedded agent in-process.
