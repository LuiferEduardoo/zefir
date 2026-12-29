//! The `clap` command tree of `zefir`. See `docs/cli.md` for the user guide.

use std::path::PathBuf;
use std::time::Duration;

use clap::parser::ValueSource;
use clap::{ArgMatches, Args, CommandFactory as _, FromArgMatches as _, Parser, Subcommand};

use crate::config::Overrides;
use crate::install::options::Mode;
use crate::target::{RolloutTarget, SecretScope, ServiceRef};
use crate::time::parse_duration;

/// `zefir`: manage services on a Zefir Control Plane from the command line.
#[derive(Debug, Parser)]
#[command(
    name = "zefir",
    version,
    about = "Command-line client of the Zefir Control Plane",
    long_about = "Command-line client of the Zefir Control Plane: list, deploy, roll back, \
                  start/stop/restart services, stream logs, manage secrets, registry credentials, backups and nodes, \
                  and watch health, metrics, alerts and Priority Shedding.\n\n\
                  Start with `zefir login --url https://zefir.example.com`.",
    propagate_version = true
)]
pub struct Cli {
    /// Options shared by every command.
    #[command(flatten)]
    pub global: GlobalArgs,
    /// The command to run.
    #[command(subcommand)]
    pub command: Command,
}

/// Options accepted by every command.
#[derive(Debug, Clone, Default, Args)]
pub struct GlobalArgs {
    /// Configuration file [default: ~/.config/zefir/config.toml].
    #[arg(long, global = true, env = "ZEFIR_CLI_CONFIG", value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// Profile of the configuration file to use [default: `default_profile`, else "default"].
    #[arg(long, global = true, env = "ZEFIR_PROFILE", value_name = "NAME")]
    pub profile: Option<String>,
    /// Control Plane URL, overriding the profile's.
    #[arg(long, global = true, env = "ZEFIR_URL", value_name = "URL")]
    pub url: Option<String>,
    /// API token, overriding the profile's.
    #[arg(
        long,
        global = true,
        env = "ZEFIR_TOKEN",
        hide_env_values = true,
        value_name = "TOKEN"
    )]
    pub token: Option<String>,
    /// Print the raw JSON responses of the API instead of tables.
    #[arg(long, global = true)]
    pub json: bool,
    /// `--token` was typed on the command line (not taken from `ZEFIR_TOKEN`):
    /// only then is it `zefir install`'s enrollment token.
    #[arg(skip)]
    pub token_on_command_line: bool,
}

impl Cli {
    /// Parses the process's arguments (exits on a usage error).
    #[must_use]
    pub fn parse_args() -> Self {
        let matches = Self::command().get_matches();
        Self::from_matches(&matches).unwrap_or_else(|e| e.exit())
    }

    /// Parses `argv` like [`Self::parse_args`].
    ///
    /// # Errors
    ///
    /// Returns `clap`'s usage error.
    pub fn try_parse_args_from<I, T>(argv: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let matches = Self::command().try_get_matches_from(argv)?;
        Self::from_matches(&matches)
    }

    fn from_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let mut cli = Self::from_arg_matches(matches)?;
        // Global arguments typed after the subcommand are propagated up.
        cli.global.token_on_command_line =
            matches.value_source("token") == Some(ValueSource::CommandLine);
        Ok(cli)
    }
}

impl GlobalArgs {
    /// The overrides to apply to the configured profile.
    #[must_use]
    pub fn overrides(&self) -> Overrides<'_> {
        Overrides {
            config: self.config.as_deref(),
            profile: self.profile.as_deref(),
            url: self.url.as_deref(),
            token: self.token.as_deref(),
        }
    }
}

/// Every command.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Save a server URL and API token in a profile (checks them first).
    Login(LoginArgs),
    /// Remove the saved token of a profile (the token stays valid on the server).
    Logout,
    /// Show who the configured token authenticates as.
    Whoami,
    /// Inspect and edit the configuration file.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// List projects (same as `projects list`) or set their display name.
    Projects {
        /// What to do; lists the projects when omitted.
        #[command(subcommand)]
        command: Option<ProjectsCommand>,
    },
    /// List services with their state and health (same as `services list`).
    Ps(PsArgs),
    /// List or inspect services.
    #[command(subcommand)]
    Services(ServicesCommand),
    /// Start a service (on every node it is placed on, or one).
    Start(NodeTargetArgs),
    /// Stop a service (its domains answer 503).
    Stop(NodeTargetArgs),
    /// Restart a service.
    Restart(NodeTargetArgs),
    /// Deploy an image to a service (blue-green), or build its GitHub source
    /// on the server and deploy it (`--from-git`).
    Deploy(DeployArgs),
    /// Roll a service back to a previous release.
    Rollback(RollbackArgs),
    /// List or inspect deployments.
    #[command(subcommand)]
    Deployments(DeploymentsCommand),
    /// Inspect rollouts (a deploy or rollback across a service's nodes).
    #[command(subcommand)]
    Rollouts(RolloutsCommand),
    /// List and inspect builds of services built from GitHub, and stream
    /// their logs.
    #[command(subcommand)]
    Builds(BuildsCommand),
    /// List a service's releases (rollback targets), newest first.
    Releases(TargetArgs),
    /// Print a service's container output.
    Logs(LogsArgs),
    /// Manage secrets (values are write-only).
    #[command(subcommand)]
    Secrets(SecretsCommand),
    /// Manage private container registry credentials (passwords are
    /// write-only).
    #[command(subcommand)]
    Registries(RegistriesCommand),
    /// Back up databases, restore them, and manage backup policies and
    /// destinations.
    #[command(subcommand)]
    Backups(BackupsCommand),
    /// Browse the one-click service catalog and deploy a template as a new
    /// project.
    #[command(subcommand)]
    Catalog(CatalogCommand),
    /// Import a Docker Compose file as a new project (admin).
    #[command(subcommand)]
    Compose(ComposeCommand),
    /// Show the health of every monitored service, or of one.
    Health(HealthArgs),
    /// Show host or service metrics over a time range.
    Metrics(MetricsArgs),
    /// Show alert history.
    #[command(subcommand)]
    Alerts(AlertsCommand),
    /// Inspect and control Priority Shedding.
    Shedding(SheddingArgs),
    /// Manage the nodes of the fleet and their enrollment tokens.
    #[command(subcommand)]
    Nodes(NodesCommand),
    /// Stream live events (health changes, alerts, shedding…).
    Events(EventsArgs),
    /// Install Zefir on this server (interactive without flags; run as root).
    #[command(long_about = INSTALL_ABOUT)]
    Install(InstallArgs),
    /// Undo or finish a migration from Docker + nginx (run as root on the
    /// migrated server).
    #[command(subcommand)]
    Migrate(MigrateCommand),
    /// Self-update: check for and apply new Zefir releases.
    #[command(subcommand)]
    Update(UpdateCommand),
}

/// `zefir update …`.
#[derive(Debug, Clone, Subcommand)]
pub enum UpdateCommand {
    /// Show the running and latest versions, the settings, the last update
    /// and the agents of the fleet.
    Status,
    /// Ask GitHub for the latest release now.
    Check,
    /// Apply the latest release now (or update the agents that lag when the
    /// Control Plane is up to date).
    Apply {
        /// Do not ask for confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Show or change the update mode and the maintenance window.
    Settings {
        /// `automatic` (inside the window), `notify` (the default) or `off`.
        #[arg(long)]
        mode: Option<String>,
        /// The daily maintenance window in UTC, `HH:MM-HH:MM` (may wrap
        /// midnight).
        #[arg(long, value_name = "HH:MM-HH:MM")]
        window: Option<String>,
    },
    /// Apply the update requested by the Control Plane or the agent (run as
    /// root by `zefir-updater.service`; see docs/updates.md).
    ApplyStaged(ApplyStagedArgs),
}

/// Options of `zefir update apply-staged` (the defaults are the installed
/// paths; the flags exist for tests and mirrors).
#[derive(Debug, Clone, Default, Args)]
pub struct ApplyStagedArgs {
    /// The request file [default: /var/lib/zefir/update/request].
    #[arg(long, value_name = "PATH")]
    pub request: Option<PathBuf>,
    /// The updater's directory (status.json, staging) [default:
    /// /var/lib/zefir-updater].
    #[arg(long, value_name = "DIR")]
    pub state_dir: Option<PathBuf>,
    /// Where the Zefir binaries are installed [default: /usr/local/bin].
    #[arg(long, value_name = "DIR")]
    pub bin_dir: Option<PathBuf>,
    /// Base URL of the releases (https:// or file://) [default: the GitHub
    /// releases of LuiferEduardoo/zefir].
    #[arg(long, value_name = "URL")]
    pub release_url: Option<String>,
    /// The Control Plane configuration, for its health URL [default:
    /// /etc/zefir/zefir.toml].
    #[arg(long, value_name = "PATH")]
    pub control_config: Option<PathBuf>,
}

/// `zefir projects …`.
#[derive(Debug, Clone, Subcommand)]
pub enum ProjectsCommand {
    /// List projects with their display name.
    #[command(visible_alias = "ls")]
    List,
    /// Set the display name shown for a project (the project name, used in
    /// container names, webhook URLs and `project/service` targets, never
    /// changes).
    Rename {
        /// Project name.
        project: String,
        /// The new display name (1-64 characters).
        #[arg(value_name = "DISPLAY_NAME", required_unless_present = "clear")]
        display_name: Option<String>,
        /// Remove the display name instead (the project name is shown).
        #[arg(long, conflicts_with = "display_name")]
        clear: bool,
    },
}

/// `zefir migrate …`.
#[derive(Debug, Subcommand)]
pub enum MigrateCommand {
    /// Undo a migration: delete the Zefir services it created (never their
    /// volumes), stop Caddy if the migration started it, start the old
    /// containers again, restore nginx's files and start or reload nginx.
    Rollback(MigrateArgs),
    /// Remove the old containers of the migrated services (stopped since the
    /// migration). Their volumes, images and nginx's files stay.
    Finalize(MigrateArgs),
}

/// Options of `zefir migrate rollback` and `finalize`.
#[derive(Debug, Clone, Default, Args)]
pub struct MigrateArgs {
    /// The migration's backup directory [default: the latest under
    /// <data-dir>/migration].
    #[arg(long, value_name = "DIR")]
    pub backup: Option<PathBuf>,
    /// The data directory [default: /var/lib/zefir].
    #[arg(long, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,
    /// Do not ask for confirmation.
    #[arg(long, short = 'y')]
    pub yes: bool,
}

const INSTALL_ABOUT: &str = "Install Zefir on this server: all-in-one (the Control Plane with the \
embedded agent) or an agent joining an existing Control Plane. With a terminal it runs a \
full-screen installer (checks, configuration, migration of Docker + nginx sites, summary, \
progress); with --yes, --no-tui or without a terminal it runs from the flags. Nothing changes \
before the summary is confirmed (or --yes). The enrollment token comes from ZEFIR_ENROLL_TOKEN \
(or --token on the command line; ZEFIR_TOKEN is never used for it). See docs/installation.md.";

/// `zefir install`.
#[allow(clippy::struct_excessive_bools)] // Independent command-line flags.
#[derive(Debug, Clone, Default, Args)]
pub struct InstallArgs {
    /// all-in-one: the Control Plane with the embedded agent; agent: a node
    /// of an existing Control Plane.
    #[arg(long, value_enum)]
    pub mode: Option<Mode>,
    /// The Control Plane's domain (all-in-one): the dashboard is published
    /// on https://<HOST>/ with a Let's Encrypt certificate, and agents dial
    /// it. Its A record must point to this server.
    #[arg(long, value_name = "HOST")]
    pub domain: Option<String>,
    /// All-in-one without a domain: the dashboard stays on 127.0.0.1:8443
    /// (reach it through an SSH tunnel).
    #[arg(long, conflicts_with = "domain")]
    pub no_domain: bool,
    /// Do not check that the domain resolves to this server.
    #[arg(long)]
    pub skip_dns_check: bool,
    /// ACME (Let's Encrypt) account email for Caddy.
    #[arg(long, value_name = "EMAIL")]
    pub acme_email: Option<String>,
    /// The data directory [default: /var/lib/zefir].
    #[arg(long, value_name = "DIR")]
    pub data_dir: Option<PathBuf>,
    /// The Control Plane's gRPC URL, `https://host[:port]` (agent).
    #[arg(long = "cp", value_name = "URL")]
    pub cp: Option<String>,
    /// SHA-256 fingerprint of the fleet CA (agent).
    #[arg(long = "ca-sha256", value_name = "HEX")]
    pub ca_sha256: Option<String>,
    /// The node name, if the token does not set it (agent).
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
    /// Placement tags, comma-separated, if the token does not set them (agent).
    #[arg(long, value_name = "A,B")]
    pub tags: Option<String>,
    /// Enroll again although this node is already enrolled (agent).
    #[arg(long)]
    pub force: bool,
    /// Containers to migrate from Docker + nginx: all, none, or container
    /// names (or project/service) separated by commas [default: none].
    #[arg(long, value_name = "all|none|NAMES")]
    pub migrate: Option<String>,
    /// Port nginx keeps serving the sites that are not migrated on, behind
    /// Caddy (not 80 or 443): on the `zefir-edge` network's gateway address
    /// for a host nginx, inside the container for an nginx container
    /// [default: 8080].
    #[arg(long, value_name = "PORT")]
    pub nginx_port: Option<u16>,
    /// Apply without asking (non-interactive).
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Print what would change instead of changing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Never start the full-screen interface, even on a terminal.
    #[arg(long)]
    pub no_tui: bool,
}

/// `zefir login`.
#[derive(Debug, Clone, Args)]
pub struct LoginArgs {
    /// Read the token from standard input instead of prompting.
    #[arg(long)]
    pub token_stdin: bool,
}

/// `zefir config …`.
#[derive(Debug, Clone, Subcommand)]
pub enum ConfigCommand {
    /// Print the configuration file path.
    Path,
    /// List the profiles (tokens are masked).
    Show,
    /// Make a profile the default.
    Use {
        /// Profile name.
        profile: String,
    },
    /// Delete a profile.
    Remove {
        /// Profile name.
        profile: String,
    },
}

/// A `<project>/<service>` argument.
#[derive(Debug, Clone, Args)]
pub struct TargetArgs {
    /// The service, as `<project>/<service>`.
    #[arg(value_name = "PROJECT/SERVICE")]
    pub target: ServiceRef,
}

/// A `<project>/<service>` argument and an optional node.
#[derive(Debug, Clone, Args)]
pub struct NodeTargetArgs {
    /// The service, as `<project>/<service>`.
    #[arg(value_name = "PROJECT/SERVICE")]
    pub target: ServiceRef,
    /// Only on this node [default: every node the service is placed on].
    #[arg(long, value_name = "NAME")]
    pub node: Option<String>,
}

/// `zefir ps` / `zefir services list`.
#[derive(Debug, Clone, Args)]
pub struct PsArgs {
    /// Only this project's services.
    pub project: Option<String>,
}

/// `zefir services …`.
#[derive(Debug, Clone, Subcommand)]
pub enum ServicesCommand {
    /// List services with their state and health.
    #[command(visible_alias = "ls")]
    List(PsArgs),
    /// Show a service's configuration and health.
    Show(TargetArgs),
}

/// Options to wait for a rollout to finish.
#[derive(Debug, Clone, Args)]
pub struct FollowArgs {
    /// Wait for the rollout to finish on every node, printing each node's
    /// progress; exits with status 1 unless every deployment succeeded.
    #[arg(short, long)]
    pub follow: bool,
    /// Give up following after this long (e.g. 10m); the rollout continues.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration, requires = "follow")]
    pub timeout: Option<Duration>,
    /// How often to poll the rollout while following.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration, default_value = "1s")]
    pub poll_interval: Duration,
}

/// `zefir deploy`.
#[derive(Debug, Clone, Args)]
pub struct DeployArgs {
    /// The service, as `<project>/<service>`.
    #[arg(value_name = "PROJECT/SERVICE")]
    pub target: ServiceRef,
    /// Image to deploy [default: the service's configured image].
    #[arg(long, short, conflicts_with = "from_git")]
    pub image: Option<String>,
    /// Build the service's GitHub source on the server (the branch's latest
    /// commit, or `--commit`), then deploy the image.
    #[arg(long)]
    pub from_git: bool,
    /// The commit (SHA or ref) to build [default: the branch's latest].
    #[arg(long, value_name = "SHA", requires = "from_git")]
    pub commit: Option<String>,
    /// Build only: do not deploy the image.
    #[arg(long, requires = "from_git", conflicts_with = "targets")]
    pub no_deploy: bool,
    /// Only some of the service's nodes: `node=<name>` (repeat for several
    /// nodes) or `tag=<tag>` (repeat: nodes with all the tags) [default:
    /// every node its placement selects].
    #[arg(long = "target", value_name = "node=NAME|tag=TAG")]
    pub targets: Vec<RolloutTarget>,
    /// Following options.
    #[command(flatten)]
    pub follow: FollowArgs,
}

/// `zefir rollback`.
#[derive(Debug, Clone, Args)]
pub struct RollbackArgs {
    /// The service, as `<project>/<service>`.
    #[arg(value_name = "PROJECT/SERVICE")]
    pub target: ServiceRef,
    /// Release to roll back to (see `zefir releases`) [default: the previous one].
    #[arg(long, value_name = "ID")]
    pub release: Option<String>,
    /// Only some of the service's nodes, as for `deploy --target`.
    #[arg(long = "target", value_name = "node=NAME|tag=TAG")]
    pub targets: Vec<RolloutTarget>,
    /// Following options.
    #[command(flatten)]
    pub follow: FollowArgs,
}

/// `zefir deployments …`.
#[derive(Debug, Clone, Subcommand)]
pub enum DeploymentsCommand {
    /// List recent deployments, newest first.
    #[command(visible_alias = "ls")]
    List {
        /// Only this service's deployments (`<project>/<service>`).
        #[arg(value_name = "PROJECT/SERVICE")]
        target: Option<ServiceRef>,
        /// How many to list.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// Show a deployment and its progress events.
    Show {
        /// Deployment id.
        id: String,
    },
}

/// `zefir rollouts …`.
#[derive(Debug, Clone, Subcommand)]
pub enum RolloutsCommand {
    /// Show a rollout and the deployment on each of its nodes.
    Show {
        /// Rollout id.
        id: String,
    },
}

/// `zefir builds …`.
#[derive(Debug, Clone, Subcommand)]
pub enum BuildsCommand {
    /// List recent builds, newest first.
    #[command(visible_alias = "ls")]
    List {
        /// Only this service's builds (`<project>/<service>`).
        #[arg(value_name = "PROJECT/SERVICE")]
        target: Option<ServiceRef>,
        /// How many to list.
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// Show a build: commit, image, status, error.
    Show {
        /// Build id.
        id: String,
    },
    /// Print a build's log; a running build's is followed until it ends.
    Logs {
        /// Build id.
        id: String,
    },
}

/// `zefir logs`.
#[derive(Debug, Clone, Args)]
pub struct LogsArgs {
    /// The service, as `<project>/<service>`.
    #[arg(value_name = "PROJECT/SERVICE")]
    pub target: ServiceRef,
    /// Keep streaming new output (until the container stops or Ctrl-C).
    #[arg(short, long)]
    pub follow: bool,
    /// Only the last N existing lines [server default: 200].
    #[arg(short = 'n', long, value_name = "N", value_parser = clap::value_parser!(u32).range(0..=10_000))]
    pub tail: Option<u32>,
    /// Only output after this time: a duration ago (10m, 1h) or a Unix timestamp in ms.
    #[arg(long, value_name = "WHEN")]
    pub since: Option<String>,
    /// Prefix each line with its UTC timestamp.
    #[arg(short, long)]
    pub timestamps: bool,
    /// Only this node's output [default: every node's, merged, each line
    /// prefixed with its node when there are several].
    #[arg(long, value_name = "NAME")]
    pub node: Option<String>,
}

/// `zefir catalog …`.
#[derive(Debug, Clone, Subcommand)]
pub enum CatalogCommand {
    /// List the templates.
    #[command(visible_alias = "ls")]
    List {
        /// Only this category (`database`, `cms`, `monitoring`, …).
        #[arg(long, short)]
        category: Option<String>,
        /// Only templates whose id, name, description or tags contain this
        /// text.
        #[arg(long, short)]
        search: Option<String>,
    },
    /// Show a template: its services, inputs and notes.
    Show {
        /// Template id (`postgresql`, `wordpress`, …).
        id: String,
    },
    /// Create a new project from a template and deploy its services in
    /// dependency order. Prints the generated secrets once.
    Deploy(CatalogDeployArgs),
}

/// `zefir catalog deploy`.
#[derive(Debug, Clone, Args)]
pub struct CatalogDeployArgs {
    /// Template id.
    pub id: String,
    /// Name (slug) of the project to create; it must not exist.
    pub project: String,
    /// Hostname of the public service (templates with a web interface).
    #[arg(long, short)]
    pub domain: Option<String>,
    /// Display name of the project [default: the template's name].
    #[arg(long)]
    pub name: Option<String>,
    /// Place every service on this node [default: the default node].
    #[arg(long, value_name = "NAME")]
    pub node: Option<String>,
    /// A template input, as `key=value` (repeatable).
    #[arg(long = "input", short = 'i', value_name = "KEY=VALUE")]
    pub inputs: Vec<String>,
    /// Following the deployments.
    #[command(flatten)]
    pub follow: FollowArgs,
}

/// `zefir compose …`.
#[derive(Debug, Clone, Subcommand)]
pub enum ComposeCommand {
    /// Show what a Docker Compose file would become, creating nothing. Fails if
    /// the file cannot be imported as it is.
    Preview {
        /// The file and the decisions about it.
        #[command(flatten)]
        file: ComposeFileArgs,
        /// Name (slug) of the project [default: the file's directory].
        #[arg(long)]
        project: Option<String>,
    },
    /// Create a new project from a Docker Compose file and deploy its services
    /// in order. Shows the preview and asks first.
    Import(ComposeImportArgs),
}

/// `zefir compose import`.
#[derive(Debug, Clone, Args)]
pub struct ComposeImportArgs {
    /// The file and the decisions about it.
    #[command(flatten)]
    pub file: ComposeFileArgs,
    /// Name (slug) of the project to create; it must not exist.
    pub project: String,
    /// Display name of the project.
    #[arg(long)]
    pub name: Option<String>,
    /// Do not ask before creating the project.
    #[arg(long, short)]
    pub yes: bool,
    /// Following the deployments.
    #[command(flatten)]
    pub follow: FollowArgs,
}

/// A Compose file and the decisions about it.
#[derive(Debug, Clone, Args)]
pub struct ComposeFileArgs {
    /// The Compose file. `.env` and the env files it names are read from its
    /// directory.
    pub file: PathBuf,
    /// A domain of a service, as `service=host` or `service=host/path`
    /// (repeatable).
    #[arg(long = "domain", short, value_name = "SERVICE=DOMAIN")]
    pub domains: Vec<String>,
    /// The port a service listens on, as `service=port` (repeatable).
    #[arg(long = "port", value_name = "SERVICE=PORT")]
    pub ports: Vec<String>,
    /// The port that tells whether a service is ready, as `service=port`; 0 for
    /// none (repeatable).
    #[arg(long = "probe-port", value_name = "SERVICE=PORT")]
    pub probe_ports: Vec<String>,
    /// Store a variable as a sealed secret (repeatable).
    #[arg(long = "secret", value_name = "SERVICE/VARIABLE")]
    pub secrets: Vec<String>,
    /// Store a variable in plain text although it looks like a credential
    /// (repeatable).
    #[arg(long = "plain", value_name = "SERVICE/VARIABLE")]
    pub plain: Vec<String>,
    /// Replace a relative path of the file by a volume that starts empty
    /// (repeatable).
    #[arg(long = "empty-volume", value_name = "PATH")]
    pub empty_volumes: Vec<String>,
    /// Let the services use this path of the server (repeatable).
    #[arg(long = "allow-host-path", value_name = "PATH")]
    pub host_paths: Vec<String>,
    /// Import the services of a profile of the file too (repeatable).
    #[arg(long = "with-profile", value_name = "NAME")]
    pub profiles: Vec<String>,
    /// Read an env file the Compose file names (or `.env`) from another path
    /// (repeatable).
    #[arg(long = "env-file", value_name = "NAME=PATH")]
    pub env_files: Vec<String>,
    /// Place every service on this node [default: the default node].
    #[arg(long, value_name = "NAME")]
    pub node: Option<String>,
}

/// `zefir registries …`.
#[derive(Debug, Clone, Subcommand)]
pub enum RegistriesCommand {
    /// List the registry credentials (host and username, never the password).
    #[command(visible_alias = "ls")]
    List,
    /// Add or replace the credential of a registry. The password (or token)
    /// is read from standard input when it is not a terminal (or with
    /// --password-stdin), otherwise prompted without echo; it is never taken
    /// from the command line.
    Add {
        /// Registry host (`ghcr.io`, `registry.example.com:5000`, `docker.io`).
        host: String,
        /// The registry account (for `ghcr.io`, the GitHub user owning the
        /// token).
        #[arg(long, short = 'u')]
        username: String,
        /// Read the password from standard input even when it is a terminal.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Remove the credential of a registry.
    #[command(visible_alias = "rm")]
    Remove {
        /// Registry host.
        host: String,
    },
}

/// `zefir backups …`.
#[derive(Debug, Clone, Subcommand)]
pub enum BackupsCommand {
    /// List backups and restores, newest first (deleted services included).
    #[command(visible_alias = "ls")]
    List {
        /// Only those of `<project>` or `<project>/<service>`.
        #[arg(value_name = "PROJECT[/SERVICE]")]
        scope: Option<SecretScope>,
        /// How many to show.
        #[arg(long, short = 'n', default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=500))]
        limit: u32,
    },
    /// Back up now with a policy of the service (one backup per node).
    Run {
        /// The service, as `<project>/<service>`.
        #[arg(value_name = "PROJECT/SERVICE")]
        target: ServiceRef,
        /// Id of the policy (needed when the service has several).
        #[arg(long, value_name = "ID")]
        policy: Option<String>,
        /// Following options.
        #[command(flatten)]
        follow: BackupFollowArgs,
    },
    /// Replace a service's database with a backup. Asks for the name of the
    /// service first; the current data is backed up before anything changes.
    Restore(RestoreArgs),
    /// Delete a backup and its file.
    #[command(visible_alias = "rm")]
    Delete {
        /// Id of the backup.
        id: String,
        /// Remove only the record, for a file that can no longer be reached.
        #[arg(long)]
        forget: bool,
    },
    /// Manage what is backed up, where and when.
    #[command(subcommand)]
    Policies(PoliciesCommand),
    /// Manage S3-compatible destinations (secret keys are write-only).
    #[command(subcommand)]
    Destinations(DestinationsCommand),
}

/// Options to wait for a backup or a restore.
#[derive(Debug, Clone, Args)]
pub struct BackupFollowArgs {
    /// Wait until it ends; exits with status 1 if it fails.
    #[arg(short, long)]
    pub follow: bool,
    /// Give up following after this long (e.g. 10m); it goes on.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration, requires = "follow")]
    pub timeout: Option<Duration>,
    /// How often to ask while following.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration, default_value = "1s")]
    pub poll_interval: Duration,
}

/// `zefir backups restore`.
#[derive(Debug, Clone, Args)]
pub struct RestoreArgs {
    /// Id of the backup (see `zefir backups list`).
    pub id: String,
    /// Restore into this service [default: the one the backup is of].
    #[arg(long, value_name = "PROJECT/SERVICE")]
    pub into: Option<ServiceRef>,
    /// Name of the service whose database is replaced, instead of being asked
    /// for it.
    #[arg(long, value_name = "PROJECT/SERVICE")]
    pub confirm: Option<String>,
    /// Do not back up the current data first: it cannot be recovered.
    #[arg(long)]
    pub no_safety_backup: bool,
    /// Following options.
    #[command(flatten)]
    pub follow: BackupFollowArgs,
}

/// `zefir backups policies …`.
#[derive(Debug, Clone, Subcommand)]
pub enum PoliciesCommand {
    /// List the policies of a service.
    #[command(visible_alias = "ls")]
    List {
        /// The service, as `<project>/<service>`.
        #[arg(value_name = "PROJECT/SERVICE")]
        target: ServiceRef,
    },
    /// Add a policy. What is not given is taken from the service's image and
    /// variables, and printed.
    Add(AddPolicyArgs),
    /// Remove a policy; its backups stay.
    #[command(visible_alias = "rm")]
    Remove {
        /// Id of the policy.
        id: String,
    },
}

/// `zefir backups policies add`.
#[derive(Debug, Clone, Args)]
pub struct AddPolicyArgs {
    /// The service, as `<project>/<service>`.
    #[arg(value_name = "PROJECT/SERVICE")]
    pub target: ServiceRef,
    /// Database engine.
    #[arg(long, value_parser = ["postgres", "mysql", "mariadb", "mongodb"])]
    pub engine: Option<String>,
    /// Database to save.
    #[arg(long, short)]
    pub database: Option<String>,
    /// Save every database (MongoDB only).
    #[arg(long, conflicts_with = "database")]
    pub all_databases: bool,
    /// Database user.
    #[arg(long, short = 'u')]
    pub username: Option<String>,
    /// Name of the secret holding its password (never the password).
    #[arg(long, value_name = "KEY")]
    pub password_key: Option<String>,
    /// `local` (the node's disk: lost with the server) or the name of a
    /// destination.
    #[arg(long, default_value = "local")]
    pub destination: String,
    /// `manual`, `daily HH:MM` or `weekly <day> HH:MM`, in UTC.
    #[arg(long, default_value = "daily 03:00")]
    pub schedule: String,
    /// Scheduled backups kept on each node.
    #[arg(long, default_value_t = 7)]
    pub keep: u32,
}

/// `zefir backups destinations …`.
#[derive(Debug, Clone, Subcommand)]
pub enum DestinationsCommand {
    /// List the destinations (never their secret key).
    #[command(visible_alias = "ls")]
    List,
    /// Add an S3-compatible bucket. The secret access key is read from
    /// standard input when it is not a terminal (or with --secret-stdin),
    /// otherwise prompted without echo.
    Add(AddDestinationArgs),
    /// Remove a destination that nothing uses.
    #[command(visible_alias = "rm")]
    Remove {
        /// Name or id of the destination.
        destination: String,
    },
}

/// `zefir backups destinations add`.
#[derive(Debug, Clone, Args)]
pub struct AddDestinationArgs {
    /// Name of the destination.
    pub name: String,
    /// `https://` URL of the S3 API, without the bucket.
    #[arg(long, value_name = "URL")]
    pub endpoint: String,
    /// Region (`auto` when the provider has none).
    #[arg(long, default_value = "auto")]
    pub region: String,
    /// Bucket name.
    #[arg(long)]
    pub bucket: String,
    /// Folder inside the bucket.
    #[arg(long)]
    pub prefix: Option<String>,
    /// Access key id.
    #[arg(long)]
    pub access_key_id: String,
    /// Read the secret access key from standard input even when it is a
    /// terminal.
    #[arg(long)]
    pub secret_stdin: bool,
    /// Put the bucket in the host name instead of the path.
    #[arg(long)]
    pub virtual_host: bool,
}

/// `zefir secrets …`.
#[derive(Debug, Clone, Subcommand)]
pub enum SecretsCommand {
    /// List the secret keys of a project or service (never values).
    #[command(visible_alias = "ls")]
    List {
        /// `<project>` or `<project>/<service>`.
        #[arg(value_name = "PROJECT[/SERVICE]")]
        scope: SecretScope,
    },
    /// Set a secret. The value is read from standard input when it is not a
    /// terminal (or with --stdin), otherwise prompted without echo; it is never
    /// taken from the command line.
    Set {
        /// `<project>` or `<project>/<service>`.
        #[arg(value_name = "PROJECT[/SERVICE]")]
        scope: SecretScope,
        /// Secret key (e.g. `DATABASE_URL`).
        key: String,
        /// Read the value from standard input even when it is a terminal.
        #[arg(long)]
        stdin: bool,
    },
    /// Delete a secret.
    #[command(visible_alias = "rm")]
    Unset {
        /// `<project>` or `<project>/<service>`.
        #[arg(value_name = "PROJECT[/SERVICE]")]
        scope: SecretScope,
        /// Secret key.
        key: String,
    },
}

/// `zefir health`.
#[derive(Debug, Clone, Args)]
pub struct HealthArgs {
    /// Only this service (`<project>/<service>`).
    #[arg(value_name = "PROJECT/SERVICE")]
    pub target: Option<ServiceRef>,
    /// The node to ask [default: the default node, or the only node the
    /// service runs on].
    #[arg(long, value_name = "NAME")]
    pub node: Option<String>,
}

/// `zefir metrics`.
#[derive(Debug, Clone, Args)]
pub struct MetricsArgs {
    /// A service (`<project>/<service>`) [default: the host].
    #[arg(value_name = "PROJECT/SERVICE")]
    pub target: Option<ServiceRef>,
    /// Start of the range: a duration ago (1h) or a Unix timestamp in ms [server default: 15m].
    #[arg(long, value_name = "WHEN")]
    pub since: Option<String>,
    /// `raw` (last hour) or `1m` (rollups) [default: by range].
    #[arg(long, value_parser = ["raw", "1m"])]
    pub resolution: Option<String>,
    /// The node whose host (or whose container of the service) to show
    /// [default: the default node, or the only node the service runs on].
    #[arg(long, value_name = "NAME")]
    pub node: Option<String>,
}

/// `zefir alerts …`.
#[derive(Debug, Clone, Subcommand)]
pub enum AlertsCommand {
    /// List alerts, newest first.
    #[command(visible_alias = "ls")]
    List {
        /// Only alerts still firing.
        #[arg(long)]
        open: bool,
        /// How many to list.
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=500))]
        limit: u32,
    },
}

/// `zefir shedding [--node NAME] …`.
#[derive(Debug, Clone, Args)]
pub struct SheddingArgs {
    /// The node whose shedder to use [default: the default node].
    #[arg(long, global = true, value_name = "NAME")]
    pub node: Option<String>,
    /// The action.
    #[command(subcommand)]
    pub command: SheddingCommand,
}

/// `zefir shedding …` actions.
#[derive(Debug, Clone, Copy, Subcommand)]
pub enum SheddingCommand {
    /// Show the phase, shed services and last action.
    Status,
    /// Stop automatic shedding actions (shed services stay shed).
    Pause,
    /// Resume automatic shedding actions.
    Resume,
    /// Restore every shed service now and return to normal.
    ReleaseAll,
}

/// `zefir nodes …`.
#[derive(Debug, Clone, Subcommand)]
pub enum NodesCommand {
    /// List every node (revoked ones included) with its status and tags.
    #[command(visible_alias = "ls")]
    List,
    /// Show a node and the services placed on it.
    Show {
        /// Node name.
        node: String,
    },
    /// Create, list or delete enrollment tokens.
    #[command(subcommand)]
    Token(TokenCommand),
    /// Replace a node's tags (services placed by tag follow at once).
    #[command(subcommand)]
    Tags(TagsCommand),
    /// Revoke a remote node: it leaves the fleet for good and its
    /// certificates are refused.
    Revoke {
        /// Node name.
        node: String,
    },
}

/// `zefir nodes token …`.
#[derive(Debug, Clone, Subcommand)]
pub enum TokenCommand {
    /// Create a one-time enrollment token and print the agent's install
    /// command (the token is shown only once).
    Create {
        /// Name the enrolled node gets [default: the agent chooses].
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// A tag the enrolled node gets (repeat for several).
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// How long the token stays valid (1m to 24h) [server default: 15m].
        #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
        ttl: Option<Duration>,
    },
    /// List enrollment tokens, newest first (never their value).
    #[command(visible_alias = "ls")]
    List,
    /// Delete an unused enrollment token.
    #[command(visible_alias = "rm")]
    Delete {
        /// Token id.
        id: String,
    },
}

/// `zefir nodes tags …`.
#[derive(Debug, Clone, Subcommand)]
pub enum TagsCommand {
    /// Replace every tag of a node.
    Set {
        /// Node name.
        node: String,
        /// The new tags.
        #[arg(value_name = "TAG", required_unless_present = "clear")]
        tags: Vec<String>,
        /// Remove every tag instead.
        #[arg(long, conflicts_with = "tags")]
        clear: bool,
    },
}

/// `zefir events`.
#[derive(Debug, Clone, Args)]
pub struct EventsArgs {
    /// Also print the `metrics` samples (every 5 s).
    #[arg(long)]
    pub metrics: bool,
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn the_command_tree_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_install_and_the_source_of_the_token() {
        let cli = Cli::try_parse_args_from([
            "zefir",
            "install",
            "--mode",
            "agent",
            "--cp",
            "https://cp:8444",
            "--token",
            "zfe_x",
            "--migrate",
            "a,b",
            "--nginx-port",
            "8081",
            "-y",
        ])
        .unwrap();
        assert!(cli.global.token_on_command_line);
        assert_eq!(cli.global.token.as_deref(), Some("zfe_x"));
        let Command::Install(args) = cli.command else {
            panic!("not install");
        };
        assert_eq!(args.mode, Some(Mode::Agent));
        assert_eq!(args.nginx_port, Some(8081));
        assert!(args.yes);

        let cli = Cli::try_parse_args_from(["zefir", "--token", "t", "install"]).unwrap();
        assert!(cli.global.token_on_command_line);
        let cli = Cli::try_parse_args_from(["zefir", "install", "--mode", "all-in-one"]).unwrap();
        assert!(!cli.global.token_on_command_line);
        assert!(Cli::try_parse_args_from(["zefir", "install", "--mode", "x"]).is_err());
    }

    #[test]
    fn parses_targets_and_follow_options() {
        let cli = Cli::try_parse_from([
            "zefir",
            "deploy",
            "shop/api",
            "--image",
            "nginx:1",
            "-f",
            "--timeout",
            "10m",
            "--json",
        ])
        .unwrap();
        assert!(cli.global.json);
        let Command::Deploy(args) = cli.command else {
            panic!("not a deploy: {:?}", cli.command);
        };
        assert_eq!(args.target.to_string(), "shop/api");
        assert_eq!(args.image.as_deref(), Some("nginx:1"));
        assert!(args.follow.follow);
        assert_eq!(args.follow.timeout, Some(Duration::from_secs(600)));
        assert_eq!(args.follow.poll_interval, Duration::from_secs(1));

        assert!(Cli::try_parse_from(["zefir", "deploy", "shop"]).is_err());
        assert!(Cli::try_parse_from(["zefir", "deploy", "shop/api", "--timeout", "1m"]).is_err());
        assert!(Cli::try_parse_from(["zefir", "logs", "shop/api", "--tail", "10001"]).is_err());
    }

    #[test]
    fn parses_nodes_targets_and_node_options() {
        let cli = Cli::try_parse_from([
            "zefir",
            "deploy",
            "shop/api",
            "--target",
            "node=edge-1",
            "--target",
            "tag=eu",
        ])
        .unwrap();
        let Command::Deploy(args) = cli.command else {
            panic!("not a deploy: {:?}", cli.command);
        };
        assert_eq!(
            args.targets,
            [
                RolloutTarget::Node("edge-1".into()),
                RolloutTarget::Tag("eu".into())
            ]
        );
        assert!(Cli::try_parse_from(["zefir", "deploy", "shop/api", "--target", "eu"]).is_err());

        // `--node` of `shedding` goes before or after the action.
        for argv in [
            ["zefir", "shedding", "--node", "edge-1", "status"],
            ["zefir", "shedding", "status", "--node", "edge-1"],
        ] {
            let Command::Shedding(args) = Cli::try_parse_from(argv).unwrap().command else {
                panic!("not shedding");
            };
            assert_eq!(args.node.as_deref(), Some("edge-1"));
        }

        // `tags set` needs tags or --clear, not both.
        assert!(Cli::try_parse_from(["zefir", "nodes", "tags", "set", "edge-1"]).is_err());
        assert!(
            Cli::try_parse_from(["zefir", "nodes", "tags", "set", "edge-1", "a", "--clear"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["zefir", "nodes", "tags", "set", "edge-1", "--clear"]).is_ok()
        );
    }
}
