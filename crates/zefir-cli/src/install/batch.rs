//! The non-interactive installer: the same checks, plan and steps as the
//! terminal interface, driven by flags, printed as text. Without `--yes` (or
//! with `--dry-run`) it changes nothing.

use std::io::Write;
use std::sync::Arc;

use zefir_domain::migration::MigrationSelection;

use super::exec::{HostActions, ProgressEvent};
use super::facts::{Check, HostProbe, blocked, evaluate};
use super::migrate::{badge, describe, select, summary_notes};
use super::options::{InstallOptions, RawOptions};
use super::ready::ReadyProbe;
use super::steps::{InstallPlan, edge_blocker, plan_steps};
use super::{Confirmed, Discovery, Executors, Update, discover, execute};
use crate::error::CliError;

/// Prints the discovery: checks and migration candidates.
fn print_discovery(
    out: &mut dyn Write,
    discovery: &Discovery,
    checks: &[super::facts::Check],
) -> std::io::Result<()> {
    writeln!(out, "Checks")?;
    for check in checks {
        writeln!(
            out,
            "  [{}] {:<13} {}",
            check.level, check.name, check.detail
        )?;
    }
    if let Some(error) = &discovery.nginx_error {
        writeln!(
            out,
            "  [warn] nginx's configuration cannot be read ({error}): containers are migrated without domains"
        )?;
    }
    if discovery.plan.candidates.is_empty() {
        return Ok(());
    }
    writeln!(out)?;
    writeln!(out, "Migration candidates")?;
    for candidate in &discovery.plan.candidates {
        writeln!(
            out,
            "  {} [{}]",
            candidate.container_name,
            badge(candidate.classification)
        )?;
        for (label, value) in describe(candidate) {
            writeln!(out, "      {label:<8} {value}")?;
        }
        for finding in &candidate.findings {
            writeln!(out, "      - {}: {finding}", finding.level)?;
        }
    }
    Ok(())
}

/// Prints the summary: the steps, their notes, the migration and the
/// equivalent command.
fn print_summary(
    out: &mut dyn Write,
    options: &InstallOptions,
    plan: &InstallPlan,
    selection: &MigrationSelection,
) -> std::io::Result<()> {
    writeln!(out)?;
    writeln!(out, "Summary ({})", options.mode)?;
    for (i, step) in plan.steps.iter().enumerate() {
        writeln!(out, "  {:>2}. {}: {}", i + 1, step.title, step.action)?;
    }
    for note in &plan.notes {
        writeln!(out, "  note: {note}")?;
    }
    if selection.is_empty() {
        writeln!(out, "  migrate: nothing")?;
    } else {
        let names: Vec<&str> = selection
            .candidates()
            .map(|c| c.container_name.as_str())
            .collect();
        writeln!(out, "  migrate: {}", names.join(", "))?;
        for note in summary_notes(selection) {
            writeln!(out, "  note: {note}")?;
        }
        for site in selection.kept_sites() {
            for finding in site.findings_if_kept() {
                writeln!(out, "  kept in nginx: {finding}")?;
            }
        }
    }
    writeln!(out, "  command: {}", options.equivalent_command())?;
    Ok(())
}

/// The DNS preflight of `options` ([`super::dns::checked_domain`]).
pub async fn dns_checks(
    options: &InstallOptions,
    probe: &dyn HostProbe,
    discovery: &Discovery,
) -> Vec<Check> {
    let Some(domain) = super::dns::checked_domain(options) else {
        return Vec::new();
    };
    let resolved = probe.resolve(domain).await;
    super::dns::preflight(options, domain, &resolved, &discovery.facts.addresses)
}

/// Runs the non-interactive installer; all-in-one, it then waits for the
/// Control Plane through `ready` and prints the final message.
///
/// # Errors
///
/// Returns a [`CliError`] for an invalid value, a failed check or preflight,
/// a Caddy edge that cannot start ([`edge_blocker`]), a missing `--yes`, or a
/// failed installation.
pub async fn run(
    raw: RawOptions,
    yes: bool,
    probe: &dyn HostProbe,
    executors: &Executors,
    ready: Arc<dyn ReadyProbe>,
    actions: Box<dyn HostActions>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    if raw.mode.is_none() {
        return Err(CliError::usage(
            "--mode all-in-one|agent is required without a terminal",
        ));
    }
    let options = InstallOptions::from_raw(&raw).map_err(|e| CliError::usage(e.to_string()))?;
    let discovery = discover(probe, &options.data_dir).await;
    let mut checks = evaluate(&discovery.facts, options.mode, options.dry_run);
    checks.extend(dns_checks(&options, probe, &discovery).await);
    print_discovery(out, &discovery, &checks)?;
    if blocked(&checks) {
        return Err(CliError::Failed(
            "a system check failed: nothing was changed".to_owned(),
        ));
    }
    let selection = select(
        discovery.plan.clone(),
        &options.migrate,
        discovery.nginx.clone(),
        options.nginx_port,
    )
    .map_err(CliError::Usage)?;
    if let Some(blocker) = edge_blocker(&discovery.facts, options.mode, &selection) {
        return Err(CliError::Failed(format!("{blocker} Nothing was changed.")));
    }
    let plan = plan_steps(&options, &discovery.facts).map_err(CliError::Usage)?;

    print_summary(out, &options, &plan, &selection)?;

    let executor = executors(&options);
    if let Err(error) = executor.preflight(&selection).await {
        if !options.dry_run {
            return Err(CliError::Failed(format!("{error}: nothing was changed")));
        }
        writeln!(out, "  warning: {error}")?;
    }
    if !yes && !options.dry_run {
        return Err(CliError::usage(
            "nothing was changed: pass --yes to apply this plan, or --dry-run to preview it",
        ));
    }

    writeln!(out)?;
    let total = plan.steps.len();
    let titles: Vec<String> = plan.steps.iter().map(|s| s.title.clone()).collect();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(execute(
        Confirmed {
            options,
            plan,
            selection,
        },
        actions,
        executor,
        ready,
        sender,
    ));
    let mut outcome = Err("the installation stopped".to_owned());
    while let Some(update) = receiver.recv().await {
        match update {
            Update::Step(ProgressEvent::Started(i)) => {
                writeln!(out, "[{}/{total}] {}", i + 1, titles[i])?;
            }
            Update::Step(ProgressEvent::Log(line)) => writeln!(out, "      {line}")?,
            Update::Step(ProgressEvent::Failed(_, error)) => {
                writeln!(out, "      failed: {error}")?;
            }
            Update::Step(ProgressEvent::Done(_) | ProgressEvent::Finished) => {}
            Update::Migration(line) => writeln!(out, "  migration: {line}")?,
            Update::Waiting(line) => writeln!(out, "  {line}")?,
            Update::Finished(result) => outcome = result,
        }
    }
    task.await
        .map_err(|e| CliError::Failed(format!("the installation stopped: {e}")))?;
    let message = outcome.map_err(CliError::Failed)?;
    writeln!(out, "{message}")?;
    Ok(())
}
