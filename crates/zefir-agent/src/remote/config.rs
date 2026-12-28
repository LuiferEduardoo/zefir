//! The configuration of a remote node's agent (`zefir-agent run`), usually
//! `/etc/zefir/agent.toml`:
//!
//! ```toml
//! data_dir = "/var/lib/zefir"          # agent.db, node.key, tls/
//! node_name = "edge-1"                 # alerts and metrics on this node
//!
//! [control_plane]
//! url = "https://cp.example.com:8444"  # the [grpc] listener (default: the enrolled URL)
//! # ca_file = "/var/lib/zefir/tls/ca.pem"
//! # cert_file = "/var/lib/zefir/tls/node.pem"
//! # key_file = "/var/lib/zefir/tls/node.key"
//!
//! [caddy]                              # and [deploy], [monitoring], [shedding]
//! acme_email = "ops@example.com"
//! ```
//!
//! The node-scoped keys are those of the Control Plane's `zefir.toml` (a
//! [`NodeConfig`]), with the same `ZEFIR_*` overrides.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;
use zefir_adapters::tls::TlsFiles;

use crate::node::{
    CaddySection, DeploySection, MonitoringSection, NodeConfig, NodeConfigError, ShedPolicyInput,
};

/// Path read when `zefir-agent run` gets no `--config`.
pub const DEFAULT_AGENT_CONFIG_PATH: &str = "/etc/zefir/agent.toml";

/// An invalid agent configuration.
#[derive(Debug, Error)]
pub enum AgentConfigError {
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

impl From<NodeConfigError> for AgentConfigError {
    fn from(err: NodeConfigError) -> Self {
        match err {
            NodeConfigError::Invalid { key, reason } => Self::Invalid { key, reason },
        }
    }
}

/// `[control_plane]`: where the agent connects and the PEM files it
/// authenticates with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ControlPlaneSection {
    /// The Control Plane's gRPC URL, `https://host[:port]` (port 8444 when
    /// omitted) (`ZEFIR_CONTROL_PLANE_URL`). Optional for an enrolled node,
    /// which defaults to the URL it enrolled with.
    pub url: String,
    /// The fleet CA certificate (default `<data_dir>/tls/ca.pem`): the only
    /// trust anchor for the Control Plane's certificate.
    pub ca_file: Option<PathBuf>,
    /// This node's certificate (default `<data_dir>/tls/node.pem`).
    pub cert_file: Option<PathBuf>,
    /// This node's private key, mode `0600` (default `<data_dir>/tls/node.key`).
    pub key_file: Option<PathBuf>,
}

/// The configuration of a remote node's agent (see the module docs).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(from = "AgentConfigFile")]
pub struct AgentConfig {
    /// Directory of `agent.db`, the node key and the default TLS files
    /// (`ZEFIR_DATA_DIR`).
    pub data_dir: PathBuf,
    /// The Control Plane connection.
    pub control_plane: ControlPlaneSection,
    /// The node-scoped settings (naming, Caddy, deploy, monitoring, shedding),
    /// at the top level and in their own sections.
    pub node: NodeConfig,
}

/// The flat on-disk layout of [`AgentConfig`] (like the Control Plane's, not
/// `#[serde(flatten)]`, which loses the position of parse errors).
#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct AgentConfigFile {
    data_dir: PathBuf,
    naming_prefix: String,
    node_name: String,
    control_plane: ControlPlaneSection,
    caddy: CaddySection,
    deploy: DeploySection,
    monitoring: MonitoringSection,
    shedding: ShedPolicyInput,
}

impl Default for AgentConfigFile {
    fn default() -> Self {
        let AgentConfig {
            data_dir,
            control_plane,
            node:
                NodeConfig {
                    naming_prefix,
                    node_name,
                    caddy,
                    deploy,
                    monitoring,
                    shedding,
                },
        } = AgentConfig::default();
        Self {
            data_dir,
            naming_prefix,
            node_name,
            control_plane,
            caddy,
            deploy,
            monitoring,
            shedding,
        }
    }
}

impl From<AgentConfigFile> for AgentConfig {
    fn from(file: AgentConfigFile) -> Self {
        Self {
            data_dir: file.data_dir,
            control_plane: file.control_plane,
            node: NodeConfig {
                naming_prefix: file.naming_prefix,
                node_name: file.node_name,
                caddy: file.caddy,
                deploy: file.deploy,
                monitoring: file.monitoring,
                shedding: file.shedding,
            },
        }
    }
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("/var/lib/zefir"),
            control_plane: ControlPlaneSection::default(),
            node: NodeConfig::default(),
        }
    }
}

impl AgentConfig {
    /// Parses a TOML document (without environment overrides or validation).
    ///
    /// # Errors
    ///
    /// [`AgentConfigError::Parse`] for invalid TOML or unknown keys.
    pub fn from_toml(text: &str) -> Result<Self, AgentConfigError> {
        toml::from_str(text).map_err(|e| AgentConfigError::Parse(e.to_string()))
    }

    /// Loads `path`, applies `ZEFIR_*` environment overrides and validates the
    /// result.
    ///
    /// # Errors
    ///
    /// Any [`AgentConfigError`].
    pub fn load(path: &Path) -> Result<Self, AgentConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| AgentConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let mut config = Self::from_toml(&text)?;
        config.apply_env(|key| std::env::var(key).ok())?;
        config.validate()?;
        Ok(config)
    }

    /// Applies `ZEFIR_DATA_DIR`, `ZEFIR_CONTROL_PLANE_URL` and the node's
    /// overrides read through `env`.
    ///
    /// # Errors
    ///
    /// [`AgentConfigError::Invalid`] for unparsable values.
    pub fn apply_env(
        &mut self,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<(), AgentConfigError> {
        if let Some(v) = env("ZEFIR_DATA_DIR") {
            self.data_dir = v.into();
        }
        if let Some(v) = env("ZEFIR_CONTROL_PLANE_URL") {
            self.control_plane.url = v;
        }
        Ok(self.node.apply_env(env)?)
    }

    /// Checks the node settings and the Control Plane URL, when set.
    ///
    /// # Errors
    ///
    /// [`AgentConfigError::Invalid`] for an invalid node setting (see
    /// [`NodeConfig::validate`]) or a non-`https://` URL.
    pub fn validate(&self) -> Result<(), AgentConfigError> {
        self.node.validate()?;
        self.control_plane_url()?;
        Ok(())
    }

    /// The Control Plane URL, or `None` when it is not set (an enrolled node
    /// then uses the URL it enrolled with).
    ///
    /// # Errors
    ///
    /// [`AgentConfigError::Invalid`] unless it is empty or
    /// `https://host[:port]`.
    pub fn control_plane_url(&self) -> Result<Option<&str>, AgentConfigError> {
        let url = self.control_plane.url.trim();
        if url.is_empty() {
            return Ok(None);
        }
        validate_url(url).map(Some)
    }

    /// Loads `path` like [`Self::load`], or starts from the defaults (with
    /// the environment overrides) when the file does not exist: enrollment
    /// may run before the configuration file is written.
    ///
    /// # Errors
    ///
    /// Any [`AgentConfigError`] except a missing file.
    pub fn load_or_default(path: &Path) -> Result<Self, AgentConfigError> {
        if path.exists() {
            return Self::load(path);
        }
        let mut config = Self::default();
        config.apply_env(|key| std::env::var(key).ok())?;
        config.validate()?;
        Ok(config)
    }

    /// The node's PEM files, defaulting to `<data_dir>/tls/{ca.pem, node.pem,
    /// node.key}`.
    #[must_use]
    pub fn tls_files(&self) -> TlsFiles {
        let tls = self.data_dir.join("tls");
        let c = &self.control_plane;
        TlsFiles {
            ca_file: c.ca_file.clone().unwrap_or_else(|| tls.join("ca.pem")),
            cert_file: c.cert_file.clone().unwrap_or_else(|| tls.join("node.pem")),
            key_file: c.key_file.clone().unwrap_or_else(|| tls.join("node.key")),
        }
    }

    /// Path of the agent database.
    #[must_use]
    pub fn agent_db(&self) -> PathBuf {
        self.data_dir.join("agent.db")
    }

    /// The database backups kept on this node: `<data_dir>/backups`.
    #[must_use]
    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    /// Path of the node key, which seals the cached secrets (mode `0600`,
    /// created on first start).
    #[must_use]
    pub fn node_key(&self) -> PathBuf {
        self.data_dir.join("node.key")
    }
}

/// Checks a Control Plane URL: `https://host[:port]` (the `[grpc]`
/// listener), with an optional trailing slash.
///
/// # Errors
///
/// [`AgentConfigError::Invalid`] (key `control_plane.url`) otherwise.
pub fn validate_url(url: &str) -> Result<&str, AgentConfigError> {
    let url = url.trim();
    let authority = url.strip_prefix("https://").unwrap_or_default();
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty() || authority.contains(['/', '?', '#', '@', ' ']) {
        return Err(AgentConfigError::Invalid {
            key: "control_plane.url",
            reason: "expected https://host[:port] (the Control Plane's [grpc] listener)".to_owned(),
        });
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::HashMap;

    use super::*;

    #[test]
    fn a_minimal_file_uses_the_defaults() {
        let config = AgentConfig::from_toml(
            r#"
            [control_plane]
            url = "https://cp.example.com:8444"
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(config.data_dir, Path::new("/var/lib/zefir"));
        assert_eq!(config.node, NodeConfig::default());
        assert_eq!(
            config.control_plane_url().unwrap(),
            Some("https://cp.example.com:8444")
        );
        assert_eq!(
            config.tls_files(),
            TlsFiles {
                ca_file: "/var/lib/zefir/tls/ca.pem".into(),
                cert_file: "/var/lib/zefir/tls/node.pem".into(),
                key_file: "/var/lib/zefir/tls/node.key".into(),
            }
        );
        assert_eq!(config.agent_db(), Path::new("/var/lib/zefir/agent.db"));
        assert_eq!(config.node_key(), Path::new("/var/lib/zefir/node.key"));
    }

    #[test]
    fn node_sections_keep_the_control_plane_layout() {
        let config = AgentConfig::from_toml(
            r#"
            data_dir = "/srv/zefir"
            node_name = "edge-1"
            naming_prefix = "edge"

            [control_plane]
            url = "https://10.0.0.1"
            ca_file = "/etc/zefir/ca.pem"
            cert_file = "/etc/zefir/node.pem"
            key_file = "/etc/zefir/node.key"

            [caddy]
            acme_email = "ops@example.com"

            [deploy]
            retained_releases = 3

            [shedding]
            enabled = false
            "#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(config.node.node_name, "edge-1");
        assert_eq!(config.node.naming_prefix, "edge");
        assert_eq!(
            config.node.caddy.acme_email.as_deref(),
            Some("ops@example.com")
        );
        assert_eq!(config.node.deploy.retained_releases, 3);
        assert!(!config.node.shedding.enabled);
        assert_eq!(config.tls_files().ca_file, Path::new("/etc/zefir/ca.pem"));
        assert_eq!(config.agent_db(), Path::new("/srv/zefir/agent.db"));
    }

    #[test]
    fn unknown_keys_are_refused() {
        let err = AgentConfig::from_toml("listen = \"0.0.0.0:8443\"").unwrap_err();
        assert!(matches!(err, AgentConfigError::Parse(_)), "{err}");
        let err = AgentConfig::from_toml("[control_plane]\ntoken = \"x\"").unwrap_err();
        assert!(matches!(err, AgentConfigError::Parse(_)), "{err}");
    }

    #[test]
    fn the_control_plane_url_must_be_https() {
        for url in [
            "http://cp.example.com:8444",
            "cp.example.com:8444",
            "https://",
            "https://cp.example.com/agent",
            "https://user@cp.example.com",
        ] {
            let mut config = AgentConfig::default();
            config.control_plane.url = url.to_owned();
            let err = config.validate().unwrap_err();
            assert!(
                matches!(
                    err,
                    AgentConfigError::Invalid {
                        key: "control_plane.url",
                        ..
                    }
                ),
                "{url}: {err}"
            );
        }
        for url in ["https://cp.example.com", "https://[::1]:8444/"] {
            let mut config = AgentConfig::default();
            config.control_plane.url = url.to_owned();
            config.validate().unwrap();
        }
        // Optional: an enrolled node uses the URL it enrolled with.
        for url in ["", "  "] {
            let mut config = AgentConfig::default();
            config.control_plane.url = url.to_owned();
            config.validate().unwrap();
            assert_eq!(config.control_plane_url().unwrap(), None);
        }
    }

    #[test]
    fn a_missing_file_is_the_defaults_for_enrollment() {
        let dir = tempfile::tempdir().unwrap();
        let config = AgentConfig::load_or_default(&dir.path().join("agent.toml")).unwrap();
        // The environment may override the data directory; nothing else is set.
        assert_eq!(config.control_plane.ca_file, None);
        let path = dir.path().join("agent.toml");
        std::fs::write(&path, "node_name = \"edge-1\"\n").unwrap();
        let config = AgentConfig::load_or_default(&path).unwrap();
        assert_eq!(config.node.node_name, "edge-1");
        std::fs::write(&path, "nope = 1\n").unwrap();
        assert!(AgentConfig::load_or_default(&path).is_err());
    }

    #[test]
    fn environment_overrides_the_file() {
        let mut config = AgentConfig::from_toml("node_name = \"edge-1\"").unwrap();
        let env: HashMap<&str, &str> = HashMap::from([
            ("ZEFIR_DATA_DIR", "/data"),
            ("ZEFIR_CONTROL_PLANE_URL", "https://cp:8444"),
            ("ZEFIR_NODE_NAME", "edge-2"),
        ]);
        config
            .apply_env(|k| env.get(k).map(|v| (*v).to_owned()))
            .unwrap();
        config.validate().unwrap();
        assert_eq!(config.data_dir, Path::new("/data"));
        assert_eq!(config.control_plane.url, "https://cp:8444");
        assert_eq!(config.node.node_name, "edge-2");
    }
}
