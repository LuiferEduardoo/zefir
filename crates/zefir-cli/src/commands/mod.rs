//! One module per command group, and [`dispatch`], which runs a parsed command
//! line.
//!
//! Local commands (`login`, `logout`, `config`) work on the configuration file,
//! `install` and `migrate` on this host;
//! every other command resolves the profile into a [`Ctx`] holding an API
//! [`Client`] and the output streams.

mod auth;
mod backups;
mod builds;
mod catalog;
mod compose;
mod deploy;
mod logs;
mod migrate;
mod monitor;
mod nodes;
mod registries;
mod secrets;
mod services;
mod shedding;
mod update;

use std::io::Write;

use serde_json::Value;

use crate::cli::{Cli, Command, GlobalArgs};
use crate::client::{ApiError, Client};
use crate::config::{self, Resolved};
use crate::error::CliError;
use crate::output;

/// What a remote command needs: the API client, the output mode and streams.
pub struct Ctx<'a> {
    /// The API client.
    pub client: Client,
    /// The resolved profile.
    pub resolved: Resolved,
    /// `--json`: print raw responses.
    pub json: bool,
    /// Normal output.
    pub out: &'a mut dyn Write,
    /// Diagnostics (and a container's stderr lines in `logs`).
    pub err: &'a mut dyn Write,
}

impl<'a> Ctx<'a> {
    /// Resolves the profile and builds the client.
    ///
    /// # Errors
    ///
    /// Returns a configuration or URL error.
    pub fn connect(
        global: &GlobalArgs,
        out: &'a mut dyn Write,
        err: &'a mut dyn Write,
    ) -> Result<Self, CliError> {
        let resolved = config::resolve(&global.overrides())?;
        let client = Client::new(&resolved.url, resolved.token.clone())?;
        Ok(Self {
            client,
            resolved,
            json: global.json,
            out,
            err,
        })
    }

    /// Prints a raw response in `--json` mode.
    ///
    /// # Errors
    ///
    /// Returns the writer's error.
    pub fn print_json(&mut self, value: &Value) -> Result<(), CliError> {
        output::write_json(self.out, value)?;
        Ok(())
    }
}

/// The body of a response that must have one.
fn body(value: Option<Value>) -> Result<Value, ApiError> {
    value.ok_or_else(|| ApiError::Decode {
        url: "the server".to_owned(),
        message: "empty response body".to_owned(),
    })
}

/// Runs a parsed command line.
///
/// # Errors
///
/// Returns the command's [`CliError`].
pub async fn dispatch(cli: Cli, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), CliError> {
    let Cli { global, command } = cli;
    match command {
        Command::Login(args) => auth::login(&global, &args, out).await,
        Command::Logout => auth::logout(&global, out),
        Command::Config(command) => auth::config(&global, command, out),
        Command::Whoami => auth::whoami(&mut Ctx::connect(&global, out, err)?).await,
        Command::Projects { command } => {
            services::projects(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Ps(args) => services::list(&mut Ctx::connect(&global, out, err)?, &args).await,
        Command::Services(command) => {
            services::run(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Start(args) => {
            let ctx = &mut Ctx::connect(&global, out, err)?;
            services::action(ctx, &args.target, args.node.as_deref(), "start").await
        }
        Command::Stop(args) => {
            let ctx = &mut Ctx::connect(&global, out, err)?;
            services::action(ctx, &args.target, args.node.as_deref(), "stop").await
        }
        Command::Restart(args) => {
            let ctx = &mut Ctx::connect(&global, out, err)?;
            services::action(ctx, &args.target, args.node.as_deref(), "restart").await
        }
        Command::Deploy(args) if args.from_git => {
            builds::deploy_from_git(&mut Ctx::connect(&global, out, err)?, &args).await
        }
        Command::Deploy(args) => deploy::deploy(&mut Ctx::connect(&global, out, err)?, &args).await,
        Command::Builds(command) => {
            builds::run(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Rollback(args) => {
            deploy::rollback(&mut Ctx::connect(&global, out, err)?, &args).await
        }
        Command::Deployments(command) => {
            deploy::deployments(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Rollouts(command) => {
            deploy::rollouts(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Releases(args) => {
            deploy::releases(&mut Ctx::connect(&global, out, err)?, &args.target).await
        }
        Command::Logs(args) => logs::logs(&mut Ctx::connect(&global, out, err)?, &args).await,
        Command::Events(args) => logs::events(&mut Ctx::connect(&global, out, err)?, &args).await,
        Command::Secrets(command) => {
            secrets::run(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Registries(command) => {
            registries::run(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Backups(command) => {
            backups::run(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Compose(command) => {
            compose::run(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Catalog(command) => {
            catalog::run(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Health(args) => {
            monitor::health(&mut Ctx::connect(&global, out, err)?, &args).await
        }
        Command::Metrics(args) => {
            monitor::metrics(&mut Ctx::connect(&global, out, err)?, &args).await
        }
        Command::Alerts(command) => {
            monitor::alerts(&mut Ctx::connect(&global, out, err)?, command).await
        }
        Command::Shedding(args) => shedding::run(&mut Ctx::connect(&global, out, err)?, args).await,
        Command::Nodes(command) => nodes::run(&mut Ctx::connect(&global, out, err)?, command).await,
        Command::Install(args) => {
            let token = std::env::var("ZEFIR_ENROLL_TOKEN")
                .ok()
                .filter(|t| !t.is_empty())
                .or_else(|| {
                    global
                        .token
                        .clone()
                        .filter(|_| global.token_on_command_line)
                });
            // A migration on an agent node reaches the Control Plane with an
            // admin API token from `ZEFIR_TOKEN` (never the enrollment token).
            let api = crate::install::ApiAccess {
                url: global.url.clone(),
                token: std::env::var("ZEFIR_TOKEN").ok().filter(|t| !t.is_empty()),
            };
            crate::install::run(&args, token, api, out).await
        }
        Command::Migrate(command) => migrate::run(&global, command, out).await,
        Command::Update(crate::cli::UpdateCommand::ApplyStaged(args)) => {
            crate::updater::apply_staged(&args, err).await
        }
        Command::Update(command) => {
            update::run(&mut Ctx::connect(&global, out, err)?, command).await
        }
    }
}
