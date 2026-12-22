//! `zefir-agent`: the agent of a remote node.
//!
//! ```text
//! zefir-agent run [--config /etc/zefir/agent.toml]
//! ```
//!
//! It manages Docker and Caddy on its server from its own database
//! (`agent.db`) and keeps one mutual-TLS gRPC session open with the Control
//! Plane, reconnecting with backoff. It keeps working while the Control Plane
//! is down: routes, probes, auto-restart and shedding run from the cached
//! desired state, and events wait in the outbox. See `docs/multi-server.md`.
//!
//! In all-in-one mode there is no separate agent: run
//! `zefir-control serve --with-agent`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteAppliedCommandRepository, SqliteDeploymentRepository,
    SqliteDesiredStateRepository, SqliteOutboxRepository, SqliteReleaseRepository,
};
use zefir_agent::node::{AGENT_DB_CONNECTIONS, NodeLinks, NodeRuntime};
use zefir_agent::remote::{
    AgentConfig, CommandExecutor, DEFAULT_AGENT_CONFIG_PATH, ExecutorPorts, LocalWorkloads,
    OutboxDeploymentRepository, Session, SessionConfig, SessionPorts, StreamLink, TlsDial,
    recover_interrupted,
};
use zefir_domain::OutboxBound;
use zefir_domain::ports::Clock;

/// The Zefir agent of a remote node.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Runs the agent: manages this node and connects to the Control Plane.
    Run {
        /// Configuration file.
        #[arg(long, env = "ZEFIR_CONFIG", default_value = DEFAULT_AGENT_CONFIG_PATH)]
        config: PathBuf,
    },
}

fn init_tracing() {
    let filter = EnvFilter::try_from_env("ZEFIR_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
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
    match Cli::parse().command {
        Command::Run { config } => run(&AgentConfig::load(&config)?).await,
    }
}

/// Loads the node key, generating it (mode `0600`) on first start. It seals
/// the secrets cached in `agent.db`.
fn node_key(path: &Path) -> Result<MasterKey> {
    if path.exists() {
        return MasterKey::load_file(path)
            .with_context(|| format!("cannot load the node key {}", path.display()));
    }
    let key = MasterKey::generate()?;
    key.write_new_file(path)
        .with_context(|| format!("cannot write the node key {}", path.display()))?;
    info!(path = %path.display(), "node key generated");
    Ok(key)
}

async fn run(config: &AgentConfig) -> Result<()> {
    // Fail fast on the TLS material, before touching Docker or the database.
    let files = config.tls_files();
    let tls = files
        .client_config()
        .context("cannot load the node's TLS files")?;
    let (fingerprint, not_after) = files.leaf()?;
    info!(
        cert = %files.cert_file.display(),
        %fingerprint,
        not_after = not_after.as_millis(),
        "node certificate loaded"
    );
    let url = config.control_plane_url()?;
    let dial = TlsDial::new(url, tls)?;

    std::fs::create_dir_all(&config.data_dir)
        .with_context(|| format!("cannot create {}", config.data_dir.display()))?;
    let cipher = Arc::new(XChaChaCipher::new(node_key(&config.node_key())?));
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let db = sqlite::open(&config.agent_db(), Schema::Agent, AGENT_DB_CONNECTIONS).await?;

    // The order matters: every outbox writer goes through the link, which
    // wakes the session after each append.
    let link = StreamLink::new(
        Arc::new(SqliteOutboxRepository::new(
            db.clone(),
            OutboxBound::default(),
        )),
        Arc::clone(&clock),
    );
    let releases = Arc::new(SqliteReleaseRepository::new(db.clone()));
    let deployments = Arc::new(OutboxDeploymentRepository::new(
        Arc::new(SqliteDeploymentRepository::new(db.clone())),
        releases.clone(),
        link.outbox(),
        Arc::clone(&clock),
    ));
    let desired = Arc::new(SqliteDesiredStateRepository::new(
        db.clone(),
        cipher.clone(),
        Arc::clone(&clock),
    ));
    let workloads = LocalWorkloads::new(desired.clone());
    let node = NodeRuntime::build_on(
        &config.node,
        db.clone(),
        NodeLinks {
            workloads: Arc::new(workloads.clone()),
            link: Arc::new(link.clone()),
            cipher,
            releases: releases.clone(),
            deployments: deployments.clone(),
        },
    )
    .await?;

    let shutdown = CancellationToken::new();
    let mut tasks = JoinSet::new();
    node.spawn(&mut tasks, &shutdown);
    let recovered = recover_interrupted(deployments.as_ref(), &workloads, node.ops()).await?;
    if recovered > 0 {
        info!(count = recovered, "recovered interrupted deployments");
    }

    let executor = Arc::new(CommandExecutor::new(
        node.ops().clone(),
        ExecutorPorts {
            desired: desired.clone(),
            applied: Arc::new(SqliteAppliedCommandRepository::new(db)),
            deployments,
            releases,
            clock: Arc::clone(&clock),
        },
    ));
    let session = Session::new(
        Arc::new(dial),
        link,
        SessionPorts {
            ops: node.ops().clone(),
            executor,
            desired,
            clock,
        },
        SessionConfig::default(),
    );
    info!(control_plane = %url, node = %config.node.node_name, "zefir-agent is running");
    tasks.spawn({
        let shutdown = shutdown.clone();
        async move { session.run(shutdown).await }
    });

    shutdown_signal().await;
    shutdown.cancel();
    while let Some(result) = tasks.join_next().await {
        if let Err(err) = result {
            warn!(error = %err, "background loop panicked");
        }
    }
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
