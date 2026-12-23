//! Configuration: a TOML file overridden by `ZEFIR_*` environment variables.
//!
//! ```toml
//! listen = "127.0.0.1:8443"
//! data_dir = "/var/lib/zefir"
//! master_key_file = "/etc/zefir/master.key"   # or ZEFIR_MASTER_KEY (base64)
//! naming_prefix = "zefir"
//!
//! [caddy]
//! admin_socket = "/run/zefir/caddy/caddy-admin.sock"   # default
//! # admin_url = "http://127.0.0.1:2019"               # loopback only
//! acme_email = "ops@example.com"
//!
//! [deploy]
//! pull_policy = "always"          # always | if-missing | never
//! readiness_timeout_secs = 120
//! probe_interval_ms = 1000
//! drain_delay_secs = 2
//! retained_releases = 5
//!
//! [monitoring]
//! disk_mounts = ["/"]
//! auto_restart = false
//!
//! [alerts]
//! cooldown_secs = 300
//!
//! [heartbeat]
//! url = "https://hc-ping.com/<uuid>"   # or ZEFIR_HEARTBEAT_URL
//! interval_secs = 30
//!
//! [auth]                          # dashboard sessions
//! session_idle_secs = 28800       # 8 h without a request
//! session_ttl_secs = 604800       # 7 days after login
//! cookie_secure = true
//! public_url = "https://zefir.example.com"
//!
//! [tls]                           # HTTPS on `listen` (PEM files)
//! cert_file = "/etc/zefir/tls/cert.pem"
//! key_file = "/etc/zefir/tls/key.pem"
//! # allow_plain_http = false      # plain HTTP on a non-loopback `listen`
//!
//! [proxy]                         # proxy-only listener for Caddy (optional)
//! socket = "/run/zefir/caddy/control/http.sock"
//!
//! [dashboard]                     # publish on auth.public_url's host
//! publish = true                  # needs [proxy] and an https public_url
//! # upstream = "unix//run/zefir/control/http.sock"  # the socket, as Caddy sees it
//!
//! [grpc]                          # remote agents over mutual TLS (optional)
//! listen = "0.0.0.0:8444"
//! server_names = ["cp.example.com"] # names agents dial; the internal CA
//!                                 # issues the server certificate for them
//! # cert_file = "/etc/zefir/grpc/server.pem"   # or an operator certificate
//! # key_file = "/etc/zefir/grpc/server.key"
//! # client_ca_file = "/etc/zefir/grpc/ca.pem"  # extra CA of node certificates
//!
//! [updates]                       # self-update (docs/updates.md)
//! check = true                    # ask GitHub for new releases
//! check_interval_mins = 360       # every 6 hours
//!
//! [github]                        # GitHub Apps (docs/github.md)
//! web_url = "https://github.com"
//! api_url = "https://api.github.com"
//!
//! [builds]                        # builds on the server (docs/github.md)
//! enabled = true
//! builder = "buildkit"            # or "classic" (honours memory_mib and cpus)
//! timeout_mins = 30
//!
//! [shedding]                      # Priority Shedding defaults of this node
//! enabled = true
//! cooldown_secs = 120
//! [shedding.expendable]           # tier 3
//! memory_percent = 85
//! sustain_secs = 60
//! ```
//!
//! The node-scoped keys (`naming_prefix`, `node_name`, `[caddy]`, `[deploy]`,
//! `[monitoring]`, `[shedding]`) belong to [`NodeConfig`] ([`Config::node`]);
//! the file layout and the variables are those of a single flat document.
//!
//! See `docs/configuration.md` for every option and its environment variable.

use std::net::{Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use std::num::NonZeroU32;

use serde::Deserialize;
use thiserror::Error;
use zefir_adapters::notify::PingMethod;
use zefir_agent::node::{NodeConfigError, is_loopback_http};
use zefir_domain::{AlertPolicy, Hostname};

use crate::app::AuthOptions;
use crate::monitoring::HubOptions;

pub use zefir_agent::node::{
    CaddySection, DEFAULT_ADMIN_SOCKET, DeploySection, MonitoringSection, NodeConfig,
    ShedPolicyInput,
};

/// Path read when no `--config` is given (if it exists).
pub const DEFAULT_CONFIG_PATH: &str = "/etc/zefir/zefir.toml";

/// An invalid configuration.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The file.
        path: String,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The file is not valid TOML for this schema.
    #[error("invalid configuration: {0}")]
    Parse(String),
    /// A value is invalid.
    #[error("invalid configuration value `{key}`: {reason}")]
    Invalid {
        /// The option.
        key: &'static str,
        /// Why.
        reason: String,
    },
}

impl From<NodeConfigError> for ConfigError {
    fn from(err: NodeConfigError) -> Self {
        match err {
            NodeConfigError::Invalid { key, reason } => Self::Invalid { key, reason },
        }
    }
}

fn invalid(key: &'static str, reason: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        key,
        reason: reason.into(),
    }
}

/// Top-level configuration.
///
/// Deserialized through [`ConfigFile`], the flat on-disk layout, rather than
/// with `#[serde(flatten)]`: flattening buffers the document and loses the line
/// and column of parse errors.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(from = "ConfigFile")]
pub struct Config {
    /// Address of the HTTP API (`ZEFIR_LISTEN`).
    pub listen: SocketAddr,
    /// Directory of `cp.db` and `agent.db` (`ZEFIR_DATA_DIR`).
    pub data_dir: PathBuf,
    /// Master key file, mode `0600` (`ZEFIR_MASTER_KEY_FILE`). `ZEFIR_MASTER_KEY`
    /// (base64) takes precedence when set.
    pub master_key_file: PathBuf,
    /// The node-scoped settings of the embedded agent (naming, Caddy, deploy,
    /// monitoring, shedding), at the top level and in their own sections.
    pub node: NodeConfig,
    /// Alert notification throttling.
    pub alerts: AlertsSection,
    /// External heartbeat (dead man's switch).
    pub heartbeat: HeartbeatSection,
    /// Dashboard sessions.
    pub auth: AuthSection,
    /// HTTPS for the API and dashboard listener.
    pub tls: TlsSection,
    /// The proxy-only listener (a Unix socket for Caddy).
    pub proxy: ProxySection,
    /// Publishing the dashboard and API through this node's Caddy.
    pub dashboard: DashboardSection,
    /// The mutual-TLS gRPC listener of remote agents; `None` (no `[grpc]`
    /// section) serves none.
    pub grpc: Option<GrpcSection>,
    /// The self-update.
    pub updates: UpdatesSection,
    /// The GitHub App URLs.
    pub github: GithubSection,
    /// Builds on the server.
    pub builds: BuildsSection,
}

/// The on-disk layout of [`Config`]: node-scoped keys mixed with the Control
/// Plane's own, in the order unknown-key errors list them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct ConfigFile {
    listen: SocketAddr,
    data_dir: PathBuf,
    master_key_file: PathBuf,
    naming_prefix: String,
    caddy: CaddySection,
    deploy: DeploySection,
    node_name: String,
    monitoring: MonitoringSection,
    alerts: AlertsSection,
    heartbeat: HeartbeatSection,
    shedding: ShedPolicyInput,
    auth: AuthSection,
    tls: TlsSection,
    proxy: ProxySection,
    dashboard: DashboardSection,
    grpc: Option<GrpcSection>,
    updates: UpdatesSection,
    github: GithubSection,
    builds: BuildsSection,
}

impl Default for ConfigFile {
    fn default() -> Self {
        let Config {
            listen,
            data_dir,
            master_key_file,
            node:
                NodeConfig {
                    naming_prefix,
                    node_name,
                    caddy,
                    deploy,
                    monitoring,
                    shedding,
                },
            alerts,
            heartbeat,
            auth,
            tls,
            proxy,
            dashboard,
            grpc,
            updates,
            github,
            builds,
        } = Config::default();
        Self {
            listen,
            data_dir,
            master_key_file,
            naming_prefix,
            caddy,
            deploy,
            node_name,
            monitoring,
            alerts,
            heartbeat,
            shedding,
            auth,
            tls,
            proxy,
            dashboard,
            grpc,
            updates,
            github,
            builds,
        }
    }
}

impl From<ConfigFile> for Config {
    fn from(file: ConfigFile) -> Self {
        Self {
            listen: file.listen,
            data_dir: file.data_dir,
            master_key_file: file.master_key_file,
            node: NodeConfig {
                naming_prefix: file.naming_prefix,
                node_name: file.node_name,
                caddy: file.caddy,
                deploy: file.deploy,
                monitoring: file.monitoring,
                shedding: file.shedding,
            },
            alerts: file.alerts,
            heartbeat: file.heartbeat,
            auth: file.auth,
            tls: file.tls,
            proxy: file.proxy,
            dashboard: file.dashboard,
            grpc: file.grpc,
            updates: file.updates,
            github: file.github,
            builds: file.builds,
        }
    }
}

/// `[tls]`: HTTPS for the API and dashboard listener.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TlsSection {
    /// PEM certificate chain, leaf first (`ZEFIR_TLS_CERT_FILE`).
    pub cert_file: Option<PathBuf>,
    /// PEM private key (PKCS#8, PKCS#1 or SEC1) of the certificate
    /// (`ZEFIR_TLS_KEY_FILE`).
    pub key_file: Option<PathBuf>,
    /// Accept plain HTTP on a non-loopback `listen` (`ZEFIR_TLS_ALLOW_PLAIN_HTTP`),
    /// for a TLS-terminating proxy on a trusted network. Refused otherwise,
    /// because session cookies and bearer tokens would travel in clear text.
    pub allow_plain_http: bool,
}

/// `[proxy]`: a second listener for the API and the dashboard, reachable only
/// by the reverse proxy (Caddy) that publishes them on a domain (see
/// `docs/security.md#transport`).
///
/// It is a Unix socket in a directory mounted into the Caddy container and
/// nowhere else, created with mode `0600`: app containers on `zefir-edge`
/// cannot reach it. On this listener only, the client address of a request is
/// the last `X-Forwarded-For` entry (set by Caddy from the TCP peer); on
/// `listen` the header is never trusted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ProxySection {
    /// Path of the socket (`ZEFIR_PROXY_SOCKET`; empty disables it), for
    /// example `/run/zefir/caddy/control/http.sock`. A stale socket file is
    /// replaced at start; any other file there is an error.
    pub socket: Option<PathBuf>,
}

/// Where Caddy dials the proxy socket by default: the in-container path of
/// `/run/zefir/caddy/control/http.sock` (the Caddy container mounts
/// `/run/zefir/caddy` at `/run/zefir`).
pub const DEFAULT_DASHBOARD_UPSTREAM: &str = "unix//run/zefir/control/http.sock";

/// `[dashboard]`: publishing the dashboard and the API on the host of
/// `auth.public_url` through this node's Caddy, with automatic HTTPS (see
/// `docs/dashboard.md#access-on-a-domain`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DashboardSection {
    /// Keep a Caddy route for the dashboard's host (`ZEFIR_DASHBOARD_PUBLISH`).
    /// Needs an `https://` `auth.public_url` without a path or port and a
    /// `[proxy] socket`. Default `false`.
    pub publish: bool,
    /// The upstream of the route, as Caddy dials it
    /// (`ZEFIR_DASHBOARD_UPSTREAM`): the proxy socket seen from inside the
    /// Caddy container. Default [`DEFAULT_DASHBOARD_UPSTREAM`].
    pub upstream: String,
}

impl Default for DashboardSection {
    fn default() -> Self {
        Self {
            publish: false,
            upstream: DEFAULT_DASHBOARD_UPSTREAM.to_owned(),
        }
    }
}

/// `[updates]`: the self-update (see `docs/updates.md`). The mode and the
/// maintenance window are settings of the dashboard (stored in `cp.db`); this
/// section only controls the outbound check and the files shared with the
/// privileged updater.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UpdatesSection {
    /// Ask the release feed for new releases (`ZEFIR_UPDATES_CHECK`).
    /// `false` makes no outbound call at all (air-gapped hosts). Default
    /// `true`.
    pub check: bool,
    /// Minutes between two checks (at least 15). Default 360.
    pub check_interval_mins: u64,
    /// The GitHub API URL of the repository releases are read from.
    pub api_url: String,
    /// The request file the privileged updater watches.
    pub request_file: PathBuf,
    /// The updater's status file.
    pub status_file: PathBuf,
    /// The updater's trigger unit: the updater is installed when it exists.
    pub trigger_unit: PathBuf,
}

impl Default for UpdatesSection {
    fn default() -> Self {
        Self {
            check: true,
            check_interval_mins: 360,
            api_url: zefir_adapters::update::GITHUB_REPOSITORY_API.to_owned(),
            request_file: PathBuf::from("/var/lib/zefir/update/request"),
            status_file: PathBuf::from("/var/lib/zefir-updater/status.json"),
            trigger_unit: PathBuf::from("/etc/systemd/system/zefir-updater.path"),
        }
    }
}

/// `[github]`: where GitHub is (see `docs/github.md`). The defaults are
/// GitHub.com; GitHub Enterprise Server URLs are accepted but untested.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GithubSection {
    /// GitHub's web site: the App manifest and installation pages.
    pub web_url: String,
    /// GitHub's REST API.
    pub api_url: String,
}

impl Default for GithubSection {
    fn default() -> Self {
        Self {
            web_url: crate::app::GITHUB_WEB.to_owned(),
            api_url: zefir_adapters::github::GITHUB_API.to_owned(),
        }
    }
}

/// Which Docker builder runs the builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuilderKind {
    /// BuildKit (default): modern Dockerfiles and build secrets; CPU and
    /// memory limits are not enforced.
    #[default]
    Buildkit,
    /// The legacy builder: `memory_mib` and `cpus` apply; no BuildKit
    /// features and no build secrets.
    Classic,
}

/// `[builds]`: images built on the server from GitHub sources (see
/// `docs/github.md`). Builds need the embedded agent (`--with-agent`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BuildsSection {
    /// Enable GitHub sources and builds (`ZEFIR_BUILDS_ENABLED`).
    pub enabled: bool,
    /// `buildkit` (default) or `classic`.
    pub builder: BuilderKind,
    /// The longest a build may run, in minutes.
    pub timeout_mins: u64,
    /// The largest source archive and build context, in MiB.
    pub max_source_mib: u64,
    /// The stored tail of each build log, in KiB.
    pub log_max_kib: u64,
    /// The build cache is pruned down to this size after each build, in GiB.
    pub cache_max_gib: u64,
    /// Built images kept per service; default `deploy.retained_releases`.
    pub keep_images: Option<usize>,
    /// Memory limit of a build in MiB (classic builder only; `0` = none).
    pub memory_mib: u64,
    /// CPUs of a build (classic builder only; `0` = no limit).
    pub cpus: f64,
    /// Where builds keep their private scratch directories; default
    /// `<data_dir>/builds`.
    pub work_dir: Option<PathBuf>,
}

impl Default for BuildsSection {
    fn default() -> Self {
        Self {
            enabled: true,
            builder: BuilderKind::default(),
            timeout_mins: 30,
            max_source_mib: 512,
            log_max_kib: 1024,
            cache_max_gib: 5,
            keep_images: None,
            memory_mib: 0,
            cpus: 0.0,
            work_dir: None,
        }
    }
}

/// `[grpc]`: the listener remote agents connect to, over mutual TLS (see
/// `docs/multi-server.md`). There is no plaintext mode.
///
/// The Control Plane's server certificate is either issued by the internal CA
/// for `server_names` (the default: reissued at every start and renewed in
/// memory) or read from `cert_file` and `key_file` (both or neither). Node
/// certificates issued by the internal CA are always accepted;
/// `client_ca_file` adds the CA of manually issued ones.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GrpcSection {
    /// Address of the listener (`ZEFIR_GRPC_LISTEN`), default `0.0.0.0:8444`.
    pub listen: SocketAddr,
    /// The DNS names or IP addresses agents dial
    /// (`ZEFIR_GRPC_SERVER_NAMES`, comma-separated): the subject alternative
    /// names of the self-issued server certificate; the first one also forms
    /// the URL of the install command. Required without `cert_file`.
    pub server_names: Vec<String>,
    /// PEM certificate chain of the Control Plane, leaf first; agents verify
    /// it against the CA they trust and the host of their `control_plane.url`
    /// (`ZEFIR_GRPC_CERT_FILE`).
    pub cert_file: Option<PathBuf>,
    /// PEM private key of the certificate, mode `0600`
    /// (`ZEFIR_GRPC_KEY_FILE`).
    pub key_file: Option<PathBuf>,
    /// PEM certificate of a CA that issues node certificates besides the
    /// internal CA (manual PKI; `ZEFIR_GRPC_CLIENT_CA_FILE`).
    pub client_ca_file: Option<PathBuf>,
}

impl Default for GrpcSection {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 8444)),
            server_names: Vec::new(),
            cert_file: None,
            key_file: None,
            client_ca_file: None,
        }
    }
}

/// Where the `[grpc]` listener's server certificate comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrpcCertificate {
    /// Issued by the internal CA for [`GrpcSettings::server_names`].
    SelfIssued,
    /// Operator-provided PEM files.
    Files {
        /// The certificate chain, leaf first.
        cert_file: PathBuf,
        /// Its private key (mode `0600`).
        key_file: PathBuf,
    },
}

/// The validated `[grpc]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcSettings {
    /// Address of the listener.
    pub listen: SocketAddr,
    /// The server certificate's source.
    pub certificate: GrpcCertificate,
    /// The names agents dial (may be empty with operator files).
    pub server_names: Vec<String>,
    /// An extra CA of node certificates (manual PKI).
    pub client_ca_file: Option<PathBuf>,
}

impl GrpcSettings {
    /// The URL agents dial, `https://<first server name>:<listen port>`, if a
    /// server name is configured.
    #[must_use]
    pub fn url(&self) -> Option<String> {
        let host = self.server_names.first()?;
        let port = self.listen.port();
        Some(if host.parse::<Ipv6Addr>().is_ok() {
            format!("https://[{host}]:{port}")
        } else {
            format!("https://{host}:{port}")
        })
    }
}

/// `[auth]`: dashboard sessions.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuthSection {
    /// A session expires after this long without a request
    /// (`ZEFIR_AUTH_SESSION_IDLE_SECS`).
    pub session_idle_secs: u64,
    /// A session expires this long after login, whatever its activity
    /// (`ZEFIR_AUTH_SESSION_TTL_SECS`).
    pub session_ttl_secs: u64,
    /// Send the session cookie only over HTTPS (`Secure`, `__Host-` prefix)
    /// (`ZEFIR_AUTH_COOKIE_SECURE`). Browsers also accept it on
    /// `http://localhost`; turn it off only for plain-HTTP access over a trusted
    /// network.
    pub cookie_secure: bool,
    /// The dashboard's public URL (`https://zefir.example.com`), whose origin
    /// cookie-authenticated requests must come from (`ZEFIR_AUTH_PUBLIC_URL`).
    /// Without it, the `Origin` must match the `Host` header.
    pub public_url: Option<String>,
}

impl Default for AuthSection {
    fn default() -> Self {
        let defaults = AuthOptions::default();
        Self {
            session_idle_secs: defaults.session_idle.as_secs(),
            session_ttl_secs: defaults.session_ttl.as_secs(),
            cookie_secure: defaults.cookie_secure,
            public_url: None,
        }
    }
}

/// `[alerts]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AlertsSection {
    /// Minimum time between two notified firings of the same alert.
    pub cooldown_secs: u64,
    /// Maximum notifications per alert fingerprint per window.
    pub rate_limit: u32,
    /// The rate-limit window.
    pub rate_window_secs: u64,
    /// Timeout of one notification request.
    pub timeout_secs: u64,
    /// Telegram Bot API base URL (self-hosted Bot API servers).
    pub telegram_api: String,
}

impl Default for AlertsSection {
    fn default() -> Self {
        let policy = AlertPolicy::default();
        Self {
            cooldown_secs: policy.cooldown.as_secs(),
            rate_limit: policy.rate_limit,
            rate_window_secs: policy.rate_window.as_secs(),
            timeout_secs: 10,
            telegram_api: zefir_adapters::notify::TELEGRAM_API.to_owned(),
        }
    }
}

/// `[heartbeat]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HeartbeatSection {
    /// URL to ping (`ZEFIR_HEARTBEAT_URL`); disabled when unset. Treated as a
    /// secret: never logged.
    pub url: Option<String>,
    /// `get` or `post` (`ZEFIR_HEARTBEAT_METHOD`).
    pub method: String,
    /// Time between pings (`ZEFIR_HEARTBEAT_INTERVAL_SECS`).
    pub interval_secs: u64,
    /// Random shift of each ping, up to half the interval.
    pub jitter_secs: u64,
    /// Timeout of one ping.
    pub timeout_secs: u64,
}

impl Default for HeartbeatSection {
    fn default() -> Self {
        Self {
            url: None,
            method: "get".to_owned(),
            interval_secs: 30,
            jitter_secs: 5,
            timeout_secs: 10,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 8443)),
            data_dir: PathBuf::from("/var/lib/zefir"),
            master_key_file: PathBuf::from("/etc/zefir/master.key"),
            node: NodeConfig::default(),
            alerts: AlertsSection::default(),
            heartbeat: HeartbeatSection::default(),
            auth: AuthSection::default(),
            tls: TlsSection::default(),
            proxy: ProxySection::default(),
            dashboard: DashboardSection::default(),
            grpc: None,
            updates: UpdatesSection::default(),
            github: GithubSection::default(),
            builds: BuildsSection::default(),
        }
    }
}

impl Config {
    /// Parses a TOML document (without environment overrides or validation).
    ///
    /// # Errors
    ///
    /// [`ConfigError::Parse`] for invalid TOML or unknown keys.
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        toml::from_str(text).map_err(|e| ConfigError::Parse(e.to_string()))
    }

    /// Loads `path` (or [`DEFAULT_CONFIG_PATH`] if it exists, or the defaults),
    /// applies `ZEFIR_*` environment overrides and validates the result.
    ///
    /// # Errors
    ///
    /// Any [`ConfigError`].
    pub fn load(path: Option<&Path>) -> Result<Self, ConfigError> {
        let default = Path::new(DEFAULT_CONFIG_PATH);
        let path = path.or_else(|| default.exists().then_some(default));
        let mut config = match path {
            Some(path) => {
                let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
                    path: path.display().to_string(),
                    source,
                })?;
                Self::from_toml(&text)?
            }
            None => Self::default(),
        };
        config.apply_env(|key| std::env::var(key).ok())?;
        config.validate()?;
        Ok(config)
    }

    /// Applies `ZEFIR_*` overrides read through `env`.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] for unparsable values.
    pub fn apply_env(&mut self, env: impl Fn(&str) -> Option<String>) -> Result<(), ConfigError> {
        if let Some(v) = env("ZEFIR_LISTEN") {
            self.listen = v
                .parse()
                .map_err(|e| invalid("ZEFIR_LISTEN", format!("{e}")))?;
        }
        if let Some(v) = env("ZEFIR_DATA_DIR") {
            self.data_dir = v.into();
        }
        if let Some(v) = env("ZEFIR_MASTER_KEY_FILE") {
            self.master_key_file = v.into();
        }
        self.node.apply_env(&env)?;
        if let Some(v) = env("ZEFIR_HEARTBEAT_URL") {
            self.heartbeat.url = Some(v).filter(|u| !u.is_empty());
        }
        if let Some(v) = env("ZEFIR_HEARTBEAT_METHOD") {
            self.heartbeat.method = v;
        }
        if let Some(v) = env("ZEFIR_HEARTBEAT_INTERVAL_SECS") {
            self.heartbeat.interval_secs = v
                .parse()
                .map_err(|e| invalid("ZEFIR_HEARTBEAT_INTERVAL_SECS", format!("{e}")))?;
        }
        if let Some(v) = env("ZEFIR_PROXY_SOCKET") {
            self.proxy.socket = Some(PathBuf::from(v)).filter(|p| !p.as_os_str().is_empty());
        }
        if let Some(v) = env("ZEFIR_DASHBOARD_PUBLISH") {
            self.dashboard.publish = v
                .parse()
                .map_err(|e| invalid("ZEFIR_DASHBOARD_PUBLISH", format!("{e}")))?;
        }
        if let Some(v) = env("ZEFIR_DASHBOARD_UPSTREAM") {
            self.dashboard.upstream = v;
        }
        if let Some(v) = env("ZEFIR_BUILDS_ENABLED") {
            self.builds.enabled = v
                .parse()
                .map_err(|e| invalid("ZEFIR_BUILDS_ENABLED", format!("{e}")))?;
        }
        if let Some(v) = env("ZEFIR_UPDATES_CHECK") {
            self.updates.check = v
                .parse()
                .map_err(|e| invalid("ZEFIR_UPDATES_CHECK", format!("{e}")))?;
        }
        self.apply_auth_env(&env)?;
        self.apply_tls_env(&env)?;
        self.apply_grpc_env(&env)
    }

    /// Any `ZEFIR_GRPC_*` variable enables the `[grpc]` listener.
    fn apply_grpc_env(&mut self, env: &impl Fn(&str) -> Option<String>) -> Result<(), ConfigError> {
        let file = |key| {
            env(key)
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        };
        let listen = env("ZEFIR_GRPC_LISTEN");
        let names = env("ZEFIR_GRPC_SERVER_NAMES");
        let cert = file("ZEFIR_GRPC_CERT_FILE");
        let key = file("ZEFIR_GRPC_KEY_FILE");
        let ca = file("ZEFIR_GRPC_CLIENT_CA_FILE");
        if listen.is_none() && names.is_none() && cert.is_none() && key.is_none() && ca.is_none() {
            return Ok(());
        }
        let g = self.grpc.get_or_insert_with(GrpcSection::default);
        if let Some(v) = listen {
            g.listen = v
                .parse()
                .map_err(|e| invalid("ZEFIR_GRPC_LISTEN", format!("{e}")))?;
        }
        if let Some(v) = names {
            g.server_names = v
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect();
        }
        g.cert_file = cert.or(g.cert_file.take());
        g.key_file = key.or(g.key_file.take());
        g.client_ca_file = ca.or(g.client_ca_file.take());
        Ok(())
    }

    fn apply_tls_env(&mut self, env: &impl Fn(&str) -> Option<String>) -> Result<(), ConfigError> {
        let t = &mut self.tls;
        if let Some(v) = env("ZEFIR_TLS_CERT_FILE") {
            t.cert_file = Some(PathBuf::from(v)).filter(|p| !p.as_os_str().is_empty());
        }
        if let Some(v) = env("ZEFIR_TLS_KEY_FILE") {
            t.key_file = Some(PathBuf::from(v)).filter(|p| !p.as_os_str().is_empty());
        }
        if let Some(v) = env("ZEFIR_TLS_ALLOW_PLAIN_HTTP") {
            t.allow_plain_http = v
                .parse()
                .map_err(|e| invalid("ZEFIR_TLS_ALLOW_PLAIN_HTTP", format!("{e}")))?;
        }
        Ok(())
    }

    fn apply_auth_env(&mut self, env: &impl Fn(&str) -> Option<String>) -> Result<(), ConfigError> {
        let a = &mut self.auth;
        if let Some(v) = env("ZEFIR_AUTH_SESSION_IDLE_SECS") {
            a.session_idle_secs = v
                .parse()
                .map_err(|e| invalid("ZEFIR_AUTH_SESSION_IDLE_SECS", format!("{e}")))?;
        }
        if let Some(v) = env("ZEFIR_AUTH_SESSION_TTL_SECS") {
            a.session_ttl_secs = v
                .parse()
                .map_err(|e| invalid("ZEFIR_AUTH_SESSION_TTL_SECS", format!("{e}")))?;
        }
        if let Some(v) = env("ZEFIR_AUTH_COOKIE_SECURE") {
            a.cookie_secure = v
                .parse()
                .map_err(|e| invalid("ZEFIR_AUTH_COOKIE_SECURE", format!("{e}")))?;
        }
        if let Some(v) = env("ZEFIR_AUTH_PUBLIC_URL") {
            a.public_url = Some(v).filter(|v| !v.is_empty());
        }
        Ok(())
    }

    /// Checks cross-field rules.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when:
    /// - both a Caddy admin socket and URL are set;
    /// - the admin URL is not plain HTTP on a loopback address (a TCP admin API
    ///   reachable from containers can reconfigure all routing);
    /// - the pull policy is unknown, or a deploy duration or retention is zero;
    /// - the naming prefix or the node name is invalid, or a monitoring value is
    ///   out of range;
    /// - the shedding policy is incoherent (see
    ///   [`ShedPolicy::validate`](zefir_domain::shedding::ShedPolicy::validate));
    /// - an alerts or heartbeat value is out of range;
    /// - a session lifetime is zero, or `auth.public_url` is not an
    ///   `http(s)://host[:port]` URL;
    /// - `[grpc]` has only one of `cert_file` and `key_file`, or neither and
    ///   no `server_names`, or an empty server name;
    /// - `proxy.socket` is not an absolute path;
    /// - `dashboard.publish` is set without an `https://host` `auth.public_url`
    ///   (no port, a valid hostname), without `proxy.socket`, or with an empty
    ///   `dashboard.upstream`.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.node.validate()?;
        if self
            .proxy
            .socket
            .as_deref()
            .is_some_and(|p| !p.is_absolute())
        {
            return Err(invalid("proxy.socket", "must be an absolute path"));
        }
        self.dashboard_host()?;
        self.validate_alerts()?;
        self.validate_heartbeat()?;
        self.validate_tls()?;
        self.validate_grpc()?;
        self.validate_updates()?;
        self.validate_builds()?;
        self.auth_options().map(|_| ())
    }

    fn validate_builds(&self) -> Result<(), ConfigError> {
        let b = &self.builds;
        for (key, url) in [
            ("github.web_url", &self.github.web_url),
            ("github.api_url", &self.github.api_url),
        ] {
            if !url.starts_with("https://") {
                return Err(invalid(key, "must be an https:// URL"));
            }
        }
        if b.timeout_mins == 0 || b.timeout_mins > 24 * 60 {
            return Err(invalid("builds.timeout_mins", "must be 1-1440"));
        }
        if b.max_source_mib == 0 || b.log_max_kib == 0 {
            return Err(invalid(
                "builds",
                "max_source_mib and log_max_kib must be positive",
            ));
        }
        if !b.cpus.is_finite() || b.cpus < 0.0 || b.cpus > 1024.0 {
            return Err(invalid("builds.cpus", "must be 0-1024"));
        }
        if b.builder == BuilderKind::Buildkit && (b.memory_mib > 0 || b.cpus > 0.0) {
            return Err(invalid(
                "builds",
                "memory_mib and cpus only apply to builder = \"classic\": Docker does not \
                 enforce them on BuildKit builds",
            ));
        }
        if b.work_dir.as_deref().is_some_and(|p| !p.is_absolute()) {
            return Err(invalid("builds.work_dir", "must be an absolute path"));
        }
        Ok(())
    }

    /// Where builds keep their scratch directories.
    #[must_use]
    pub fn build_dir(&self) -> PathBuf {
        self.builds
            .work_dir
            .clone()
            .unwrap_or_else(|| self.data_dir.join("builds"))
    }

    fn validate_updates(&self) -> Result<(), ConfigError> {
        let u = &self.updates;
        if u.check_interval_mins < 15 {
            return Err(invalid(
                "updates.check_interval_mins",
                "must be at least 15 (GitHub limits unauthenticated requests)",
            ));
        }
        if !u.api_url.starts_with("https://") {
            return Err(invalid("updates.api_url", "must be an https:// URL"));
        }
        for (key, path) in [
            ("updates.request_file", &u.request_file),
            ("updates.status_file", &u.status_file),
            ("updates.trigger_unit", &u.trigger_unit),
        ] {
            if !path.is_absolute() {
                return Err(invalid(key, "must be an absolute path"));
            }
        }
        Ok(())
    }

    fn validate_grpc(&self) -> Result<(), ConfigError> {
        let Some(g) = &self.grpc else {
            return Ok(());
        };
        if g.server_names.iter().any(|name| name.trim().is_empty()) {
            return Err(invalid("grpc.server_names", "a server name is empty"));
        }
        match (&g.cert_file, &g.key_file) {
            (Some(_), Some(_)) => Ok(()),
            (None, None) if !g.server_names.is_empty() => Ok(()),
            (None, None) => Err(invalid(
                "grpc",
                "set grpc.server_names (the names agents dial; the internal CA issues the server \
                 certificate) or grpc.cert_file and grpc.key_file (there is no plaintext mode)",
            )),
            _ => Err(invalid(
                "grpc",
                "set both grpc.cert_file and grpc.key_file, or neither",
            )),
        }
    }

    /// The `[grpc]` listener's settings, when the section is configured and
    /// valid ([`Self::validate`]).
    #[must_use]
    pub fn grpc(&self) -> Option<GrpcSettings> {
        let g = self.grpc.as_ref()?;
        let certificate = match (&g.cert_file, &g.key_file) {
            (Some(cert_file), Some(key_file)) => GrpcCertificate::Files {
                cert_file: cert_file.clone(),
                key_file: key_file.clone(),
            },
            (None, None) if !g.server_names.is_empty() => GrpcCertificate::SelfIssued,
            _ => return None,
        };
        Some(GrpcSettings {
            listen: g.listen,
            certificate,
            server_names: g.server_names.clone(),
            client_ca_file: g.client_ca_file.clone(),
        })
    }

    fn validate_tls(&self) -> Result<(), ConfigError> {
        let t = &self.tls;
        if t.cert_file.is_some() != t.key_file.is_some() {
            return Err(invalid(
                "tls",
                "set both tls.cert_file and tls.key_file, or neither",
            ));
        }
        if self.tls_files().is_none() && !self.listen.ip().is_loopback() && !t.allow_plain_http {
            return Err(invalid(
                "listen",
                format!(
                    "{} is not a loopback address: configure tls.cert_file and tls.key_file, \
                     or set tls.allow_plain_http = true behind a TLS-terminating proxy",
                    self.listen
                ),
            ));
        }
        Ok(())
    }

    /// The host the dashboard is published on: the host of `auth.public_url`
    /// when `dashboard.publish` is set, `None` otherwise.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when publishing is enabled but the
    /// configuration cannot support it (see [`Self::validate`]).
    pub fn dashboard_host(&self) -> Result<Option<Hostname>, ConfigError> {
        if !self.dashboard.publish {
            return Ok(None);
        }
        let need_https = || {
            invalid(
                "dashboard.publish",
                "needs auth.public_url = \"https://<domain>\" (no port: Caddy serves it on 443)",
            )
        };
        let origin = self
            .auth
            .public_url
            .as_deref()
            .map(origin_of)
            .transpose()?
            .ok_or_else(need_https)?;
        let host = origin.strip_prefix("https://").ok_or_else(need_https)?;
        let host = host.strip_suffix(":443").unwrap_or(host);
        if host.parse::<std::net::IpAddr>().is_ok() {
            return Err(need_https());
        }
        let host = Hostname::new(host).map_err(|_| need_https())?;
        if self.proxy.socket.is_none() {
            return Err(invalid(
                "dashboard.publish",
                "needs [proxy] socket: Caddy reaches the Control Plane through it",
            ));
        }
        if self.dashboard.upstream.trim().is_empty() {
            return Err(invalid("dashboard.upstream", "must not be empty"));
        }
        Ok(Some(host))
    }

    /// The certificate and key files when `[tls]` is configured: `listen` then
    /// serves HTTPS only.
    #[must_use]
    pub fn tls_files(&self) -> Option<(&Path, &Path)> {
        Some((
            self.tls.cert_file.as_deref()?,
            self.tls.key_file.as_deref()?,
        ))
    }

    /// The dashboard session settings.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] for a zero session lifetime or an invalid
    /// `auth.public_url`.
    pub fn auth_options(&self) -> Result<AuthOptions, ConfigError> {
        let a = &self.auth;
        if a.session_idle_secs == 0 || a.session_ttl_secs == 0 {
            return Err(invalid(
                "auth",
                "session_idle_secs and session_ttl_secs must be positive",
            ));
        }
        let public_origin = a.public_url.as_deref().map(origin_of).transpose()?;
        Ok(AuthOptions {
            session_idle: Duration::from_secs(a.session_idle_secs),
            session_ttl: Duration::from_secs(a.session_ttl_secs),
            cookie_secure: a.cookie_secure,
            public_origin,
        })
    }

    fn validate_alerts(&self) -> Result<(), ConfigError> {
        let a = &self.alerts;
        if a.rate_window_secs == 0 || a.timeout_secs == 0 || a.rate_limit == 0 {
            return Err(invalid(
                "monitoring",
                "intervals, windows, retention and thresholds must be positive",
            ));
        }
        Ok(())
    }

    fn validate_heartbeat(&self) -> Result<(), ConfigError> {
        let h = &self.heartbeat;
        self.ping_method()?;
        if h.interval_secs < 5 || h.timeout_secs == 0 || h.timeout_secs >= h.interval_secs {
            return Err(invalid(
                "heartbeat.interval_secs",
                "the interval must be at least 5 s and longer than the timeout",
            ));
        }
        if let Some(url) = &h.url
            && !(url.starts_with("https://") || is_loopback_http(url))
        {
            // Never echo the URL: it usually embeds a secret token.
            return Err(invalid(
                "heartbeat.url",
                "must be an https:// URL (http:// only on loopback)",
            ));
        }
        Ok(())
    }

    fn ping_method(&self) -> Result<PingMethod, ConfigError> {
        match self.heartbeat.method.as_str() {
            "get" => Ok(PingMethod::Get),
            "post" => Ok(PingMethod::Post),
            other => Err(invalid(
                "heartbeat.method",
                format!("`{other}`: expected get or post"),
            )),
        }
    }

    /// The alerting hub options. `with_agent` names this node in deploy alerts.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] for an invalid node name.
    pub fn hub_options(&self, with_agent: bool) -> Result<HubOptions, ConfigError> {
        Ok(HubOptions {
            policy: AlertPolicy {
                cooldown: Duration::from_secs(self.alerts.cooldown_secs),
                rate_limit: self.alerts.rate_limit,
                rate_window: Duration::from_secs(self.alerts.rate_window_secs),
            },
            heartbeat_interval: Duration::from_secs(self.node.monitoring.heartbeat_interval_secs),
            heartbeat_missed: NonZeroU32::new(self.node.monitoring.heartbeat_missed)
                .unwrap_or(NonZeroU32::MIN),
            local_node: if with_agent {
                Some(self.node.name()?)
            } else {
                None
            },
        })
    }

    /// The external heartbeat: `(url, method)` if configured.
    #[must_use]
    pub fn external_heartbeat(&self) -> Option<(&str, PingMethod)> {
        let url = self.heartbeat.url.as_deref()?;
        // `validate` rejected unknown methods.
        Some((url, self.ping_method().unwrap_or_default()))
    }

    /// Path of the Control Plane database.
    #[must_use]
    pub fn control_db(&self) -> PathBuf {
        self.data_dir.join("cp.db")
    }

    /// Path of the agent database.
    #[must_use]
    pub fn agent_db(&self) -> PathBuf {
        self.data_dir.join("agent.db")
    }
}

/// The origin (`scheme://host[:port]`, lowercase) of an `http(s)` URL without a
/// path, query or credentials.
fn origin_of(url: &str) -> Result<String, ConfigError> {
    let bad = || {
        invalid(
            "auth.public_url",
            "must be http(s)://host[:port] without a path",
        )
    };
    let url = url.trim().trim_end_matches('/');
    let (scheme, authority) = url.split_once("://").ok_or_else(bad)?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https")
        || authority.is_empty()
        || authority.contains(['/', '?', '#', '@', ' '])
    {
        return Err(bad());
    }
    Ok(format!("{scheme}://{}", authority.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zefir_adapters::caddy::AdminEndpoint;
    use zefir_agent::{DeployOptions, PullPolicy};
    use zefir_domain::shedding::ShedPolicy;

    use super::*;

    #[test]
    fn defaults_are_secure_and_valid() {
        let config = Config::default();
        config.validate().unwrap();
        assert!(config.listen.ip().is_loopback());
        assert_eq!(
            config.node.admin_endpoint(),
            AdminEndpoint::Unix(DEFAULT_ADMIN_SOCKET.into())
        );
        assert_eq!(config.node.deploy_options(), DeployOptions::default());
    }

    #[test]
    fn proxy_section_from_file_and_environment() {
        assert_eq!(Config::default().proxy.socket, None);
        let mut config = Config::from_toml(
            r#"
            [proxy]
            socket = "/run/zefir/caddy/control/http.sock"
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(
            config.proxy.socket.as_deref(),
            Some(Path::new("/run/zefir/caddy/control/http.sock"))
        );
        assert!(Config::from_toml("[proxy]\nlisten = \"x\"").is_err());

        config
            .apply_env(|k| (k == "ZEFIR_PROXY_SOCKET").then(|| "/run/other.sock".to_owned()))
            .unwrap();
        assert_eq!(
            config.proxy.socket.as_deref(),
            Some(Path::new("/run/other.sock"))
        );
        config
            .apply_env(|k| (k == "ZEFIR_PROXY_SOCKET").then(String::new))
            .unwrap();
        assert_eq!(config.proxy.socket, None, "empty disables it");

        config.proxy.socket = Some("relative/http.sock".into());
        let err = config.validate().unwrap_err().to_string();
        assert!(err.contains("proxy.socket"), "{err}");
    }

    /// The files `zefir install` writes (golden files of its tests) are
    /// valid here: the domain one publishes the dashboard on its domain
    /// through the proxy socket Caddy dials by default.
    #[test]
    fn the_installer_configurations_are_valid() {
        let domain = Config::from_toml(include_str!(
            "../../zefir-cli/tests/golden/zefir-domain.toml"
        ))
        .unwrap();
        domain.validate().unwrap();
        assert_eq!(
            domain.dashboard_host().unwrap(),
            Some(Hostname::new("cp.example.com").unwrap())
        );
        assert_eq!(
            domain.proxy.socket.as_deref(),
            Some(Path::new("/run/zefir/caddy/control/http.sock"))
        );
        // `/run/zefir/caddy` is mounted at `/run/zefir` in the Caddy
        // container: the default upstream is the same socket.
        assert_eq!(domain.dashboard.upstream, DEFAULT_DASHBOARD_UPSTREAM);
        assert_eq!(
            domain.auth.public_url.as_deref(),
            Some("https://cp.example.com")
        );
        assert!(domain.grpc().is_some());

        let bare = Config::from_toml(include_str!(
            "../../zefir-cli/tests/golden/zefir-no-domain.toml"
        ))
        .unwrap();
        bare.validate().unwrap();
        assert_eq!(bare.dashboard_host().unwrap(), None);
        assert!(bare.grpc().is_none());
    }

    #[test]
    fn builds_default_to_buildkit_and_validate_their_limits() {
        let config = Config::from_toml("data_dir = \"/srv/zefir\"\n").unwrap();
        assert!(config.builds.enabled);
        assert_eq!(config.builds.builder, BuilderKind::Buildkit);
        assert_eq!(config.builds.timeout_mins, 30);
        assert_eq!(config.github.api_url, "https://api.github.com");
        assert_eq!(config.github.web_url, "https://github.com");
        assert_eq!(config.build_dir(), PathBuf::from("/srv/zefir/builds"));
        config.validate().unwrap();
        let classic = Config::from_toml(
            "[builds]\nbuilder = \"classic\"\nmemory_mib = 2048\ncpus = 1.5\nwork_dir = \"/scratch\"\n",
        )
        .unwrap();
        classic.validate().unwrap();
        assert_eq!(classic.build_dir(), PathBuf::from("/scratch"));
        for bad in [
            "[builds]\nmemory_mib = 512\n",
            "[builds]\ncpus = 2.0\n",
            "[builds]\nbuilder = \"classic\"\ncpus = -1.0\n",
            "[builds]\ntimeout_mins = 0\n",
            "[builds]\nwork_dir = \"builds\"\n",
            "[github]\napi_url = \"http://api.github.com\"\n",
        ] {
            let config = Config::from_toml(bad).unwrap();
            assert!(config.validate().is_err(), "{bad}");
        }
        assert!(Config::from_toml("[builds]\nbuilder = \"kaniko\"\n").is_err());
        let env = |name: &str| (name == "ZEFIR_BUILDS_ENABLED").then(|| "false".to_owned());
        let mut off = Config::default();
        off.apply_env(env).unwrap();
        assert!(!off.builds.enabled);
    }

    #[test]
    fn updates_check_github_every_six_hours_by_default_and_validate() {
        let config = Config::from_toml("").unwrap();
        assert!(config.updates.check);
        assert_eq!(config.updates.check_interval_mins, 360);
        assert_eq!(
            config.updates.api_url,
            "https://api.github.com/repos/LuiferEduardoo/zefir"
        );
        assert_eq!(
            config.updates.request_file,
            Path::new("/var/lib/zefir/update/request")
        );
        config.validate().unwrap();

        let off =
            Config::from_toml("[updates]\ncheck = false\ncheck_interval_mins = 60\n").unwrap();
        assert!(!off.updates.check);
        off.validate().unwrap();

        for bad in [
            "[updates]\ncheck_interval_mins = 5\n",
            "[updates]\napi_url = \"http://api.github.com/repos/x/y\"\n",
            "[updates]\nrequest_file = \"request\"\n",
        ] {
            assert!(Config::from_toml(bad).unwrap().validate().is_err(), "{bad}");
        }
        assert!(
            Config::from_toml("[updates]\nmode = \"automatic\"\n").is_err(),
            "mode lives in cp.db"
        );

        let mut env = Config::default();
        env.apply_env(|key| (key == "ZEFIR_UPDATES_CHECK").then(|| "false".to_owned()))
            .unwrap();
        assert!(!env.updates.check);
    }

    #[test]
    fn dashboard_publishing_needs_an_https_domain_and_the_proxy() {
        let config = Config::default();
        assert_eq!(config.dashboard, DashboardSection::default());
        assert_eq!(config.dashboard_host().unwrap(), None);

        let config = Config::from_toml(
            r#"
            [auth]
            public_url = "https://Zefir.Example.com/"
            [proxy]
            socket = "/run/zefir/caddy/control/http.sock"
            [dashboard]
            publish = true
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(
            config.dashboard_host().unwrap(),
            Some(Hostname::new("zefir.example.com").unwrap())
        );
        assert_eq!(config.dashboard.upstream, DEFAULT_DASHBOARD_UPSTREAM);

        let error = |change: &dyn Fn(&mut Config)| {
            let mut bad = config.clone();
            change(&mut bad);
            bad.validate().unwrap_err().to_string()
        };
        for url in [
            None,
            Some("http://zefir.example.com"),
            Some("https://zefir.example.com:8443"),
            Some("https://10.0.0.5"),
        ] {
            let message = error(&|c| c.auth.public_url = url.map(str::to_owned));
            assert!(
                message.contains("needs auth.public_url"),
                "{url:?}: {message}"
            );
        }
        assert!(error(&|c| c.proxy.socket = None).contains("needs [proxy] socket"));
        assert!(error(&|c| c.dashboard.upstream = " ".into()).contains("dashboard.upstream"));
        let mut port_443 = config.clone();
        port_443.auth.public_url = Some("https://zefir.example.com:443".into());
        assert!(port_443.dashboard_host().unwrap().is_some());

        let mut env = Config::default();
        env.apply_env(|k| match k {
            "ZEFIR_DASHBOARD_PUBLISH" => Some("true".into()),
            "ZEFIR_DASHBOARD_UPSTREAM" => Some("127.0.0.1:9".into()),
            _ => None,
        })
        .unwrap();
        assert!(env.dashboard.publish);
        assert_eq!(env.dashboard.upstream, "127.0.0.1:9");
        assert!(
            Config::default()
                .apply_env(|k| (k == "ZEFIR_DASHBOARD_PUBLISH").then(|| "yes".into()))
                .is_err()
        );
    }

    #[test]
    fn parses_a_full_file() {
        let config = Config::from_toml(
            r#"
            listen = "0.0.0.0:9000"
            data_dir = "/srv/zefir"
            [tls]
            cert_file = "/etc/zefir/tls/cert.pem"
            key_file = "/etc/zefir/tls/key.pem"
            [caddy]
            admin_url = "http://127.0.0.1:2019"
            acme_email = "ops@example.com"
            [deploy]
            pull_policy = "if-missing"
            readiness_timeout_secs = 30
            retained_releases = 3
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(config.control_db(), PathBuf::from("/srv/zefir/cp.db"));
        assert_eq!(
            config.node.admin_endpoint(),
            AdminEndpoint::Http("http://127.0.0.1:2019".into())
        );
        let options = config.node.deploy_options();
        assert_eq!(options.pull_policy, PullPolicy::IfMissing);
        assert_eq!(options.readiness_timeout, Duration::from_secs(30));
        assert_eq!(options.retained_releases, 3);
        assert!(Config::from_toml("unknown = 1").is_err());
    }

    #[test]
    fn environment_overrides_the_file() {
        let env: HashMap<&str, &str> = HashMap::from([
            ("ZEFIR_LISTEN", "127.0.0.1:7000"),
            ("ZEFIR_CADDY_ADMIN_URL", "http://localhost:2019"),
            ("ZEFIR_RETAINED_RELEASES", "9"),
        ]);
        let mut config = Config::from_toml("[caddy]\nadmin_socket = \"/tmp/a.sock\"").unwrap();
        config
            .apply_env(|k| env.get(k).map(|v| (*v).to_owned()))
            .unwrap();
        config.validate().unwrap();
        assert_eq!(config.listen.port(), 7000);
        assert_eq!(config.node.caddy.admin_socket, None);
        assert_eq!(config.node.deploy.retained_releases, 9);
        assert!(
            config
                .apply_env(|k| (k == "ZEFIR_LISTEN").then(|| "nope".to_owned()))
                .is_err()
        );
    }

    #[test]
    fn the_admin_api_must_stay_local() {
        for url in [
            "http://127.0.0.1:2019",
            "http://localhost:2019",
            "http://[::1]:2019/",
        ] {
            assert!(is_loopback_http(url), "{url}");
        }
        for url in [
            "http://0.0.0.0:2019",
            "http://10.0.0.5:2019",
            "http://caddy:2019",
            "https://127.0.0.1:2019",
            "127.0.0.1:2019",
        ] {
            assert!(!is_loopback_http(url), "{url}");
            let mut config = Config::default();
            config.node.caddy.admin_url = Some(url.to_owned());
            assert!(config.validate().is_err(), "{url}");
        }
    }

    #[test]
    fn monitoring_settings_map_to_options() {
        let env: HashMap<&str, &str> = HashMap::from([
            ("ZEFIR_NODE_NAME", "prod-1"),
            ("ZEFIR_DISK_MOUNTS", "/, /var/lib/docker"),
            ("ZEFIR_AUTO_RESTART", "true"),
            ("ZEFIR_HEARTBEAT_URL", "https://hc-ping.com/abc"),
        ]);
        let mut config = Config::from_toml(
            "[monitoring]\ncrash_loop_restarts = 4\ndisk_threshold_percent = 90\n\
             [alerts]\ncooldown_secs = 60\n[heartbeat]\nmethod = \"post\"\ninterval_secs = 60",
        )
        .unwrap();
        config
            .apply_env(|k| env.get(k).map(|v| (*v).to_owned()))
            .unwrap();
        config.validate().unwrap();
        let options = config.node.monitor_options().unwrap();
        assert_eq!(options.node.as_str(), "prod-1");
        assert!(options.auto_restart);
        assert_eq!(options.crash_loop.max_crashes.get(), 4);
        assert!((options.disk_threshold_percent - 90.0).abs() < f64::EPSILON);
        assert_eq!(options.rollup_retention, Duration::from_hours(7 * 24));
        assert_eq!(config.node.monitoring.disk_mounts, ["/", "/var/lib/docker"]);
        let hub = config.hub_options(true).unwrap();
        assert_eq!(hub.policy.cooldown, Duration::from_mins(1));
        assert_eq!(hub.local_node.unwrap().as_str(), "prod-1");
        assert_eq!(
            config.external_heartbeat(),
            Some(("https://hc-ping.com/abc", PingMethod::Post))
        );
        assert_eq!(Config::default().external_heartbeat(), None);
    }

    #[test]
    fn rejects_bad_monitoring_settings() {
        for toml in [
            "node_name = \"Bad Name\"",
            "[monitoring]\nsample_interval_secs = 0",
            "[monitoring]\ndisk_threshold_percent = 80\ndisk_clear_percent = 80",
            "[monitoring]\ndisk_threshold_percent = 101",
            "[monitoring]\ndisk_mounts = [\"relative\"]",
            "[alerts]\nrate_limit = 0",
            "[heartbeat]\nmethod = \"put\"",
            "[heartbeat]\ninterval_secs = 2",
            "[heartbeat]\nurl = \"http://example.com/ping\"",
        ] {
            assert!(
                Config::from_toml(toml).unwrap().validate().is_err(),
                "{toml}"
            );
        }
        let err = Config::from_toml("[heartbeat]\nurl = \"http://example.com/secret-token\"")
            .unwrap()
            .validate()
            .unwrap_err();
        assert!(!err.to_string().contains("secret-token"));
    }

    #[test]
    fn shedding_settings_map_to_the_policy() {
        assert_eq!(Config::default().node.shed_policy(), ShedPolicy::default());
        let env: HashMap<&str, &str> = HashMap::from([
            ("ZEFIR_SHEDDING_ENABLED", "false"),
            ("ZEFIR_SHEDDING_NORMAL_MEMORY_PERCENT", "97.5"),
            ("ZEFIR_SHEDDING_COOLDOWN_SECS", "300"),
        ]);
        let mut config = Config::from_toml(
            "[shedding]\nstagger_secs = 10\n[shedding.expendable]\nmemory_percent = 80\n\
             cpu_percent = 100\nsustain_secs = 90\n[shedding.recovery]\nmemory_percent = 60\n\
             cpu_percent = 70\nsustain_secs = 600",
        )
        .unwrap();
        config
            .apply_env(|k| env.get(k).map(|v| (*v).to_owned()))
            .unwrap();
        config.validate().unwrap();
        let policy = config.node.shed_policy();
        assert!(!policy.enabled);
        assert!((policy.expendable.memory_percent - 80.0).abs() < f64::EPSILON);
        assert_eq!(policy.expendable.sustain, Duration::from_secs(90));
        assert!((policy.normal.memory_percent - 97.5).abs() < f64::EPSILON);
        assert_eq!(policy.recovery.sustain, Duration::from_mins(10));
        assert_eq!(policy.cooldown, Duration::from_mins(5));
        assert_eq!(policy.stagger, Duration::from_secs(10));
        for toml in [
            "[shedding.recovery]\nmemory_percent = 90\ncpu_percent = 70\nsustain_secs = 60",
            "[shedding]\ncooldown_secs = 0",
            "[shedding]\nbogus = 1",
        ] {
            assert!(
                Config::from_toml(toml).and_then(|c| c.validate()).is_err(),
                "{toml}"
            );
        }
        assert!(
            config
                .apply_env(|k| (k == "ZEFIR_SHEDDING_ENABLED").then(|| "maybe".to_owned()))
                .is_err()
        );
    }

    #[test]
    fn node_sections_keep_their_file_layout() {
        let config = Config::from_toml(
            r#"
            listen = "127.0.0.1:9000"
            naming_prefix = "edge"
            node_name = "edge-1"
            [caddy]
            internal_tls = true
            [deploy]
            pull_policy = "never"
            [monitoring]
            auto_restart = true
            [shedding]
            enabled = false
            [alerts]
            cooldown_secs = 60
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(config.listen.port(), 9000);
        assert_eq!(config.node.naming_prefix, "edge");
        assert_eq!(config.node.name().unwrap().as_str(), "edge-1");
        assert!(config.node.caddy.internal_tls);
        assert_eq!(config.node.deploy_options().pull_policy, PullPolicy::Never);
        assert!(config.node.monitoring.auto_restart);
        assert!(!config.node.shed_policy().enabled);
        assert_eq!(config.alerts.cooldown_secs, 60);
        // Unknown keys are still refused, at the top level and in node
        // sections, and parse errors still point at the offending line.
        for (toml, line, fragment) in [
            (
                "unknown = 1",
                "line 1",
                "unknown field `unknown`, expected one of `listen`",
            ),
            ("[caddy]\nbogus = 1", "line 2", "unknown field `bogus`"),
            ("[monitoring]\nbogus = 1", "line 2", "unknown field `bogus`"),
            (
                "[deploy]\nretained_releases = \"many\"",
                "line 2",
                "\"many\"",
            ),
        ] {
            let err = Config::from_toml(toml).unwrap_err().to_string();
            assert!(
                err.contains(line) && err.contains(fragment),
                "{toml}: {err}"
            );
        }
    }

    #[test]
    fn rejects_bad_deploy_settings() {
        for toml in [
            "[deploy]\npull_policy = \"sometimes\"",
            "[deploy]\nretained_releases = 0",
            "[deploy]\nreadiness_timeout_secs = 0",
            "naming_prefix = \"Bad_Prefix\"",
            "[caddy]\nadmin_socket = \"/a\"\nadmin_url = \"http://127.0.0.1:1\"",
        ] {
            assert!(
                Config::from_toml(toml).unwrap().validate().is_err(),
                "{toml}"
            );
        }
    }

    #[test]
    fn auth_section_from_file_and_environment() {
        let config = Config::default();
        assert_eq!(config.auth_options().unwrap(), AuthOptions::default());

        let mut config = Config::from_toml(
            r#"
            [auth]
            session_idle_secs = 600
            cookie_secure = false
            public_url = "HTTPS://Zefir.Example.com/"
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        let options = config.auth_options().unwrap();
        assert_eq!(options.session_idle, Duration::from_secs(600));
        assert!(!options.cookie_secure);
        assert_eq!(
            options.public_origin.as_deref(),
            Some("https://zefir.example.com")
        );

        let env: HashMap<&str, &str> = HashMap::from([
            ("ZEFIR_AUTH_SESSION_TTL_SECS", "3600"),
            ("ZEFIR_AUTH_COOKIE_SECURE", "true"),
            ("ZEFIR_AUTH_PUBLIC_URL", "http://10.0.0.5:8443"),
        ]);
        config
            .apply_env(|k| env.get(k).map(|v| (*v).to_owned()))
            .unwrap();
        let options = config.auth_options().unwrap();
        assert_eq!(options.session_ttl, Duration::from_secs(3600));
        assert!(options.cookie_secure);
        assert_eq!(
            options.public_origin.as_deref(),
            Some("http://10.0.0.5:8443")
        );

        for bad in [
            "zefir.example.com",
            "ftp://x",
            "https://x/dash",
            "https://u@x",
        ] {
            config.auth.public_url = Some(bad.to_owned());
            assert!(config.validate().is_err(), "{bad}");
        }
        config.auth.public_url = None;
        config.auth.session_idle_secs = 0;
        assert!(config.validate().is_err());
        assert!(
            config
                .apply_env(|k| (k == "ZEFIR_AUTH_COOKIE_SECURE").then(|| "maybe".to_owned()))
                .is_err()
        );
    }

    #[test]
    fn tls_section_from_file_and_environment() {
        assert_eq!(Config::default().tls_files(), None);
        let config = Config::from_toml(
            r#"
            listen = "[::]:443"
            [tls]
            cert_file = "/etc/zefir/tls/cert.pem"
            key_file = "/etc/zefir/tls/key.pem"
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(
            config.tls_files(),
            Some((
                Path::new("/etc/zefir/tls/cert.pem"),
                Path::new("/etc/zefir/tls/key.pem")
            ))
        );

        let mut config = Config::default();
        let env: HashMap<&str, &str> = HashMap::from([
            ("ZEFIR_LISTEN", "0.0.0.0:8443"),
            ("ZEFIR_TLS_CERT_FILE", "/run/cert.pem"),
            ("ZEFIR_TLS_KEY_FILE", "/run/key.pem"),
        ]);
        config
            .apply_env(|k| env.get(k).map(|v| (*v).to_owned()))
            .unwrap();
        config.validate().unwrap();
        assert_eq!(
            config.tls_files(),
            Some((Path::new("/run/cert.pem"), Path::new("/run/key.pem")))
        );
        // An empty variable unsets a file from the configuration file.
        config
            .apply_env(|k| (k == "ZEFIR_TLS_KEY_FILE").then(String::new))
            .unwrap();
        assert!(config.validate().is_err(), "a certificate without its key");
        assert!(
            config
                .apply_env(|k| (k == "ZEFIR_TLS_ALLOW_PLAIN_HTTP").then(|| "maybe".to_owned()))
                .is_err()
        );
    }

    #[test]
    fn grpc_section_from_file_and_environment() {
        assert_eq!(Config::default().grpc(), None, "no listener by default");
        let config = Config::from_toml(
            r#"
            [grpc]
            cert_file = "/etc/zefir/grpc/server.pem"
            key_file = "/etc/zefir/grpc/server.key"
            client_ca_file = "/etc/zefir/grpc/ca.pem"
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        let settings = config.grpc().unwrap();
        assert_eq!(settings.listen, "0.0.0.0:8444".parse().unwrap());
        assert_eq!(
            settings.certificate,
            GrpcCertificate::Files {
                cert_file: "/etc/zefir/grpc/server.pem".into(),
                key_file: "/etc/zefir/grpc/server.key".into(),
            }
        );
        assert_eq!(
            settings.client_ca_file.as_deref(),
            Some(Path::new("/etc/zefir/grpc/ca.pem"))
        );
        assert_eq!(settings.url(), None, "no server name");

        // Without files, the internal CA issues the certificate for the
        // server names; the client CA defaults to the internal CA.
        let config = Config::from_toml(
            "[grpc]\nlisten = \"10.0.0.1:9444\"\nserver_names = [\"cp.example\", \"10.0.0.1\"]",
        )
        .unwrap();
        config.validate().unwrap();
        let settings = config.grpc().unwrap();
        assert_eq!(settings.certificate, GrpcCertificate::SelfIssued);
        assert_eq!(settings.client_ca_file, None);
        assert_eq!(settings.url().as_deref(), Some("https://cp.example:9444"));

        // There is no plaintext mode: a certificate source is required.
        let config = Config::from_toml("[grpc]\nlisten = \"10.0.0.1:9444\"").unwrap();
        let err = config.validate().unwrap_err().to_string();
        assert!(err.contains("grpc.server_names"), "{err}");
        let config = Config::from_toml("[grpc]\ncert_file = \"/run/server.pem\"").unwrap();
        let err = config.validate().unwrap_err().to_string();
        assert!(err.contains("both"), "{err}");
        let config = Config::from_toml("[grpc]\nserver_names = [\" \"]").unwrap();
        assert!(config.validate().is_err(), "an empty name");
        assert!(Config::from_toml("[grpc]\nplaintext = true").is_err());

        // Any variable enables the section.
        let mut config = Config::default();
        let env: HashMap<&str, &str> = HashMap::from([
            ("ZEFIR_GRPC_LISTEN", "[::]:9444"),
            ("ZEFIR_GRPC_CERT_FILE", "/run/server.pem"),
            ("ZEFIR_GRPC_KEY_FILE", "/run/server.key"),
            ("ZEFIR_GRPC_CLIENT_CA_FILE", "/run/ca.pem"),
        ]);
        config
            .apply_env(|k| env.get(k).map(|v| (*v).to_owned()))
            .unwrap();
        config.validate().unwrap();
        let settings = config.grpc().unwrap();
        assert_eq!(settings.listen, "[::]:9444".parse().unwrap());
        assert_eq!(
            settings.client_ca_file.as_deref(),
            Some(Path::new("/run/ca.pem"))
        );
        assert!(
            config
                .apply_env(|k| (k == "ZEFIR_GRPC_LISTEN").then(|| "nope".to_owned()))
                .is_err()
        );
        let mut config = Config::default();
        config
            .apply_env(|k| (k == "ZEFIR_GRPC_CERT_FILE").then(|| "/run/server.pem".to_owned()))
            .unwrap();
        assert!(config.validate().is_err(), "a certificate alone");
        let mut config = Config::default();
        config
            .apply_env(|k| (k == "ZEFIR_GRPC_SERVER_NAMES").then(|| "cp.example, ::1,".to_owned()))
            .unwrap();
        config.validate().unwrap();
        let settings = config.grpc().unwrap();
        assert_eq!(settings.server_names, ["cp.example", "::1"]);
        assert_eq!(settings.url().as_deref(), Some("https://cp.example:8444"));
        let ipv6 = GrpcSettings {
            server_names: vec!["::1".to_owned()],
            ..settings
        };
        assert_eq!(ipv6.url().as_deref(), Some("https://[::1]:8444"));
    }

    #[test]
    fn plain_http_is_refused_on_non_loopback_addresses() {
        for listen in ["127.0.0.1:8443", "[::1]:8443"] {
            let config = Config::from_toml(&format!("listen = \"{listen}\"")).unwrap();
            config.validate().unwrap();
        }
        for listen in ["0.0.0.0:8443", "10.0.0.5:8443", "[::]:8443"] {
            let mut config = Config::from_toml(&format!("listen = \"{listen}\"")).unwrap();
            let err = config.validate().unwrap_err().to_string();
            assert!(err.contains("tls.allow_plain_http"), "{err}");
            config
                .apply_env(|k| (k == "ZEFIR_TLS_ALLOW_PLAIN_HTTP").then(|| "true".to_owned()))
                .unwrap();
            config.validate().unwrap();
        }
    }
}
