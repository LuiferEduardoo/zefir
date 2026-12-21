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
//! [shedding]                      # Priority Shedding defaults of this node
//! enabled = true
//! cooldown_secs = 120
//! [shedding.expendable]           # tier 3
//! memory_percent = 85
//! sustain_secs = 60
//! ```
//!
//! See `docs/configuration.md` for every option and its environment variable.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use std::num::NonZeroU32;

use serde::Deserialize;
use thiserror::Error;
use zefir_adapters::caddy::{AdminEndpoint, TlsIssuer};
use zefir_adapters::notify::PingMethod;
use zefir_agent::monitor::MonitorOptions;
use zefir_agent::{DeployOptions, PullPolicy};
use zefir_domain::monitor::CrashLoopPolicy;
use zefir_domain::shedding::ShedPolicy;
use zefir_domain::{AlertPolicy, NodeName};

use crate::app::{AuthOptions, ShedPolicyInput};
use crate::monitoring::HubOptions;

/// Path read when no `--config` is given (if it exists).
pub const DEFAULT_CONFIG_PATH: &str = "/etc/zefir/zefir.toml";
/// Default Caddy Admin API socket.
pub const DEFAULT_ADMIN_SOCKET: &str = "/run/zefir/caddy/caddy-admin.sock";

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

fn invalid(key: &'static str, reason: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        key,
        reason: reason.into(),
    }
}

/// Top-level configuration.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Address of the HTTP API (`ZEFIR_LISTEN`).
    pub listen: SocketAddr,
    /// Directory of `cp.db` and `agent.db` (`ZEFIR_DATA_DIR`).
    pub data_dir: PathBuf,
    /// Master key file, mode `0600` (`ZEFIR_MASTER_KEY_FILE`). `ZEFIR_MASTER_KEY`
    /// (base64) takes precedence when set.
    pub master_key_file: PathBuf,
    /// Prefix of every Docker resource and Caddy route (`ZEFIR_NAMING_PREFIX`).
    pub naming_prefix: String,
    /// Caddy settings.
    pub caddy: CaddySection,
    /// Deploy pipeline settings.
    pub deploy: DeploySection,
    /// Name of this node (`ZEFIR_NODE_NAME`), used in alerts and metrics.
    pub node_name: String,
    /// Metrics, health checks and crash-loop detection.
    pub monitoring: MonitoringSection,
    /// Alert notification throttling.
    pub alerts: AlertsSection,
    /// External heartbeat (dead man's switch).
    pub heartbeat: HeartbeatSection,
    /// Priority Shedding policy of this node (overridable through the API).
    pub shedding: ShedPolicyInput,
    /// Dashboard sessions.
    pub auth: AuthSection,
    /// HTTPS for the API and dashboard listener.
    pub tls: TlsSection,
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

/// `[monitoring]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MonitoringSection {
    /// Where `/proc` is mounted (`ZEFIR_PROC_ROOT`); `/host/proc` when Zefir runs
    /// in a container.
    pub proc_root: PathBuf,
    /// Mount points watched for disk usage (`ZEFIR_DISK_MOUNTS`, comma-separated).
    pub disk_mounts: Vec<String>,
    /// Time between metric samples.
    pub sample_interval_secs: u64,
    /// Raw samples kept in memory.
    pub ring_buffer_secs: u64,
    /// Days of 1-minute rollups kept on disk.
    pub rollup_retention_days: u64,
    /// Time between rollup cleanups.
    pub cleanup_interval_secs: u64,
    /// Disk usage that raises an alert, percent.
    pub disk_threshold_percent: u8,
    /// Disk usage at which the alert resolves, percent.
    pub disk_clear_percent: u8,
    /// Restart services that become unhealthy (`ZEFIR_AUTO_RESTART`).
    pub auto_restart: bool,
    /// First wait between automatic restarts.
    pub restart_backoff_secs: u64,
    /// Longest wait between automatic restarts.
    pub restart_backoff_max_secs: u64,
    /// Crashes within the window that make a crash loop.
    pub crash_loop_restarts: u32,
    /// The crash-loop window.
    pub crash_loop_window_secs: u64,
    /// Time between agent heartbeats.
    pub heartbeat_interval_secs: u64,
    /// Missed heartbeats before a node is lost.
    pub heartbeat_missed: u32,
}

impl Default for MonitoringSection {
    fn default() -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            disk_mounts: vec!["/".to_owned()],
            sample_interval_secs: 5,
            ring_buffer_secs: 3_600,
            rollup_retention_days: 7,
            cleanup_interval_secs: 3_600,
            disk_threshold_percent: 85,
            disk_clear_percent: 80,
            auto_restart: false,
            restart_backoff_secs: 30,
            restart_backoff_max_secs: 600,
            crash_loop_restarts: 5,
            crash_loop_window_secs: 600,
            heartbeat_interval_secs: 5,
            heartbeat_missed: 3,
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
            naming_prefix: "zefir".to_owned(),
            caddy: CaddySection::default(),
            deploy: DeploySection::default(),
            node_name: "local".to_owned(),
            monitoring: MonitoringSection::default(),
            alerts: AlertsSection::default(),
            heartbeat: HeartbeatSection::default(),
            shedding: ShedPolicyInput::default(),
            auth: AuthSection::default(),
            tls: TlsSection::default(),
        }
    }
}

/// `[caddy]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CaddySection {
    /// Admin API Unix socket (`ZEFIR_CADDY_ADMIN_SOCKET`). Default
    /// [`DEFAULT_ADMIN_SOCKET`].
    pub admin_socket: Option<PathBuf>,
    /// Admin API TCP URL, loopback only (`ZEFIR_CADDY_ADMIN_URL`). Mutually
    /// exclusive with `admin_socket`.
    pub admin_url: Option<String>,
    /// ACME account email (`ZEFIR_ACME_EMAIL`).
    pub acme_email: Option<String>,
    /// ACME directory URL; default Let's Encrypt (`ZEFIR_ACME_CA`).
    pub acme_ca: Option<String>,
    /// Use Caddy's internal CA instead of ACME (tests and private networks).
    pub internal_tls: bool,
}

/// `[deploy]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DeploySection {
    /// `always`, `if-missing` or `never` (`ZEFIR_PULL_POLICY`).
    pub pull_policy: String,
    /// Time a candidate has to become ready (`ZEFIR_READINESS_TIMEOUT_SECS`).
    pub readiness_timeout_secs: u64,
    /// Time between readiness probes.
    pub probe_interval_ms: u64,
    /// Delay between cutover and stopping the old container.
    pub drain_delay_secs: u64,
    /// Deployed releases kept per service (`ZEFIR_RETAINED_RELEASES`).
    pub retained_releases: usize,
}

impl Default for DeploySection {
    fn default() -> Self {
        let defaults = DeployOptions::default();
        Self {
            pull_policy: "always".to_owned(),
            readiness_timeout_secs: defaults.readiness_timeout.as_secs(),
            probe_interval_ms: u64::try_from(defaults.probe_interval.as_millis()).unwrap_or(1_000),
            drain_delay_secs: defaults.drain_delay.as_secs(),
            retained_releases: defaults.retained_releases,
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
        if let Some(v) = env("ZEFIR_NAMING_PREFIX") {
            self.naming_prefix = v;
        }
        if let Some(v) = env("ZEFIR_CADDY_ADMIN_SOCKET") {
            self.caddy.admin_socket = Some(v.into());
            self.caddy.admin_url = None;
        }
        if let Some(v) = env("ZEFIR_CADDY_ADMIN_URL") {
            self.caddy.admin_url = Some(v);
            self.caddy.admin_socket = None;
        }
        if let Some(v) = env("ZEFIR_ACME_EMAIL") {
            self.caddy.acme_email = Some(v);
        }
        if let Some(v) = env("ZEFIR_ACME_CA") {
            self.caddy.acme_ca = Some(v);
        }
        if let Some(v) = env("ZEFIR_PULL_POLICY") {
            self.deploy.pull_policy = v;
        }
        if let Some(v) = env("ZEFIR_READINESS_TIMEOUT_SECS") {
            self.deploy.readiness_timeout_secs = v
                .parse()
                .map_err(|e| invalid("ZEFIR_READINESS_TIMEOUT_SECS", format!("{e}")))?;
        }
        if let Some(v) = env("ZEFIR_RETAINED_RELEASES") {
            self.deploy.retained_releases = v
                .parse()
                .map_err(|e| invalid("ZEFIR_RETAINED_RELEASES", format!("{e}")))?;
        }
        if let Some(v) = env("ZEFIR_NODE_NAME") {
            self.node_name = v;
        }
        if let Some(v) = env("ZEFIR_PROC_ROOT") {
            self.monitoring.proc_root = v.into();
        }
        if let Some(v) = env("ZEFIR_DISK_MOUNTS") {
            self.monitoring.disk_mounts = v
                .split(',')
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
                .collect();
        }
        if let Some(v) = env("ZEFIR_AUTO_RESTART") {
            self.monitoring.auto_restart = v
                .parse()
                .map_err(|e| invalid("ZEFIR_AUTO_RESTART", format!("{e}")))?;
        }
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
        self.apply_shedding_env(&env)?;
        self.apply_auth_env(&env)?;
        self.apply_tls_env(&env)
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

    fn apply_shedding_env(
        &mut self,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<(), ConfigError> {
        fn parse<T: std::str::FromStr>(key: &'static str, value: &str) -> Result<T, ConfigError>
        where
            T::Err: std::fmt::Display,
        {
            value.parse().map_err(|e| invalid(key, format!("{e}")))
        }
        let s = &mut self.shedding;
        if let Some(v) = env("ZEFIR_SHEDDING_ENABLED") {
            s.enabled = parse("ZEFIR_SHEDDING_ENABLED", &v)?;
        }
        if let Some(v) = env("ZEFIR_SHEDDING_EXPENDABLE_MEMORY_PERCENT") {
            s.expendable.memory_percent = parse("ZEFIR_SHEDDING_EXPENDABLE_MEMORY_PERCENT", &v)?;
        }
        if let Some(v) = env("ZEFIR_SHEDDING_NORMAL_MEMORY_PERCENT") {
            s.normal.memory_percent = parse("ZEFIR_SHEDDING_NORMAL_MEMORY_PERCENT", &v)?;
        }
        if let Some(v) = env("ZEFIR_SHEDDING_RECOVERY_MEMORY_PERCENT") {
            s.recovery.memory_percent = parse("ZEFIR_SHEDDING_RECOVERY_MEMORY_PERCENT", &v)?;
        }
        if let Some(v) = env("ZEFIR_SHEDDING_COOLDOWN_SECS") {
            s.cooldown_secs = parse("ZEFIR_SHEDDING_COOLDOWN_SECS", &v)?;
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
    /// - the shedding policy is incoherent (see [`ShedPolicy::validate`]);
    /// - a session lifetime is zero, or `auth.public_url` is not an
    ///   `http(s)://host[:port]` URL.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.caddy.admin_socket.is_some() && self.caddy.admin_url.is_some() {
            return Err(invalid(
                "caddy.admin_url",
                "set either caddy.admin_socket or caddy.admin_url, not both",
            ));
        }
        if let Some(url) = &self.caddy.admin_url
            && !is_loopback_http(url)
        {
            return Err(invalid(
                "caddy.admin_url",
                "the Caddy Admin API must be a Unix socket or http:// on 127.0.0.1, [::1] or localhost",
            ));
        }
        self.pull_policy()?;
        if self.deploy.readiness_timeout_secs == 0 || self.deploy.probe_interval_ms == 0 {
            return Err(invalid(
                "deploy",
                "readiness_timeout_secs and probe_interval_ms must be positive",
            ));
        }
        if self.deploy.retained_releases == 0 {
            return Err(invalid(
                "deploy.retained_releases",
                "keep at least one release (the live one)",
            ));
        }
        zefir_domain::naming::ResourceNaming::new(self.naming_prefix.as_str())
            .map_err(|e| invalid("naming_prefix", e.to_string()))?;
        self.node()?;
        self.validate_monitoring()?;
        self.shed_policy()
            .validate()
            .map_err(|e| invalid("shedding", e.to_string()))?;
        self.validate_heartbeat()?;
        self.validate_tls()?;
        self.auth_options().map(|_| ())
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

    /// This node's default shedding policy.
    #[must_use]
    pub fn shed_policy(&self) -> ShedPolicy {
        self.shedding.to_policy()
    }

    fn validate_monitoring(&self) -> Result<(), ConfigError> {
        let m = &self.monitoring;
        if [
            m.sample_interval_secs,
            m.ring_buffer_secs,
            m.rollup_retention_days,
            m.cleanup_interval_secs,
            m.restart_backoff_secs,
            m.crash_loop_window_secs,
            m.heartbeat_interval_secs,
            self.alerts.rate_window_secs,
            self.alerts.timeout_secs,
        ]
        .contains(&0)
            || m.crash_loop_restarts == 0
            || m.heartbeat_missed == 0
            || self.alerts.rate_limit == 0
        {
            return Err(invalid(
                "monitoring",
                "intervals, windows, retention and thresholds must be positive",
            ));
        }
        if m.disk_threshold_percent > 100 || m.disk_clear_percent >= m.disk_threshold_percent {
            return Err(invalid(
                "monitoring.disk_threshold_percent",
                "expected disk_clear_percent < disk_threshold_percent <= 100",
            ));
        }
        if m.disk_mounts.iter().any(|p| !p.starts_with('/')) {
            return Err(invalid(
                "monitoring.disk_mounts",
                "mount points must be absolute paths",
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

    /// This node's name.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] if `node_name` is not a valid slug.
    pub fn node(&self) -> Result<NodeName, ConfigError> {
        NodeName::new(self.node_name.as_str()).map_err(|e| invalid("node_name", e.to_string()))
    }

    /// The monitoring loop options.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] for an invalid node name.
    pub fn monitor_options(&self) -> Result<MonitorOptions, ConfigError> {
        let m = &self.monitoring;
        let mut options = MonitorOptions::new(self.node()?);
        options.sample_interval = Duration::from_secs(m.sample_interval_secs);
        options.ring_retention = Duration::from_secs(m.ring_buffer_secs);
        options.rollup_retention = Duration::from_hours(m.rollup_retention_days.saturating_mul(24));
        options.cleanup_interval = Duration::from_secs(m.cleanup_interval_secs);
        options.disk_threshold_percent = f64::from(m.disk_threshold_percent);
        options.disk_clear_percent = f64::from(m.disk_clear_percent);
        options.auto_restart = m.auto_restart;
        options.restart_backoff = Duration::from_secs(m.restart_backoff_secs);
        options.restart_backoff_max = Duration::from_secs(m.restart_backoff_max_secs);
        options.crash_loop = CrashLoopPolicy {
            max_crashes: NonZeroU32::new(m.crash_loop_restarts).unwrap_or(NonZeroU32::MIN),
            window: Duration::from_secs(m.crash_loop_window_secs),
        };
        options.heartbeat_interval = Duration::from_secs(m.heartbeat_interval_secs);
        Ok(options)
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
            heartbeat_interval: Duration::from_secs(self.monitoring.heartbeat_interval_secs),
            heartbeat_missed: NonZeroU32::new(self.monitoring.heartbeat_missed)
                .unwrap_or(NonZeroU32::MIN),
            local_node: if with_agent { Some(self.node()?) } else { None },
        })
    }

    /// The external heartbeat: `(url, method)` if configured.
    #[must_use]
    pub fn external_heartbeat(&self) -> Option<(&str, PingMethod)> {
        let url = self.heartbeat.url.as_deref()?;
        // `validate` rejected unknown methods.
        Some((url, self.ping_method().unwrap_or_default()))
    }

    fn pull_policy(&self) -> Result<PullPolicy, ConfigError> {
        match self.deploy.pull_policy.as_str() {
            "always" => Ok(PullPolicy::Always),
            "if-missing" => Ok(PullPolicy::IfMissing),
            "never" => Ok(PullPolicy::Never),
            other => Err(invalid(
                "deploy.pull_policy",
                format!("`{other}`: expected always, if-missing or never"),
            )),
        }
    }

    /// Where the Caddy Admin API listens.
    #[must_use]
    pub fn admin_endpoint(&self) -> AdminEndpoint {
        match (&self.caddy.admin_url, &self.caddy.admin_socket) {
            (Some(url), _) => AdminEndpoint::Http(url.clone()),
            (None, Some(socket)) => AdminEndpoint::Unix(socket.clone()),
            (None, None) => AdminEndpoint::Unix(PathBuf::from(DEFAULT_ADMIN_SOCKET)),
        }
    }

    /// The certificate issuer for routed hostnames.
    #[must_use]
    pub fn tls_issuer(&self) -> TlsIssuer {
        if self.caddy.internal_tls {
            TlsIssuer::Internal
        } else {
            TlsIssuer::Acme {
                email: self.caddy.acme_email.clone(),
                ca: self.caddy.acme_ca.clone(),
            }
        }
    }

    /// The deploy pipeline options.
    #[must_use]
    pub fn deploy_options(&self) -> DeployOptions {
        DeployOptions {
            // `validate` rejected unknown policies.
            pull_policy: self.pull_policy().unwrap_or_default(),
            readiness_timeout: Duration::from_secs(self.deploy.readiness_timeout_secs),
            probe_interval: Duration::from_millis(self.deploy.probe_interval_ms),
            drain_delay: Duration::from_secs(self.deploy.drain_delay_secs),
            retained_releases: self.deploy.retained_releases,
        }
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

fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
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

    use super::*;

    #[test]
    fn defaults_are_secure_and_valid() {
        let config = Config::default();
        config.validate().unwrap();
        assert!(config.listen.ip().is_loopback());
        assert_eq!(
            config.admin_endpoint(),
            AdminEndpoint::Unix(DEFAULT_ADMIN_SOCKET.into())
        );
        assert_eq!(config.deploy_options(), DeployOptions::default());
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
            config.admin_endpoint(),
            AdminEndpoint::Http("http://127.0.0.1:2019".into())
        );
        let options = config.deploy_options();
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
        assert_eq!(config.caddy.admin_socket, None);
        assert_eq!(config.deploy.retained_releases, 9);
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
            config.caddy.admin_url = Some(url.to_owned());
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
        let options = config.monitor_options().unwrap();
        assert_eq!(options.node.as_str(), "prod-1");
        assert!(options.auto_restart);
        assert_eq!(options.crash_loop.max_crashes.get(), 4);
        assert!((options.disk_threshold_percent - 90.0).abs() < f64::EPSILON);
        assert_eq!(options.rollup_retention, Duration::from_hours(7 * 24));
        assert_eq!(config.monitoring.disk_mounts, ["/", "/var/lib/docker"]);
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
        assert_eq!(Config::default().shed_policy(), ShedPolicy::default());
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
        let policy = config.shed_policy();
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
