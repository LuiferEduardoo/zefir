//! # zefir-domain
//!
//! The pure core of Zefir: entities, value objects, validation rules, policies and
//! the **ports** (traits) that the outside world must implement.
//!
//! This crate performs no I/O, owns no async runtime and knows nothing about Docker,
//! HTTP or SQL. Adapters (`zefir-adapters`) and applications (`zefir-agent`,
//! `zefir-control`, `zefir-cli`) depend on it; it never depends on them.
