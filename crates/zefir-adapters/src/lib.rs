//! # zefir-adapters
//!
//! Implementations of the ports defined in `zefir-domain`: Docker (bollard), the Caddy
//! Admin API (reqwest), SQLite (sqlx), and later procfs, crypto and notifiers.
//!
//! Adapters are thin translators between domain types and external systems. They hold
//! no business rules.
