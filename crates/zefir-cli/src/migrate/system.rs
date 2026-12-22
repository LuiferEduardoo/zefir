//! The migration's ports on a real host: Docker and nginx through
//! [`zefir_adapters::migration`], Caddy through its Admin API socket, the
//! backups under `<data_dir>/migration/`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use zefir_adapters::caddy::{AdminEndpoint, CaddyConfig, CaddyGateway, TlsIssuer};
use zefir_adapters::discovery::{ContainerNginx, HostNginx};
use zefir_adapters::migration::{ContainerNginxControl, DockerHost, HostNginxControl};
use zefir_domain::Hostname;
use zefir_domain::migration::NginxHost;
use zefir_domain::naming::ResourceNaming;
use zefir_domain::ports::{NginxConfigSource, ProxyGateway};

use super::ports::{
    Backups, ContainerState, Containers, Edge, NginxControl, NginxLocator, Rebind, StepError,
};
use crate::install::paths;
use crate::install::steps::caddy_run_args;

/// The `@id` of Caddy's route to nginx.
pub const FALLBACK_ROUTE: &str = "zefir-nginx-fallback";
/// How long a container gets between `SIGTERM` and `SIGKILL`.
const STOP_GRACE: Duration = Duration::from_secs(30);
/// How long Caddy may take to open its Admin API socket.
const CADDY_TIMEOUT: Duration = Duration::from_secs(60);

fn docker() -> Result<DockerHost, StepError> {
    Ok(DockerHost::connect_local()?)
}

/// [`Containers`] through the local Docker daemon.
#[derive(Debug, Clone)]
pub struct SystemContainers {
    docker: DockerHost,
}

impl SystemContainers {
    /// Uses the local Docker daemon.
    ///
    /// # Errors
    ///
    /// Returns why Docker cannot be reached.
    pub fn connect() -> Result<Self, StepError> {
        Ok(Self { docker: docker()? })
    }
}

#[async_trait]
impl Containers for SystemContainers {
    async fn inspect(&self, name: &str) -> Result<Option<ContainerState>, StepError> {
        Ok(self.docker.inspect(name).await?.map(|c| ContainerState {
            running: c.running,
            restart_policy: c.restart_policy,
            published_ports: c.published_ports,
            inspect: c.json,
        }))
    }

    async fn stop(&self, name: &str) -> Result<(), StepError> {
        Ok(self.docker.stop(name, STOP_GRACE).await?)
    }

    async fn start(&self, name: &str) -> Result<(), StepError> {
        Ok(self.docker.start(name).await?)
    }

    async fn remove(&self, name: &str) -> Result<(), StepError> {
        Ok(self.docker.remove(name).await?)
    }

    async fn set_restart_policy(&self, name: &str, policy: &str) -> Result<(), StepError> {
        Ok(self.docker.set_restart_policy(name, policy).await?)
    }
}

/// [`NginxLocator`] for this host.
#[derive(Debug, Clone)]
pub struct SystemNginx {
    docker: DockerHost,
    edge_network: String,
}

impl SystemNginx {
    /// nginx on this host or in one of its containers; Caddy reaches it
    /// through `edge_network`.
    ///
    /// # Errors
    ///
    /// Returns why Docker cannot be reached.
    pub fn connect(edge_network: impl Into<String>) -> Result<Self, StepError> {
        Ok(Self {
            docker: docker()?,
            edge_network: edge_network.into(),
        })
    }
}

impl NginxLocator for SystemNginx {
    fn locate(&self, host: &NginxHost) -> Box<dyn NginxControl> {
        match host {
            NginxHost::Host => {
                let program = HostNginx::find()
                    .map_or_else(|| PathBuf::from("nginx"), |n| n.program().to_owned());
                Box::new(OnHost {
                    control: HostNginxControl::new(&program),
                    program,
                    docker: self.docker.clone(),
                    edge_network: self.edge_network.clone(),
                })
            }
            NginxHost::Container(name) => Box::new(InContainer {
                control: ContainerNginxControl::new(self.docker.clone(), name.clone()),
                docker: self.docker.clone(),
                name: name.clone(),
                edge_network: self.edge_network.clone(),
            }),
        }
    }
}

/// nginx on the host: rebound to the edge network's gateway, which Caddy's
/// container reaches and the outside does not.
struct OnHost {
    control: HostNginxControl,
    program: PathBuf,
    docker: DockerHost,
    edge_network: String,
}

#[async_trait]
impl NginxControl for OnHost {
    async fn dump(&self) -> Result<String, StepError> {
        HostNginx::new(&self.program)
            .dump()
            .await
            .map_err(|e| StepError::new(e.to_string()))
    }

    async fn read(&self, path: &str) -> Result<String, StepError> {
        Ok(self.control.read(path).await?)
    }

    async fn write(&self, path: &str, contents: &str) -> Result<(), StepError> {
        Ok(self.control.write(path, contents).await?)
    }

    async fn test(&self) -> Result<(), StepError> {
        Ok(self.control.test().await?)
    }

    async fn reload(&self) -> Result<(), StepError> {
        Ok(self.control.reload().await?)
    }

    async fn stop(&self) -> Result<Option<String>, StepError> {
        self.control.stop().await?;
        Ok(None)
    }

    async fn start(&self, _restore: Option<&str>) -> Result<(), StepError> {
        Ok(self.control.start().await?)
    }

    async fn publishes_web_ports(&self) -> Result<bool, StepError> {
        Ok(false)
    }

    async fn prepare_rebind(&self, port: u16) -> Result<Rebind, StepError> {
        let gateway = self.docker.network_gateway(&self.edge_network).await?;
        self.control.order_after_docker(true).await?;
        let address = format!("{gateway}:{port}");
        Ok(Rebind {
            listen: address.clone(),
            dial: address,
            joined: false,
        })
    }

    async fn undo_rebind(&self, _rebind: &Rebind) -> Result<(), StepError> {
        Ok(self.control.order_after_docker(false).await?)
    }
}

/// nginx in a container: joins the edge network, where Caddy dials it by
/// name.
struct InContainer {
    control: ContainerNginxControl,
    docker: DockerHost,
    name: String,
    edge_network: String,
}

#[async_trait]
impl NginxControl for InContainer {
    async fn dump(&self) -> Result<String, StepError> {
        ContainerNginx::new(self.docker.docker().clone(), self.name.clone())
            .dump()
            .await
            .map_err(|e| StepError::new(e.to_string()))
    }

    async fn read(&self, path: &str) -> Result<String, StepError> {
        Ok(self.control.read(path).await?)
    }

    async fn write(&self, path: &str, contents: &str) -> Result<(), StepError> {
        Ok(self.control.write(path, contents).await?)
    }

    async fn test(&self) -> Result<(), StepError> {
        Ok(self.control.test().await?)
    }

    async fn reload(&self) -> Result<(), StepError> {
        Ok(self.control.reload().await?)
    }

    async fn stop(&self) -> Result<Option<String>, StepError> {
        let policy = self
            .docker
            .inspect(&self.name)
            .await?
            .map_or_else(|| "no".to_owned(), |c| c.restart_policy);
        self.docker.set_restart_policy(&self.name, "no").await?;
        self.docker.stop(&self.name, STOP_GRACE).await?;
        Ok(Some(policy))
    }

    async fn start(&self, restore: Option<&str>) -> Result<(), StepError> {
        self.docker
            .set_restart_policy(&self.name, restore.unwrap_or("no"))
            .await?;
        Ok(self.docker.start(&self.name).await?)
    }

    async fn publishes_web_ports(&self) -> Result<bool, StepError> {
        let container = self
            .docker
            .inspect(&self.name)
            .await?
            .ok_or_else(|| StepError::new(format!("container `{}` is gone", self.name)))?;
        Ok(container
            .published_ports
            .iter()
            .any(|p| matches!(p, 80 | 443)))
    }

    async fn prepare_rebind(&self, port: u16) -> Result<Rebind, StepError> {
        let connected = self
            .docker
            .inspect(&self.name)
            .await?
            .is_some_and(|c| c.networks.contains(&self.edge_network));
        if !connected {
            self.docker.connect(&self.edge_network, &self.name).await?;
        }
        Ok(Rebind {
            listen: port.to_string(),
            dial: format!("{}:{port}", self.name),
            joined: !connected,
        })
    }

    async fn undo_rebind(&self, rebind: &Rebind) -> Result<(), StepError> {
        if rebind.joined {
            self.docker
                .disconnect(&self.edge_network, &self.name)
                .await?;
        }
        Ok(())
    }
}

/// Zefir's Caddy container and its Admin API socket.
#[derive(Debug, Clone)]
pub struct SystemEdge {
    docker: DockerHost,
    container: String,
    socket: PathBuf,
    acme_email: Option<String>,
    unit: Option<String>,
    route_prefix: String,
}

impl SystemEdge {
    /// The `zefir-caddy` container with its socket under `/run/zefir/caddy`;
    /// `unit` is Zefir's systemd service, restarted once Caddy runs.
    ///
    /// # Errors
    ///
    /// Returns why Docker cannot be reached.
    pub fn connect(acme_email: Option<String>, unit: Option<String>) -> Result<Self, StepError> {
        Ok(Self {
            docker: docker()?,
            container: paths::CADDY_CONTAINER.to_owned(),
            socket: Path::new(paths::CADDY_SOCKET_DIR).join("caddy-admin.sock"),
            acme_email,
            unit,
            route_prefix: ResourceNaming::default().route_prefix(),
        })
    }

    /// Uses another container and Admin API socket (tests).
    #[must_use]
    pub fn with_container(mut self, container: impl Into<String>, socket: PathBuf) -> Self {
        self.container = container.into();
        self.socket = socket;
        self
    }

    fn gateway(&self) -> Result<CaddyGateway, StepError> {
        let mut config = CaddyConfig::new(
            AdminEndpoint::Unix(self.socket.clone()),
            self.route_prefix.clone(),
        );
        config.server.tls = TlsIssuer::Acme {
            email: self.acme_email.clone(),
            ca: None,
        };
        CaddyGateway::new(config).map_err(|e| StepError::new(e.to_string()))
    }

    async fn create(&self) -> Result<(), StepError> {
        let output = tokio::process::Command::new("docker")
            .args(caddy_run_args())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| StepError::new(format!("cannot run docker: {e}")))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(StepError::new(format!(
                "`docker run … {}` failed: {}",
                paths::CADDY_IMAGE,
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }
}

#[async_trait]
impl Edge for SystemEdge {
    async fn start(&self) -> Result<bool, StepError> {
        let was_running = match self.docker.inspect(&self.container).await? {
            Some(caddy) if caddy.running => true,
            Some(_) => {
                self.docker
                    .set_restart_policy(&self.container, "unless-stopped")
                    .await?;
                self.docker.start(&self.container).await?;
                false
            }
            None => {
                self.create().await?;
                false
            }
        };
        let gateway = self.gateway()?;
        let deadline = Instant::now() + CADDY_TIMEOUT;
        loop {
            match gateway.bootstrap().await {
                Ok(()) => break,
                Err(e) if Instant::now() >= deadline => {
                    return Err(StepError::new(format!(
                        "Caddy's Admin API did not answer: {e}"
                    )));
                }
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
        if !was_running && let Some(unit) = &self.unit {
            let status = tokio::process::Command::new("systemctl")
                .args(["restart", unit])
                .status()
                .await
                .map_err(|e| StepError::new(format!("cannot run systemctl: {e}")))?;
            if !status.success() {
                return Err(StepError::new(format!(
                    "`systemctl restart {unit}` failed ({status})"
                )));
            }
        }
        Ok(!was_running)
    }

    async fn stop(&self) -> Result<(), StepError> {
        self.docker
            .set_restart_policy(&self.container, "no")
            .await?;
        Ok(self.docker.stop(&self.container, STOP_GRACE).await?)
    }

    async fn set_fallback(&self, hosts: &[Hostname], dial: &str) -> Result<(), StepError> {
        self.gateway()?
            .set_fallback(FALLBACK_ROUTE, hosts, dial)
            .await
            .map_err(|e| StepError::new(format!("Caddy: {e}")))
    }

    async fn remove_fallback(&self) -> Result<(), StepError> {
        self.gateway()?
            .remove_fallback(FALLBACK_ROUTE)
            .await
            .map_err(|e| StepError::new(format!("Caddy: {e}")))
    }

    async fn serves(&self, host: &Hostname) -> Result<bool, StepError> {
        self.gateway()?
            .proxies_host(host)
            .await
            .map_err(|e| StepError::new(format!("Caddy: {e}")))
    }
}

/// [`Backups`] under a directory (`<data_dir>/migration/`), readable by root
/// only.
#[derive(Debug, Clone)]
pub struct DirBackups {
    root: PathBuf,
}

impl DirBackups {
    /// Backups under `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Backups under `<data_dir>/migration/`.
    #[must_use]
    pub fn in_data_dir(data_dir: &Path) -> Self {
        Self::new(data_dir.join("migration"))
    }
}

fn io(what: &Path) -> impl Fn(std::io::Error) -> StepError + '_ {
    move |e| StepError::new(format!("{}: {e}", what.display()))
}

fn private_dir(path: &Path) -> Result<(), StepError> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(io(path))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(io(path))
}

impl Backups for DirBackups {
    fn create(&self, name: &str) -> Result<PathBuf, StepError> {
        private_dir(&self.root)?;
        let dir = self.root.join(name);
        if dir.exists() {
            return Err(StepError::new(format!("{} exists", dir.display())));
        }
        private_dir(&dir)?;
        Ok(dir)
    }

    fn write(&self, dir: &Path, file: &str, contents: &[u8]) -> Result<(), StepError> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        if file.split('/').any(|part| part == "..") {
            return Err(StepError::new(format!("invalid backup file name {file}")));
        }
        let path = dir.join(file);
        if let Some(parent) = path.parent() {
            private_dir(parent)?;
        }
        let tmp = path.with_extension("zefir-tmp");
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(io(&tmp))?;
        out.write_all(contents).map_err(io(&tmp))?;
        out.sync_all().map_err(io(&tmp))?;
        std::fs::rename(&tmp, &path).map_err(io(&path))
    }

    fn read(&self, dir: &Path, file: &str) -> Result<Vec<u8>, StepError> {
        let path = dir.join(file);
        std::fs::read(&path).map_err(io(&path))
    }

    fn latest(&self) -> Result<Option<PathBuf>, StepError> {
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io(&self.root)(e)),
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.join(super::manifest::MANIFEST).is_file())
            .collect();
        dirs.sort();
        Ok(dirs.pop())
    }

    fn check(&self) -> Result<(), StepError> {
        let mut existing = self.root.as_path();
        while !existing.exists() {
            existing = existing
                .parent()
                .ok_or_else(|| StepError::new(format!("{}: no parent", self.root.display())))?;
        }
        let metadata = std::fs::metadata(existing).map_err(io(existing))?;
        if !metadata.is_dir() {
            return Err(StepError::new(format!(
                "{} is not a directory",
                existing.display()
            )));
        }
        if rustix::fs::access(existing, rustix::fs::Access::WRITE_OK).is_err() {
            return Err(StepError::new(format!(
                "cannot write backups under {}",
                existing.display()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backups_are_private_and_the_latest_is_found() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let backups = DirBackups::in_data_dir(dir.path());
        backups.check().unwrap();
        assert_eq!(backups.latest().unwrap(), None);
        let first = backups.create("20260101T000000Z").unwrap();
        backups.write(&first, "manifest.json", b"{}").unwrap();
        backups
            .write(&first, "files/etc/nginx/sites-enabled/shop", b"server {}")
            .unwrap();
        assert_eq!(
            backups
                .read(&first, "files/etc/nginx/sites-enabled/shop")
                .unwrap(),
            b"server {}"
        );
        let second = backups.create("20260102T000000Z").unwrap();
        backups.write(&second, "manifest.json", b"{}").unwrap();
        backups.create("20260103T000000Z").unwrap(); // no manifest: ignored
        assert_eq!(backups.latest().unwrap(), Some(second));
        assert!(backups.create("20260101T000000Z").is_err(), "never reused");
        assert!(backups.write(&first, "../escape", b"x").is_err());
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.path().join("migration")), 0o700);
        assert_eq!(mode(&first), 0o700);
        assert_eq!(mode(&first.join("manifest.json")), 0o600);
    }
}
