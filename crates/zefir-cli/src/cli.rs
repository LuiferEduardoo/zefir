//! The `clap` command tree of `zefir`. See `docs/cli.md` for the user guide.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

use crate::config::Overrides;
use crate::target::{RolloutTarget, SecretScope, ServiceRef};
use crate::time::parse_duration;

/// `zefir`: manage services on a Zefir Control Plane from the command line.
#[derive(Debug, Parser)]
#[command(
    name = "zefir",
    version,
    about = "Command-line client of the Zefir Control Plane",
    long_about = "Command-line client of the Zefir Control Plane: list, deploy, roll back, \
                  start/stop/restart services, stream logs, manage secrets and nodes, \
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
    /// List projects.
    Projects,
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
    /// Deploy an image to a service (blue-green).
    Deploy(DeployArgs),
    /// Roll a service back to a previous release.
    Rollback(RollbackArgs),
    /// List or inspect deployments.
    #[command(subcommand)]
    Deployments(DeploymentsCommand),
    /// Inspect rollouts (a deploy or rollback across a service's nodes).
    #[command(subcommand)]
    Rollouts(RolloutsCommand),
    /// List a service's releases (rollback targets), newest first.
    Releases(TargetArgs),
    /// Print a service's container output.
    Logs(LogsArgs),
    /// Manage secrets (values are write-only).
    #[command(subcommand)]
    Secrets(SecretsCommand),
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
    #[arg(long, short)]
    pub image: Option<String>,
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
