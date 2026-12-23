//! # zefir-cli
//!
//! The `zefir` command-line client of the Zefir Control Plane: it talks to the
//! HTTP API (`/api/v1`, see `docs/api.md`) with an API token and renders the
//! responses as aligned tables, or as raw JSON with `--json`.
//!
//! The crate is a small library behind a thin `main`, so request building and
//! rendering can be tested against an in-process mock server:
//!
//! - [`cli`]: the `clap` command tree;
//! - [`config`]: profiles in `~/.config/zefir/config.toml`;
//! - [`client`]: the HTTP client and its errors;
//! - [`model`]: typed shapes of the API responses;
//! - [`sse`]: an incremental Server-Sent Events parser (logs);
//! - [`output`], [`time`]: tables, relative times, sizes and durations;
//! - [`target`]: `<project>/<service>` addresses;
//! - [`commands`]: one module per command group;
//! - [`install`]: `zefir install`, the interactive installer (ratatui) and
//!   its non-interactive equivalent;
//! - [`migrate`]: the migration from Docker + nginx (`zefir install`'s
//!   executor, `zefir migrate rollback` and `finalize`);
//! - [`updater`]: `zefir update apply-staged`, the privileged side of the
//!   self-update (run as root by `zefir-updater.service`).
//!
//! See `docs/cli.md` for the user guide.

pub mod cli;
pub mod client;
pub mod commands;
pub mod config;
pub mod error;
pub mod install;
pub mod migrate;
pub mod model;
pub mod output;
pub mod sse;
pub mod target;
pub mod time;
pub mod updater;

use std::io::Write;

pub use cli::Cli;
pub use error::CliError;

/// Runs one parsed command line, writing normal output to `out` and
/// diagnostics to `err`.
///
/// # Errors
///
/// Returns a [`CliError`] when the configuration is unusable, the server
/// answers with an error, or a followed deployment fails; the binary prints it
/// and exits with status 1.
pub async fn run(cli: Cli, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), CliError> {
    commands::dispatch(cli, out, err).await
}
