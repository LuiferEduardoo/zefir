//! `zefir install`: the interactive installer (plan 0002, M6e) and its
//! non-interactive equivalent.
//!
//! The flow is the same with or without a terminal:
//!
//! 1. **Mode**: all-in-one (the Control Plane with the embedded agent) or an
//!    agent joining an existing Control Plane ([`options::Mode`]).
//! 2. **Checks** ([`facts`]): architecture, root, systemd, Docker reachable,
//!    ports 80/443 (and 8443/8444 all-in-one) free or held by nginx, disk,
//!    the binary to run. Everything is read-only, through the
//!    [`facts::HostProbe`] port (Docker, `/proc`, `nginx -T`).
//! 3. **Configuration** ([`options`]): domain (required all-in-one unless
//!    `--no-domain`; its DNS is checked by [`dns`]), ACME email, data
//!    directory; the Control Plane URL, token and CA fingerprint for an agent.
//! 4. **Migration** ([`migrate`]), when unmanaged containers exist: the
//!    candidates of the [`zefir_domain::migration::Planner`] with their
//!    findings; migrate all, choose, or skip. The choice becomes a
//!    [`MigrationSelection`] handed to a [`MigrationExecutor`].
//! 5. **Summary**: the planned [`steps`]; nothing changes before it is
//!    confirmed (`--yes` without a terminal).
//! 6. **Progress** ([`exec`]): each step and its output, then the migration;
//!    all-in-one, [`ready`] waits for the Control Plane, its setup token and
//!    the certificate, and prints where the dashboard is.
//!
//! [`wizard`] is the terminal interface's state machine (pure), [`view`] draws
//! it with ratatui, [`tui`] runs it; [`batch`] is the flag-driven path.

pub mod batch;
pub mod dns;
pub mod exec;
pub mod facts;
pub mod migrate;
pub mod options;
pub mod paths;
pub mod ready;
pub mod steps;
pub mod system;
pub mod tui;
pub mod view;
pub mod wizard;

use std::io::{IsTerminal as _, Write};
use std::path::Path;
use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;
use zefir_domain::migration::{MigrationPlan, MigrationSelection, NginxHost};
use zefir_domain::ports::{MigrationEvent, MigrationExecutor, MigrationProgress};

use crate::cli::InstallArgs;
use crate::error::CliError;
use exec::{DryRunActions, HostActions, ProgressEvent, SystemActions, run_steps};
use facts::{HostFacts, HostProbe};
use options::{InstallOptions, RawOptions};
use ready::ReadyProbe;
use steps::InstallPlan;

/// What the read-only discovery found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    /// The host facts.
    pub facts: HostFacts,
    /// Where nginx runs, if anywhere.
    pub nginx: Option<NginxHost>,
    /// Why its configuration could not be loaded (its sites are then
    /// ignored: containers are migrated without domains).
    pub nginx_error: Option<String>,
    /// The migration plan (empty without unmanaged containers).
    pub plan: MigrationPlan,
}

/// Gathers the facts, loads nginx's configuration and plans the migration.
/// Read-only.
pub async fn discover(probe: &dyn HostProbe, data_dir: &Path) -> Discovery {
    let facts = probe.gather(data_dir).await;
    let nginx = facts.nginx();
    let (config, nginx_error) = match &nginx {
        Some(host) => match probe.nginx_config(host).await {
            Ok(config) => (Some(config), None),
            Err(error) => (None, Some(error)),
        },
        None => (None, None),
    };
    let plan = migrate::plan(&facts, nginx.as_ref(), config.as_ref());
    Discovery {
        facts,
        nginx,
        nginx_error,
        plan,
    }
}

/// A confirmed installation.
#[derive(Debug, Clone)]
pub struct Confirmed {
    /// The options (with the migration choice made).
    pub options: InstallOptions,
    /// The host changes.
    pub plan: InstallPlan,
    /// The candidates to migrate (possibly none).
    pub selection: MigrationSelection,
}

/// A progress update of [`execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// A step of the installation.
    Step(ProgressEvent),
    /// A step of the migration.
    Migration(String),
    /// Waiting for the Control Plane after the installation.
    Waiting(String),
    /// Everything ended: a closing message, or the error.
    Finished(Result<String, String>),
}

struct ChannelProgress(UnboundedSender<Update>);

impl MigrationProgress for ChannelProgress {
    fn report(&self, event: MigrationEvent) {
        // The receiver only goes away when the installer exits.
        let _ = self.0.send(Update::Migration(event.to_string()));
    }
}

/// Applies a confirmed installation with `actions`, then migrates its
/// selection with `executor` (described only in a dry run) and, all-in-one,
/// waits for the Control Plane through `ready` ([`ready::finish`]), sending
/// every [`Update`] to `updates` and ending with [`Update::Finished`] (its
/// message ends with the [`ready::banner`]).
pub async fn execute(
    confirmed: Confirmed,
    mut actions: Box<dyn HostActions>,
    executor: Arc<dyn MigrationExecutor>,
    ready: Arc<dyn ReadyProbe>,
    updates: UnboundedSender<Update>,
) {
    let Confirmed {
        options,
        plan,
        selection,
    } = confirmed;
    let sender = updates.clone();
    let steps = plan.steps;
    let installed = tokio::task::spawn_blocking(move || {
        run_steps(&steps, actions.as_mut(), &mut |event| {
            let _ = sender.send(Update::Step(event));
        })
    })
    .await
    .unwrap_or_else(|e| Err(format!("the installation stopped: {e}")));
    let finished = match installed {
        Err(error) => Err(error),
        Ok(()) if selection.is_empty() => Ok(done_message(&options)),
        Ok(()) if options.dry_run => {
            for candidate in selection.candidates() {
                let _ = updates.send(Update::Migration(format!(
                    "would migrate `{}` as {}/{}",
                    candidate.container_name, candidate.project, candidate.service
                )));
            }
            Ok(done_message(&options))
        }
        Ok(()) => {
            let progress = ChannelProgress(updates.clone());
            match executor.migrate(&selection, &progress).await {
                Ok(outcome) => Ok(format!(
                    "{} Migrated: {}.{}{}{}",
                    done_message(&options),
                    if outcome.migrated.is_empty() {
                        "nothing".to_owned()
                    } else {
                        outcome.migrated.join(", ")
                    },
                    outcome
                        .rolled_back
                        .iter()
                        .map(|(name, why)| format!(" Restored {name}: {why}."))
                        .collect::<Vec<_>>()
                        .concat(),
                    if outcome.registries.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " Registry credentials imported from `docker login`: {} (manage them with `zefir registries`).",
                            outcome.registries.join(", ")
                        )
                    },
                    outcome
                        .backup
                        .map(|b| format!(" Backup: {b}."))
                        .unwrap_or_default()
                )),
                Err(error) => Err(format!("installed, but {error}")),
            }
        }
    };
    let finished = match finished {
        Ok(message) => {
            let sender = updates.clone();
            let mut report = move |line: String| {
                let _ = sender.send(Update::Waiting(line));
            };
            match ready::finish(&options, ready.as_ref(), &mut report).await {
                None => Ok(message),
                Some(Ok(banner)) => Ok(format!("{message}\n\n{banner}")),
                Some(Err(error)) => Err(error),
            }
        }
        Err(error) => Err(error),
    };
    let _ = updates.send(Update::Finished(finished));
}

fn done_message(options: &InstallOptions) -> String {
    if options.dry_run {
        "Dry run: nothing was changed.".to_owned()
    } else {
        format!("{} is installed and running.", paths::service(options.mode))
    }
}

/// The raw options of the command line; the enrollment token comes from
/// `ZEFIR_ENROLL_TOKEN`, else `--token` when it was typed on the command line
/// (never from `ZEFIR_TOKEN`, the API token).
#[must_use]
pub fn raw_options(args: &InstallArgs, enroll_token: Option<String>) -> RawOptions {
    RawOptions {
        mode: args.mode,
        domain: args.domain.clone().unwrap_or_default(),
        acme_email: args.acme_email.clone().unwrap_or_default(),
        data_dir: args
            .data_dir
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        cp: args.cp.clone().unwrap_or_default(),
        token: enroll_token.unwrap_or_default(),
        ca_sha256: args.ca_sha256.clone().unwrap_or_default(),
        name: args.name.clone().unwrap_or_default(),
        tags: args.tags.clone().unwrap_or_default(),
        force: args.force,
        migrate: args.migrate.clone().unwrap_or_default(),
        nginx_port: args.nginx_port.map(|p| p.to_string()).unwrap_or_default(),
        dry_run: args.dry_run,
        no_domain: args.no_domain,
        skip_dns_check: args.skip_dns_check,
    }
}

/// Builds the migration executor of a confirmed configuration (its mode,
/// data directory and ACME email decide how it reaches the Control Plane and
/// Caddy).
pub type Executors = Arc<dyn Fn(&InstallOptions) -> Arc<dyn MigrationExecutor> + Send + Sync>;

/// How a migration on an agent node reaches the Control Plane's API (`--url`
/// or `ZEFIR_URL`, and `ZEFIR_TOKEN`, an admin API token).
#[derive(Clone, Default)]
pub struct ApiAccess {
    /// The API URL.
    pub url: Option<String>,
    /// The API token.
    pub token: Option<String>,
}

impl std::fmt::Debug for ApiAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiAccess")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The executors of this host ([`crate::migrate::Executor`]).
#[must_use]
pub fn system_executors(api: ApiAccess) -> Executors {
    Arc::new(move |options: &InstallOptions| {
        crate::migrate::system_executor(&crate::migrate::HostSettings {
            mode: options.mode,
            data_dir: options.data_dir.clone(),
            acme_email: options.acme_email.clone(),
            url: api.url.clone(),
            token: api.token.clone(),
            restart_service: true,
        })
    })
}

/// The host actions for a run: described only in a dry run.
#[must_use]
pub fn actions(dry_run: bool) -> Box<dyn HostActions> {
    if dry_run {
        Box::new(DryRunActions)
    } else {
        Box::new(SystemActions)
    }
}

/// Runs `zefir install`: the terminal interface when stdin and stdout are
/// terminals (and neither `--yes` nor `--no-tui` is given), the
/// non-interactive path otherwise. The final message (with the setup token)
/// is printed after the interface closes.
///
/// # Errors
///
/// Returns a [`CliError`] when a check fails, a value is invalid, the
/// installation fails, or (without a terminal) `--yes` is missing.
pub async fn run(
    args: &InstallArgs,
    enroll_token: Option<String>,
    api: ApiAccess,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let raw = raw_options(args, enroll_token);
    let probe: Arc<dyn HostProbe> = Arc::new(system::SystemProbe);
    let executor = system_executors(api);
    let ready: Arc<dyn ReadyProbe> = Arc::new(ready::SystemReady::default());
    let interactive = !args.yes
        && !args.no_tui
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();
    if interactive {
        let dry_run = raw.dry_run;
        let ended = tui::run(
            wizard::Wizard::new(raw),
            &probe,
            &executor,
            &ready,
            move || actions(dry_run),
        )?;
        if let Some(message) = ended.message {
            writeln!(out, "{message}")?;
            writeln!(out)?;
        }
        if let Some(command) = ended.command {
            writeln!(out, "Repeat this installation without the interface:")?;
            writeln!(out, "  {command}")?;
        }
        Ok(())
    } else {
        let actions = actions(raw.dry_run);
        batch::run(
            raw,
            args.yes,
            probe.as_ref(),
            &executor,
            ready,
            actions,
            out,
        )
        .await
    }
}
