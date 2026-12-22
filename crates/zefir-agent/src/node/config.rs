//! The node-scoped configuration: resource naming, the Caddy Admin API, the
//! deploy pipeline, monitoring and Priority Shedding.
//!
//! These keys sit at the top level and in their own sections of the Control
//! Plane's `zefir.toml`, which embeds a [`NodeConfig`] while keeping that file
//! layout, so existing configuration files and `ZEFIR_*` variables keep working.
//! On its own, a [`NodeConfig`] reads the same keys:
//!
//! ```toml
//! naming_prefix = "zefir"
//! node_name = "local"
//!
//! [caddy]
//! admin_socket = "/run/zefir/caddy/caddy-admin.sock"
//!
//! [deploy]
//! pull_policy = "always"
//!
//! [monitoring]
//! disk_mounts = ["/"]
//!
//! [shedding]
//! enabled = true
//! ```

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zefir_adapters::caddy::{AdminEndpoint, CaddyConfig, TlsIssuer};
use zefir_domain::monitor::CrashLoopPolicy;
use zefir_domain::naming::ResourceNaming;
use zefir_domain::shedding::{RecoveryRule, ShedPolicy, ShedTrigger};
use zefir_domain::{BindPolicy, HostPath, NodeName};

use crate::deploy::{DeployOptions, PullPolicy};
use crate::monitor::MonitorOptions;

/// Default Caddy Admin API socket.
pub const DEFAULT_ADMIN_SOCKET: &str = "/run/zefir/caddy/caddy-admin.sock";

/// An invalid node configuration value.
#[derive(Debug, Error)]
pub enum NodeConfigError {
    /// A value is invalid.
    #[error("invalid configuration value `{key}`: {reason}")]
    Invalid {
        /// The option.
        key: &'static str,
        /// Why.
        reason: String,
    },
}

fn invalid(key: &'static str, reason: impl Into<String>) -> NodeConfigError {
    NodeConfigError::Invalid {
        key,
        reason: reason.into(),
    }
}

/// The configuration of one node: everything its agent needs to manage Docker,
/// Caddy, deployments, monitoring and shedding.
///
/// Every field takes its default when absent; unknown keys are refused.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NodeConfig {
    /// Prefix of every Docker resource and Caddy route (`ZEFIR_NAMING_PREFIX`).
    pub naming_prefix: String,
    /// Name of this node (`ZEFIR_NODE_NAME`), used in alerts and metrics.
    pub node_name: String,
    /// Caddy settings.
    pub caddy: CaddySection,
    /// Deploy pipeline settings.
    pub deploy: DeploySection,
    /// Metrics, health checks and crash-loop detection.
    pub monitoring: MonitoringSection,
    /// Priority Shedding policy of this node (overridable through the API).
    pub shedding: ShedPolicyInput,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            naming_prefix: "zefir".to_owned(),
            node_name: "local".to_owned(),
            caddy: CaddySection::default(),
            deploy: DeploySection::default(),
            monitoring: MonitoringSection::default(),
            shedding: ShedPolicyInput::default(),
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

/// A shedding trigger, as configured (`[shedding.expendable]`,
/// `[shedding.normal]`) and exchanged with the API.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerInput {
    /// Memory usage above which the tier is stopped, percent.
    pub memory_percent: f64,
    /// CPU usage above which the tier is stopped, percent (`100` disables).
    pub cpu_percent: f64,
    /// How long the pressure must last, seconds.
    pub sustain_secs: u64,
}

impl From<ShedTrigger> for TriggerInput {
    fn from(t: ShedTrigger) -> Self {
        Self {
            memory_percent: t.memory_percent,
            cpu_percent: t.cpu_percent,
            sustain_secs: t.sustain.as_secs(),
        }
    }
}

impl From<TriggerInput> for ShedTrigger {
    fn from(t: TriggerInput) -> Self {
        Self {
            memory_percent: t.memory_percent,
            cpu_percent: t.cpu_percent,
            sustain: Duration::from_secs(t.sustain_secs),
        }
    }
}

/// The recovery rule, as configured (`[shedding.recovery]`) and exchanged with
/// the API.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryInput {
    /// Memory usage below which the node is calm, percent.
    pub memory_percent: f64,
    /// CPU usage below which the node is calm, percent.
    pub cpu_percent: f64,
    /// How long the calm must last, seconds.
    pub sustain_secs: u64,
}

/// A shedding policy: the `[shedding]` configuration section and the body of
/// `PUT /api/v1/shedding/policy`. Absent fields take their defaults.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ShedPolicyInput {
    /// Shedding acts (it always measures).
    pub enabled: bool,
    /// When to stop tier 3 (expendable) services.
    pub expendable: TriggerInput,
    /// When to stop tier 2 (normal) services.
    pub normal: TriggerInput,
    /// When to restore services.
    pub recovery: RecoveryInput,
    /// Minimum time between two state changes, seconds.
    pub cooldown_secs: u64,
    /// Minimum time between two restores, seconds.
    pub stagger_secs: u64,
}

impl Default for ShedPolicyInput {
    fn default() -> Self {
        ShedPolicy::default().into()
    }
}

impl From<ShedPolicy> for ShedPolicyInput {
    fn from(p: ShedPolicy) -> Self {
        Self {
            enabled: p.enabled,
            expendable: p.expendable.into(),
            normal: p.normal.into(),
            recovery: RecoveryInput {
                memory_percent: p.recovery.memory_percent,
                cpu_percent: p.recovery.cpu_percent,
                sustain_secs: p.recovery.sustain.as_secs(),
            },
            cooldown_secs: p.cooldown.as_secs(),
            stagger_secs: p.stagger.as_secs(),
        }
    }
}

impl ShedPolicyInput {
    /// The domain policy (not validated; see [`ShedPolicy::validate`]).
    #[must_use]
    pub fn to_policy(&self) -> ShedPolicy {
        ShedPolicy {
            enabled: self.enabled,
            expendable: self.expendable.into(),
            normal: self.normal.into(),
            recovery: RecoveryRule {
                memory_percent: self.recovery.memory_percent,
                cpu_percent: self.recovery.cpu_percent,
                sustain: Duration::from_secs(self.recovery.sustain_secs),
            },
            cooldown: Duration::from_secs(self.cooldown_secs),
            stagger: Duration::from_secs(self.stagger_secs),
        }
    }
}

impl NodeConfig {
    /// Applies the node's `ZEFIR_*` overrides read through `env`.
    ///
    /// # Errors
    ///
    /// [`NodeConfigError::Invalid`] for unparsable values.
    pub fn apply_env(
        &mut self,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<(), NodeConfigError> {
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
        self.apply_shedding_env(&env)
    }

    fn apply_shedding_env(
        &mut self,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<(), NodeConfigError> {
        fn parse<T: std::str::FromStr>(key: &'static str, value: &str) -> Result<T, NodeConfigError>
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
    /// [`NodeConfigError::Invalid`] when:
    /// - both a Caddy admin socket and URL are set;
    /// - the admin URL is not plain HTTP on a loopback address (a TCP admin API
    ///   reachable from containers can reconfigure all routing);
    /// - the pull policy is unknown, or a deploy duration or retention is zero;
    /// - the naming prefix or the node name is invalid;
    /// - a monitoring interval, window or threshold is out of range;
    /// - the shedding policy is incoherent (see [`ShedPolicy::validate`]).
    pub fn validate(&self) -> Result<(), NodeConfigError> {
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
        self.naming()?;
        self.name()?;
        self.validate_monitoring()?;
        self.shed_policy()
            .validate()
            .map_err(|e| invalid("shedding", e.to_string()))
    }

    fn validate_monitoring(&self) -> Result<(), NodeConfigError> {
        let m = &self.monitoring;
        if [
            m.sample_interval_secs,
            m.ring_buffer_secs,
            m.rollup_retention_days,
            m.cleanup_interval_secs,
            m.restart_backoff_secs,
            m.crash_loop_window_secs,
            m.heartbeat_interval_secs,
        ]
        .contains(&0)
            || m.crash_loop_restarts == 0
            || m.heartbeat_missed == 0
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

    /// This node's name.
    ///
    /// # Errors
    ///
    /// [`NodeConfigError::Invalid`] if `node_name` is not a valid slug.
    pub fn name(&self) -> Result<NodeName, NodeConfigError> {
        NodeName::new(self.node_name.as_str()).map_err(|e| invalid("node_name", e.to_string()))
    }

    /// The resource naming scheme of this node.
    ///
    /// # Errors
    ///
    /// [`NodeConfigError::Invalid`] if `naming_prefix` is invalid.
    pub fn naming(&self) -> Result<ResourceNaming, NodeConfigError> {
        ResourceNaming::new(self.naming_prefix.as_str())
            .map_err(|e| invalid("naming_prefix", e.to_string()))
    }

    /// This node's default shedding policy.
    #[must_use]
    pub fn shed_policy(&self) -> ShedPolicy {
        self.shedding.to_policy()
    }

    /// The monitoring loop options.
    ///
    /// # Errors
    ///
    /// [`NodeConfigError::Invalid`] for an invalid node name.
    pub fn monitor_options(&self) -> Result<MonitorOptions, NodeConfigError> {
        let m = &self.monitoring;
        let mut options = MonitorOptions::new(self.name()?);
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

    fn pull_policy(&self) -> Result<PullPolicy, NodeConfigError> {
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

    /// The settings of this node's Caddy gateway: its Admin API, the route
    /// prefix of the naming scheme and the certificate issuer. Every client of
    /// the node's Caddy builds its gateway from them, so their bootstraps agree.
    ///
    /// # Errors
    ///
    /// [`NodeConfigError::Invalid`] if `naming_prefix` is invalid.
    pub fn caddy_config(&self) -> Result<CaddyConfig, NodeConfigError> {
        let mut caddy = CaddyConfig::new(self.admin_endpoint(), self.naming()?.route_prefix());
        caddy.server.tls = self.tls_issuer();
        Ok(caddy)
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

    /// Which host paths service bind mounts may use: the standard
    /// [`BindPolicy`], plus the directory of the Caddy Admin API socket (a
    /// non-default socket path would otherwise be mountable).
    #[must_use]
    pub fn bind_policy(&self) -> BindPolicy {
        let socket_dir = match self.admin_endpoint() {
            AdminEndpoint::Unix(socket) => socket
                .parent()
                .and_then(|dir| dir.to_str())
                .and_then(|dir| HostPath::new(dir).ok()),
            AdminEndpoint::Http(_) => None,
        };
        socket_dir.map_or_else(BindPolicy::standard, |dir| BindPolicy::standard().deny(dir))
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
}

/// Whether `url` is plain `http://` on a loopback host (`127.0.0.0/8`, `[::1]`
/// or `localhost`).
#[must_use]
pub fn is_loopback_http(url: &str) -> bool {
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn defaults_are_valid() {
        let config = NodeConfig::default();
        config.validate().unwrap();
        assert_eq!(config.name().unwrap().as_str(), "local");
        assert_eq!(
            config.admin_endpoint(),
            AdminEndpoint::Unix(DEFAULT_ADMIN_SOCKET.into())
        );
        assert_eq!(config.deploy_options(), DeployOptions::default());
        assert_eq!(config.shed_policy(), ShedPolicy::default());
    }

    #[test]
    fn bind_mounts_never_reach_the_caddy_admin_socket() {
        let mut config = NodeConfig::default();
        assert_eq!(
            config.bind_policy(),
            BindPolicy::standard().deny(HostPath::new("/run/zefir/caddy").unwrap())
        );
        config.caddy.admin_socket = Some("/srv/zefir/caddy/admin.sock".into());
        let dir = HostPath::new("/srv/zefir/caddy").unwrap();
        assert!(config.bind_policy().check(&dir, true).is_err());
        let sibling = HostPath::new("/srv/zefir/data").unwrap();
        assert!(config.bind_policy().check(&sibling, false).is_ok());
    }

    #[test]
    fn parses_on_its_own() {
        let config: NodeConfig = toml::from_str(
            "naming_prefix = \"edge\"\nnode_name = \"edge-1\"\n\
             [caddy]\ninternal_tls = true\n[deploy]\npull_policy = \"never\"\n\
             [monitoring]\nauto_restart = true\n[shedding]\nenabled = false",
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(config.naming().unwrap().route_prefix(), "edge-svc-");
        assert_eq!(config.monitor_options().unwrap().node.as_str(), "edge-1");
        assert_eq!(config.tls_issuer(), TlsIssuer::Internal);
        assert_eq!(config.deploy_options().pull_policy, PullPolicy::Never);
        assert!(config.monitoring.auto_restart);
        assert!(!config.shed_policy().enabled);
        assert!(toml::from_str::<NodeConfig>("[caddy]\nbogus = 1").is_err());
        assert!(toml::from_str::<NodeConfig>("bogus = 1").is_err());
    }

    #[test]
    fn environment_overrides_node_settings() {
        let env: HashMap<&str, &str> = HashMap::from([
            ("ZEFIR_NAMING_PREFIX", "edge"),
            ("ZEFIR_CADDY_ADMIN_URL", "http://localhost:2019"),
            ("ZEFIR_PULL_POLICY", "if-missing"),
            ("ZEFIR_NODE_NAME", "edge-2"),
            ("ZEFIR_SHEDDING_COOLDOWN_SECS", "300"),
        ]);
        let mut config = NodeConfig::default();
        config
            .apply_env(|k| env.get(k).map(|v| (*v).to_owned()))
            .unwrap();
        config.validate().unwrap();
        assert_eq!(config.naming_prefix, "edge");
        assert_eq!(
            config.admin_endpoint(),
            AdminEndpoint::Http("http://localhost:2019".into())
        );
        assert_eq!(config.deploy_options().pull_policy, PullPolicy::IfMissing);
        assert_eq!(config.name().unwrap().as_str(), "edge-2");
        assert_eq!(config.shed_policy().cooldown, Duration::from_mins(5));
        let err = config
            .apply_env(|k| (k == "ZEFIR_AUTO_RESTART").then(|| "maybe".to_owned()))
            .unwrap_err();
        assert!(err.to_string().contains("ZEFIR_AUTO_RESTART"), "{err}");
    }

    #[test]
    fn policy_input_round_trips_and_defaults() {
        let input = ShedPolicyInput::default();
        assert_eq!(input.to_policy(), ShedPolicy::default());
        let parsed: ShedPolicyInput =
            serde_json::from_str(r#"{"enabled": false, "cooldown_secs": 300}"#).unwrap();
        assert!(!parsed.enabled);
        assert_eq!(parsed.cooldown_secs, 300);
        assert_eq!(parsed.expendable, input.expendable);
        assert!(serde_json::from_str::<ShedPolicyInput>(r#"{"bogus": 1}"#).is_err());
    }
}
