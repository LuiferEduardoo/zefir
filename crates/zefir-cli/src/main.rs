//! # zefir
//!
//! The `zefir` command-line client of the Zefir Control Plane: list services
//! (`ps`), deploy, roll back, start/stop/restart, stream logs, manage secrets
//! and nodes, and watch health, metrics, alerts and Priority Shedding. See
//! `docs/cli.md`.

use std::process::ExitCode;

use clap::Parser as _;
use zefir_cli::Cli;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr();
    match zefir_cli::run(cli, &mut out, &mut err).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            use std::io::Write as _;
            // Nothing sensible is left to do if stderr itself is broken.
            let _ = writeln!(err, "error: {error}");
            if let Some(hint) = error.hint() {
                let _ = writeln!(err, "hint: {hint}");
            }
            ExitCode::FAILURE
        }
    }
}
