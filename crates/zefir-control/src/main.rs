//! `zefir-control`: the Control Plane binary.
//!
//! ```text
//! zefir-control keygen --out /etc/zefir/master.key
//! zefir-control [--config FILE] token create --name github-actions --scope deploy
//! zefir-control [--config FILE] user create --username admin
//! zefir-control [--config FILE] node token create [--name edge-1] [--tag prod] [--ttl-mins 15]
//! zefir-control [--config FILE] node add --name edge-1 --cert edge-1.pem [--tag prod]
//! zefir-control [--config FILE] node revoke --name edge-1
//! zefir-control [--config FILE] serve --with-agent
//! ```

use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::json;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use zefir_adapters::caddy::CaddyGateway;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::docker::{BuilderMode, ClassicLimits, DockerBuilder};
use zefir_adapters::github::GithubClient;
use zefir_adapters::notify::{HttpHeartbeatPinger, HttpNotifier};
use zefir_adapters::pki::CertificateAuthority;
use zefir_adapters::sqlite::{
    self, Schema, SqliteAlertChannelRepository, SqliteAlertRepository, SqliteApiTokenRepository,
    SqliteAuditRepository, SqliteBackupDestinationRepository, SqliteBackupPolicyRepository,
    SqliteBackupRepository, SqliteBuildRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteEnrollTokenRepository, SqliteGitSourceRepository,
    SqliteGithubRepository, SqliteNodeRepository, SqlitePkiStore, SqlitePool,
    SqliteProjectRepository, SqliteRegistryCredentialRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteSessionRepository,
    SqliteUpdateRepository, SqliteUserRepository, SqliteWebhookRepository,
};
use zefir_adapters::tls::rustls::pki_types::CertificateDer;
use zefir_adapters::tls::rustls::server::ResolvesServerCert;
use zefir_adapters::tls::rustls::sign::{CertifiedKey, SingleCertAndKey};
use zefir_adapters::tls::{load_certified_key, parse_certificates, read_certificates};
use zefir_adapters::update::GithubReleases;
use zefir_agent::monitor::ExternalHeartbeat;
use zefir_agent::node::{NodeBackups, NodeLinks, NodeRuntime};
use zefir_control::agent::{InProcessAgent, NodeAgent};
use zefir_control::app::{
    AuditEvent, BuildOptions, BuildPorts, ControlOptions, ControlPlane, EnrollmentPorts,
    LocalAgent, NewEnrollToken, NewToken, Repositories, RepositoryWorkloads, UpdateFiles,
    UpdatePorts,
};
use zefir_control::backups::{BackupPorts, BackupSink, LocalBackupReporter};
use zefir_control::config::{BuilderKind, Config, GrpcCertificate, GrpcSettings};
use zefir_control::edge::{DASHBOARD_ROUTE_INTERVAL, DashboardRoute, dashboard_route};
use zefir_control::fleet::{FleetConfig, FleetPorts, FleetServer, ProgressPorts, ProgressSink};
use zefir_control::grpc::{
    CertificateAuthenticator, GrpcTls, SERVER_CERTIFICATE_CHECK, SelfIssuedCertificate, serve_grpc,
};
use zefir_control::monitoring::{HubPorts, MonitoringHub};
use zefir_control::server::TlsConfig;
use zefir_control::setup_token::SetupTokenFile;
use zefir_domain::ports::Clock as _;
use zefir_domain::ports::ReleaseFeed;
use zefir_domain::update::Version;
use zefir_domain::{
    Actor, EnrollPolicy, NodeCertificate, NodeName, NodeTag, Scope, SecretValue, ValidationError,
};
use zeroize::Zeroizing;

/// The Zefir Control Plane.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Configuration file (default: /etc/zefir/zefir.toml if it exists).
    #[arg(long, global = true, env = "ZEFIR_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Serves the API (and, with --with-agent, manages this node).
    Serve {
        /// Embed the agent: manage Docker and Caddy on this node (all-in-one mode).
        #[arg(long)]
        with_agent: bool,
    },
    /// Manages API tokens.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Manages dashboard users.
    User {
        #[command(subcommand)]
        command: UserCommand,
    },
    /// Manages remote nodes.
    Node {
        #[command(subcommand)]
        command: NodeCommand,
    },
    /// Generates a new master key file (mode 0600).
    Keygen {
        /// Where to write the key; refuses to overwrite.
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum TokenCommand {
    /// Creates a token and prints it once.
    Create {
        /// A name to recognize the token by.
        #[arg(long)]
        name: String,
        /// What the token may do: `read`, `deploy` or `admin` (each includes the
        /// ones before it). Repeatable.
        #[arg(long = "scope", value_name = "SCOPE", default_value = "admin", value_parser = parse_scope)]
        scopes: Vec<Scope>,
        /// Expire the token after this many days.
        #[arg(long)]
        ttl_days: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
enum UserCommand {
    /// Creates a dashboard user. The password is prompted for on the terminal.
    Create {
        /// Login name (letters, digits, `.`, `_`, `-`).
        #[arg(long)]
        username: String,
        /// What the user may do: `read` (viewer), `deploy` (operator) or `admin`.
        /// The first user must be an `admin`.
        #[arg(long, value_name = "ROLE", default_value = "admin", value_parser = parse_scope)]
        role: Scope,
        /// Read the password from the first line of stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
    },
}

#[derive(Debug, Subcommand)]
enum NodeCommand {
    /// Manages enrollment tokens.
    Token {
        #[command(subcommand)]
        command: NodeTokenCommand,
    },
    /// Revokes a remote node: its certificates are refused from now on. A
    /// running `serve` closes its session at the node's next heartbeat.
    Revoke {
        /// The node's name.
        #[arg(long)]
        name: String,
    },
    /// Registers a remote node by its client certificate (manual PKI: issue it
    /// from the CA of `[grpc] client_ca_file`). Restart `serve` afterwards so
    /// the node joins the fleet.
    Add {
        /// The node's name (letters, digits, `-`).
        #[arg(long, value_parser = parse_node_name)]
        name: NodeName,
        /// The node's PEM certificate: its SHA-256 fingerprint becomes the
        /// node's identity.
        #[arg(long)]
        cert: PathBuf,
        /// A placement tag. Repeatable.
        #[arg(long = "tag", value_name = "TAG", value_parser = parse_node_tag)]
        tags: Vec<NodeTag>,
    },
}

#[derive(Debug, Subcommand)]
enum NodeTokenCommand {
    /// Creates a one-time enrollment token and prints it once, with the
    /// internal CA's fingerprint and the `zefir-agent enroll` command.
    Create {
        /// The enrolled node's name; without it, the agent chooses it.
        #[arg(long, value_parser = parse_node_name)]
        name: Option<NodeName>,
        /// A tag of the enrolled node. Repeatable; without any, the agent
        /// chooses them.
        #[arg(long = "tag", value_name = "TAG", value_parser = parse_node_tag)]
        tags: Vec<NodeTag>,
        /// The token's lifetime in minutes (1 to 1440).
        #[arg(long, default_value_t = 15)]
        ttl_mins: u64,
    },
}

fn parse_node_name(value: &str) -> Result<NodeName, String> {
    NodeName::new(value).map_err(|e| e.to_string())
}

fn parse_node_tag(value: &str) -> Result<NodeTag, String> {
    NodeTag::new(value).map_err(|e| e.to_string())
}

fn parse_scope(value: &str) -> Result<Scope, String> {
    value.parse().map_err(|e: ValidationError| e.to_string())
}

fn init_tracing() {
    let filter = EnvFilter::try_from_env("ZEFIR_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    // Logs go to stderr: stdout is reserved for command output (tokens).
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    if std::env::var("ZEFIR_LOG_FORMAT").is_ok_and(|f| f == "json") {
        builder.json().init();
    } else {
        builder.init();
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();
    let cli = Cli::parse();
    match cli.command {
        Command::Keygen { out } => keygen(&out),
        Command::Token {
            command:
                TokenCommand::Create {
                    name,
                    scopes,
                    ttl_days,
                },
        } => {
            let config = Config::load(cli.config.as_deref())?;
            let pool = open_control_db(&config).await?;
            let app = control_plane(&config, &pool, master_key(&config)?)?;
            let ttl = ttl_days.map(|days| Duration::from_secs(days.saturating_mul(86_400)));
            let (token, plaintext) = app
                .create_token(NewToken {
                    name,
                    scopes: scopes.into_iter().collect(),
                    ttl,
                    user_id: None,
                })
                .await?;
            app.record(cli_event(
                "token.create",
                json!({ "id": token.id.to_string(), "name": token.name, "scopes": token.scopes.iter().map(|s| s.as_str()).collect::<Vec<_>>() }),
            ))
            .await;
            info!(token = %token.id, "token created");
            // The token must reach the operator: stdout is the only place it is
            // ever shown.
            #[allow(clippy::print_stdout)]
            {
                println!("{}", plaintext.as_str());
            }
            Ok(())
        }
        Command::User {
            command:
                UserCommand::Create {
                    username,
                    role,
                    password_stdin,
                },
        } => {
            let password = read_password(password_stdin)?;
            let config = Config::load(cli.config.as_deref())?;
            let pool = open_control_db(&config).await?;
            // Creating a user removes the setup token file of a running server.
            let app = control_plane(&config, &pool, master_key(&config)?)?
                .with_setup_token_sink(Arc::new(SetupTokenFile::in_data_dir(&config.data_dir)));
            let user = app
                .create_user(&username, SecretValue::new(password.as_bytes()), role)
                .await?;
            app.record(cli_event(
                "user.create",
                json!({ "id": user.id.to_string(), "username": user.username.as_str(), "role": user.role.as_str() }),
            ))
            .await;
            info!(user = %user.username, id = %user.id, "user created");
            Ok(())
        }
        Command::Node { command } => node(cli.config.as_deref(), command).await,
        Command::Serve { with_agent } => {
            let config = Config::load(cli.config.as_deref())?;
            serve(&config, with_agent).await
        }
    }
}

/// `zefir-control node token create`: prints the token once, with the CA
/// fingerprint and the install command.
async fn create_enroll_token(
    config_path: Option<&Path>,
    name: Option<NodeName>,
    tags: &[NodeTag],
    ttl_mins: u64,
) -> Result<()> {
    let config = Config::load(config_path)?;
    let settings = config
        .grpc()
        .context("node enrollment needs the [grpc] listener: configure [grpc] server_names")?;
    let key = master_key(&config)?;
    let pool = open_control_db(&config).await?;
    let ca = load_ca(&pool, key.clone()).await?;
    let app = control_plane(&config, &pool, key)?
        .with_enrollment(enrollment_ports(&config, &pool, ca, &settings)?);
    let created = app
        .create_enroll_token(NewEnrollToken {
            node_name: name.map(|name| name.as_str().to_owned()),
            tags: tags.iter().map(|tag| tag.as_str().to_owned()).collect(),
            ttl: Some(Duration::from_secs(ttl_mins.saturating_mul(60))),
            created_by: None,
        })
        .await?;
    let token = &created.token;
    app.record(cli_event(
        "enroll_token.create",
        json!({
            "id": token.id.to_string(),
            "node_name": token.node_name.as_ref().map(NodeName::as_str),
            "tags": token.tags.iter().map(NodeTag::as_str).collect::<Vec<_>>(),
            "expires_at": token.expires_at.as_millis(),
        }),
    ))
    .await;
    info!(token = %token.id, "enrollment token created");
    // The token must reach the operator: stdout is the only place it is
    // ever shown.
    #[allow(clippy::print_stdout)]
    {
        println!("token: {}", created.plaintext.as_str());
        println!("expires_at: {}", token.expires_at.as_millis());
        println!("ca_sha256: {}", created.ca_fingerprint);
        if let Some(url) = &created.grpc_url {
            println!("grpc_url: {url}");
        }
        if let Some(command) = created.install_command() {
            println!("install: {command}");
        }
    }
    Ok(())
}

/// `zefir-control node …`.
async fn node(config_path: Option<&Path>, command: NodeCommand) -> Result<()> {
    match command {
        NodeCommand::Token {
            command:
                NodeTokenCommand::Create {
                    name,
                    tags,
                    ttl_mins,
                },
        } => create_enroll_token(config_path, name, &tags, ttl_mins).await,
        NodeCommand::Revoke { name } => {
            let config = Config::load(config_path)?;
            let pool = open_control_db(&config).await?;
            let app = control_plane(&config, &pool, master_key(&config)?)?;
            let record = app.revoke_node(&name).await?;
            app.record(cli_event(
                "node.revoke",
                json!({ "id": record.node.id.to_string(), "name": record.node.name.as_str() }),
            ))
            .await;
            info!(node = %record.node.name, id = %record.node.id, "node revoked");
            Ok(())
        }
        NodeCommand::Add { name, cert, tags } => {
            let (fingerprint, not_after) = zefir_adapters::tls::certificate_identity(&cert)
                .with_context(|| format!("cannot read the node certificate {}", cert.display()))?;
            let config = Config::load(config_path)?;
            let pool = open_control_db(&config).await?;
            let app = control_plane(&config, &pool, master_key(&config)?)?;
            let node = app
                .add_node(
                    name,
                    tags.into_iter().collect(),
                    NodeCertificate {
                        fingerprint: fingerprint.clone(),
                        not_after,
                    },
                )
                .await?;
            app.record(cli_event(
                "node.add",
                json!({ "id": node.id.to_string(), "name": node.name.as_str(), "fingerprint": fingerprint }),
            ))
            .await;
            info!(node = %node.name, id = %node.id, %fingerprint, "node registered; restart `zefir-control serve` to attach it");
            #[allow(clippy::print_stdout)]
            {
                println!("{}", node.id);
            }
            Ok(())
        }
    }
}

/// An audit event of the server's command line (actor `system`).
fn cli_event(action: &str, details: serde_json::Value) -> AuditEvent {
    AuditEvent {
        actor: Actor::system(),
        action: action.to_owned(),
        target: "cli".to_owned(),
        ip: None,
        status: None,
        details,
    }
}

/// Reads a new password: from stdin's first line, or prompted twice on the
/// terminal (without echo).
fn read_password(from_stdin: bool) -> Result<Zeroizing<String>> {
    if from_stdin {
        let mut line = Zeroizing::new(String::new());
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .context("cannot read the password from stdin")?;
        let trimmed = line.trim_end_matches(['\r', '\n']).len();
        line.truncate(trimmed);
        return Ok(line);
    }
    let first = Zeroizing::new(rpassword::prompt_password("Password: ")?);
    let second = Zeroizing::new(rpassword::prompt_password("Repeat the password: ")?);
    anyhow::ensure!(*first == *second, "the passwords do not match");
    Ok(first)
}

fn keygen(out: &Path) -> Result<()> {
    let key = MasterKey::generate()?;
    key.write_new_file(out)?;
    info!(path = %out.display(), key_id = key.id(), "master key written");
    Ok(())
}

fn master_key(config: &Config) -> Result<MasterKey> {
    if let Some(key) = MasterKey::from_env("ZEFIR_MASTER_KEY")? {
        return Ok(key);
    }
    MasterKey::load_file(&config.master_key_file).with_context(|| {
        format!(
            "no master key: set ZEFIR_MASTER_KEY or create {} with `zefir-control keygen --out {}`",
            config.master_key_file.display(),
            config.master_key_file.display()
        )
    })
}

async fn open_control_db(config: &Config) -> Result<SqlitePool> {
    std::fs::create_dir_all(&config.data_dir)
        .with_context(|| format!("cannot create {}", config.data_dir.display()))?;
    Ok(sqlite::open(&config.control_db(), Schema::Control, 8).await?)
}

fn repositories(pool: &SqlitePool) -> Repositories {
    let pool = pool.clone();
    Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
        deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: Arc::new(SqliteNodeRepository::new(pool.clone())),
        registries: Arc::new(SqliteRegistryCredentialRepository::new(pool)),
    }
}

/// Loads the fleet's internal CA from `cp.db`, generating it on first use.
async fn load_ca(pool: &SqlitePool, key: MasterKey) -> Result<Arc<CertificateAuthority>> {
    let ca = SqlitePkiStore::new(pool.clone(), Arc::new(XChaChaCipher::new(key)))
        .load_or_create(SystemClock.now())
        .await
        .context("cannot load the internal CA")?;
    info!(ca_sha256 = %ca.fingerprint(), "internal CA loaded");
    Ok(Arc::new(ca))
}

/// Node enrollment over `cp.db`, signed by `ca`. The install command
/// downloads `install.sh` from `auth.public_url` when it is an `https://` URL.
fn enrollment_ports(
    config: &Config,
    pool: &SqlitePool,
    ca: Arc<CertificateAuthority>,
    settings: &GrpcSettings,
) -> Result<EnrollmentPorts> {
    let public_url = config
        .auth_options()?
        .public_origin
        .filter(|origin| origin.starts_with("https://"));
    Ok(EnrollmentPorts {
        tokens: Arc::new(SqliteEnrollTokenRepository::new(pool.clone())),
        issuer: ca,
        grpc_url: settings.url(),
        public_url,
        policy: EnrollPolicy::default(),
    })
}

fn control_plane(config: &Config, pool: &SqlitePool, key: MasterKey) -> Result<ControlPlane> {
    info!(key_id = key.id(), "master key loaded");
    Ok(ControlPlane::new(
        repositories(pool),
        Arc::new(XChaChaCipher::new(key)),
        Arc::new(Argon2idHasher::new()),
        Arc::new(SystemClock),
        ControlOptions {
            retained_releases: config.node.deploy.retained_releases,
            auth: config.auth_options()?,
            dashboard_host: config.dashboard_host()?,
        },
    ))
}

/// The self-update: settings and state in `cp.db`, GitHub Releases as the
/// feed (unless `[updates] check = false`), the files shared with the
/// privileged updater.
fn update_ports(config: &Config, pool: &SqlitePool) -> Result<UpdatePorts> {
    let section = &config.updates;
    let feed: Option<Arc<dyn ReleaseFeed>> = if section.check {
        Some(Arc::new(
            GithubReleases::new(&section.api_url, Duration::from_secs(30))
                .map_err(|e| anyhow::anyhow!("{e}"))?,
        ))
    } else {
        None
    };
    Ok(UpdatePorts {
        repository: Arc::new(SqliteUpdateRepository::new(pool.clone())),
        feed,
        files: UpdateFiles {
            request: section.request_file.clone(),
            status: section.status_file.clone(),
            trigger: section.trigger_unit.clone(),
        },
        current: Version::parse(env!("CARGO_PKG_VERSION"))?,
        check_interval: Duration::from_mins(section.check_interval_mins),
        agent_timeout: Duration::from_mins(10),
        agent_poll: Duration::from_secs(5),
    })
}

/// GitHub sources and builds (`[github]`, `[builds]`): the GitHub API
/// client and, with the embedded agent, the local Docker builder.
fn build_ports(config: &Config, pool: &SqlitePool, with_agent: bool) -> Result<BuildPorts> {
    let b = &config.builds;
    let timeout = Duration::from_mins(b.timeout_mins);
    let builder: Option<Arc<dyn zefir_domain::ports::ImageBuilder>> = if with_agent {
        let mode = match b.builder {
            BuilderKind::Buildkit => BuilderMode::BuildKit,
            BuilderKind::Classic => BuilderMode::Classic,
        };
        let limits = ClassicLimits {
            memory_bytes: b.memory_mib.saturating_mul(1 << 20),
            cpus: b.cpus,
        };
        Some(Arc::new(
            DockerBuilder::connect_local(mode, limits, timeout + Duration::from_mins(5))
                .map_err(|e| anyhow::anyhow!("{e}"))?,
        ))
    } else {
        None
    };
    let api = GithubClient::new(
        &config.github.api_url,
        Duration::from_secs(60),
        Arc::new(SystemClock),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(BuildPorts {
        github: Arc::new(SqliteGithubRepository::new(pool.clone())),
        sources: Arc::new(SqliteGitSourceRepository::new(pool.clone())),
        builds: Arc::new(SqliteBuildRepository::new(pool.clone())),
        api: Arc::new(api),
        builder,
        options: BuildOptions {
            web_url: config.github.web_url.clone(),
            work_dir: config.build_dir(),
            timeout,
            max_source_bytes: b.max_source_mib.saturating_mul(1 << 20),
            log_max_bytes: usize::try_from(b.log_max_kib.saturating_mul(1024))
                .unwrap_or(usize::MAX),
            cache_max_bytes: b.cache_max_gib.saturating_mul(1 << 30),
            keep_images: b
                .keep_images
                .unwrap_or(config.node.deploy.retained_releases),
            flush_interval: Duration::from_secs(2),
        },
    })
}

/// The backup repositories of `cp.db`.
fn backup_ports(pool: &SqlitePool) -> BackupPorts {
    BackupPorts {
        destinations: Arc::new(SqliteBackupDestinationRepository::new(pool.clone())),
        policies: Arc::new(SqliteBackupPolicyRepository::new(pool.clone())),
        records: Arc::new(SqliteBackupRepository::new(pool.clone())),
    }
}

/// Records backup jobs in `cp.db` and raises their alerts through `hub`.
fn backup_sink(pool: &SqlitePool, hub: &Arc<MonitoringHub>) -> BackupSink {
    BackupSink::new(
        backup_ports(pool),
        Some(Arc::clone(hub)),
        Arc::new(SystemClock),
    )
}

/// How often expired and idle sessions and expired enrollment tokens are
/// deleted.
const PURGE_INTERVAL: Duration = Duration::from_hours(1);

/// Deletes expired sessions and unused expired enrollment tokens every
/// [`PURGE_INTERVAL`] until `shutdown`.
async fn purge_expired(app: Arc<ControlPlane>, shutdown: CancellationToken) {
    let mut interval = tokio::time::interval(PURGE_INTERVAL);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = interval.tick() => {
                match app.purge_sessions().await {
                    Ok(0) => {}
                    Ok(count) => info!(count, "expired sessions purged"),
                    Err(err) => warn!(error = %err, "cannot purge sessions"),
                }
                match app.purge_enroll_tokens().await {
                    Ok(0) => {}
                    Ok(count) => info!(count, "expired enrollment tokens purged"),
                    Err(err) => warn!(error = %err, "cannot purge enrollment tokens"),
                }
                match app.purge_github().await {
                    Ok(0) => {}
                    Ok(count) => info!(count, "old GitHub deliveries and states purged"),
                    Err(err) => warn!(error = %err, "cannot purge GitHub deliveries"),
                }
            }
        }
    }
}

/// Builds the embedded agent of this node (see [`NodeRuntime::build`]). The
/// deployer shares the Control Plane's release and deployment history; the
/// monitor and the shedder report to `hub` in-process.
async fn embedded_agent(
    config: &Config,
    control: SqlitePool,
    key: MasterKey,
    hub: Arc<MonitoringHub>,
) -> Result<NodeRuntime> {
    let reporter = LocalBackupReporter::new(backup_sink(&control, &hub), config.node.name()?);
    let links = NodeLinks {
        workloads: Arc::new(RepositoryWorkloads::new(repositories(&control))),
        link: hub,
        cipher: Arc::new(XChaChaCipher::new(key)),
        releases: Arc::new(SqliteReleaseRepository::new(control.clone())),
        deployments: Arc::new(SqliteDeploymentRepository::new(control)),
        backups: NodeBackups {
            dir: config.data_dir.join("backups"),
            reporter: Arc::new(reporter),
        },
    };
    Ok(NodeRuntime::build(&config.node, &config.agent_db(), links).await?)
}

/// The `AgentService` of remote agents: identities from client certificates,
/// liveness and deployment snapshots into `cp.db`, monitoring into `hub`.
fn fleet_server(pool: &SqlitePool, key: MasterKey, hub: Arc<MonitoringHub>) -> FleetServer {
    let nodes = Arc::new(SqliteNodeRepository::new(pool.clone()));
    let progress = ProgressSink::new(
        ProgressPorts {
            deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
            releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
            services: Arc::new(SqliteServiceRepository::new(pool.clone())),
            projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        },
        Some(Arc::clone(&hub)),
    );
    let backups = backup_sink(pool, &hub);
    FleetServer::new(
        FleetPorts {
            authenticator: Arc::new(CertificateAuthenticator::new(
                nodes.clone(),
                Arc::new(SystemClock),
            )),
            nodes,
            monitoring: hub,
            progress,
            backups: Some(backups),
            desired: None,
            cipher: Arc::new(XChaChaCipher::new(key)),
            clock: Arc::new(SystemClock),
        },
        FleetConfig::default(),
    )
}

/// The `[grpc]` material read from files, loaded before the databases are
/// touched so a bad file fails fast.
struct GrpcFiles {
    /// The operator's server certificate, if configured.
    certificate: Option<Arc<CertifiedKey>>,
    /// Extra CAs of node certificates (`client_ca_file`).
    client_cas: Vec<CertificateDer<'static>>,
}

fn load_grpc_files(settings: &GrpcSettings) -> Result<GrpcFiles> {
    let certificate = match &settings.certificate {
        GrpcCertificate::Files {
            cert_file,
            key_file,
        } => Some(load_certified_key(cert_file, key_file).context("[grpc] certificate")?),
        GrpcCertificate::SelfIssued => None,
    };
    let client_cas = match &settings.client_ca_file {
        Some(path) => read_certificates(path).context("[grpc] client_ca_file")?,
        None => Vec::new(),
    };
    Ok(GrpcFiles {
        certificate,
        client_cas,
    })
}

/// The `[grpc]` TLS configuration: the operator's certificate, or one the
/// internal CA issues now and renews in memory (a task in `tasks`); node
/// certificates of the internal CA and of `client_ca_file` are accepted.
fn grpc_tls(
    settings: &GrpcSettings,
    files: GrpcFiles,
    ca: &Arc<CertificateAuthority>,
    tasks: &mut JoinSet<()>,
    shutdown: &CancellationToken,
) -> Result<GrpcTls> {
    let mut client_cas = parse_certificates(ca.certificate_pem())?;
    client_cas.extend(files.client_cas);
    let certificates: Arc<dyn ResolvesServerCert> = if let Some(certificate) = files.certificate {
        Arc::new(SingleCertAndKey::from(certificate))
    } else {
        let certificate = Arc::new(SelfIssuedCertificate::issue(
            Arc::clone(ca),
            settings.server_names.clone(),
            Arc::new(SystemClock),
        )?);
        info!(
            names = ?settings.server_names,
            fingerprint = %certificate.fingerprint(),
            "gRPC server certificate issued by the internal CA"
        );
        tasks.spawn(
            Arc::clone(&certificate).renew_periodically(SERVER_CERTIFICATE_CHECK, shutdown.clone()),
        );
        certificate
    };
    Ok(GrpcTls::new(certificates, client_cas)?)
}

/// The `[grpc]` listener to start: its settings, files and the internal CA.
struct RemoteAgents {
    settings: GrpcSettings,
    files: GrpcFiles,
    ca: Arc<CertificateAuthority>,
}

/// Builds the fleet server (with enrollment and the desired state of each
/// node), attaches the remote nodes to the fleet and serves it on the
/// `[grpc]` listener until `shutdown`; if the listener fails, the Control
/// Plane shuts down (no remote node could reach it).
async fn serve_remote_agents(
    app: &Arc<ControlPlane>,
    remote: RemoteAgents,
    fleet: FleetServer,
    tasks: &mut JoinSet<()>,
    shutdown: &CancellationToken,
) -> Result<()> {
    let RemoteAgents {
        settings,
        files,
        ca,
    } = remote;
    let tls = grpc_tls(&settings, files, &ca, tasks, shutdown)?;
    let fleet = Arc::new(
        fleet
            .with_enrollment(app.enrollment_service())
            .with_desired(app.desired_source()),
    );
    app.attach_remote_nodes(&fleet).await?;
    let listen = settings.listen;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen} ([grpc])"))?;
    info!(listen = %listen, "serving remote agents over mutual TLS");
    let shutdown = shutdown.clone();
    tasks.spawn(async move {
        if let Err(err) = serve_grpc(listener, fleet, tls, shutdown.clone()).await {
            warn!(error = %err, "the gRPC listener stopped");
            shutdown.cancel();
        }
    });
    Ok(())
}

/// The alerting hub over the Control Plane database.
fn monitoring_hub(
    config: &Config,
    pool: &SqlitePool,
    key: MasterKey,
    with_agent: bool,
    shutdown: CancellationToken,
) -> Result<MonitoringHub> {
    let notifier = HttpNotifier::new(Duration::from_secs(config.alerts.timeout_secs))?
        .with_telegram_api(config.alerts.telegram_api.clone());
    Ok(MonitoringHub::new(
        HubPorts {
            alerts: Arc::new(SqliteAlertRepository::new(pool.clone())),
            channels: Arc::new(SqliteAlertChannelRepository::new(pool.clone())),
            cipher: Arc::new(XChaChaCipher::new(key)),
            notifier: Arc::new(notifier),
            clock: Arc::new(SystemClock),
        },
        config.hub_options(with_agent)?,
        shutdown,
    ))
}

/// Pings the external heartbeat URL, if one is configured, from a task in
/// `tasks`.
fn external_heartbeat(
    config: &Config,
    tasks: &mut JoinSet<()>,
    shutdown: &CancellationToken,
) -> Result<()> {
    let Some((url, method)) = config.external_heartbeat() else {
        return Ok(());
    };
    let pinger = HttpHeartbeatPinger::new(
        url,
        method,
        format!("zefir {}", config.node.node_name),
        Duration::from_secs(config.heartbeat.timeout_secs),
    )?;
    let heartbeat = ExternalHeartbeat::new(
        Arc::new(pinger),
        Duration::from_secs(config.heartbeat.interval_secs),
        Duration::from_secs(config.heartbeat.jitter_secs),
    );
    info!(
        interval_secs = config.heartbeat.interval_secs,
        "external heartbeat enabled"
    );
    tasks.spawn(heartbeat.run(shutdown.clone()));
    Ok(())
}

async fn serve(config: &Config, with_agent: bool) -> Result<()> {
    // A broken embedded template is a build defect: refuse to start rather
    // than serve half a catalog.
    zefir_control::templates::embedded_catalog().map_err(anyhow::Error::msg)?;
    let key = master_key(config)?;
    // Fail fast on a bad certificate, before touching the databases.
    let tls = match config.tls_files() {
        Some((cert, key)) => Some(TlsConfig::from_pem_files(cert, key).await?),
        None => None,
    };
    let grpc = match config.grpc() {
        Some(settings) => {
            let files = load_grpc_files(&settings)?;
            Some((settings, files))
        }
        None => None,
    };
    let pool = open_control_db(config).await?;
    let remote = match grpc {
        Some((settings, files)) => Some(RemoteAgents {
            ca: load_ca(&pool, key.clone()).await?,
            settings,
            files,
        }),
        None => None,
    };
    // Cancelled on SIGTERM/Ctrl-C: stops background loops and live streams.
    let shutdown = CancellationToken::new();
    let mut tasks = JoinSet::new();
    let hub = Arc::new(monitoring_hub(
        config,
        &pool,
        key.clone(),
        with_agent,
        shutdown.clone(),
    )?);
    hub.startup().await?;
    hub.spawn(&mut tasks, &shutdown);

    let local = if with_agent {
        let node = embedded_agent(config, pool.clone(), key.clone(), Arc::clone(&hub)).await?;
        node.spawn(&mut tasks, &shutdown);
        let agent: Arc<dyn NodeAgent> = Arc::new(InProcessAgent::new(node.ops().clone()));
        Some(LocalAgent {
            name: config.node.name()?,
            agent,
        })
    } else {
        if remote.is_none() {
            warn!("no agent attached: deploys and start/stop return 503 (use --with-agent)");
        }
        None
    };
    external_heartbeat(config, &mut tasks, &shutdown)?;
    let key_for_fleet = key.clone();
    let hub_for_fleet = Arc::clone(&hub);
    let setup_token = SetupTokenFile::in_data_dir(&config.data_dir);
    let setup_token_path = setup_token.path().to_owned();
    let mut app = control_plane(config, &pool, key)?
        .with_backups(backup_ports(&pool), backup_sink(&pool, &hub))
        .with_monitoring(hub)
        .with_shutdown(shutdown.clone())
        .with_setup_token_sink(Arc::new(setup_token))
        .with_updates(update_ports(config, &pool)?);
    if config.builds.enabled {
        app = app.with_builds(build_ports(config, &pool, with_agent)?);
    }
    if let Some(remote) = &remote {
        app = app.with_enrollment(enrollment_ports(
            config,
            &pool,
            Arc::clone(&remote.ca),
            &remote.settings,
        )?);
    }
    let app = Arc::new(app);
    app.start_fleet(local).await?;
    if let Some(remote) = remote {
        let fleet = fleet_server(&pool, key_for_fleet, hub_for_fleet);
        serve_remote_agents(&app, remote, fleet, &mut tasks, &shutdown).await?;
    }
    recover_interrupted(&app).await?;
    if app.issue_setup_token().await?.is_some() {
        // The operator needs it to create the first user from the dashboard;
        // it is single-use and dies with the process or the first user. Its
        // value is never logged: the journal is readable by more users.
        warn!(
            path = %setup_token_path.display(),
            "no user exists yet: open the dashboard and use the one-time setup token from {} (readable by root and the service user)",
            setup_token_path.display()
        );
        warn!("or create a user with `zefir-control user create --username <name>`");
    }
    spawn_loops(&app, &mut tasks, &shutdown);
    publish_dashboard(config, &app, &mut tasks, &shutdown).await?;

    listen(config, tls, Arc::clone(&app), with_agent, shutdown.clone()).await?;
    info!("stopping background loops");
    while let Some(result) = tasks.join_next().await {
        if let Err(err) = result {
            warn!(error = %err, "background loop panicked");
        }
    }
    info!("waiting for running deployments to finish");
    app.shutdown().await;
    Ok(())
}

/// The periodic work of the Control Plane, on `tasks` until `shutdown`.
fn spawn_loops(app: &Arc<ControlPlane>, tasks: &mut JoinSet<()>, shutdown: &CancellationToken) {
    tasks.spawn(purge_expired(Arc::clone(app), shutdown.clone()));
    tasks.spawn(Arc::clone(app).run_updates(shutdown.clone()));
    tasks.spawn(Arc::clone(app).run_builds(shutdown.clone()));
    tasks.spawn(Arc::clone(app).run_backups(shutdown.clone()));
}

/// Cleans up the deployments and builds a previous process left running.
async fn recover_interrupted(app: &ControlPlane) -> Result<()> {
    let recovered = app.recover().await?;
    if recovered > 0 {
        info!(count = recovered, "recovered interrupted deployments");
    }
    let interrupted = app.recover_builds().await?;
    if interrupted > 0 {
        warn!(
            count = interrupted,
            "builds interrupted by the restart were marked failed"
        );
    }
    Ok(())
}

/// With `[dashboard] publish`, refuses to start while a service uses the
/// dashboard's host, then keeps the dashboard route in this node's Caddy
/// (asserted now and every [`DASHBOARD_ROUTE_INTERVAL`] on `tasks`).
async fn publish_dashboard(
    config: &Config,
    app: &ControlPlane,
    tasks: &mut JoinSet<()>,
    shutdown: &CancellationToken,
) -> Result<()> {
    let Some(host) = config.dashboard_host()? else {
        return Ok(());
    };
    let taken = app.services_on_dashboard_host().await?;
    if !taken.is_empty() {
        bail!(
            "the dashboard domain {host} (auth.public_url) is also a domain of {}: remove it from \
             the service or publish the dashboard on another domain",
            taken.join(", ")
        );
    }
    let gateway = CaddyGateway::new(config.node.caddy_config()?)?;
    let keeper = Arc::new(DashboardRoute::new(
        Arc::new(gateway),
        dashboard_route(host.clone(), &config.dashboard.upstream),
    ));
    info!(%host, upstream = %config.dashboard.upstream, "publishing the dashboard through Caddy");
    tasks.spawn(keeper.run(DASHBOARD_ROUTE_INTERVAL, shutdown.clone()));
    Ok(())
}

/// Serves the API on `config.listen` (HTTPS with `tls`), and on the proxy
/// socket of `[proxy]` when configured, until `SIGTERM`/`Ctrl-C`, which cancels
/// `shutdown`. If either listener fails, both stop.
async fn listen(
    config: &Config,
    tls: Option<TlsConfig>,
    app: Arc<ControlPlane>,
    with_agent: bool,
    shutdown: CancellationToken,
) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("cannot listen on {}", config.listen))?;
    if tls.is_none() && !config.listen.ip().is_loopback() {
        // `validate` only lets this through with tls.allow_plain_http.
        warn!(
            listen = %config.listen,
            "the API serves PLAIN HTTP on a non-loopback address (tls.allow_plain_http): \
             only expose it through a TLS-terminating proxy on a trusted network"
        );
    }
    if tls.is_some() && !config.auth.cookie_secure {
        warn!(
            "serving HTTPS with auth.cookie_secure = false: enable it so the session cookie never travels in clear text"
        );
    }
    let proxy = match &config.proxy.socket {
        Some(path) => {
            let listener = zefir_control::server::bind_proxy_socket(path)?;
            info!(socket = %path.display(), "serving the proxy listener (X-Forwarded-For trusted)");
            Some(listener)
        }
        None => None,
    };
    info!(listen = %config.listen, tls = tls.is_some(), with_agent, "zefir-control is ready");
    let signal = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            shutdown_signal().await;
            shutdown.cancel();
        })
    };
    let router = zefir_control::http::router(app);
    let direct = zefir_control::server::serve(listener, router.clone(), tls, shutdown.clone());
    let proxied = async {
        match proxy {
            Some(listener) => {
                zefir_control::server::serve_proxy(listener, router, shutdown.clone()).await
            }
            None => Ok(()),
        }
    };
    let served = tokio::try_join!(direct, proxied).map(|((), ())| ());
    signal.abort();
    shutdown.cancel();
    Ok(served?)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            warn!(error = %err, "cannot listen for ctrl-c");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                warn!(error = %err, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    info!("shutting down");
}
