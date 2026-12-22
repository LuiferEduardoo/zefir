//! [`ContainerDiscovery`] with the Docker Engine API (bollard): list and
//! inspect, nothing else.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::num::NonZeroU16;
use std::time::Duration;

use async_trait::async_trait;
use bollard::Docker;
use bollard::errors::Error as DockerError;
use bollard::models::{
    ContainerInspectResponse, EndpointSettings, HostConfig, ImageInspect, MountPoint, PortMap,
    RestartPolicyNameEnum,
};
use bollard::query_parameters::{
    InspectContainerOptions, InspectImageOptions, ListContainersOptions,
};
use zefir_domain::migration::{
    DiscoveredContainer, DiscoveredEnv, DiscoveredMount, DiscoveredNetwork, DiscoveredPort,
    DiscoveredRestart, MountSource, NetworkMode,
};
use zefir_domain::naming::labels;
use zefir_domain::ports::{ContainerDiscovery, DiscoveryError, Labels, PortProtocol};

/// Request timeout of the read-only calls.
const TIMEOUT: Duration = Duration::from_secs(60);

/// Discovers the containers of a Docker daemon that do not carry Zefir's
/// managed label (`dev.zefir.managed`), with `docker ps -a` and `docker
/// inspect` (container and image). It never changes anything.
#[derive(Debug, Clone)]
pub struct DockerDiscovery {
    docker: Docker,
    filter: Labels,
}

impl DockerDiscovery {
    /// Connects to the local Docker daemon (honors `DOCKER_HOST`).
    ///
    /// # Errors
    ///
    /// Returns [`DiscoveryError::Unavailable`] if the client cannot be
    /// configured; the daemon is only contacted on the first call.
    pub fn connect_local() -> Result<Self, DiscoveryError> {
        let docker = Docker::connect_with_local_defaults()
            .map_err(|e| DiscoveryError::Unavailable(e.to_string()))?
            .with_timeout(TIMEOUT);
        Ok(Self::new(docker))
    }

    /// Wraps an existing bollard client.
    #[must_use]
    pub fn new(docker: Docker) -> Self {
        Self {
            docker,
            filter: Labels::new(),
        }
    }

    /// Only lists containers carrying all of `labels` (tests use it to see
    /// their own containers only).
    #[must_use]
    pub fn with_label_filter(mut self, labels: Labels) -> Self {
        self.filter = labels;
        self
    }
}

fn unavailable(err: &DockerError) -> DiscoveryError {
    match err {
        DockerError::DockerResponseServerError {
            status_code,
            message,
        } => DiscoveryError::Failed(format!("Docker returned {status_code}: {message}")),
        other => DiscoveryError::Unavailable(other.to_string()),
    }
}

fn is_not_found(err: &DockerError) -> bool {
    matches!(
        err,
        DockerError::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

#[async_trait]
impl ContainerDiscovery for DockerDiscovery {
    async fn unmanaged_containers(&self) -> Result<Vec<DiscoveredContainer>, DiscoveryError> {
        let filters = (!self.filter.is_empty()).then(|| {
            HashMap::from([(
                "label".to_owned(),
                self.filter
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect(),
            )])
        });
        let summaries = self
            .docker
            .list_containers(Some(ListContainersOptions {
                all: true,
                filters,
                ..Default::default()
            }))
            .await
            .map_err(|e| unavailable(&e))?;

        let mut images: HashMap<String, Option<ImageInspect>> = HashMap::new();
        let mut found = Vec::new();
        for summary in summaries {
            let managed = summary
                .labels
                .as_ref()
                .is_some_and(|l| l.contains_key(labels::MANAGED));
            let Some(id) = summary.id.filter(|_| !managed) else {
                continue;
            };
            let inspect = match self
                .docker
                .inspect_container(&id, None::<InspectContainerOptions>)
                .await
            {
                Ok(inspect) => inspect,
                // Removed since it was listed.
                Err(e) if is_not_found(&e) => continue,
                Err(e) => return Err(unavailable(&e)),
            };
            let image = match inspect.image.clone() {
                Some(image_id) => {
                    if !images.contains_key(&image_id) {
                        let image = match self
                            .docker
                            .inspect_image(&image_id, None::<InspectImageOptions>)
                            .await
                        {
                            Ok(image) => Some(image),
                            Err(e) if is_not_found(&e) => None,
                            Err(e) => return Err(unavailable(&e)),
                        };
                        images.insert(image_id.clone(), image);
                    }
                    images.get(&image_id).and_then(Option::as_ref)
                }
                None => None,
            };
            found.extend(discovered(inspect, image));
        }
        Ok(found)
    }
}

/// Converts `docker inspect` output (and its image's, when known); `None` for a
/// managed container or one without an id.
pub(crate) fn discovered(
    inspect: ContainerInspectResponse,
    image: Option<&ImageInspect>,
) -> Option<DiscoveredContainer> {
    let config = inspect.config.unwrap_or_default();
    let labels: BTreeMap<String, String> = config.labels.unwrap_or_default().into_iter().collect();
    if labels.contains_key(labels::MANAGED) {
        return None;
    }
    let host = inspect.host_config.unwrap_or_default();
    let network = inspect.network_settings.unwrap_or_default();
    let image_config = image.and_then(|i| i.config.as_ref());

    let image_env: Vec<&str> = image_config
        .and_then(|c| c.env.as_ref())
        .map(|env| env.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let env = DiscoveredEnv::from_docker(
        config
            .env
            .iter()
            .flatten()
            .map(String::as_str)
            .filter(|entry| !image_env.contains(entry)),
    );
    let differs = |mine: Option<Vec<String>>, theirs: Option<&Vec<String>>| {
        mine.filter(|m| !m.is_empty() && Some(m) != theirs)
    };

    let mut ports = Vec::new();
    let published = network
        .ports
        .filter(|p| !p.is_empty())
        .or_else(|| host.port_bindings.clone())
        .unwrap_or_default();
    ports_from(&published, &mut ports);
    for exposed in config.exposed_ports.iter().flatten() {
        if let Some((port, protocol)) = port_key(exposed)
            && !ports
                .iter()
                .any(|p: &DiscoveredPort| p.container_port == port && p.protocol == protocol)
        {
            ports.push(DiscoveredPort {
                container_port: port,
                protocol,
                host_ip: None,
                host_port: None,
            });
        }
    }

    let mounts = mounts_from(inspect.mounts.unwrap_or_default());
    let networks = networks_from(network.networks.unwrap_or_default());

    Some(DiscoveredContainer {
        id: inspect.id?,
        name: inspect
            .name
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_owned(),
        image: config.image.unwrap_or_default(),
        image_in_registry: image.map(|i| i.repo_digests.as_ref().is_some_and(|d| !d.is_empty())),
        running: inspect.state.and_then(|s| s.running).unwrap_or(false),
        env,
        ports,
        mounts,
        networks,
        network_mode: network_mode(host.network_mode.as_deref()),
        privileged: host.privileged.unwrap_or(false),
        restart: restart(&host),
        command: differs(config.cmd, image_config.and_then(|c| c.cmd.as_ref())),
        entrypoint: differs(
            config.entrypoint,
            image_config.and_then(|c| c.entrypoint.as_ref()),
        ),
        extra_settings: extra_settings(&host),
        labels,
    })
}

fn mounts_from(mounts: Vec<MountPoint>) -> Vec<DiscoveredMount> {
    mounts
        .into_iter()
        .filter_map(|m| {
            let target = m.destination?;
            let source = match m.typ.as_deref() {
                Some("volume") => MountSource::Volume(m.name?),
                Some("bind") => MountSource::Bind(m.source?),
                Some("tmpfs") => MountSource::Tmpfs,
                other => MountSource::Other(other.unwrap_or("unknown").to_owned()),
            };
            Some(DiscoveredMount {
                source,
                target,
                read_only: !m.rw.unwrap_or(true),
            })
        })
        .collect()
}

fn networks_from(networks: HashMap<String, EndpointSettings>) -> Vec<DiscoveredNetwork> {
    let mut networks: Vec<DiscoveredNetwork> = networks
        .into_iter()
        .map(|(name, endpoint)| {
            let mut aliases: Vec<String> = Vec::new();
            for alias in endpoint
                .aliases
                .into_iter()
                .flatten()
                .chain(endpoint.dns_names.into_iter().flatten())
            {
                if !aliases.contains(&alias) {
                    aliases.push(alias);
                }
            }
            DiscoveredNetwork {
                name,
                ip: endpoint
                    .ip_address
                    .as_deref()
                    .and_then(|ip| ip.parse::<IpAddr>().ok()),
                aliases,
            }
        })
        .collect();
    networks.sort_by(|a, b| a.name.cmp(&b.name));
    networks
}

/// Parses `3000/tcp`.
fn port_key(key: &str) -> Option<(NonZeroU16, PortProtocol)> {
    let (port, protocol) = key.split_once('/').unwrap_or((key, "tcp"));
    let protocol = match protocol {
        "tcp" => PortProtocol::Tcp,
        "udp" => PortProtocol::Udp,
        _ => return None,
    };
    Some((port.parse().ok()?, protocol))
}

/// Publishes each binding once: Docker reports `0.0.0.0` and `::` separately
/// for the same port.
fn ports_from(map: &PortMap, ports: &mut Vec<DiscoveredPort>) {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    for key in keys {
        let Some((container_port, protocol)) = port_key(key) else {
            continue;
        };
        let bindings = map.get(key).cloned().flatten().unwrap_or_default();
        let mut any = false;
        for binding in bindings {
            let Some(host_port) = binding
                .host_port
                .as_deref()
                .and_then(|p| p.parse::<u16>().ok())
            else {
                continue;
            };
            let host_ip = binding
                .host_ip
                .as_deref()
                .and_then(|ip| ip.parse::<IpAddr>().ok())
                .filter(|ip| !ip.is_unspecified());
            let port = DiscoveredPort {
                container_port,
                protocol,
                host_ip,
                host_port: Some(host_port),
            };
            any = true;
            if !ports.contains(&port) {
                ports.push(port);
            }
        }
        if !any {
            ports.push(DiscoveredPort {
                container_port,
                protocol,
                host_ip: None,
                host_port: None,
            });
        }
    }
}

fn network_mode(mode: Option<&str>) -> NetworkMode {
    match mode {
        Some("host") => NetworkMode::Host,
        Some("none") => NetworkMode::None,
        Some(mode) if mode.starts_with("container:") => {
            NetworkMode::Container(mode.trim_start_matches("container:").to_owned())
        }
        _ => NetworkMode::Bridge,
    }
}

fn restart(host: &HostConfig) -> DiscoveredRestart {
    let Some(policy) = &host.restart_policy else {
        return DiscoveredRestart::No;
    };
    match policy.name {
        Some(RestartPolicyNameEnum::ALWAYS) => DiscoveredRestart::Always,
        Some(RestartPolicyNameEnum::UNLESS_STOPPED) => DiscoveredRestart::UnlessStopped,
        Some(RestartPolicyNameEnum::ON_FAILURE) => DiscoveredRestart::OnFailure {
            max_retries: policy
                .maximum_retry_count
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
        },
        Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY) | None => {
            DiscoveredRestart::No
        }
    }
}

/// Non-default settings a Zefir service does not replicate.
fn extra_settings(host: &HostConfig) -> Vec<String> {
    let mut settings = Vec::new();
    let mut list = |name: &str, values: Option<&Vec<String>>| {
        if let Some(values) = values.filter(|v| !v.is_empty()) {
            settings.push(format!("{name}={}", values.join(",")));
        }
    };
    list("cap_add", host.cap_add.as_ref());
    list("extra_hosts", host.extra_hosts.as_ref());
    list("security_opt", host.security_opt.as_ref());
    let devices: Vec<String> = host
        .devices
        .iter()
        .flatten()
        .filter_map(|d| d.path_on_host.clone())
        .collect();
    if !devices.is_empty() {
        settings.push(format!("devices={}", devices.join(",")));
    }
    if let Some(sysctls) = host.sysctls.as_ref().filter(|s| !s.is_empty()) {
        let mut keys: Vec<&String> = sysctls.keys().collect();
        keys.sort();
        settings.push(format!(
            "sysctls={}",
            keys.iter()
                .map(|k| k.as_str())
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    let mut mode = |name: &str, value: Option<&String>, defaults: &[&str]| {
        if let Some(value) = value.filter(|v| !defaults.contains(&v.as_str())) {
            settings.push(format!("{name}={value}"));
        }
    };
    mode("pid", host.pid_mode.as_ref(), &[""]);
    mode(
        "ipc",
        host.ipc_mode.as_ref(),
        &["", "private", "shareable", "none"],
    );
    mode("userns", host.userns_mode.as_ref(), &[""]);
    mode("runtime", host.runtime.as_ref(), &["", "runc"]);
    settings
}

#[cfg(test)]
mod tests {
    use bollard::models::{
        ContainerConfig, ContainerState, DeviceMapping, EndpointSettings, ImageConfig, MountPoint,
        NetworkSettings, PortBinding, RestartPolicy,
    };

    use super::*;

    // bollard's fields are all options.
    #[allow(clippy::unnecessary_wraps)]
    fn strings(list: &[&str]) -> Option<Vec<String>> {
        Some(list.iter().map(|s| (*s).to_owned()).collect())
    }

    fn binding(ip: &str, port: &str) -> PortBinding {
        PortBinding {
            host_ip: Some(ip.to_owned()),
            host_port: Some(port.to_owned()),
        }
    }

    fn inspect() -> ContainerInspectResponse {
        ContainerInspectResponse {
            id: Some("c0ffee".into()),
            name: Some("/shop-db-1".into()),
            image: Some("sha256:abc".into()),
            state: Some(ContainerState {
                running: Some(true),
                ..Default::default()
            }),
            config: Some(ContainerConfig {
                image: Some("postgres:16".into()),
                env: strings(&["POSTGRES_PASSWORD=example", "PATH=/usr/bin", "PGDATA=/data"]),
                cmd: strings(&["postgres"]),
                entrypoint: strings(&["docker-entrypoint.sh"]),
                exposed_ports: strings(&["5432/tcp", "9187/tcp"]),
                labels: Some(HashMap::from([
                    ("com.docker.compose.project".into(), "shop".into()),
                    ("com.docker.compose.service".into(), "db".into()),
                ])),
                ..Default::default()
            }),
            host_config: Some(HostConfig {
                network_mode: Some("shop_default".into()),
                restart_policy: Some(RestartPolicy {
                    name: Some(RestartPolicyNameEnum::ON_FAILURE),
                    maximum_retry_count: Some(5),
                }),
                ipc_mode: Some("private".into()),
                runtime: Some("runc".into()),
                ..Default::default()
            }),
            mounts: Some(vec![
                MountPoint {
                    typ: Some("volume".into()),
                    name: Some("shop_pgdata".into()),
                    source: Some("/var/lib/docker/volumes/shop_pgdata/_data".into()),
                    destination: Some("/var/lib/postgresql/data".into()),
                    rw: Some(true),
                    ..Default::default()
                },
                MountPoint {
                    typ: Some("bind".into()),
                    source: Some("/srv/shop/init".into()),
                    destination: Some("/docker-entrypoint-initdb.d".into()),
                    rw: Some(false),
                    ..Default::default()
                },
                MountPoint {
                    typ: Some("tmpfs".into()),
                    destination: Some("/run/postgresql".into()),
                    ..Default::default()
                },
            ]),
            network_settings: Some(NetworkSettings {
                ports: Some(HashMap::from([
                    (
                        "5432/tcp".into(),
                        Some(vec![binding("0.0.0.0", "5433"), binding("::", "5433")]),
                    ),
                    ("9187/tcp".into(), None),
                    ("53/udp".into(), Some(vec![binding("127.0.0.1", "1053")])),
                ])),
                networks: Some(HashMap::from([(
                    "shop_default".into(),
                    EndpointSettings {
                        ip_address: Some("172.22.0.2".into()),
                        aliases: strings(&["db", "shop-db-1"]),
                        dns_names: strings(&["shop-db-1", "db", "c0ffee"]),
                        ..Default::default()
                    },
                )])),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn image() -> ImageInspect {
        ImageInspect {
            repo_digests: strings(&["postgres@sha256:0000"]),
            config: Some(ImageConfig {
                env: strings(&["PATH=/usr/bin", "PGDATA=/var/lib/postgresql/data"]),
                cmd: strings(&["postgres"]),
                entrypoint: strings(&["docker-entrypoint.sh"]),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn converts_an_inspected_container() {
        let c = discovered(inspect(), Some(&image())).unwrap();
        assert_eq!(c.id, "c0ffee");
        assert_eq!(c.name, "shop-db-1");
        assert_eq!(c.image, "postgres:16");
        assert_eq!(c.image_in_registry, Some(true));
        assert!(c.running);
        assert_eq!(c.compose_project(), Some("shop"));
        assert_eq!(c.compose_service(), Some("db"));
        // The image's own variables are dropped, overridden ones kept.
        let env: Vec<(&str, &str)> = c.env.iter().collect();
        assert_eq!(env, [("POSTGRES_PASSWORD", "example"), ("PGDATA", "/data")]);
        assert_eq!(c.command, None);
        assert_eq!(c.entrypoint, None);
        assert_eq!(
            c.ports,
            [
                DiscoveredPort {
                    container_port: NonZeroU16::new(53).unwrap(),
                    protocol: PortProtocol::Udp,
                    host_ip: Some("127.0.0.1".parse().unwrap()),
                    host_port: Some(1053),
                },
                DiscoveredPort {
                    container_port: NonZeroU16::new(5432).unwrap(),
                    protocol: PortProtocol::Tcp,
                    host_ip: None,
                    host_port: Some(5433),
                },
                DiscoveredPort {
                    container_port: NonZeroU16::new(9187).unwrap(),
                    protocol: PortProtocol::Tcp,
                    host_ip: None,
                    host_port: None,
                },
            ]
        );
        assert_eq!(
            c.mounts,
            [
                DiscoveredMount {
                    source: MountSource::Volume("shop_pgdata".into()),
                    target: "/var/lib/postgresql/data".into(),
                    read_only: false,
                },
                DiscoveredMount {
                    source: MountSource::Bind("/srv/shop/init".into()),
                    target: "/docker-entrypoint-initdb.d".into(),
                    read_only: true,
                },
                DiscoveredMount {
                    source: MountSource::Tmpfs,
                    target: "/run/postgresql".into(),
                    read_only: false,
                },
            ]
        );
        assert_eq!(
            c.networks,
            [DiscoveredNetwork {
                name: "shop_default".into(),
                ip: Some("172.22.0.2".parse().unwrap()),
                aliases: vec!["db".into(), "shop-db-1".into(), "c0ffee".into()],
            }]
        );
        assert_eq!(c.network_mode, NetworkMode::Bridge);
        assert!(!c.privileged);
        assert_eq!(c.restart, DiscoveredRestart::OnFailure { max_retries: 5 });
        assert!(c.extra_settings.is_empty(), "{:?}", c.extra_settings);
    }

    #[test]
    fn reports_overrides_and_unusual_settings() {
        let mut i = inspect();
        let config = i.config.as_mut().unwrap();
        config.cmd = strings(&["postgres", "-c", "max_connections=500"]);
        config.entrypoint = strings(&["/custom.sh"]);
        let host = i.host_config.as_mut().unwrap();
        host.network_mode = Some("host".into());
        host.privileged = Some(true);
        host.cap_add = strings(&["NET_ADMIN", "SYS_TIME"]);
        host.extra_hosts = strings(&["host.docker.internal:host-gateway"]);
        host.devices = Some(vec![DeviceMapping {
            path_on_host: Some("/dev/fuse".into()),
            ..Default::default()
        }]);
        host.pid_mode = Some("host".into());
        host.sysctls = Some(HashMap::from([(
            "net.core.somaxconn".into(),
            "1024".into(),
        )]));
        host.runtime = Some("nvidia".into());
        host.restart_policy = Some(RestartPolicy {
            name: Some(RestartPolicyNameEnum::UNLESS_STOPPED),
            maximum_retry_count: None,
        });
        let c = discovered(i, Some(&image())).unwrap();
        assert_eq!(
            c.command,
            strings(&["postgres", "-c", "max_connections=500"])
        );
        assert_eq!(c.entrypoint, strings(&["/custom.sh"]));
        assert_eq!(c.network_mode, NetworkMode::Host);
        assert!(c.privileged);
        assert_eq!(c.restart, DiscoveredRestart::UnlessStopped);
        assert_eq!(
            c.extra_settings,
            [
                "cap_add=NET_ADMIN,SYS_TIME",
                "extra_hosts=host.docker.internal:host-gateway",
                "devices=/dev/fuse",
                "sysctls=net.core.somaxconn",
                "pid=host",
                "runtime=nvidia",
            ]
        );
    }

    #[test]
    fn handles_missing_images_stopped_containers_and_managed_ones() {
        let mut i = inspect();
        i.state = None;
        i.network_settings.as_mut().unwrap().ports = Some(HashMap::new());
        i.host_config.as_mut().unwrap().port_bindings = Some(HashMap::from([(
            "5432/tcp".into(),
            Some(vec![binding("", "5432")]),
        )]));
        let c = discovered(i, None).unwrap();
        assert!(!c.running);
        assert_eq!(c.image_in_registry, None);
        // Without the image, every variable is kept and nothing is an override.
        assert_eq!(c.env.len(), 3);
        assert_eq!(c.command, strings(&["postgres"]));
        assert_eq!(c.ports[0].host_port, Some(5432));
        assert_eq!(c.ports[0].host_ip, None);

        let mut local = image();
        local.repo_digests = Some(Vec::new());
        assert_eq!(
            discovered(inspect(), Some(&local))
                .unwrap()
                .image_in_registry,
            Some(false)
        );

        let mut managed = inspect();
        managed
            .config
            .as_mut()
            .unwrap()
            .labels
            .as_mut()
            .unwrap()
            .insert(labels::MANAGED.into(), "true".into());
        assert!(discovered(managed, None).is_none());

        let mut no_id = inspect();
        no_id.id = None;
        assert!(discovered(no_id, None).is_none());
    }

    #[test]
    fn maps_network_modes_and_port_keys() {
        assert_eq!(network_mode(Some("none")), NetworkMode::None);
        assert_eq!(
            network_mode(Some("container:abc")),
            NetworkMode::Container("abc".into())
        );
        assert_eq!(network_mode(Some("bridge")), NetworkMode::Bridge);
        assert_eq!(network_mode(None), NetworkMode::Bridge);
        assert_eq!(
            port_key("80"),
            Some((NonZeroU16::new(80).unwrap(), PortProtocol::Tcp))
        );
        assert_eq!(port_key("80/sctp"), None);
        assert_eq!(port_key("0/tcp"), None);
    }
}
