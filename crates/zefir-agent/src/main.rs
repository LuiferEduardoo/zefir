//! `zefir-agent`: the agent of a remote node.
//!
//! ```text
//! zefir-agent enroll --cp URL --token T --ca-sha256 H [--name N] [--tags a,b] [--force]
//! zefir-agent run [--config /etc/zefir/agent.toml]
//! ```
//!
//! `enroll` redeems a one-time token from the Control Plane (first contact
//! pinned to the fleet CA's fingerprint), generates the node's key locally and
//! stores its certificate under `<data_dir>/tls` and its identity in
//! `agent.db`. `run` manages Docker and Caddy on its server from its own database
//! (`agent.db`) and keeps one mutual-TLS gRPC session open with the Control
//! Plane, reconnecting with backoff, and renews the certificate of an enrolled
//! node before it expires. It keeps working while the Control Plane
//! is down: routes, probes, auto-restart and shedding run from the cached
//! desired state, and events wait in the outbox. See `docs/multi-server.md`.
//!
//! In all-in-one mode there is no separate agent: run
//! `zefir-control serve --with-agent`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteAppliedCommandRepository, SqliteDeploymentRepository,
    SqliteDesiredStateRepository, SqliteIdentityStore, SqliteOutboxRepository, SqlitePool,
    SqliteReleaseRepository,
};
use zefir_adapters::tls::{TlsFiles, certificate_identity};
use zefir_agent::node::{AGENT_DB_CONNECTIONS, NodeBackups, NodeLinks, NodeRuntime};
use zefir_agent::remote::{
    AgentConfig, CertificateRenewer, CommandExecutor, DEFAULT_AGENT_CONFIG_PATH, EnrollOptions,
    ExecutorPorts, GrpcRenewal, LocalWorkloads, OutboxBackupReporter, OutboxDeploymentRepository,
    RenewalConfig, RenewerPorts, Session, SessionConfig, SessionPorts, StreamLink, TlsDial, enroll,
    recover_interrupted,
};
use zefir_domain::PATH_ROUTING_CAPABILITY;
use zefir_domain::backup::BACKUPS_CAPABILITY;
use zefir_domain::ports::Clock;
use zefir_domain::update::{SELF_UPDATE_CAPABILITY, Version};
use zefir_domain::{NodeName, NodeTag, OutboxBound};

/// The updater's trigger unit: the node can update itself when it exists.
const UPDATER_TRIGGER: &str = "/etc/systemd/system/zefir-updater.path";
/// The request file the updater watches (under `StateDirectory=zefir`).
const UPDATE_REQUEST: &str = "/var/lib/zefir/update/request";
use zeroize::Zeroizing;

/// The Zefir agent of a remote node.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Enrolls this node with the Control Plane using a one-time token.
    Enroll {
        /// The Control Plane's gRPC URL, `https://host[:port]`.
        #[arg(long = "cp", value_name = "URL")]
        control_plane: String,
        /// The enrollment token (`zefir-control node token create`). Prefer
        /// the environment variable: arguments are visible to other users.
        #[arg(long, env = "ZEFIR_ENROLL_TOKEN", hide_env_values = true)]
        token: String,
        /// SHA-256 fingerprint of the fleet CA, printed with the token: the
        /// only thing trusted on first contact.
        #[arg(long = "ca-sha256", value_name = "HEX")]
        ca_sha256: String,
        /// The node name, if the token does not set it.
        #[arg(long)]
        name: Option<String>,
        /// Placement tags, comma-separated, if the token does not set them.
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        /// Replaces an existing identity and certificate (revoke the old node
        /// on the Control Plane).
        #[arg(long)]
        force: bool,
        /// Configuration file (read for `data_dir` and the TLS file paths;
        /// optional).
        #[arg(long, env = "ZEFIR_CONFIG", default_value = DEFAULT_AGENT_CONFIG_PATH)]
        config: PathBuf,
    },
    /// Runs the agent: manages this node and connects to the Control Plane.
    Run {
        /// Configuration file.
        #[arg(long, env = "ZEFIR_CONFIG", default_value = DEFAULT_AGENT_CONFIG_PATH)]
        config: PathBuf,
    },
}

// Not derived: `Enroll` holds the token.
impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Enroll { control_plane, .. } => f
                .debug_struct("Enroll")
                .field("control_plane", control_plane)
                .finish_non_exhaustive(),
            Self::Run { config } => f.debug_struct("Run").field("config", config).finish(),
        }
    }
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
        Command::Enroll {
            control_plane,
            token,
            ca_sha256,
            name,
            tags,
            force,
            config,
        } => {
            let options = EnrollOptions {
                control_plane_url: control_plane,
                token: Zeroizing::new(token),
                ca_sha256,
                name: name
                    .map(NodeName::new)
                    .transpose()
                    .context("invalid --name")?,
                tags: tags
                    .into_iter()
                    .filter(|tag| !tag.trim().is_empty())
                    .map(|tag| NodeTag::new(tag.trim()))
                    .collect::<Result<_, _>>()
                    .context("invalid --tags")?,
                force,
                agent_version: env!("CARGO_PKG_VERSION").to_owned(),
            };
            enroll_node(&AgentConfig::load_or_default(&config)?, options).await
        }
        Command::Run { config } => run(&AgentConfig::load(&config)?).await,
    }
}

async fn enroll_node(config: &AgentConfig, options: EnrollOptions) -> Result<()> {
    let enrolled = enroll(config, options).await?;
    info!(
        node_id = %enrolled.node_id,
        node = %enrolled.node_name,
        fingerprint = %enrolled.fingerprint,
        "node enrolled"
    );
    // The operator reads the result on stdout; logs go to stderr.
    #[allow(clippy::print_stdout)]
    {
        println!("node_id: {}", enrolled.node_id);
        println!("node_name: {}", enrolled.node_name);
        println!("fingerprint: {}", enrolled.fingerprint);
        println!("not_after: {}", enrolled.not_after.as_millis());
        println!("cert_file: {}", enrolled.files.cert_file.display());
        if config.node.node_name != enrolled.node_name {
            println!(
                "hint: set node_name = \"{}\" in the agent configuration",
                enrolled.node_name
            );
        }
    }
    Ok(())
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

/// What `run` connects with.
struct Connection {
    files: TlsFiles,
    url: String,
    dial: Arc<TlsDial>,
    db: SqlitePool,
    /// The node has an identity in `agent.db`: its certificate is renewed.
    enrolled: bool,
}

/// Loads the TLS files (completing an interrupted renewal), opens `agent.db`
/// and resolves the Control Plane URL (the configured one, else the enrolled
/// one).
async fn connection(config: &AgentConfig) -> Result<Connection> {
    // Fail fast on the TLS material, before touching Docker or the database.
    let files = config.tls_files();
    if files
        .finish_pending()
        .context("cannot complete an interrupted certificate renewal")?
    {
        info!("completed an interrupted certificate renewal");
    }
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

    std::fs::create_dir_all(&config.data_dir)
        .with_context(|| format!("cannot create {}", config.data_dir.display()))?;
    let db = sqlite::open(&config.agent_db(), Schema::Agent, AGENT_DB_CONNECTIONS).await?;
    let identity = SqliteIdentityStore::new(db.clone()).load().await?;
    if let Some(identity) = &identity {
        let (ca, _) = certificate_identity(&files.ca_file)?;
        if ca != identity.ca_fingerprint {
            bail!(
                "{} is not the CA pinned at enrollment ({}); enroll the node again",
                files.ca_file.display(),
                identity.ca_fingerprint
            );
        }
    }
    let url = match (config.control_plane_url()?, &identity) {
        (Some(url), _) => url.to_owned(),
        (None, Some(identity)) => identity.control_plane_url.clone(),
        (None, None) => bail!(
            "control_plane.url is not set and the node is not enrolled (run `zefir-agent enroll`)"
        ),
    };
    let dial = Arc::new(TlsDial::new(&url, tls)?);
    Ok(Connection {
        files,
        url,
        dial,
        db,
        enrolled: identity.is_some(),
    })
}

/// Accepts `UpdateAgent` when the node runs the updater units, which
/// `install.sh` and `zefir install` set up (docs/updates.md); returns the
/// executor and the capabilities to advertise in `Hello`.
fn with_self_update(executor: CommandExecutor) -> Result<(CommandExecutor, Vec<String>)> {
    if !Path::new(UPDATER_TRIGGER).exists() {
        info!(
            "the updater units are not installed: this node cannot update itself (re-run install.sh)"
        );
        return Ok((executor, Vec::new()));
    }
    let executor = executor.with_self_update(
        PathBuf::from(UPDATE_REQUEST),
        Version::parse(env!("CARGO_PKG_VERSION"))?,
    );
    Ok((executor, vec![SELF_UPDATE_CAPABILITY.to_owned()]))
}

/// The renewer of an enrolled node's certificate.
fn renewer(
    config: &AgentConfig,
    files: TlsFiles,
    dial: &Arc<TlsDial>,
    clock: &Arc<dyn Clock>,
) -> Result<Arc<CertificateRenewer>> {
    Ok(Arc::new(CertificateRenewer::new(
        files,
        NodeName::new(config.node.node_name.as_str())?,
        RenewerPorts {
            dial: Arc::clone(dial),
            renewal: Arc::new(GrpcRenewal::new(Arc::clone(dial))),
            clock: Arc::clone(clock),
        },
        RenewalConfig::default(),
    )?))
}

async fn run(config: &AgentConfig) -> Result<()> {
    let Connection {
        files,
        url,
        dial,
        db,
        enrolled,
    } = connection(config).await?;
    let cipher = Arc::new(XChaChaCipher::new(node_key(&config.node_key())?));
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);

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
            backups: NodeBackups {
                dir: config.backups_dir(),
                reporter: Arc::new(OutboxBackupReporter::new(link.outbox(), Arc::clone(&clock))),
            },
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

    let (executor, mut capabilities) = with_self_update(CommandExecutor::new(
        node.ops().clone(),
        ExecutorPorts {
            desired: desired.clone(),
            applied: Arc::new(SqliteAppliedCommandRepository::new(db)),
            deployments,
            releases,
            clock: Arc::clone(&clock),
        },
    ))?;
    capabilities.push(BACKUPS_CAPABILITY.to_owned());
    capabilities.push(PATH_ROUTING_CAPABILITY.to_owned());
    let executor = Arc::new(executor);
    if enrolled {
        let renewer = renewer(config, files, &dial, &clock)?;
        tasks.spawn(renewer.run(shutdown.clone()));
    } else {
        info!("not enrolled: the node certificate is managed by the operator (no renewal)");
    }
    let session = Session::new(
        dial,
        link,
        SessionPorts {
            ops: node.ops().clone(),
            executor,
            desired,
            clock,
        },
        SessionConfig {
            capabilities,
            ..SessionConfig::default()
        },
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
