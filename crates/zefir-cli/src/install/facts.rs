//! What the installer knows about the host (read-only), and the system checks
//! it derives from it.
//!
//! [`HostProbe`] gathers [`HostFacts`] and loads the nginx configuration; the
//! production probe ([`super::system::SystemProbe`]) reads Docker, `/proc`,
//! the file system and `nginx -T`, and changes nothing. [`evaluate`] and
//! [`port_owner`] are pure.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use zefir_domain::Hostname;
use zefir_domain::migration::{DiscoveredContainer, NginxConfig, NginxHost, find_nginx_container};
use zefir_domain::ports::HostListener;

use super::options::Mode;
use super::paths;

/// The label of the infrastructure containers the installer creates (the
/// Caddy edge, `dev.zefir.infra=caddy`). They are not migration candidates.
pub const INFRA_LABEL: &str = "dev.zefir.infra";

/// Below this much free space in the data directory the disk check fails.
pub const MIN_FREE_DISK: u64 = 1 << 30;
/// Below this much free space the disk check warns.
pub const LOW_FREE_DISK: u64 = 5 << 30;

/// Read-only facts about the host.
#[allow(clippy::struct_excessive_bools)] // Independent facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFacts {
    /// The CPU architecture (`x86_64`, `aarch64`, …).
    pub arch: String,
    /// Running as root.
    pub is_root: bool,
    /// systemd is the init system.
    pub systemd: bool,
    /// The containers Zefir does not manage, or why Docker cannot be reached.
    pub docker: Result<Vec<DiscoveredContainer>, String>,
    /// The listening TCP sockets.
    pub listeners: Vec<HostListener>,
    /// The host's own addresses (loopback excluded).
    pub addresses: Vec<IpAddr>,
    /// An `nginx` binary exists on the host.
    pub host_nginx: bool,
    /// Free bytes in the file system of the data directory (or its nearest
    /// existing parent), if known.
    pub free_disk: Option<u64>,
    /// Which of the installer's files ([`paths::watched`]) exist.
    pub existing: BTreeSet<PathBuf>,
    /// The current contents of the systemd unit files the installer writes.
    pub units: BTreeMap<PathBuf, String>,
    /// The `zefir` system user exists.
    pub user_exists: bool,
}

impl Default for HostFacts {
    fn default() -> Self {
        Self {
            arch: String::new(),
            is_root: false,
            systemd: false,
            docker: Ok(Vec::new()),
            listeners: Vec::new(),
            addresses: Vec::new(),
            host_nginx: false,
            free_disk: None,
            existing: BTreeSet::new(),
            units: BTreeMap::new(),
            user_exists: false,
        }
    }
}

impl HostFacts {
    /// Returns `true` if `path` exists.
    #[must_use]
    pub fn exists(&self, path: &Path) -> bool {
        self.existing.contains(path)
    }

    /// The unmanaged containers (none when Docker is unreachable).
    #[must_use]
    pub fn containers(&self) -> &[DiscoveredContainer] {
        self.docker.as_deref().unwrap_or_default()
    }

    /// The Caddy edge container created by an earlier run, if any.
    #[must_use]
    pub fn caddy_container(&self) -> Option<&DiscoveredContainer> {
        self.containers()
            .iter()
            .find(|c| c.labels.contains_key(INFRA_LABEL) || c.name == paths::CADDY_CONTAINER)
    }

    /// Where nginx runs: a container serving the web ports wins over the
    /// host's binary; any nginx container comes next.
    #[must_use]
    pub fn nginx(&self) -> Option<NginxHost> {
        let container = find_nginx_container(self.containers());
        let serves_web = container.is_some_and(|c| {
            c.running
                && c.ports
                    .iter()
                    .any(|p| matches!(p.host_port, Some(80 | 443)))
        });
        match container {
            Some(c) if serves_web || !self.host_nginx => Some(NginxHost::Container(c.name.clone())),
            _ if self.host_nginx => Some(NginxHost::Host),
            _ => None,
        }
    }

    /// The containers that are migration candidates: unmanaged ones without
    /// the infrastructure label (the nginx container is excluded by the
    /// planner).
    #[must_use]
    pub fn candidates(&self) -> Vec<DiscoveredContainer> {
        self.containers()
            .iter()
            .filter(|c| !c.labels.contains_key(INFRA_LABEL) && c.name != paths::CADDY_CONTAINER)
            .cloned()
            .collect()
    }
}

/// Reads the host for the installer. Implementations never change it.
#[async_trait]
pub trait HostProbe: Send + Sync {
    /// Gathers the facts, with `data_dir` as the data directory.
    async fn gather(&self, data_dir: &Path) -> HostFacts;

    /// Loads and parses the nginx configuration (`nginx -T`) where it runs.
    ///
    /// # Errors
    ///
    /// Returns why it could not be loaded.
    async fn nginx_config(&self, nginx: &NginxHost) -> Result<NginxConfig, String>;

    /// The addresses `domain` resolves to (A and AAAA records, or the
    /// resolver's other sources such as `/etc/hosts`), for the DNS preflight
    /// ([`super::dns::classify`]).
    ///
    /// # Errors
    ///
    /// Returns why it does not resolve.
    async fn resolve(&self, domain: &Hostname) -> Result<Vec<IpAddr>, String>;
}

/// Who holds a TCP port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortOwner {
    /// Nobody.
    Free,
    /// nginx (on the host or in its container).
    Nginx,
    /// Zefir itself (an earlier install: the Caddy edge or the Control
    /// Plane).
    Zefir,
    /// Something else, described.
    Other(String),
}

/// Who holds `port`: a container publishing it (the nginx container, the
/// Caddy edge, or another), else the process listening on it.
#[must_use]
pub fn port_owner(facts: &HostFacts, port: u16) -> PortOwner {
    let nginx = facts.nginx();
    if let Some(container) = facts
        .containers()
        .iter()
        .find(|c| c.running && c.ports.iter().any(|p| p.host_port == Some(port)))
    {
        if facts
            .caddy_container()
            .is_some_and(|c| c.id == container.id)
        {
            return PortOwner::Zefir;
        }
        if nginx == Some(NginxHost::Container(container.name.clone())) {
            return PortOwner::Nginx;
        }
        return PortOwner::Other(format!("container `{}`", container.name));
    }
    match facts.listeners.iter().find(|l| l.port == port) {
        None => PortOwner::Free,
        Some(listener) => match listener.process.as_deref() {
            Some("nginx") => PortOwner::Nginx,
            Some("zefir-control" | "zefir-agent") => PortOwner::Zefir,
            Some(process) => PortOwner::Other(format!("process `{process}`")),
            None => PortOwner::Other("an unknown process".to_owned()),
        },
    }
}

/// The outcome of a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Fine.
    Pass,
    /// Fine, with something to know.
    Warn,
    /// Blocks the installation.
    Fail,
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pass => " ok ",
            Self::Warn => "warn",
            Self::Fail => "FAIL",
        })
    }
}

/// One system check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// What is checked.
    pub name: String,
    /// The outcome.
    pub level: Level,
    /// Why.
    pub detail: String,
}

impl Check {
    /// A check named `name`.
    pub fn new(name: impl Into<String>, level: Level, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            level,
            detail: detail.into(),
        }
    }
}

/// The ports the installer needs free (or held by nginx for 80/443) in
/// `mode`.
#[must_use]
pub fn required_ports(mode: Mode) -> &'static [u16] {
    match mode {
        Mode::AllInOne => &[80, 443, 8443, 8444],
        Mode::Agent => &[80, 443],
    }
}

/// Returns `true` when Caddy can bind ports 80 and 443 (free, or already the
/// Caddy edge's).
#[must_use]
pub fn web_ports_available(facts: &HostFacts) -> bool {
    [80, 443]
        .into_iter()
        .all(|p| matches!(port_owner(facts, p), PortOwner::Free | PortOwner::Zefir))
}

/// The system checks for `mode`. Without root or systemd a dry run only
/// warns.
#[must_use]
pub fn evaluate(facts: &HostFacts, mode: Mode, dry_run: bool) -> Vec<Check> {
    let soft = if dry_run { Level::Warn } else { Level::Fail };
    let mut checks = Vec::new();
    checks.push(match facts.arch.as_str() {
        "x86_64" | "aarch64" => Check::new("architecture", Level::Pass, facts.arch.clone()),
        other => Check::new(
            "architecture",
            Level::Fail,
            format!("{other} is not supported (x86_64 or aarch64)"),
        ),
    });
    checks.push(if facts.is_root {
        Check::new("privileges", Level::Pass, "running as root")
    } else {
        Check::new("privileges", soft, "run the installer as root")
    });
    checks.push(if facts.systemd {
        Check::new("systemd", Level::Pass, "systemd is running")
    } else {
        Check::new(
            "systemd",
            soft,
            "systemd is required to run Zefir as a service",
        )
    });
    checks.push(match &facts.docker {
        Ok(containers) => Check::new(
            "docker",
            Level::Pass,
            format!(
                "reachable, {} container(s) not managed by Zefir",
                containers.len()
            ),
        ),
        Err(error) => Check::new("docker", Level::Fail, format!("unreachable: {error}")),
    });
    for &port in required_ports(mode) {
        let name = format!("port {port}");
        let web = matches!(port, 80 | 443);
        checks.push(match port_owner(facts, port) {
            PortOwner::Free => Check::new(name, Level::Pass, "free"),
            PortOwner::Zefir => Check::new(name, Level::Pass, "held by Zefir (earlier install)"),
            PortOwner::Nginx if web => Check::new(
                name,
                Level::Warn,
                "held by nginx: Caddy takes it over only if containers are migrated (--migrate)",
            ),
            PortOwner::Nginx => Check::new(name, Level::Fail, "held by nginx"),
            PortOwner::Other(who) => Check::new(name, Level::Fail, format!("held by {who}")),
        });
    }
    checks.push(match facts.free_disk {
        Some(free) if free < MIN_FREE_DISK => Check::new(
            "disk",
            Level::Fail,
            format!("{} free, at least 1 GiB needed", gib(free)),
        ),
        Some(free) if free < LOW_FREE_DISK => {
            Check::new("disk", Level::Warn, format!("{} free (low)", gib(free)))
        }
        Some(free) => Check::new("disk", Level::Pass, format!("{} free", gib(free))),
        None => Check::new("disk", Level::Warn, "free space unknown"),
    });
    let binary = paths::binary(mode);
    checks.push(if facts.exists(binary) {
        Check::new("binary", Level::Pass, binary.display().to_string())
    } else {
        Check::new(
            "binary",
            soft,
            format!(
                "{} is missing: install it with install.sh, or copy it there",
                binary.display()
            ),
        )
    });
    checks.push(Check::new(
        "nginx",
        Level::Pass,
        match facts.nginx() {
            Some(nginx) => format!("found on {nginx}: its sites can be migrated"),
            None => "not found".to_owned(),
        },
    ));
    checks
}

/// Returns `true` when a check fails.
#[must_use]
pub fn blocked(checks: &[Check]) -> bool {
    checks.iter().any(|c| c.level == Level::Fail)
}

#[allow(clippy::cast_precision_loss)] // Display only.
fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / f64::from(1_u32 << 30))
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]

    use std::num::NonZeroU16;

    use zefir_domain::migration::{DiscoveredEnv, DiscoveredPort, DiscoveredRestart, NetworkMode};
    use zefir_domain::ports::PortProtocol;

    use super::*;

    /// A running container of `image` publishing `host_ports`.
    pub fn container(name: &str, image: &str, host_ports: &[u16]) -> DiscoveredContainer {
        DiscoveredContainer {
            id: format!("{name}-id"),
            name: name.to_owned(),
            image: image.to_owned(),
            image_in_registry: Some(true),
            running: true,
            env: DiscoveredEnv::new(),
            ports: host_ports
                .iter()
                .map(|&p| DiscoveredPort {
                    container_port: NonZeroU16::new(80).unwrap(),
                    protocol: PortProtocol::Tcp,
                    host_ip: None,
                    host_port: Some(p),
                })
                .collect(),
            mounts: Vec::new(),
            networks: Vec::new(),
            network_mode: NetworkMode::Bridge,
            privileged: false,
            restart: DiscoveredRestart::UnlessStopped,
            command: None,
            entrypoint: None,
            extra_settings: Vec::new(),
            labels: BTreeMap::new(),
        }
    }

    /// A healthy root host with Docker, systemd and both binaries.
    pub fn facts() -> HostFacts {
        HostFacts {
            arch: "x86_64".into(),
            is_root: true,
            systemd: true,
            docker: Ok(Vec::new()),
            free_disk: Some(20 << 30),
            existing: [paths::AGENT_BIN, paths::CONTROL_BIN]
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            ..HostFacts::default()
        }
    }

    fn listener(port: u16, process: Option<&str>) -> HostListener {
        HostListener {
            address: "0.0.0.0".parse().unwrap(),
            port,
            process: process.map(str::to_owned),
        }
    }

    fn level(checks: &[Check], name: &str) -> Level {
        checks.iter().find(|c| c.name == name).unwrap().level
    }

    #[test]
    fn a_healthy_host_passes() {
        let checks = evaluate(&facts(), Mode::AllInOne, false);
        assert!(checks.iter().all(|c| c.level == Level::Pass), "{checks:?}");
        assert!(!blocked(&checks));
        let names: Vec<&str> = checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "architecture",
                "privileges",
                "systemd",
                "docker",
                "port 80",
                "port 443",
                "port 8443",
                "port 8444",
                "disk",
                "binary",
                "nginx"
            ]
        );
        let agent: Vec<String> = evaluate(&facts(), Mode::Agent, false)
            .into_iter()
            .map(|c| c.name)
            .filter(|n| n.starts_with("port"))
            .collect();
        assert_eq!(agent, ["port 80", "port 443"]);
    }

    #[test]
    fn missing_prerequisites_fail_or_warn_in_a_dry_run() {
        let mut host = facts();
        host.arch = "riscv64".into();
        host.is_root = false;
        host.systemd = false;
        host.docker = Err("connection refused".into());
        host.existing.clear();
        host.free_disk = Some(512 << 20);
        let checks = evaluate(&host, Mode::Agent, false);
        for name in [
            "architecture",
            "privileges",
            "systemd",
            "docker",
            "disk",
            "binary",
        ] {
            assert_eq!(level(&checks, name), Level::Fail, "{name}");
        }
        assert!(blocked(&checks));
        let dry = evaluate(&host, Mode::Agent, true);
        for name in ["privileges", "systemd", "binary"] {
            assert_eq!(level(&dry, name), Level::Warn, "{name}");
        }
        assert_eq!(level(&dry, "docker"), Level::Fail);

        host.free_disk = Some(2 << 30);
        assert_eq!(
            level(&evaluate(&host, Mode::Agent, false), "disk"),
            Level::Warn
        );
        host.free_disk = None;
        assert_eq!(
            level(&evaluate(&host, Mode::Agent, false), "disk"),
            Level::Warn
        );
    }

    #[test]
    fn ports_held_by_nginx_on_the_host_only_warn_for_the_web_ports() {
        let mut host = facts();
        host.host_nginx = true;
        host.listeners = vec![
            listener(80, Some("nginx")),
            listener(443, Some("nginx")),
            listener(8443, Some("nginx")),
            listener(8444, None),
        ];
        assert_eq!(port_owner(&host, 80), PortOwner::Nginx);
        assert_eq!(
            port_owner(&host, 8444),
            PortOwner::Other("an unknown process".into())
        );
        assert_eq!(port_owner(&host, 22), PortOwner::Free);
        let checks = evaluate(&host, Mode::AllInOne, false);
        assert_eq!(level(&checks, "port 80"), Level::Warn);
        assert_eq!(level(&checks, "port 443"), Level::Warn);
        assert_eq!(level(&checks, "port 8443"), Level::Fail);
        assert_eq!(level(&checks, "port 8444"), Level::Fail);
        assert_eq!(host.nginx(), Some(NginxHost::Host));
        assert!(!web_ports_available(&host));
    }

    #[test]
    fn containers_publishing_ports_are_their_owners() {
        let mut host = facts();
        let mut caddy = container("zefir-caddy", "caddy:2", &[443]);
        caddy.labels.insert(INFRA_LABEL.into(), "caddy".into());
        host.docker = Ok(vec![
            container("edge", "nginx:1.27", &[80]),
            caddy,
            container("api", "acme/api:1", &[8444]),
        ]);
        // docker-proxy listens for every published port.
        host.listeners = vec![
            listener(80, Some("docker-proxy")),
            listener(443, Some("docker-proxy")),
        ];
        host.host_nginx = true;
        assert_eq!(host.nginx(), Some(NginxHost::Container("edge".into())));
        assert_eq!(port_owner(&host, 80), PortOwner::Nginx);
        assert_eq!(port_owner(&host, 443), PortOwner::Zefir);
        assert_eq!(
            port_owner(&host, 8444),
            PortOwner::Other("container `api`".into())
        );
        let names: Vec<String> = host.candidates().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["edge", "api"]);
        host.listeners = vec![listener(8443, Some("zefir-control"))];
        assert_eq!(port_owner(&host, 8443), PortOwner::Zefir);
    }

    #[test]
    fn finds_nginx_on_the_host_or_in_a_container() {
        let mut host = facts();
        assert_eq!(host.nginx(), None);
        host.docker = Ok(vec![container("side", "nginx:1", &[])]);
        assert_eq!(host.nginx(), Some(NginxHost::Container("side".into())));
        host.host_nginx = true;
        assert_eq!(host.nginx(), Some(NginxHost::Host));
        host.docker = Ok(Vec::new());
        assert_eq!(host.nginx(), Some(NginxHost::Host));
    }
}
