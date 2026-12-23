//! [`HttpControlPlane`]: the [`ControlPlane`] port over the HTTP API.
//!
//! - **All-in-one**: the Control Plane runs on this host
//!   (`http://127.0.0.1:8443`). The migration bootstraps its own admin API
//!   token with `zefir-control token create --name zefir-migration --scope
//!   admin --ttl-days 7`, run as the `zefir` user, and keeps it in
//!   `<data_dir>/migration/api-token` (mode `0600`, root) for `zefir migrate
//!   rollback` and `finalize`; a token that no longer works is replaced. The
//!   token is never printed. Revoke it in the dashboard or with `DELETE
//!   /api/v1/tokens/{id}`, and delete the file.
//! - **Agent**: the Control Plane is elsewhere: its API URL (`--url` or
//!   `ZEFIR_URL`) and an admin API token (`ZEFIR_TOKEN`) are required, and the
//!   services are placed on this node (`node:<name>` from
//!   `/etc/zefir/agent.toml`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use zefir_domain::{ProjectName, RegistryAuth, RegistryHost, ServiceName, VolumeSource};

use super::ports::{ControlPlane, ImportSpec, StepError};
use crate::client::{ApiError, Client, decode};
use crate::install::options::Mode;
use crate::install::paths;
use crate::model::{Accepted, Deployment, Service};

/// The Control Plane's local API (all-in-one).
pub const LOCAL_URL: &str = "http://127.0.0.1:8443";
/// The name of the migration's API token.
pub const TOKEN_NAME: &str = "zefir-migration";
/// How long the Control Plane may take to come up.
const READY_TIMEOUT: Duration = Duration::from_secs(180);
/// How long one deployment may take.
const DEPLOY_TIMEOUT: Duration = Duration::from_mins(30);
/// How often a deployment is polled.
const POLL: Duration = Duration::from_secs(2);

/// Where the migration's API token is kept.
#[must_use]
pub fn token_file(data_dir: &Path) -> PathBuf {
    data_dir.join("migration").join("api-token")
}

/// How to reach the Control Plane.
#[derive(Clone)]
pub struct ApiConfig {
    /// all-in-one (local, bootstrapped token) or agent (URL and token given).
    pub mode: Mode,
    /// The data directory (the token file).
    pub data_dir: PathBuf,
    /// The API URL (agent).
    pub url: Option<String>,
    /// An admin API token (agent).
    pub token: Option<String>,
    /// The agent's configuration (its node name).
    pub agent_config: PathBuf,
}

impl std::fmt::Debug for ApiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiConfig")
            .field("mode", &self.mode)
            .field("data_dir", &self.data_dir)
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("agent_config", &self.agent_config)
            .finish()
    }
}

struct Connected {
    client: Client,
    placement: Option<String>,
}

/// The [`ControlPlane`] port over the HTTP API; see the module documentation.
pub struct HttpControlPlane {
    config: ApiConfig,
    connected: OnceCell<Connected>,
}

fn step(context: &str) -> impl Fn(ApiError) -> StepError + '_ {
    move |e| StepError::new(format!("{context}: {e}"))
}

impl HttpControlPlane {
    /// A Control Plane reached as `config` says; nothing is contacted before
    /// [`ControlPlane::connect`].
    #[must_use]
    pub fn new(config: ApiConfig) -> Self {
        Self {
            config,
            connected: OnceCell::new(),
        }
    }

    fn client(&self) -> Result<&Client, StepError> {
        self.connected
            .get()
            .map(|c| &c.client)
            .ok_or_else(|| StepError::new("not connected to the Control Plane"))
    }

    async fn establish(&self) -> Result<Connected, StepError> {
        match self.config.mode {
            Mode::AllInOne => {
                wait_ready(LOCAL_URL).await?;
                let file = token_file(&self.config.data_dir);
                if let Some(token) = read_token(&file)
                    && let Ok(client) = authenticated(LOCAL_URL, token).await
                {
                    return Ok(Connected {
                        client,
                        placement: None,
                    });
                }
                let token = create_token().await?;
                write_token(&file, &token)?;
                let client = authenticated(LOCAL_URL, token).await?;
                Ok(Connected {
                    client,
                    placement: None,
                })
            }
            Mode::Agent => {
                let (url, token) = self.agent_credentials()?;
                let client = authenticated(url, token.to_owned()).await?;
                let placement =
                    node_name(&self.config.agent_config).map(|name| format!("node:{name}"));
                if placement.is_none() {
                    return Err(StepError::new(format!(
                        "{} names no node: the services cannot be placed on this node",
                        self.config.agent_config.display()
                    )));
                }
                Ok(Connected { client, placement })
            }
        }
    }

    fn agent_credentials(&self) -> Result<(&str, &str), StepError> {
        match (&self.config.url, &self.config.token) {
            (Some(url), Some(token)) if !url.is_empty() && !token.is_empty() => Ok((url, token)),
            _ => Err(StepError::new(
                "migrating on an agent node needs the Control Plane's API URL (--url or ZEFIR_URL) and an admin API token (ZEFIR_TOKEN)",
            )),
        }
    }

    fn body(&self, spec: &ImportSpec, domains: bool) -> Value {
        let mut body = json!({
            "name": spec.service.as_str(),
            "image": spec.image,
            "env": spec.env.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(),
            "secrets": spec.secrets.iter().map(|(k, _)| k.to_string()).collect::<Vec<_>>(),
            "volumes": spec.volumes.iter().map(|v| json!({
                "source": match &v.source {
                    VolumeSource::Named(name) => name.to_string(),
                    VolumeSource::Bind(path) => path.to_string(),
                },
                "target": v.target.to_string(),
                "read_only": v.read_only,
            })).collect::<Vec<_>>(),
            "deploy_strategy": if spec.stop_first { "stop-first" } else { "blue-green" },
            "domains": if domains {
                spec.domains.iter().map(ToString::to_string).collect::<Vec<_>>()
            } else {
                Vec::new()
            },
        });
        if let Some(port) = spec.exposure.port() {
            body["port"] = json!(port.get());
        }
        if let Some(placement) = self.connected.get().and_then(|c| c.placement.as_deref()) {
            body["placement"] = json!(placement);
        }
        body
    }
}

/// Polls `<url>/healthz` until it answers.
async fn wait_ready(url: &str) -> Result<(), StepError> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| StepError::new(e.to_string()))?;
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if http
            .get(format!("{url}/healthz"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(StepError::new(format!(
                "the Control Plane at {url} did not answer within {}s (see `journalctl -u zefir-control`)",
                READY_TIMEOUT.as_secs()
            )));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// A client whose token works (`GET /auth/session`).
async fn authenticated(url: &str, token: String) -> Result<Client, StepError> {
    let client = Client::new(url, Some(token)).map_err(step("the Control Plane URL"))?;
    client
        .get(&["auth", "session"], &[])
        .await
        .map_err(step("the API token"))?;
    Ok(client)
}

fn read_token(file: &Path) -> Option<String> {
    let token = std::fs::read_to_string(file).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

fn write_token(file: &Path, token: &str) -> Result<(), StepError> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| StepError::new(format!("cannot create {}: {e}", dir.display())))?;
    }
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(file)
        .map_err(|e| StepError::new(format!("cannot write {}: {e}", file.display())))?;
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| StepError::new(format!("cannot protect {}: {e}", file.display())))?;
    writeln!(out, "{token}")
        .map_err(|e| StepError::new(format!("cannot write {}: {e}", file.display())))
}

/// `zefir-control token create` as the service user; returns the token.
async fn create_token() -> Result<String, StepError> {
    let output = tokio::process::Command::new("runuser")
        .args(["-u", paths::SERVICE_USER, "--", paths::CONTROL_BIN])
        .args(["--config", paths::CONTROL_CONFIG, "token", "create"])
        .args(["--name", TOKEN_NAME, "--scope", "admin", "--ttl-days", "7"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| StepError::new(format!("cannot run zefir-control: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let last = stderr.lines().last().unwrap_or_default().to_owned();
        return Err(StepError::new(format!(
            "`zefir-control token create` failed ({}): {last}",
            output.status
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| StepError::new("`zefir-control token create` printed no token"))
}

/// `node_name` of an agent configuration.
fn node_name(config: &Path) -> Option<String> {
    let text = std::fs::read_to_string(config).ok()?;
    let value: toml::Table = text.parse().ok()?;
    value
        .get("node_name")
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
}

#[async_trait]
impl ControlPlane for HttpControlPlane {
    async fn check(&self) -> Result<(), StepError> {
        match self.config.mode {
            Mode::AllInOne => Ok(()),
            Mode::Agent => self.agent_credentials().map(|_| ()),
        }
    }

    async fn connect(&self) -> Result<(), StepError> {
        if self.connected.initialized() {
            return Ok(());
        }
        let connected = self.establish().await?;
        // Only this task connects; a lost race keeps the first connection.
        let _ = self.connected.set(connected);
        Ok(())
    }

    async fn ensure_project(&self, project: &ProjectName) -> Result<(), StepError> {
        match self
            .client()?
            .post(
                &["projects"],
                &[],
                Some(&json!({ "name": project.as_str() })),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if e.status() == Some(409) => Ok(()),
            Err(e) => Err(step("create the project")(e)),
        }
    }

    async fn create_service(&self, spec: &ImportSpec) -> Result<(), StepError> {
        let body = self.body(spec, false);
        match self
            .client()?
            .post(
                &["projects", spec.project.as_str(), "services"],
                &[],
                Some(&body),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if e.status() == Some(409) => Err(StepError::new(format!(
                "{} already exists in Zefir: it is never overwritten",
                spec.name()
            ))),
            Err(e) => Err(step("create the service")(e)),
        }
    }

    async fn registry_hosts(&self) -> Result<Vec<RegistryHost>, StepError> {
        let raw = self
            .client()?
            .get(&["registries"], &[])
            .await
            .map_err(step("list the registry credentials"))?;
        let hosts = raw
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|c| c.get("host")?.as_str()?.parse().ok())
                    .collect()
            })
            .unwrap_or_default();
        Ok(hosts)
    }

    async fn add_registry(&self, auth: &RegistryAuth) -> Result<(), StepError> {
        let password = std::str::from_utf8(auth.password.expose())
            .map_err(|_| StepError::new(format!("the password of {} is not UTF-8", auth.host)))?;
        self.client()?
            .put(
                &["registries", auth.host.as_str()],
                &json!({ "username": auth.username, "password": password }),
            )
            .await
            .map_err(|e| StepError::new(format!("store the credential of {}: {e}", auth.host)))?;
        Ok(())
    }

    async fn set_secrets(&self, spec: &ImportSpec) -> Result<(), StepError> {
        let client = self.client()?;
        for (key, value) in &spec.secrets {
            client
                .put(
                    &[
                        "projects",
                        spec.project.as_str(),
                        "services",
                        spec.service.as_str(),
                        "secrets",
                        key.as_str(),
                    ],
                    &json!({ "value": value }),
                )
                .await
                .map_err(|e| StepError::new(format!("set the secret {key}: {e}")))?;
        }
        Ok(())
    }

    async fn deploy(&self, spec: &ImportSpec) -> Result<(), StepError> {
        let client = self.client()?;
        let raw = client
            .post(
                &[
                    "projects",
                    spec.project.as_str(),
                    "services",
                    spec.service.as_str(),
                    "deployments",
                ],
                &[],
                Some(&json!({ "image": spec.image })),
            )
            .await
            .map_err(step("deploy"))?
            .unwrap_or(Value::Null);
        let accepted: Accepted = decode(&raw).map_err(step("deploy"))?;
        let deadline = Instant::now() + DEPLOY_TIMEOUT;
        loop {
            let raw = client
                .get(&["deployments", &accepted.deployment_id], &[])
                .await
                .map_err(step("follow the deployment"))?;
            let deployment: Deployment = decode(&raw).map_err(step("follow the deployment"))?;
            match deployment.status.as_str() {
                "succeeded" => return Ok(()),
                "failed" => {
                    return Err(StepError::new(format!(
                        "the deployment failed: {}",
                        deployment.error.unwrap_or_else(|| "no reason given".into())
                    )));
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(StepError::new(format!(
                    "the deployment {} did not finish within {} minutes",
                    accepted.deployment_id,
                    DEPLOY_TIMEOUT.as_secs() / 60
                )));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn route_domains(&self, spec: &ImportSpec) -> Result<(), StepError> {
        let body = self.body(spec, true);
        self.client()?
            .put(
                &[
                    "projects",
                    spec.project.as_str(),
                    "services",
                    spec.service.as_str(),
                ],
                &body,
            )
            .await
            .map(|_| ())
            .map_err(step("route the domains"))
    }

    async fn runs(&self, project: &ProjectName, service: &ServiceName) -> Result<bool, StepError> {
        let raw = self
            .client()?
            .get(
                &["projects", project.as_str(), "services", service.as_str()],
                &[],
            )
            .await
            .map_err(step("read the service"))?;
        let service: Service = decode(&raw).map_err(step("read the service"))?;
        Ok(!service
            .instances
            .iter()
            .any(|i| matches!(i.state.as_str(), "offline" | "shed")))
    }

    async fn delete_service(
        &self,
        project: &ProjectName,
        service: &ServiceName,
    ) -> Result<(), StepError> {
        match self
            .client()?
            .delete(&["projects", project.as_str(), "services", service.as_str()])
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if e.status() == Some(404) => Ok(()),
            Err(e) => Err(step("delete the service")(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_node_name_and_keeps_the_token_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("agent.toml");
        std::fs::write(
            &config,
            "data_dir = \"/var/lib/zefir\"\nnode_name = \"edge-1\"\n",
        )
        .unwrap();
        assert_eq!(node_name(&config).as_deref(), Some("edge-1"));
        assert_eq!(node_name(&dir.path().join("missing")), None);

        let file = token_file(dir.path());
        write_token(&file, "zt_secret").unwrap();
        assert_eq!(read_token(&file).as_deref(), Some("zt_secret"));
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let config = ApiConfig {
            mode: Mode::Agent,
            data_dir: dir.path().to_owned(),
            url: Some("https://cp.example.com".into()),
            token: Some("zt_secret".into()),
            agent_config: config,
        };
        assert!(!format!("{config:?}").contains("zt_secret"));
    }

    #[tokio::test]
    async fn an_agent_needs_a_url_and_a_token() {
        let config = |url: Option<&str>, token: Option<&str>| ApiConfig {
            mode: Mode::Agent,
            data_dir: PathBuf::from("/var/lib/zefir"),
            url: url.map(str::to_owned),
            token: token.map(str::to_owned),
            agent_config: PathBuf::from("/nonexistent/agent.toml"),
        };
        let missing = HttpControlPlane::new(config(Some("https://cp.example.com"), None));
        assert!(missing.check().await.unwrap_err().0.contains("ZEFIR_TOKEN"));
        let ok = HttpControlPlane::new(config(Some("https://cp.example.com"), Some("t")));
        assert_eq!(ok.check().await, Ok(()));
        let local = HttpControlPlane::new(ApiConfig {
            mode: Mode::AllInOne,
            ..config(None, None)
        });
        assert_eq!(local.check().await, Ok(()));
        assert!(
            local
                .ensure_project(&ProjectName::new("shop").unwrap())
                .await
                .is_err()
        );
    }
}
