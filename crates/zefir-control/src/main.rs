//! `zefir-control`: the Control Plane binary.
//!
//! ```text
//! zefir-control keygen --out /etc/zefir/master.key
//! zefir-control [--config FILE] token create --name github-actions
//! zefir-control [--config FILE] serve --with-agent
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use zefir_adapters::caddy::{CaddyConfig, CaddyGateway};
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::docker::DockerRuntime;
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteDeploymentRepository, SqliteDomainRepository,
    SqliteInstanceRepository, SqlitePool, SqliteProjectRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteWebhookRepository,
};
use zefir_agent::{DeployPorts, Deployer, ServiceManager};
use zefir_control::agent::{InProcessAgent, NodeAgent};
use zefir_control::app::{ControlOptions, ControlPlane, Repositories};
use zefir_control::config::Config;
use zefir_domain::naming::ResourceNaming;
use zefir_domain::ports::ProxyGateway;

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
        /// Expire the token after this many days.
        #[arg(long)]
        ttl_days: Option<u64>,
    },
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
            command: TokenCommand::Create { name, ttl_days },
        } => {
            let config = Config::load(cli.config.as_deref())?;
            let pool = open_control_db(&config).await?;
            let app = control_plane(&config, pool, master_key(&config)?, None);
            let ttl = ttl_days.map(|days| Duration::from_secs(days * 86_400));
            let (token, plaintext) = app.create_token(&name, ttl).await?;
            info!(token = %token.id, "token created");
            // The token must reach the operator: stdout is the only place it is
            // ever shown.
            #[allow(clippy::print_stdout)]
            {
                println!("{}", plaintext.as_str());
            }
            Ok(())
        }
        Command::Serve { with_agent } => {
            let config = Config::load(cli.config.as_deref())?;
            serve(&config, with_agent).await
        }
    }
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

fn control_plane(
    config: &Config,
    pool: SqlitePool,
    key: MasterKey,
    agent: Option<Arc<dyn NodeAgent>>,
) -> ControlPlane {
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
        deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool)),
    };
    info!(key_id = key.id(), "master key loaded");
    ControlPlane::new(
        repos,
        Arc::new(XChaChaCipher::new(key)),
        Arc::new(SystemClock),
        agent,
        ControlOptions {
            retained_releases: config.deploy.retained_releases,
        },
    )
}

/// Builds the embedded agent: Docker, Caddy, prober and the agent database. The
/// deployer shares the Control Plane's release and deployment history.
async fn embedded_agent(
    config: &Config,
    control: SqlitePool,
    key: MasterKey,
) -> Result<Arc<dyn NodeAgent>> {
    let naming = ResourceNaming::new(config.naming_prefix.as_str())?;
    let runtime = DockerRuntime::connect_local()?;
    runtime
        .ping()
        .await
        .context("cannot reach the Docker daemon")?;

    let mut caddy = CaddyConfig::new(config.admin_endpoint(), naming.route_prefix());
    caddy.server.tls = config.tls_issuer();
    let gateway = CaddyGateway::new(caddy)?;
    gateway
        .bootstrap()
        .await
        .context("cannot reach the Caddy Admin API")?;

    let agent_db = sqlite::open(&config.agent_db(), Schema::Agent, 4).await?;
    let manager = ServiceManager::new(
        Arc::new(runtime),
        Arc::new(gateway),
        Arc::new(SqliteInstanceRepository::new(agent_db)),
        naming,
    );
    let deployer = Deployer::new(
        manager.clone(),
        DeployPorts {
            prober: Arc::new(NetworkProber::new()?),
            cipher: Arc::new(XChaChaCipher::new(key)),
            releases: Arc::new(SqliteReleaseRepository::new(control.clone())),
            deployments: Arc::new(SqliteDeploymentRepository::new(control)),
            clock: Arc::new(SystemClock),
        },
        config.deploy_options(),
    );
    Ok(Arc::new(InProcessAgent::new(deployer, manager)))
}

async fn serve(config: &Config, with_agent: bool) -> Result<()> {
    let key = master_key(config)?;
    let pool = open_control_db(config).await?;
    let agent = if with_agent {
        Some(embedded_agent(config, pool.clone(), key.clone()).await?)
    } else {
        warn!("no agent attached: deploys and start/stop return 503 (use --with-agent)");
        None
    };
    let app = Arc::new(control_plane(config, pool, key, agent));
    let recovered = app.recover().await?;
    if recovered > 0 {
        info!(count = recovered, "recovered interrupted deployments");
    }

    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("cannot listen on {}", config.listen))?;
    if !config.listen.ip().is_loopback() {
        warn!(listen = %config.listen, "the API listens on a non-loopback address; serve it behind TLS");
    }
    info!(listen = %config.listen, with_agent, "zefir-control is ready");
    axum::serve(listener, zefir_control::http::router(Arc::clone(&app)))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    info!("waiting for running deployments to finish");
    app.shutdown().await;
    Ok(())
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
