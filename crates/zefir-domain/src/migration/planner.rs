//! The migration planner: matches nginx sites to containers and classifies
//! each container as [`Classification::Ready`], [`Classification::NeedsReview`]
//! or [`Classification::Unsupported`].

use std::collections::BTreeSet;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::num::NonZeroU16;

use super::container::{DiscoveredContainer, DiscoveredRestart, MountSource, NetworkMode};
use super::nginx::{
    NginxConfig, NginxDirective, NginxListen, NginxSite, ProxyPass, ProxyTarget, split_host_port,
};
use super::secrets::looks_like_secret;
use crate::name::MAX_SLUG_LEN;
use crate::ports::PortProtocol;
use crate::{
    BindPolicy, ContainerPath, EnvKey, Exposure, HostPath, Hostname, ImageRef, ProjectName,
    ServiceName, Volume, VolumeName, VolumeSource,
};

/// The project of containers that belong to no Compose project.
pub const IMPORTED_PROJECT: &str = "imported";

/// How a candidate can be migrated, from best to worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Classification {
    /// Maps 1:1 to a Zefir service.
    #[default]
    Ready,
    /// Can be imported, but something will not be replicated: the findings
    /// say what.
    NeedsReview,
    /// Listed, never migrated.
    Unsupported,
}

impl Classification {
    /// `ready`, `needs_review` or `unsupported`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NeedsReview => "needs_review",
            Self::Unsupported => "unsupported",
        }
    }
}

impl fmt::Display for Classification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a candidate has its classification. A finding at the
/// [`Classification::Ready`] level is an informational note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The classification this finding imposes (at least).
    pub level: Classification,
    /// What is wrong or will change.
    pub message: String,
    /// The exact nginx directive or location concerned (with `file:line`).
    pub directive: Option<String>,
}

impl Finding {
    fn new(level: Classification, message: impl Into<String>) -> Self {
        Self {
            level,
            message: message.into(),
            directive: None,
        }
    }

    fn note(message: impl Into<String>) -> Self {
        Self::new(Classification::Ready, message)
    }

    fn review(message: impl Into<String>) -> Self {
        Self::new(Classification::NeedsReview, message)
    }

    fn unsupported(message: impl Into<String>) -> Self {
        Self::new(Classification::Unsupported, message)
    }

    fn at(mut self, directive: impl fmt::Display) -> Self {
        self.directive = Some(directive.to_string());
        self
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(directive) = &self.directive {
            write!(f, ": {directive}")?;
        }
        Ok(())
    }
}

/// An environment variable to import. `Debug` hides the value.
#[derive(Clone, PartialEq, Eq)]
pub struct ImportedEnv {
    /// The variable name.
    pub key: EnvKey,
    /// Its value.
    pub value: String,
    /// The value looks like a credential (see [`looks_like_secret`]): it is
    /// offered as a sealed secret instead of a plain variable.
    pub secret: bool,
}

impl fmt::Debug for ImportedEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportedEnv")
            .field("key", &self.key)
            .field("secret", &self.secret)
            .finish_non_exhaustive()
    }
}

/// How the old container hands over to the new one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Cutover {
    /// Start and probe the new container, then stop the old one (the
    /// deployments' blue-green): both briefly mount the same volumes.
    #[default]
    BlueGreen,
    /// Stop the old container before starting the new one: exclusive state
    /// (a database's data directory) must never be mounted read-write by two
    /// containers at once. Costs a short downtime.
    StopFirst {
        /// Why.
        reason: String,
    },
}

/// A container the migration can import as a Zefir service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The source container's id.
    pub container_id: String,
    /// The source container's name.
    pub container_name: String,
    /// The Zefir project: the Compose project, or [`IMPORTED_PROJECT`].
    pub project: ProjectName,
    /// The Zefir service name: the Compose service, or the container name
    /// (made a valid, unique slug).
    pub service: ServiceName,
    /// The image; `None` when the container has no usable reference.
    pub image: Option<ImageRef>,
    /// Public on the container port nginx proxies to, or internal.
    pub exposure: Exposure,
    /// Domains, from the `server_name`s of the sites proxying to it.
    pub domains: Vec<Hostname>,
    /// Environment variables, each marked as a secret candidate or not.
    pub env: Vec<ImportedEnv>,
    /// Volumes, reused in place (system-directory binds made read-only).
    pub volumes: Vec<Volume>,
    /// The source restart policy (Zefir restarts services unless stopped).
    pub restart: DiscoveredRestart,
    /// Indices into [`MigrationPlan::sites`] of the sites that go with it
    /// (proxying to it, or redirecting its domains).
    pub sites: Vec<usize>,
    /// How to hand over from the old container.
    pub cutover: Cutover,
    /// The worst level among [`Self::findings`].
    pub classification: Classification,
    /// Everything that will not be replicated or needs a decision.
    pub findings: Vec<Finding>,
}

impl Candidate {
    /// Returns `true` unless the candidate is
    /// [`Classification::Unsupported`].
    #[must_use]
    pub fn is_importable(&self) -> bool {
        self.classification != Classification::Unsupported
    }

    /// The variables offered as secrets.
    pub fn secret_candidates(&self) -> impl Iterator<Item = &ImportedEnv> {
        self.env.iter().filter(|e| e.secret)
    }
}

/// What a `server` block does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SiteKind {
    /// Proxies requests over HTTP(S) (`proxy_pass`).
    Proxy,
    /// Only redirects to HTTPS on the same host: Caddy does it, so the block
    /// is disabled with its site.
    HttpsRedirect,
    /// Only redirects elsewhere (`return 301 https://other…`).
    Redirect,
    /// Serves files (`root`, `alias`, `try_files`).
    Static,
    /// Anything else (`fastcgi_pass`, `return 404`, …).
    Other,
}

/// A `server` block and what the migration does with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePlan {
    /// The block.
    pub site: NginxSite,
    /// What it does.
    pub kind: SiteKind,
    /// Indices into [`MigrationPlan::candidates`] it goes with; empty when it
    /// stays in nginx whatever is migrated.
    pub candidates: Vec<usize>,
    /// Depends on `$scheme` or `$https`: kept in nginx behind Caddy (plain
    /// HTTP on loopback, decision 6) it would see `http`.
    pub scheme_dependent: bool,
}

impl SitePlan {
    /// What to review if this site stays in nginx while Caddy takes ports 80
    /// and 443.
    #[must_use]
    pub fn findings_if_kept(&self) -> Vec<Finding> {
        let mut findings = Vec::new();
        if self.scheme_dependent {
            findings.push(
                Finding::review(
                    "depends on `$scheme` or `$https`, which become `http` once nginx serves it on loopback behind Caddy",
                )
                .at(self.site.label()),
            );
        }
        if self.kind == SiteKind::HttpsRedirect {
            findings.push(
                Finding::note("this HTTP to HTTPS redirect is disabled: Caddy redirects")
                    .at(self.site.label()),
            );
        }
        findings
    }
}

/// The result of planning: every candidate container and every nginx site.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationPlan {
    /// Unmanaged containers (the nginx container excluded), in discovery
    /// order.
    pub candidates: Vec<Candidate>,
    /// nginx `server` blocks, in configuration order.
    pub sites: Vec<SitePlan>,
    /// The name of the container nginx runs in, if any (never migrated).
    pub nginx_container: Option<String>,
}

impl MigrationPlan {
    /// The candidate for the container called `name`.
    #[must_use]
    pub fn candidate(&self, container_name: &str) -> Option<&Candidate> {
        self.candidates
            .iter()
            .find(|c| c.container_name == container_name)
    }

    /// The `listen` of a site an earlier Zefir migration moved off ports 80
    /// and 443 (see [`NginxListen::handed_over`]): when there is one, Caddy
    /// already holds ports 80/443 and nginx serves its sites behind it, so
    /// the hand-over is not repeated.
    #[must_use]
    pub fn handed_over_listen(&self) -> Option<&NginxListen> {
        self.sites.iter().find_map(|s| s.site.handed_over_listen())
    }

    /// The sites that stay in nginx when only `selected` candidates (indices)
    /// are migrated.
    pub fn kept_sites<'a>(&'a self, selected: &'a [usize]) -> impl Iterator<Item = &'a SitePlan> {
        self.sites
            .iter()
            .filter(move |s| !s.candidates.iter().any(|c| selected.contains(c)))
    }
}

/// Plans a migration (pure: no I/O).
#[derive(Debug, Clone, Default)]
pub struct Planner {
    bind_policy: BindPolicy,
    host_addresses: Vec<IpAddr>,
    nginx_container: Option<String>,
}

/// A `proxy_pass` of a site, resolved to addresses.
#[derive(Debug)]
struct Route {
    /// The location, or `None` for a server-level `proxy_pass`.
    location: Option<usize>,
    proxy: ProxyPass,
    upstream: Option<(String, usize)>,
    endpoints: Vec<(String, u16)>,
}

#[derive(Debug)]
struct SiteAnalysis {
    kind: SiteKind,
    routes: Vec<Route>,
    scheme_dependent: bool,
}

/// A route of a site matched to a container port.
#[derive(Debug, Clone, Copy)]
struct Match {
    site: usize,
    route: usize,
    container: usize,
    port: NonZeroU16,
}

impl Planner {
    /// A planner with the standard [`BindPolicy`], nginx on the host and no
    /// known host addresses (loopback only).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Checks bind mounts against `policy` instead of the standard one.
    #[must_use]
    pub fn with_bind_policy(mut self, policy: BindPolicy) -> Self {
        self.bind_policy = policy;
        self
    }

    /// The host's own addresses: a `proxy_pass` to one of them reaches the
    /// ports published there.
    #[must_use]
    pub fn with_host_addresses(mut self, addresses: Vec<IpAddr>) -> Self {
        self.host_addresses = addresses;
        self
    }

    /// nginx runs in the container with this id or name: it is not a
    /// candidate, and its loopback is not the host's.
    #[must_use]
    pub fn with_nginx_container(mut self, id_or_name: impl Into<String>) -> Self {
        self.nginx_container = Some(id_or_name.into());
        self
    }

    /// Plans the migration of `containers` (unmanaged ones) with the sites of
    /// `nginx`, if any.
    #[must_use]
    pub fn plan(
        &self,
        containers: &[DiscoveredContainer],
        nginx: Option<&NginxConfig>,
    ) -> MigrationPlan {
        let empty = NginxConfig::default();
        let nginx = nginx.unwrap_or(&empty);
        let mut nginx_container = None;
        let containers: Vec<&DiscoveredContainer> = containers
            .iter()
            .filter(|c| {
                let is_nginx = self
                    .nginx_container
                    .as_deref()
                    .is_some_and(|wanted| same_container(c, wanted));
                if is_nginx {
                    nginx_container = Some(c.name.clone());
                }
                !is_nginx
            })
            .collect();

        let analyses: Vec<SiteAnalysis> =
            nginx.sites.iter().map(|s| analyze_site(s, nginx)).collect();
        let nginx_on_host = self.nginx_container.is_none();
        let mut matches = Vec::new();
        for (site, analysis) in analyses.iter().enumerate() {
            for (route, r) in analysis.routes.iter().enumerate() {
                for (container, c) in containers.iter().enumerate() {
                    let port = r.endpoints.iter().find_map(|(host, port)| {
                        match_endpoint(c, host, *port, nginx_on_host, &self.host_addresses)
                    });
                    if let Some(port) = port {
                        matches.push(Match {
                            site,
                            route,
                            container,
                            port,
                        });
                    }
                }
            }
        }

        let mut taken = BTreeSet::new();
        let mut candidates: Vec<Candidate> = containers
            .iter()
            .enumerate()
            .map(|(index, c)| {
                let mine: Vec<Match> = matches
                    .iter()
                    .copied()
                    .filter(|m| m.container == index)
                    .collect();
                self.candidate(c, index, &mine, &matches, nginx, &analyses, &mut taken)
            })
            .collect();

        let mut sites: Vec<SitePlan> = nginx
            .sites
            .iter()
            .zip(&analyses)
            .enumerate()
            .map(|(index, (site, analysis))| {
                let mut owners: Vec<usize> = matches
                    .iter()
                    .filter(|m| m.site == index)
                    .map(|m| m.container)
                    .collect();
                owners.sort_unstable();
                owners.dedup();
                SitePlan {
                    site: site.clone(),
                    kind: analysis.kind,
                    candidates: owners,
                    scheme_dependent: analysis.scheme_dependent,
                }
            })
            .collect();

        attach_redirects(&mut sites, &mut candidates);
        for candidate in &mut candidates {
            candidate.classification = candidate
                .findings
                .iter()
                .map(|f| f.level)
                .max()
                .unwrap_or_default();
        }
        MigrationPlan {
            candidates,
            sites,
            nginx_container,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn candidate(
        &self,
        c: &DiscoveredContainer,
        index: usize,
        mine: &[Match],
        all: &[Match],
        nginx: &NginxConfig,
        analyses: &[SiteAnalysis],
        taken: &mut BTreeSet<(ProjectName, ServiceName)>,
    ) -> Candidate {
        let mut findings = Vec::new();
        let (project, service) = names(c, taken, &mut findings);
        let image = image_findings(c, &mut findings);
        runtime_findings(c, &mut findings);
        let volumes = self.volumes(c, &mut findings);
        let env = env(c, &mut findings);

        // Sites proxying to this container.
        let mut site_indices: Vec<usize> = mine.iter().map(|m| m.site).collect();
        site_indices.dedup();
        let mut domains: Vec<Hostname> = Vec::new();
        for &site in &site_indices {
            let others = all
                .iter()
                .filter(|m| m.site == site && m.container != index)
                .count();
            site_findings(
                &nginx.sites[site],
                &analyses[site],
                mine,
                site,
                others,
                &mut domains,
                &mut findings,
            );
        }

        // Ports.
        let mut ports: Vec<NonZeroU16> = mine.iter().map(|m| m.port).collect();
        ports.sort_unstable();
        ports.dedup();
        let exposure = match ports.as_slice() {
            [] => Exposure::Internal,
            [port] => Exposure::Public { port: *port },
            [first, ..] => {
                let list = ports
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                findings.push(Finding::review(format!(
                    "nginx proxies to several container ports ({list}); a service exposes one: {first}"
                )));
                Exposure::Public { port: *first }
            }
        };
        if exposure.is_public() && domains.is_empty() {
            findings.push(Finding::review(
                "nginx proxies to it, but no server_name is a domain: it is imported without one",
            ));
        }
        for port in &c.ports {
            if let Some(host_port) = port.host_port
                && !ports.contains(&port.container_port)
            {
                let proto = match port.protocol {
                    PortProtocol::Tcp => "tcp",
                    PortProtocol::Udp => "udp",
                };
                findings.push(Finding::review(format!(
                    "publishes host port {host_port} ({}/{proto}), which is not kept: Zefir publishes no host ports and serves public services through Caddy",
                    port.container_port
                )));
            }
        }

        let cutover = cutover(c, image.as_ref(), &volumes);
        Candidate {
            container_id: c.id.clone(),
            container_name: c.name.clone(),
            project,
            service,
            image,
            exposure,
            domains,
            env,
            volumes,
            restart: c.restart,
            sites: site_indices,
            cutover,
            classification: Classification::Ready,
            findings,
        }
    }

    /// Converts the mounts into volumes, applying the bind policy.
    fn volumes(&self, c: &DiscoveredContainer, findings: &mut Vec<Finding>) -> Vec<Volume> {
        let mut volumes = Vec::new();
        for mount in &c.mounts {
            let target = match ContainerPath::new(mount.target.as_str()) {
                Ok(target) => target,
                Err(e) => {
                    findings.push(Finding::unsupported(format!("mount target: {e}")));
                    continue;
                }
            };
            let source = match &mount.source {
                MountSource::Volume(name) => match VolumeName::new(name.as_str()) {
                    Ok(name) => VolumeSource::Named(name),
                    Err(e) => {
                        findings.push(Finding::unsupported(e.to_string()));
                        continue;
                    }
                },
                MountSource::Bind(path) => match HostPath::new(path.as_str()) {
                    Ok(path) => VolumeSource::Bind(path),
                    Err(e) => {
                        findings.push(Finding::unsupported(e.to_string()));
                        continue;
                    }
                },
                MountSource::Tmpfs => {
                    findings.push(Finding::review(format!(
                        "the tmpfs mount at {target} is not imported"
                    )));
                    continue;
                }
                MountSource::Other(kind) => {
                    findings.push(Finding::review(format!(
                        "the {kind} mount at {target} is not imported"
                    )));
                    continue;
                }
            };
            let mut volume = Volume {
                source,
                target,
                read_only: mount.read_only,
            };
            if let Err(refused) = volume.validate_with(&self.bind_policy) {
                volume.read_only = true;
                if mount.read_only || volume.validate_with(&self.bind_policy).is_err() {
                    findings.push(Finding::unsupported(refused.to_string()));
                    continue;
                }
                findings.push(Finding::review(format!(
                    "{refused}; it is offered read-only"
                )));
            }
            volumes.push(volume);
        }
        volumes
    }
}

/// Returns `true` if `c` is the container `wanted` (id, id prefix or name).
fn same_container(c: &DiscoveredContainer, wanted: &str) -> bool {
    let wanted = wanted.trim_start_matches('/');
    c.name == wanted || c.id == wanted || (wanted.len() >= 12 && c.id.starts_with(wanted))
}

/// The project and a unique service name.
fn names(
    c: &DiscoveredContainer,
    taken: &mut BTreeSet<(ProjectName, ServiceName)>,
    findings: &mut Vec<Finding>,
) -> (ProjectName, ServiceName) {
    let imported = || {
        ProjectName::new(IMPORTED_PROJECT)
            .unwrap_or_else(|_| unreachable!("`imported` is a valid slug"))
    };
    let project = match c.compose_project() {
        Some(raw) => {
            if let Some(name) = slugify(raw).and_then(|s| ProjectName::new(s).ok()) {
                if name.as_str() != raw {
                    findings.push(Finding::note(format!(
                        "Compose project `{raw}` becomes project `{name}`"
                    )));
                }
                name
            } else {
                findings.push(Finding::review(format!(
                    "Compose project `{raw}` has no usable name: imported into `{IMPORTED_PROJECT}`"
                )));
                imported()
            }
        }
        None => imported(),
    };
    let raw = c.compose_service().unwrap_or(&c.name);
    let base = slugify(raw).unwrap_or_else(|| "service".to_owned());
    let fallback =
        ServiceName::new("service").unwrap_or_else(|_| unreachable!("`service` is a valid slug"));
    let mut name = base.clone();
    let mut n = 2;
    let service = loop {
        let service = ServiceName::new(name.as_str()).unwrap_or_else(|_| fallback.clone());
        if !taken.contains(&(project.clone(), service.clone())) {
            break service;
        }
        let suffix = format!("-{n}");
        let stem: String = base.chars().take(MAX_SLUG_LEN - suffix.len()).collect();
        name = format!("{}{suffix}", stem.trim_end_matches('-'));
        n += 1;
    };
    if service.as_str() != base {
        findings.push(Finding::review(format!(
            "service name `{base}` is already taken in project `{project}`: imported as `{service}`"
        )));
    } else if service.as_str() != raw {
        findings.push(Finding::note(format!(
            "`{raw}` becomes service `{service}`"
        )));
    }
    taken.insert((project.clone(), service.clone()));
    (project, service)
}

/// Lowercase letters, digits and single hyphens, starting with a letter, at
/// most [`MAX_SLUG_LEN`] characters.
pub(super) fn slugify(raw: &str) -> Option<String> {
    let mut out = String::new();
    for ch in raw.chars() {
        let ch = ch.to_ascii_lowercase();
        if ch.is_ascii_lowercase() || (ch.is_ascii_digit() && !out.is_empty()) {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.chars().take(MAX_SLUG_LEN).collect();
    let out = out.trim_end_matches('-');
    (!out.is_empty()).then(|| out.to_owned())
}

/// Checks the image reference.
fn image_findings(c: &DiscoveredContainer, findings: &mut Vec<Finding>) -> Option<ImageRef> {
    let raw = c.image.trim();
    let is_id = raw.is_empty()
        || raw.starts_with("sha256:")
        || ((raw.len() == 12 || raw.len() == 64) && raw.bytes().all(|b| b.is_ascii_hexdigit()));
    if is_id {
        findings.push(Finding::unsupported(
            "has no image reference (built locally without a tag): the image cannot be pulled or redeployed",
        ));
        return None;
    }
    match ImageRef::new(raw) {
        Ok(image) => {
            if c.image_in_registry == Some(false) {
                findings.push(Finding::review(format!(
                    "image `{image}` was built on this host and is in no registry: it only runs on this node, and a redeploy needs it rebuilt here"
                )));
            }
            Some(image)
        }
        Err(e) => {
            findings.push(Finding::unsupported(e.to_string()));
            None
        }
    }
}

/// Checks the network mode, privileges, state, command and other settings.
fn runtime_findings(c: &DiscoveredContainer, findings: &mut Vec<Finding>) {
    match &c.network_mode {
        NetworkMode::Bridge => {}
        NetworkMode::Host => findings.push(Finding::unsupported(
            "uses the host's network (`network_mode: host`)",
        )),
        NetworkMode::Container(other) => findings.push(Finding::unsupported(format!(
            "shares the network of container `{other}`"
        ))),
        NetworkMode::None => findings.push(Finding::review(
            "has networking disabled: it is imported as an internal service on its project network",
        )),
    }
    if c.privileged {
        findings.push(Finding::unsupported("runs privileged"));
    }
    if !c.running {
        findings.push(Finding::review(
            "is not running: importing it deploys and starts it",
        ));
    }
    if let Some(command) = &c.command {
        findings.push(Finding::review(format!(
            "overrides the image's command (`{}`), which a Zefir service cannot set",
            command.join(" ")
        )));
    }
    if let Some(entrypoint) = &c.entrypoint {
        findings.push(Finding::review(format!(
            "overrides the image's entrypoint (`{}`), which a Zefir service cannot set",
            entrypoint.join(" ")
        )));
    }
    for setting in &c.extra_settings {
        findings.push(Finding::review(format!("`{setting}` is not replicated")));
    }
    match c.restart {
        DiscoveredRestart::No => findings.push(Finding::note(
            "restart policy `no` becomes Zefir's restart unless stopped",
        )),
        DiscoveredRestart::OnFailure { .. } => findings.push(Finding::note(
            "restart policy `on-failure` becomes Zefir's restart unless stopped",
        )),
        DiscoveredRestart::Always | DiscoveredRestart::UnlessStopped => {}
    }
}

/// The environment, with secret candidates marked.
fn env(c: &DiscoveredContainer, findings: &mut Vec<Finding>) -> Vec<ImportedEnv> {
    c.env
        .iter()
        .filter_map(|(key, value)| {
            if let Ok(key) = EnvKey::new(key) {
                Some(ImportedEnv {
                    secret: looks_like_secret(key.as_str(), value),
                    key,
                    value: value.to_owned(),
                })
            } else {
                findings.push(Finding::review(format!(
                    "environment variable `{key}` has an unsupported name and is not imported"
                )));
                None
            }
        })
        .collect()
}

/// Repository basenames of images whose data must not be mounted read-write
/// by two containers at once.
const DATABASE_IMAGES: &[&str] = &[
    "postgres",
    "postgis",
    "timescaledb",
    "mysql",
    "mariadb",
    "percona",
    "mongo",
    "redis",
    "valkey",
    "keydb",
    "dragonfly",
    "elasticsearch",
    "opensearch",
    "clickhouse",
    "cockroach",
    "couchdb",
    "cassandra",
    "scylla",
    "influxdb",
    "neo4j",
    "rabbitmq",
    "etcd",
    "zookeeper",
    "kafka",
    "minio",
    "questdb",
    "surrealdb",
    "arangodb",
];

/// Data directories of well-known databases.
const DATABASE_PATHS: &[&str] = &[
    "/var/lib/postgresql",
    "/var/lib/mysql",
    "/data/db",
    "/var/lib/redis",
    "/var/lib/mongodb",
    "/usr/share/elasticsearch/data",
    "/usr/share/opensearch/data",
    "/var/lib/clickhouse",
    "/var/lib/rabbitmq",
    "/var/lib/influxdb",
    "/var/lib/influxdb2",
    "/var/lib/cassandra",
    "/var/lib/neo4j",
    "/bitnami",
];

/// Stop-first for a database (by image or data directory) with a read-write
/// volume.
fn cutover(c: &DiscoveredContainer, image: Option<&ImageRef>, volumes: &[Volume]) -> Cutover {
    let Some(data) = volumes.iter().find(|v| !v.read_only) else {
        return Cutover::BlueGreen;
    };
    let basename = image.map(|image| {
        let repository = image.repository();
        repository
            .rsplit('/')
            .next()
            .unwrap_or(repository)
            .to_owned()
    });
    let db_image = basename
        .as_deref()
        .is_some_and(|b| DATABASE_IMAGES.iter().any(|db| b.starts_with(db)));
    let db_path = volumes
        .iter()
        .filter(|v| !v.read_only)
        .find(|v| DATABASE_PATHS.iter().any(|p| within(v.target.as_str(), p)));
    let what = match (db_image, db_path) {
        (true, _) => format!(
            "image `{}` is a database",
            image.map_or(c.image.as_str(), ImageRef::as_str)
        ),
        (false, Some(v)) => format!("{} is a database data directory", v.target),
        (false, None) => return Cutover::BlueGreen,
    };
    let volume = db_path.unwrap_or(data);
    Cutover::StopFirst {
        reason: format!(
            "{what} with read-write data ({volume}): the old container is stopped before the new one starts, so the data is never mounted twice"
        ),
    }
}

fn within(path: &str, root: &str) -> bool {
    path == root || (path.starts_with(root) && path.as_bytes().get(root.len()) == Some(&b'/'))
}

/// Matches a `proxy_pass` endpoint to a container: its address or DNS name on
/// one of its networks, or a port it publishes on the host. Returns the
/// container port.
fn match_endpoint(
    c: &DiscoveredContainer,
    host: &str,
    port: u16,
    nginx_on_host: bool,
    host_addresses: &[IpAddr],
) -> Option<NonZeroU16> {
    let target_port = NonZeroU16::new(port)?;
    let ip: Option<IpAddr> = if host == "localhost" {
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
    } else {
        host.parse().ok()
    };
    match ip {
        None => {
            let by_name = c.name.eq_ignore_ascii_case(host)
                || c.networks
                    .iter()
                    .any(|n| n.aliases.iter().any(|a| a.eq_ignore_ascii_case(host)));
            by_name.then_some(target_port)
        }
        Some(ip) => {
            if c.networks.iter().any(|n| n.ip == Some(ip)) {
                return Some(target_port);
            }
            let reaches_host = (ip.is_loopback() && nginx_on_host) || host_addresses.contains(&ip);
            if !reaches_host {
                return None;
            }
            c.ports
                .iter()
                .find(|p| {
                    p.protocol == PortProtocol::Tcp
                        && p.host_port == Some(port)
                        && p.host_ip.is_none_or(|bound| {
                            bound.is_unspecified()
                                || bound == ip
                                || (bound.is_loopback() && ip.is_loopback())
                        })
                })
                .map(|p| p.container_port)
        }
    }
}

/// Classifies a site and resolves its `proxy_pass` targets.
fn analyze_site(site: &NginxSite, nginx: &NginxConfig) -> SiteAnalysis {
    let mut routes = Vec::new();
    let mut add = |location: Option<usize>, raw: &str| {
        let Some(proxy) = ProxyPass::parse(raw) else {
            return;
        };
        let default_port = proxy.default_port();
        let (upstream, endpoints) = match &proxy.target {
            ProxyTarget::Address { host, port } => (None, vec![(host.clone(), *port)]),
            ProxyTarget::Name(name) => match nginx.upstream(name) {
                Some(upstream) => (
                    Some((name.clone(), upstream.servers.len())),
                    upstream
                        .servers
                        .iter()
                        .filter_map(|s| split_host_port(s))
                        .map(|(host, port)| (host, port.unwrap_or(default_port)))
                        .collect(),
                ),
                None => (None, vec![(name.clone(), default_port)]),
            },
            ProxyTarget::Unix(_) | ProxyTarget::Dynamic(_) => (None, Vec::new()),
        };
        routes.push(Route {
            location,
            proxy,
            upstream,
            endpoints,
        });
    };
    for d in &site.directives {
        if d.name == "proxy_pass"
            && let Some(raw) = d.args.first()
        {
            add(None, raw);
        }
    }
    for (index, location) in site.locations.iter().enumerate() {
        if let Some(raw) = &location.proxy_pass {
            add(Some(index), raw);
        }
    }

    let all = site.all_directives();
    let has = |names: &[&str]| all.iter().any(|d| names.contains(&d.name.as_str()));
    let proxies = !site.locations.iter().all(|l| l.proxy_pass.is_none()) || has(&["proxy_pass"]);
    let kind = if proxies {
        SiteKind::Proxy
    } else if has(&[
        "fastcgi_pass",
        "uwsgi_pass",
        "scgi_pass",
        "grpc_pass",
        "memcached_pass",
    ]) {
        SiteKind::Other
    } else if has(&["root", "alias", "try_files"])
        && site
            .locations
            .iter()
            .any(|l| !is_redirect_only(&l.directives))
    {
        SiteKind::Static
    } else if let Some(target) = redirect_target(site) {
        if is_https_upgrade(&target, site) {
            SiteKind::HttpsRedirect
        } else {
            SiteKind::Redirect
        }
    } else if has(&["root", "alias", "try_files"]) {
        SiteKind::Static
    } else {
        SiteKind::Other
    };
    SiteAnalysis {
        kind,
        routes,
        scheme_dependent: site.mentions("scheme") || site.mentions("https"),
    }
}

/// Returns `true` if a block only redirects (or is empty).
fn is_redirect_only(directives: &[NginxDirective]) -> bool {
    directives
        .iter()
        .all(|d| redirect_of(d).is_some() || is_benign(d))
}

/// The target of a redirecting directive: `return 3xx URL`, `return URL`,
/// `rewrite … URL permanent|redirect` or an `if` holding one.
fn redirect_of(d: &NginxDirective) -> Option<String> {
    match (d.name.as_str(), d.args.as_slice()) {
        ("return", [code, url])
            if matches!(code.as_str(), "301" | "302" | "303" | "307" | "308") =>
        {
            Some(url.clone())
        }
        ("return", [url])
            if url.starts_with("http://")
                || url.starts_with("https://")
                || url.starts_with("$scheme") =>
        {
            Some(url.clone())
        }
        ("rewrite", [_, url, flag]) if matches!(flag.as_str(), "permanent" | "redirect") => {
            Some(url.clone())
        }
        ("if", _) => d
            .block
            .as_deref()
            .and_then(|b| b.iter().find_map(redirect_of)),
        _ => None,
    }
}

/// The redirect target of a site that only redirects: every server-level
/// directive is a redirect or benign, and so is every location.
fn redirect_target(site: &NginxSite) -> Option<String> {
    let mut target = None;
    for d in &site.directives {
        if let Some(url) = redirect_of(d) {
            target.get_or_insert(url);
        } else if !is_benign(d) {
            return None;
        }
    }
    for location in &site.locations {
        for d in &location.directives {
            if let Some(url) = redirect_of(d) {
                target.get_or_insert(url);
            } else if !is_benign(d) {
                return None;
            }
        }
    }
    target
}

/// Returns `true` for `https://<same host>…`.
fn is_https_upgrade(target: &str, site: &NginxSite) -> bool {
    let Some(rest) = target.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '$']).next().unwrap_or_default();
    let host_var = ["$host", "$server_name", "$http_host", "${host}"]
        .iter()
        .any(|v| rest.starts_with(v));
    host_var
        || (!host.is_empty()
            && site
                .server_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(host.split(':').next().unwrap_or(host))))
}

/// Request headers Caddy sets (or passes) itself.
const STANDARD_HEADERS: &[&str] = &[
    "host",
    "x-real-ip",
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "x-forwarded-port",
    "x-forwarded-ssl",
];

/// Directives Caddy replicates or that do not matter once it serves the site
/// (TLS settings, logs, timeouts, buffering, compression).
fn is_benign(d: &NginxDirective) -> bool {
    let name = d.name.as_str();
    name.starts_with("ssl_")
        || name.starts_with("gzip")
        || matches!(
            name,
            "server_name"
                | "listen"
                | "http2"
                | "http3"
                | "quic_retry"
                | "access_log"
                | "error_log"
                | "log_not_found"
                | "server_tokens"
                | "charset"
                | "client_max_body_size"
                | "client_body_timeout"
                | "client_header_timeout"
                | "keepalive_timeout"
                | "send_timeout"
                | "proxy_http_version"
                | "proxy_read_timeout"
                | "proxy_connect_timeout"
                | "proxy_send_timeout"
                | "proxy_buffering"
                | "proxy_buffers"
                | "proxy_buffer_size"
                | "proxy_busy_buffers_size"
                | "proxy_request_buffering"
                | "proxy_cache_bypass"
        )
        || (name == "proxy_redirect"
            && matches!(d.args.as_slice(), [a] if a == "off" || a == "default"))
        || (name == "proxy_set_header"
            && d.args
                .first()
                .is_some_and(|h| STANDARD_HEADERS.contains(&h.to_ascii_lowercase().as_str())))
}

/// Why a directive needs review, if it does.
fn directive_finding(d: &NginxDirective) -> Option<Finding> {
    if is_benign(d) {
        return None;
    }
    let message = match d.name.as_str() {
        "proxy_pass" => return None,
        "proxy_set_header"
            if d.args.first().is_some_and(|h| {
                h.eq_ignore_ascii_case("upgrade") || h.eq_ignore_ascii_case("connection")
            }) =>
        {
            "WebSocket upgrade headers: Caddy proxies WebSockets without them; check the application"
        }
        "proxy_set_header" => "custom request header, not replicated",
        "add_header" | "more_set_headers" | "more_clear_headers" | "proxy_hide_header"
        | "proxy_pass_header" => "custom response header, not replicated",
        "auth_basic" | "auth_basic_user_file" | "auth_request" | "satisfy" | "allow" | "deny" => {
            "access control, not replicated"
        }
        "rewrite" | "return" | "if" | "error_page" => "rewrite or redirect, not replicated",
        "root" | "alias" | "try_files" | "index" | "autoindex" => {
            "static files, not served by Caddy"
        }
        "include" => "an include nginx -T did not show, not replicated",
        _ => "unsupported directive, not replicated",
    };
    Some(Finding::review(message).at(d))
}

/// Findings and domains of one site proxying to the candidate.
fn site_findings(
    site: &NginxSite,
    analysis: &SiteAnalysis,
    mine: &[Match],
    site_index: usize,
    other_containers: usize,
    domains: &mut Vec<Hostname>,
    findings: &mut Vec<Finding>,
) {
    let label = site.label();
    let routes_here: Vec<&Route> = mine
        .iter()
        .filter(|m| m.site == site_index)
        .map(|m| &analysis.routes[m.route])
        .collect();
    if other_containers > 0 {
        findings.push(Finding::review(format!(
            "site `{label}` also routes to other containers"
        )));
    }

    for name in &site.server_names {
        if name.is_empty() || name == "_" {
            continue;
        }
        let finding = if name.starts_with('~') {
            Finding::review(format!(
                "regular-expression server_name `{name}` of site `{label}` is not imported"
            ))
        } else if name.starts_with('.') {
            Finding::review(format!(
                "server_name `{name}` of site `{label}` covers a domain and its subdomains: import them explicitly"
            ))
        } else {
            match Hostname::new(name) {
                Ok(host) => {
                    if !domains.contains(&host) {
                        domains.push(host);
                    }
                    continue;
                }
                Err(_) => Finding::review(format!(
                    "server_name `{name}` of site `{label}` is not a domain name and is not imported"
                )),
            }
        };
        findings.push(finding);
    }

    for listen in &site.listens {
        // A listen an earlier migration moved to the hand-over address is
        // already behind Caddy.
        if !matches!(listen.port, Some(80 | 443)) && !listen.handed_over {
            let at = listen
                .port
                .map_or_else(|| "a Unix socket".to_owned(), |p| format!("port {p}"));
            findings.push(Finding::review(format!(
                "site `{label}` listens on {at}; Caddy serves ports 80 and 443"
            )));
        }
    }
    if let Some(cert) = &site.ssl_certificate {
        findings.push(Finding::note(format!(
            "the certificate {cert} of site `{label}` is not imported: Caddy issues one through ACME"
        )));
    }

    for route in &routes_here {
        let at = route.location.map_or_else(
            || format!("server `{label}`"),
            |l| site.locations[l].to_string(),
        );
        if route.proxy.https {
            findings.push(Finding::review("proxies over HTTPS to the container").at(&at));
        }
        if let Some(uri) = route.proxy.uri.as_deref().filter(|u| *u != "/") {
            findings.push(Finding::review(format!("rewrites the path to `{uri}`")).at(&at));
        }
        if let Some((name, servers)) = &route.upstream
            && *servers > 1
        {
            findings.push(Finding::review(format!(
                "upstream `{name}` has {servers} servers; a service runs one container"
            )));
        }
    }
    for (index, location) in site.locations.iter().enumerate() {
        let proxied_here = routes_here.iter().any(|r| r.location == Some(index));
        if !proxied_here {
            findings.push(Finding::review("location not proxied to this container").at(location));
        } else if !location.is_root() {
            findings.push(
                Finding::review(
                    "only `location /` maps to a service; this route is not replicated (once nginx \
                     no longer serves the domain, a service can have a domain with a path, \
                     `host/path`)",
                )
                .at(location),
            );
        }
        findings.extend(location.directives.iter().filter_map(directive_finding));
    }
    findings.extend(site.directives.iter().filter_map(directive_finding));
}

/// Attaches redirect-only sites to the candidates whose domains they cover.
fn attach_redirects(sites: &mut [SitePlan], candidates: &mut [Candidate]) {
    for (index, site) in sites.iter_mut().enumerate() {
        if !matches!(site.kind, SiteKind::HttpsRedirect | SiteKind::Redirect) {
            continue;
        }
        for (ci, candidate) in candidates.iter_mut().enumerate() {
            let covers = site.site.server_names.iter().any(|name| {
                Hostname::new(name).is_ok_and(|host| candidate.domains.contains(&host))
            });
            if !covers {
                continue;
            }
            site.candidates.push(ci);
            candidate.sites.push(index);
            let label = site.site.label();
            candidate
                .findings
                .push(if site.kind == SiteKind::HttpsRedirect {
                    Finding::note(format!(
                        "the HTTP to HTTPS redirect of `{label}` is disabled: Caddy redirects"
                    ))
                } else {
                    let directive = redirect_target(&site.site).unwrap_or_default();
                    Finding::review(format!(
                        "the redirect of `{label}` to `{directive}` is not replicated"
                    ))
                });
        }
    }
}
