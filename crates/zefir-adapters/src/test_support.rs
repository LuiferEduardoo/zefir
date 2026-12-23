//! Helpers for Docker-backed integration tests (feature `test-support`).
//!
//! Every resource is named `zefir-test-<random>-*` and labeled `dev.zefir.test=true`
//! plus a per-run label, and [`TestScope::cleanup`] removes exactly those resources.
//!
//! These helpers panic on setup failures: they only run inside tests, where a panic
//! is the desired way to fail.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_panics_doc,
    clippy::missing_errors_doc
)]

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU16;
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use bollard::Docker;
use bollard::query_parameters::{
    InspectContainerOptions, ListContainersOptions, ListImagesOptions, ListNetworksOptions,
    ListVolumesOptions, RemoveContainerOptions, RemoveImageOptions, RemoveVolumeOptions,
    TagImageOptions,
};
use futures_util::FutureExt;

use crate::caddy::{AdminEndpoint, CaddyConfig, TlsIssuer};
use crate::docker::DockerRuntime;
use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::{
    ContainerRuntime, ContainerSpec, Labels, NetworkAttachment, PortProtocol, PublishedPort,
    RestartPolicy,
};
use zefir_domain::{EnvKey, EnvVars, ImageRef};

/// Label carrying the unique id of one test run.
pub const RUN_LABEL: &str = "dev.zefir.test.run";

/// Image used for service containers in tests.
pub const WHOAMI: &str = "traefik/whoami:v1.10";

/// An isolated set of Docker resources for one test.
pub struct TestScope {
    /// Unique prefix, `zefir-test-<6 hex>`.
    pub prefix: String,
    /// Naming scheme using [`Self::prefix`].
    pub naming: ResourceNaming,
    /// A runtime scoped to this test's labels.
    pub runtime: DockerRuntime,
    /// A raw Docker client, for assertions and for creating unmanaged resources.
    pub docker: Docker,
}

impl Default for TestScope {
    fn default() -> Self {
        Self::new()
    }
}

impl TestScope {
    /// Creates a scope with a fresh random prefix.
    #[must_use]
    pub fn new() -> Self {
        let id = zefir_domain::ProjectId::generate()
            .as_uuid()
            .simple()
            .to_string();
        let prefix = format!("zefir-test-{}", &id[id.len() - 6..]);
        let docker = Docker::connect_with_local_defaults().expect("docker client");
        let runtime =
            DockerRuntime::new(docker.clone()).with_scope_labels(self::scope_labels(&prefix));
        Self {
            naming: ResourceNaming::new(prefix.clone()).unwrap(),
            prefix,
            runtime,
            docker,
        }
    }

    /// Labels identifying this run's resources (also stamped by the runtime).
    #[must_use]
    pub fn labels(&self) -> Labels {
        scope_labels(&self.prefix)
    }

    /// `<prefix>-<suffix>`.
    #[must_use]
    pub fn name(&self, suffix: &str) -> String {
        format!("{}-{suffix}", self.prefix)
    }

    /// Runs `body`, then removes this run's resources even if `body` panicked.
    pub async fn run(self, body: impl AsyncFnOnce(&Self)) {
        let outcome = AssertUnwindSafe(body(&self)).catch_unwind().await;
        self.cleanup().await;
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    /// Removes containers, networks, volumes and images carrying this run's label
    /// (volumes only when also named after this run).
    pub async fn cleanup(&self) {
        let filters = HashMap::from([(
            "label".to_owned(),
            vec![
                format!("{}=true", labels::TEST),
                format!("{RUN_LABEL}={}", self.prefix),
            ],
        )]);
        let containers = self
            .docker
            .list_containers(Some(ListContainersOptions {
                all: true,
                filters: Some(filters.clone()),
                ..Default::default()
            }))
            .await
            .unwrap_or_default();
        for id in containers.into_iter().filter_map(|c| c.id) {
            let _ = self
                .docker
                .remove_container(
                    &id,
                    Some(RemoveContainerOptions {
                        force: true,
                        ..Default::default()
                    }),
                )
                .await;
        }
        let networks = self
            .docker
            .list_networks(Some(ListNetworksOptions {
                filters: Some(filters.clone()),
            }))
            .await
            .unwrap_or_default();
        for name in networks.into_iter().filter_map(|n| n.name) {
            assert!(
                name.starts_with(&self.prefix),
                "refusing to remove network {name}"
            );
            let _ = self.docker.remove_network(&name).await;
        }
        let volumes = self
            .docker
            .list_volumes(Some(ListVolumesOptions {
                filters: Some(filters.clone()),
            }))
            .await
            .ok()
            .and_then(|list| list.volumes)
            .unwrap_or_default();
        for volume in volumes {
            assert!(
                volume.name.starts_with(&self.prefix),
                "refusing to remove volume {}",
                volume.name
            );
            let _ = self
                .docker
                .remove_volume(&volume.name, None::<RemoveVolumeOptions>)
                .await;
        }
        self.untag_own_images().await;
        let images = self
            .docker
            .list_images(Some(ListImagesOptions {
                filters: Some(filters),
                ..Default::default()
            }))
            .await
            .unwrap_or_default();
        for image in images {
            let _ = self
                .docker
                .remove_image(
                    &image.id,
                    Some(RemoveImageOptions {
                        force: true,
                        ..Default::default()
                    }),
                    None,
                )
                .await;
        }
    }

    /// Removes the local tags created by `tag_image`, under `<prefix>/` (or
    /// `<registry>/<prefix>/` for images pushed to a test registry).
    async fn untag_own_images(&self) {
        let all_images = self
            .docker
            .list_images(None::<ListImagesOptions>)
            .await
            .unwrap_or_default();
        let own_tags = all_images
            .iter()
            .flat_map(|image| &image.repo_tags)
            .filter(|tag| {
                tag.starts_with(&format!("{}/", self.prefix))
                    || tag.contains(&format!("/{}/", self.prefix))
            });
        for tag in own_tags {
            let _ = self
                .docker
                .remove_image(tag, None::<RemoveImageOptions>, None)
                .await;
        }
    }
}

/// The labels stamped on every resource of the run `prefix`.
#[must_use]
pub fn scope_labels(prefix: &str) -> Labels {
    Labels::from([
        (labels::TEST.to_owned(), "true".to_owned()),
        (RUN_LABEL.to_owned(), prefix.to_owned()),
    ])
}

/// Image used for the edge proxy in tests.
/// Kept equal to the pinned image `zefir install` runs (`caddy:2.11`), so the
/// Caddy behaviour Zefir relies on is tested against the version it ships.
pub const CADDY: &str = "caddy:2.11";

/// A Caddy container started by [`TestScope::start_caddy`].
#[derive(Debug, Clone)]
pub struct CaddyHarness {
    /// Container name.
    pub container: String,
    /// Admin API base URL on the host (`http://127.0.0.1:<port>`).
    pub admin_url: String,
    /// Host port mapped to Caddy's HTTPS port.
    pub https_port: u16,
}

impl CaddyHarness {
    /// A gateway configuration for this Caddy: internal TLS issuer and an admin
    /// listener reachable through the published port.
    #[must_use]
    pub fn gateway_config(&self, naming: &ResourceNaming) -> CaddyConfig {
        let mut config = CaddyConfig::new(
            AdminEndpoint::Http(self.admin_url.clone()),
            naming.route_prefix(),
        );
        config.server.tls = TlsIssuer::Internal;
        config.server.admin_listen = Some("0.0.0.0:2019".to_owned());
        config
    }

    /// Replaces Caddy's whole configuration with an empty one that only keeps
    /// the admin listener, like a Caddy restarted without its saved
    /// configuration.
    ///
    /// # Panics
    ///
    /// When the Admin API refuses or cannot be reached.
    pub async fn reset_config(&self) {
        let response = reqwest::Client::new()
            .post(format!("{}/load", self.admin_url))
            .header("Content-Type", "application/json")
            .body(r#"{"admin":{"listen":"0.0.0.0:2019"}}"#)
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "cannot reset Caddy: {}",
            response.text().await.unwrap_or_default()
        );
    }
}

impl TestScope {
    /// Tags the local image `source` as `<prefix>/<name>:<tag>` (removed by
    /// [`Self::cleanup`]) and returns the new reference. Lets tests deploy distinct
    /// "versions" without a registry.
    pub async fn tag_image(&self, source: &str, name: &str, tag: &str) -> ImageRef {
        self.ensure_image(source).await;
        let repo = format!("{}/{name}", self.prefix);
        self.docker
            .tag_image(
                source,
                Some(TagImageOptions {
                    repo: Some(repo.clone()),
                    tag: Some(tag.to_owned()),
                }),
            )
            .await
            .unwrap();
        ImageRef::new(format!("{repo}:{tag}")).unwrap()
    }

    /// Ensures `image` is present locally.
    pub async fn ensure_image(&self, image: &str) {
        let image = ImageRef::new(image).unwrap();
        if !self.runtime.image_exists(&image).await.unwrap() {
            self.runtime.pull_image(&image, None).await.unwrap();
        }
    }

    /// Starts Caddy on `edge_network` with its HTTPS and admin ports published on
    /// random `127.0.0.1` ports, and waits for the Admin API.
    pub async fn start_caddy(&self, edge_network: &str) -> CaddyHarness {
        self.ensure_image(CADDY).await;
        let container = self.name("caddy");
        let published = |port: u16| PublishedPort {
            host_ip: IpAddr::from([127, 0, 0, 1]),
            host_port: 0,
            container_port: NonZeroU16::new(port).unwrap(),
            protocol: PortProtocol::Tcp,
        };
        let mut env = EnvVars::new();
        env.insert(EnvKey::new("CADDY_ADMIN").unwrap(), "0.0.0.0:2019");
        let spec = ContainerSpec {
            name: container.clone(),
            image: ImageRef::new(CADDY).unwrap(),
            cmd: Some(vec!["caddy".to_owned(), "run".to_owned()]),
            env,
            labels: Labels::new(),
            networks: vec![NetworkAttachment {
                network: edge_network.to_owned(),
                aliases: vec![],
            }],
            published_ports: vec![published(443), published(2019)],
            mounts: vec![],
            volumes: vec![],
            restart_policy: RestartPolicy::No,
            stop_grace: Duration::from_secs(1),
            memory_limit_bytes: None,
        };
        self.runtime.create_container(&spec).await.unwrap();
        self.runtime.start_container(&container).await.unwrap();

        let ports = self
            .docker
            .inspect_container(&container, None::<InspectContainerOptions>)
            .await
            .unwrap()
            .network_settings
            .and_then(|n| n.ports)
            .unwrap();
        let host_port = |key: &str| -> u16 {
            ports
                .get(key)
                .and_then(Option::as_ref)
                .and_then(|bindings| bindings.first())
                .and_then(|b| b.host_port.as_deref())
                .and_then(|p| p.parse().ok())
                .unwrap_or_else(|| panic!("port {key} not published: {ports:?}"))
        };
        let harness = CaddyHarness {
            container,
            admin_url: format!("http://127.0.0.1:{}", host_port("2019/tcp")),
            https_port: host_port("443/tcp"),
        };

        let client = reqwest::Client::new();
        for _ in 0..100 {
            let ready = client
                .get(format!("{}/config/", harness.admin_url))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if ready {
                return harness;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("Caddy admin API did not come up at {}", harness.admin_url);
    }
}

/// An HTTPS client that sends requests for `host` to `127.0.0.1:<https_port>` (SNI
/// and `Host` set to `host`), accepting Caddy's internal certificates. It
/// negotiates HTTP/2 like a browser; with `keep_alive = false` every request opens
/// a fresh connection.
pub fn https_client(
    https_port: u16,
    host: &str,
    keep_alive: bool,
) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .resolve(host, SocketAddr::from(([127, 0, 0, 1], https_port)))
        .timeout(Duration::from_secs(5));
    if !keep_alive {
        builder = builder.pool_max_idle_per_host(0);
    }
    builder.build()
}

/// Sends `GET https://<host>/` to `127.0.0.1:<https_port>` (SNI and `Host` set to
/// `host`), accepting Caddy's internal certificates.
pub async fn https_get(https_port: u16, host: &str) -> Result<(u16, String), reqwest::Error> {
    let client = https_client(https_port, host, false)?;
    let response = client
        .get(format!("https://{host}:{https_port}/"))
        .send()
        .await?;
    let status = response.status().as_u16();
    Ok((status, response.text().await?))
}

/// Polls [`https_get`] until `accept` returns `true`, failing after ~20 seconds.
pub async fn wait_for_https(
    https_port: u16,
    host: &str,
    accept: impl Fn(u16, &str) -> bool,
) -> (u16, String) {
    let mut last = None;
    for _ in 0..100 {
        match https_get(https_port, host).await {
            Ok((status, body)) if accept(status, &body) => return (status, body),
            outcome => last = Some(format!("{outcome:?}")),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("https://{host} never matched; last response: {last:?}");
}

/// Writes a `.tar.gz` shaped like GitHub's source archives (a pax global
/// header, then every file under one `<repo>-<sha>/` folder) holding `files`
/// (path, content), and returns its path.
#[cfg(feature = "builder")]
#[must_use]
pub fn github_archive(dir: &std::path::Path, files: &[(&str, &str)]) -> std::path::PathBuf {
    use std::io::Write as _;

    let path = dir.join("source.tar.gz");
    let gz = flate2::write::GzEncoder::new(
        std::fs::File::create(&path).unwrap(),
        flate2::Compression::fast(),
    );
    let mut builder = tar::Builder::new(gz);
    let comment = b"52 comment=0123456789abcdef0123456789abcdef01234567\n";
    let mut pax = tar::Header::new_ustar();
    pax.set_entry_type(tar::EntryType::XGlobalHeader);
    pax.set_size(comment.len() as u64);
    pax.set_cksum();
    builder
        .append_data(&mut pax, "pax_global_header", &comment[..])
        .unwrap();
    for (name, content) in files {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(content.len() as u64);
        builder
            .append_data(
                &mut header,
                format!("acme-app-0123456/{name}"),
                content.as_bytes(),
            )
            .unwrap();
    }
    builder
        .into_inner()
        .unwrap()
        .finish()
        .unwrap()
        .flush()
        .unwrap();
    path
}

/// The ids of the Docker build cache records that exist now.
#[cfg(feature = "builder")]
pub async fn build_cache_ids(docker: &Docker) -> std::collections::BTreeSet<String> {
    docker
        // bollard cannot encode the `type` filter: every kind is listed.
        .df(Some(bollard::query_parameters::DataUsageOptions {
            _type: None,
            verbose: true,
        }))
        .await
        .ok()
        .and_then(|usage| usage.build_cache_usage)
        .and_then(|usage| usage.items)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|record| {
            record
                .get("ID")
                .or_else(|| record.get("Id"))
                .and_then(|id| id.as_str())
                .map(str::to_owned)
        })
        .collect()
}

/// Removes the build cache records created since `before` (a
/// [`build_cache_ids`] snapshot), and only those. Call it once the images
/// built meanwhile are removed; parents become removable once their children
/// are gone, hence the rounds.
#[cfg(feature = "builder")]
pub async fn prune_build_cache_since(docker: &Docker, before: &std::collections::BTreeSet<String>) {
    for _ in 0..8 {
        let created: Vec<String> = build_cache_ids(docker)
            .await
            .difference(before)
            .cloned()
            .collect();
        if created.is_empty() {
            return;
        }
        // One record per call: several `id` values do not match.
        for id in created {
            let _ = docker
                .prune_build(Some(bollard::query_parameters::PruneBuildOptions {
                    all: Some(true),
                    filters: Some(HashMap::from([("id".to_owned(), vec![id])])),
                    ..Default::default()
                }))
                .await;
        }
    }
}
