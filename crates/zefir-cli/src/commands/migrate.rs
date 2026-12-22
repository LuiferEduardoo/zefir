//! `zefir migrate rollback` and `zefir migrate finalize`: undo or finish a
//! migration from Docker + nginx, from its backup directory (see
//! [`crate::migrate::rollback`]).

use std::io::{BufRead as _, IsTerminal as _, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use zefir_domain::ports::{MigrationEvent, MigrationProgress};

use crate::cli::{GlobalArgs, MigrateArgs, MigrateCommand};
use crate::error::CliError;
use crate::install::options::{DEFAULT_DATA_DIR, Mode};
use crate::install::paths;
use crate::migrate::manifest::Manifest;
use crate::migrate::ports::Backups;
use crate::migrate::system::DirBackups;
use crate::migrate::{HostSettings, Ports, rollback, system_ports};

/// Collects the steps' lines.
#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl MigrationProgress for Lines {
    fn report(&self, event: MigrationEvent) {
        if let Ok(mut lines) = self.0.lock() {
            lines.push(event.to_string());
        }
    }
}

impl Lines {
    fn print(&self, out: &mut dyn Write) -> Result<(), CliError> {
        let lines = self.0.lock().map(|l| l.clone()).unwrap_or_default();
        for line in lines {
            writeln!(out, "  {line}")?;
        }
        Ok(())
    }
}

/// The backup directory: `--backup`, else the latest one.
fn backup_dir(args: &MigrateArgs, backups: &dyn Backups) -> Result<PathBuf, CliError> {
    if let Some(dir) = &args.backup {
        return Ok(dir.clone());
    }
    backups
        .latest()
        .map_err(|e| CliError::Failed(e.to_string()))?
        .ok_or_else(|| {
            CliError::Failed(
                "no migration backup found: pass --backup <dir> (or --data-dir)".to_owned(),
            )
        })
}

/// Asks `question` on the terminal unless `yes`.
fn confirm(yes: bool, question: &str, out: &mut dyn Write) -> Result<bool, CliError> {
    if yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Err(CliError::usage(
            "nothing was changed: pass --yes to confirm without a terminal",
        ));
    }
    write!(out, "{question} [y/N] ")?;
    out.flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// The settings of this host for `zefir migrate` (the mode follows the
/// configuration file present).
fn settings(global: &GlobalArgs, data_dir: &Path) -> HostSettings {
    let mode = if Path::new(paths::CONTROL_CONFIG).exists() {
        Mode::AllInOne
    } else {
        Mode::Agent
    };
    HostSettings {
        mode,
        data_dir: data_dir.to_owned(),
        acme_email: None,
        url: global.url.clone(),
        token: std::env::var("ZEFIR_TOKEN").ok().filter(|t| !t.is_empty()),
        restart_service: false,
    }
}

/// Runs `zefir migrate …`.
///
/// # Errors
///
/// Returns a [`CliError`] when no backup is found, the confirmation is
/// missing, or a step fails (every other step still runs).
pub async fn run(
    global: &GlobalArgs,
    command: MigrateCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let (args, finalize) = match command {
        MigrateCommand::Rollback(args) => (args, false),
        MigrateCommand::Finalize(args) => (args, true),
    };
    let data_dir = args
        .data_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR));
    let backups = DirBackups::in_data_dir(&data_dir);
    let dir = backup_dir(&args, &backups)?;
    let mut manifest =
        Manifest::load(&backups, &dir).map_err(|e| CliError::Failed(e.to_string()))?;
    let ports =
        system_ports(&settings(global, &data_dir)).map_err(|e| CliError::Failed(e.to_string()))?;
    if finalize {
        run_finalize(&ports, &dir, &mut manifest, args.yes, out).await
    } else {
        run_rollback(&ports, &dir, &mut manifest, args.yes, out).await
    }
}

/// `zefir migrate rollback` once the backup is loaded.
///
/// # Errors
///
/// See [`run`].
pub async fn run_rollback(
    ports: &Ports,
    dir: &Path,
    manifest: &mut Manifest,
    yes: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let plan = rollback::describe(manifest);
    writeln!(
        out,
        "Rollback of the migration of {} ({})",
        manifest.started_at,
        dir.display()
    )?;
    if plan.is_empty() {
        writeln!(out, "Nothing to undo.")?;
        return Ok(());
    }
    for line in &plan {
        writeln!(out, "  - {line}")?;
    }
    if !confirm(yes, "Roll back?", out)? {
        writeln!(out, "Nothing was changed.")?;
        return Ok(());
    }
    if manifest.services.iter().any(|s| s.created)
        && let Err(e) = ports.api.connect().await
    {
        writeln!(
            out,
            "  warning: cannot reach the Control Plane ({e}): delete its services by hand"
        )?;
    }
    let lines = Lines::default();
    let problems = rollback::undo(ports, dir, manifest, &lines).await;
    lines.print(out)?;
    if problems.is_empty() {
        writeln!(
            out,
            "Rolled back: the old containers and nginx serve again."
        )?;
        Ok(())
    } else {
        Err(CliError::Failed(format!(
            "the rollback is incomplete: {}",
            problems.join("; ")
        )))
    }
}

/// `zefir migrate finalize` once the backup is loaded.
///
/// # Errors
///
/// See [`run`].
pub async fn run_finalize(
    ports: &Ports,
    dir: &Path,
    manifest: &mut Manifest,
    yes: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let removable = rollback::removable(manifest);
    if removable.is_empty() {
        writeln!(out, "Nothing to finalize: no old container is left.")?;
        return Ok(());
    }
    writeln!(
        out,
        "Finalizing the migration of {} ({}): remove the old containers {} (their volumes, images and nginx's files stay; `zefir migrate rollback` can no longer start them).",
        manifest.started_at,
        dir.display(),
        removable.join(", ")
    )?;
    if !confirm(yes, "Remove them?", out)? {
        writeln!(out, "Nothing was changed.")?;
        return Ok(());
    }
    let lines = Lines::default();
    let problems = rollback::finalize(ports, dir, manifest, &lines).await;
    lines.print(out)?;
    if problems.is_empty() {
        writeln!(out, "Finalized.")?;
        Ok(())
    } else {
        Err(CliError::Failed(format!(
            "finalize is incomplete: {}",
            problems.join("; ")
        )))
    }
}
