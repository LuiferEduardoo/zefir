//! `zefir-control`: the Control Plane binary.
//!
//! ```text
//! zefir-control keygen --out /etc/zefir/master.key
//! zefir-control [--config FILE] token create --name github-actions --scope deploy
//! zefir-control [--config FILE] user create --username admin
//! zefir-control [--config FILE] node add --name edge-1 --cert edge-1.pem [--tag prod]
//! zefir-control [--config FILE] serve --with-agent
//! ```

use std::io::BufRead as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::json;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::notify::{HttpHeartbeatPinger, HttpNotifier};
use zefir_adapters::sqlite::{
    self, Schema, SqliteAlertChannelRepository, SqliteAlertRepository, SqliteApiTokenRepository,
    SqliteAuditRepository, SqliteDeploymentRepository, SqliteDomainRepository,
    SqliteNodeRepository, SqlitePool, SqliteProjectRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_agent::monitor::ExternalHeartbeat;
use zefir_agent::node::{NodeLinks, NodeRuntime};
use zefir_control::agent::{InProcessAgent, NodeAgent};
use zefir_control::app::{
    AuditEvent, ControlOptions, ControlPlane, LocalAgent, NewToken, Repositories,
    RepositoryWorkloads,
};
use zefir_control::config::Config;
use zefir_control::fleet::{FleetConfig, FleetPorts, FleetServer, ProgressPorts, ProgressSink};
use zefir_control::grpc::{CertificateAuthenticator, GrpcTls, serve_grpc};
use zefir_control::monitoring::{HubPorts, MonitoringHub};
use zefir_control::server::TlsConfig;
use zefir_domain::{
    Actor, NodeCertificate, NodeName, NodeTag, Scope, SecretValue, ValidationError,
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
    /// Creates a dashboard user (an administrator). The password is prompted for
    /// on the terminal.
    Create {
        /// Login name (letters, digits, `.`, `_`, `-`).
        #[arg(long)]
        username: String,
        /// Read the password from the first line of stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
    },
}

#[derive(Debug, Subcommand)]
enum NodeCommand {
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
                    password_stdin,
                },
        } => {
            let password = read_password(password_stdin)?;
            let config = Config::load(cli.config.as_deref())?;
            let pool = open_control_db(&config).await?;
            let app = control_plane(&config, &pool, master_key(&config)?)?;
            let user = app
                .create_user(&username, SecretValue::new(password.as_bytes()))
                .await?;
            app.record(cli_event(
                "user.create",
                json!({ "id": user.id.to_string(), "username": user.username.as_str() }),
            ))
            .await;
            info!(user = %user.username, id = %user.id, "user created");
            Ok(())
        }
        Command::Node {
            command: NodeCommand::Add { name, cert, tags },
        } => {
            let (fingerprint, not_after) = zefir_adapters::tls::certificate_identity(&cert)
                .with_context(|| format!("cannot read the node certificate {}", cert.display()))?;
            let config = Config::load(cli.config.as_deref())?;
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
        Command::Serve { with_agent } => {
            let config = Config::load(cli.config.as_deref())?;
            serve(&config, with_agent).await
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
        nodes: Arc::new(SqliteNodeRepository::new(pool)),
    }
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
        },
    ))
}

/// How often expired and idle sessions are deleted.
const SESSION_PURGE_INTERVAL: Duration = Duration::from_hours(1);

/// Deletes expired sessions every [`SESSION_PURGE_INTERVAL`] until `shutdown`.
async fn purge_sessions(app: Arc<ControlPlane>, shutdown: CancellationToken) {
    let mut interval = tokio::time::interval(SESSION_PURGE_INTERVAL);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = interval.tick() => match app.purge_sessions().await {
                Ok(0) => {}
                Ok(count) => info!(count, "expired sessions purged"),
                Err(err) => warn!(error = %err, "cannot purge sessions"),
            },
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
    let links = NodeLinks {
        workloads: Arc::new(RepositoryWorkloads::new(repositories(&control))),
        link: hub,
        cipher: Arc::new(XChaChaCipher::new(key)),
        releases: Arc::new(SqliteReleaseRepository::new(control.clone())),
        deployments: Arc::new(SqliteDeploymentRepository::new(control)),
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
    FleetServer::new(
        FleetPorts {
            authenticator: Arc::new(CertificateAuthenticator::new(
                nodes.clone(),
                Arc::new(SystemClock),
            )),
            nodes,
            monitoring: hub,
            progress,
            desired: None,
            cipher: Arc::new(XChaChaCipher::new(key)),
            clock: Arc::new(SystemClock),
        },
        FleetConfig::default(),
    )
}

/// Attaches the remote nodes to the fleet and serves `fleet` on the `[grpc]`
/// listener until `shutdown`; if the listener fails, the Control Plane shuts
/// down (no remote node could reach it).
async fn serve_remote_agents(
    app: &ControlPlane,
    fleet: Arc<FleetServer>,
    listen: SocketAddr,
    tls: GrpcTls,
    tasks: &mut JoinSet<()>,
    shutdown: &CancellationToken,
) -> Result<()> {
    app.attach_remote_nodes(&fleet).await?;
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

async fn serve(config: &Config, with_agent: bool) -> Result<()> {
    let key = master_key(config)?;
    // Fail fast on a bad certificate, before touching the databases.
    let tls = match config.tls_files() {
        Some((cert, key)) => Some(TlsConfig::from_pem_files(cert, key).await?),
        None => None,
    };
    let grpc = match config.grpc() {
        Some((listen, files)) => Some((listen, GrpcTls::from_files(&files)?)),
        None => None,
    };
    let pool = open_control_db(config).await?;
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
        if grpc.is_none() {
            warn!("no agent attached: deploys and start/stop return 503 (use --with-agent)");
        }
        None
    };
    if let Some((url, method)) = config.external_heartbeat() {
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
    }
    let key_for_fleet = key.clone();
    let hub_for_fleet = Arc::clone(&hub);
    let app = Arc::new(
        control_plane(config, &pool, key)?
            .with_monitoring(hub)
            .with_shutdown(shutdown.clone()),
    );
    app.start_fleet(local).await?;
    if let Some((listen, grpc_tls)) = grpc {
        let fleet = Arc::new(fleet_server(&pool, key_for_fleet, hub_for_fleet));
        serve_remote_agents(&app, fleet, listen, grpc_tls, &mut tasks, &shutdown).await?;
    }
    let recovered = app.recover().await?;
    if recovered > 0 {
        info!(count = recovered, "recovered interrupted deployments");
    }
    if let Some(token) = app.issue_setup_token().await? {
        // The operator needs it to create the first user from the dashboard;
        // it is single-use and dies with the process or the first user.
        warn!(
            "no user exists yet: open the dashboard and use this one-time setup token: {}",
            token.as_str()
        );
        warn!("or create a user with `zefir-control user create --username <name>`");
    }
    tasks.spawn(purge_sessions(Arc::clone(&app), shutdown.clone()));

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

/// Serves the API on `config.listen` (HTTPS with `tls`) until `SIGTERM`/`Ctrl-C`,
/// which cancels `shutdown`.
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
    info!(listen = %config.listen, tls = tls.is_some(), with_agent, "zefir-control is ready");
    let signal = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            shutdown_signal().await;
            shutdown.cancel();
        })
    };
    let served = zefir_control::server::serve(
        listener,
        zefir_control::http::router(app),
        tls,
        shutdown.clone(),
    )
    .await;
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
