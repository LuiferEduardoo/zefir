//! JSON response bodies. Timestamps are Unix milliseconds; secret values never
//! appear. Field meanings are documented in `docs/api.md`.
#![allow(missing_docs)]

use std::collections::HashMap;

use serde::Serialize;
use zefir_domain::monitor::{HealthState, ServiceRef};
use zefir_domain::ports::RepositoryInfo;
use zefir_domain::{
    ApiToken, AuditEntry, Build, Deployment, DeploymentEvent, EnrollToken, Exposure, GitSource,
    GithubInstallation, NodeId, NodeName, NodeRecord, NodeTag, ProbeKind, Project,
    RegistryCredential, Release, Secret, SecretScope, Service, ServiceDomain, Timestamp, User,
    Volume,
};

use crate::app::{AppView, NodeDetail, NodeInfo, Rollout, ServiceInstance};

/// The placeholder shown instead of a secret value.
pub const MASK: &str = "********";

/// A project.
#[derive(Debug, Serialize)]
pub struct ProjectDto {
    pub id: String,
    pub name: String,
    /// `null` when the project has none (show `name`).
    pub display_name: Option<String>,
    pub internal_network: bool,
    pub created_at: i64,
}

impl From<&Project> for ProjectDto {
    fn from(p: &Project) -> Self {
        Self {
            id: p.id.to_string(),
            name: p.name.to_string(),
            display_name: p.display_name.as_ref().map(ToString::to_string),
            internal_network: p.internal_network,
            created_at: p.created_at.as_millis(),
        }
    }
}

/// A probe.
#[derive(Debug, Serialize)]
pub struct ProbeDto {
    pub kind: &'static str,
    pub path: Option<String>,
    pub port: Option<u16>,
    pub interval_ms: u128,
    pub timeout_ms: u128,
    pub healthy_threshold: u32,
    pub unhealthy_threshold: u32,
}

/// A service with its domains.
#[derive(Debug, Serialize)]
pub struct ServiceDto {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub image: String,
    pub tier: String,
    /// Public port; `null` for internal services.
    pub port: Option<u16>,
    /// Plain environment variable names (values are not returned).
    pub env: Vec<String>,
    /// Referenced secret keys.
    pub secrets: Vec<String>,
    pub probe: Option<ProbeDto>,
    pub stop_grace_secs: u64,
    pub migrate_cmd: Option<Vec<String>>,
    /// Command of the service containers; `null` runs the image's `CMD`.
    pub command: Option<Vec<String>>,
    pub desired_state: &'static str,
    pub shed: bool,
    pub domains: Vec<String>,
    /// `node:<name>` or `tags:<tag>,<tag>`; `null` for the default node.
    pub placement: Option<String>,
    /// Mounted storage, in order.
    pub volumes: Vec<VolumeDto>,
    /// `blue-green` or `stop-first`.
    pub deploy_strategy: &'static str,
    pub created_at: i64,
    pub updated_at: i64,
    /// How clients of the project connect to it (catalog databases); `null`
    /// for other services.
    pub connection: Option<ConnectionDto>,
    /// Each placed node's view of the service (`GET` of one service only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instances: Option<Vec<InstanceDto>>,
    /// Where the image comes from: `{"type": "image"}` or the GitHub source.
    pub source: SourceDto,
    /// The last build of a service built from GitHub; `null` otherwise.
    pub last_build: Option<BuildDto>,
}

/// A service's source.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SourceDto {
    /// Images built elsewhere (CI), deployed by reference.
    Image,
    /// Built on the server from a GitHub repository.
    Github(GitSourceDto),
}

/// A GitHub source.
#[derive(Debug, Serialize)]
pub struct GitSourceDto {
    pub app_id: String,
    pub installation_id: u64,
    pub repository: String,
    pub repository_id: u64,
    pub branch: String,
    pub dockerfile: String,
    pub context: String,
    pub build_args: std::collections::BTreeMap<String, String>,
    pub build_secrets: Vec<String>,
    pub auto_deploy: bool,
}

impl From<&GitSource> for GitSourceDto {
    fn from(s: &GitSource) -> Self {
        Self {
            app_id: s.app_id.to_string(),
            installation_id: s.installation_id,
            repository: s.repository.to_string(),
            repository_id: s.repository_id,
            branch: s.branch.to_string(),
            dockerfile: s.dockerfile.to_string(),
            context: s.context.to_string(),
            build_args: s
                .build_args
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            build_secrets: s.build_secrets.iter().map(ToString::to_string).collect(),
            auto_deploy: s.auto_deploy,
        }
    }
}

/// A build.
#[derive(Debug, Serialize)]
pub struct BuildDto {
    pub id: String,
    pub service_id: String,
    pub status: &'static str,
    pub trigger: &'static str,
    pub commit: CommitDto,
    pub branch: String,
    pub deploy: bool,
    /// The image tag (`zefir-build/<project>/<service>:<sha12>`).
    pub image: Option<String>,
    /// The image id releases pin (`sha256:…`).
    pub image_id: Option<String>,
    pub release_id: Option<String>,
    pub rollout_id: Option<String>,
    pub error: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

/// A commit.
#[derive(Debug, Serialize)]
pub struct CommitDto {
    pub sha: String,
    pub short_sha: String,
    pub message: Option<String>,
    pub author: Option<String>,
}

impl From<&Build> for BuildDto {
    fn from(b: &Build) -> Self {
        Self {
            id: b.id.to_string(),
            service_id: b.service_id.to_string(),
            status: b.status.as_str(),
            trigger: b.trigger.as_str(),
            commit: CommitDto {
                sha: b.commit.sha.to_string(),
                short_sha: b.commit.sha.short().to_owned(),
                message: b.commit.message.clone(),
                author: b.commit.author.clone(),
            },
            branch: b.branch.to_string(),
            deploy: b.deploy,
            image: b.image.as_ref().map(ToString::to_string),
            image_id: b.image_id.as_ref().map(ToString::to_string),
            release_id: b.release_id.map(|id| id.to_string()),
            rollout_id: b.rollout_id.map(|id| id.to_string()),
            error: b.error.clone(),
            created_at: b.created_at.as_millis(),
            started_at: b.started_at.map(Timestamp::as_millis),
            finished_at: b.finished_at.map(Timestamp::as_millis),
        }
    }
}

/// A connected GitHub App (never its key or secrets).
#[derive(Debug, Serialize)]
pub struct GithubAppDto {
    pub id: String,
    pub app_id: u64,
    pub slug: String,
    pub name: String,
    pub owner: String,
    pub html_url: String,
    pub created_at: i64,
    pub installations: Vec<InstallationDto>,
}

/// An installation of a GitHub App.
#[derive(Debug, Serialize)]
pub struct InstallationDto {
    pub id: u64,
    pub account: String,
    pub account_type: String,
    pub repository_selection: String,
    pub suspended: bool,
    pub updated_at: i64,
}

impl From<&GithubInstallation> for InstallationDto {
    fn from(i: &GithubInstallation) -> Self {
        Self {
            id: i.id,
            account: i.account.clone(),
            account_type: i.account_type.clone(),
            repository_selection: i.repository_selection.clone(),
            suspended: i.suspended,
            updated_at: i.updated_at.as_millis(),
        }
    }
}

impl From<&AppView> for GithubAppDto {
    fn from(v: &AppView) -> Self {
        Self {
            id: v.app.id.to_string(),
            app_id: v.app.app_id,
            slug: v.app.slug.clone(),
            name: v.app.name.clone(),
            owner: v.app.owner.clone(),
            html_url: v.app.html_url.clone(),
            created_at: v.app.created_at.as_millis(),
            installations: v.installations.iter().map(Into::into).collect(),
        }
    }
}

/// A repository an installation can read.
#[derive(Debug, Serialize)]
pub struct RepositoryDto {
    pub id: u64,
    pub full_name: String,
    pub default_branch: String,
    pub private: bool,
}

impl From<&RepositoryInfo> for RepositoryDto {
    fn from(r: &RepositoryInfo) -> Self {
        Self {
            id: r.id,
            full_name: r.full_name.to_string(),
            default_branch: r.default_branch.clone(),
            private: r.private,
        }
    }
}

/// How a client connects to a service, without the password.
#[derive(Debug, Serialize)]
pub struct ConnectionDto {
    pub scheme: String,
    /// The host name inside the project network (the service name).
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub database: Option<String>,
    pub params: Option<String>,
    /// The URL with `<password>` in place of the password.
    pub url: String,
    /// The service secret holding the password.
    pub password_secret: Option<String>,
    /// The project secret holding the full URL.
    pub url_secret: Option<String>,
}

impl ConnectionDto {
    fn new(service: &Service) -> Option<Self> {
        let c = service.connection.as_ref()?;
        Some(Self {
            scheme: c.scheme.clone(),
            host: service.name.to_string(),
            port: c.port.get(),
            username: c.username.clone(),
            database: c.database.clone(),
            params: c.params.clone(),
            url: c.display_url(&service.name),
            password_secret: c.password_secret.as_ref().map(ToString::to_string),
            url_secret: c.url_secret.as_ref().map(ToString::to_string),
        })
    }
}

/// A service volume, in the shape of the service body's `volumes`.
#[derive(Debug, Serialize)]
pub struct VolumeDto {
    /// A volume name or, when it starts with `/`, a host path (bind mount).
    pub source: String,
    pub target: String,
    pub read_only: bool,
}

impl From<&Volume> for VolumeDto {
    fn from(v: &Volume) -> Self {
        Self {
            source: v.source.to_string(),
            target: v.target.to_string(),
            read_only: v.read_only,
        }
    }
}

/// One node's view of a service.
#[derive(Debug, Serialize)]
pub struct InstanceDto {
    /// The node's name.
    pub node: String,
    /// `running`, `unmonitored`, `shed`, `offline` or `unknown`.
    pub state: &'static str,
    /// The health the node's monitor tracks; `null` unless `running`.
    pub health: Option<&'static str>,
}

impl From<&ServiceInstance> for InstanceDto {
    fn from(i: &ServiceInstance) -> Self {
        Self {
            node: i.node.as_str().to_owned(),
            state: i.state.as_str(),
            health: i.health.map(HealthState::as_str),
        }
    }
}

impl ServiceDto {
    /// Builds the DTO of a service and its domains.
    #[must_use]
    pub fn new(s: &Service, domains: &[ServiceDomain]) -> Self {
        Self {
            id: s.id.to_string(),
            project_id: s.project_id.to_string(),
            name: s.name.to_string(),
            image: s.image.to_string(),
            tier: s.tier.to_string(),
            port: match s.exposure {
                Exposure::Public { port } => Some(port.get()),
                Exposure::Internal => None,
            },
            env: s.env.iter().map(|(k, _)| k.to_string()).collect(),
            secrets: s.secrets.iter().map(|r| r.key.to_string()).collect(),
            probe: s.probe.as_ref().map(|p| ProbeDto {
                kind: match p.kind {
                    ProbeKind::Http { .. } => "http",
                    ProbeKind::Tcp => "tcp",
                },
                path: match &p.kind {
                    ProbeKind::Http { path } => Some(path.clone()),
                    ProbeKind::Tcp => None,
                },
                port: p.port.map(std::num::NonZeroU16::get),
                interval_ms: p.interval.as_millis(),
                timeout_ms: p.timeout.as_millis(),
                healthy_threshold: p.healthy_threshold.get(),
                unhealthy_threshold: p.unhealthy_threshold.get(),
            }),
            stop_grace_secs: s.stop_grace.as_secs(),
            migrate_cmd: s.migrate_cmd.clone(),
            command: s.command.clone(),
            desired_state: s.desired_state.as_str(),
            shed: s.shed,
            domains: domains
                .iter()
                .map(|d| d.route_match().to_string())
                .collect(),
            placement: s.placement.as_ref().map(ToString::to_string),
            volumes: s.volumes.iter().map(VolumeDto::from).collect(),
            deploy_strategy: s.deploy_strategy.as_str(),
            created_at: s.created_at.as_millis(),
            updated_at: s.updated_at.as_millis(),
            connection: ConnectionDto::new(s),
            instances: None,
            source: SourceDto::Image,
            last_build: None,
        }
    }

    /// Adds the service's Git source and last build, if it builds from
    /// GitHub.
    #[must_use]
    pub fn with_source(mut self, source: Option<&(GitSource, Option<Build>)>) -> Self {
        if let Some((source, last)) = source {
            self.source = SourceDto::Github(source.into());
            self.last_build = last.as_ref().map(BuildDto::from);
        }
        self
    }
}

/// A secret, masked.
#[derive(Debug, Serialize)]
pub struct SecretDto {
    pub key: String,
    /// `project` or `service`.
    pub scope: &'static str,
    /// Always [`MASK`].
    pub value: &'static str,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<&Secret> for SecretDto {
    fn from(s: &Secret) -> Self {
        Self {
            key: s.key.to_string(),
            scope: match s.scope {
                SecretScope::Project(_) => "project",
                SecretScope::Service(_) => "service",
            },
            value: MASK,
            created_at: s.created_at.as_millis(),
            updated_at: s.updated_at.as_millis(),
        }
    }
}

/// A registry credential. The password is write-only: never returned.
#[derive(Debug, Serialize)]
pub struct RegistryDto {
    /// The normalized registry host.
    pub host: String,
    pub username: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<&RegistryCredential> for RegistryDto {
    fn from(c: &RegistryCredential) -> Self {
        Self {
            host: c.host.to_string(),
            username: c.username.clone(),
            created_at: c.created_at.as_millis(),
            updated_at: c.updated_at.as_millis(),
        }
    }
}

/// A deployment.
#[derive(Debug, Serialize)]
pub struct DeploymentDto {
    pub id: String,
    pub service_id: String,
    pub release_id: String,
    /// The node it runs on (`null` for deployments recorded before the fleet).
    pub node_id: Option<String>,
    /// The rollout it belongs to (`null` on agents' own copies only).
    pub rollout_id: Option<String>,
    pub status: &'static str,
    pub trigger: &'static str,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub error: Option<String>,
    /// The name of its node (absent when it has none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The image being deployed, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The service deployed, in listings across services.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<ServiceRefDto>,
}

/// A service named by its project: `{"id", "project", "name"}`.
#[derive(Debug, Serialize)]
pub struct ServiceRefDto {
    pub id: String,
    pub project: String,
    pub name: String,
}

impl From<&ServiceRef> for ServiceRefDto {
    fn from(s: &ServiceRef) -> Self {
        Self {
            id: s.id.to_string(),
            project: s.project.to_string(),
            name: s.name.to_string(),
        }
    }
}

impl From<&Deployment> for DeploymentDto {
    fn from(d: &Deployment) -> Self {
        Self {
            id: d.id.to_string(),
            service_id: d.service_id.to_string(),
            release_id: d.release_id.to_string(),
            node_id: d.node_id.map(|id| id.to_string()),
            rollout_id: d.rollout_id.map(|id| id.to_string()),
            status: d.status.as_str(),
            trigger: d.trigger.as_str(),
            started_at: d.started_at.as_millis(),
            finished_at: d.finished_at.map(Timestamp::as_millis),
            error: d.error.clone(),
            node: None,
            image: None,
            service: None,
        }
    }
}

impl DeploymentDto {
    /// A deployment with the name of its node, when `names` knows it.
    #[must_use]
    pub fn named(d: &Deployment, names: &HashMap<NodeId, NodeName>) -> Self {
        Self {
            node: d
                .node_id
                .and_then(|id| names.get(&id))
                .map(ToString::to_string),
            ..Self::from(d)
        }
    }
}

/// A rollout: one deploy or rollback of a release to the nodes of a service.
#[derive(Debug, Serialize)]
pub struct RolloutDto {
    pub id: String,
    /// `running`, `succeeded`, `partial` or `failed`.
    pub status: &'static str,
    pub service: ServiceRefDto,
    pub release_id: String,
    /// The image deployed (pinned to its digest when known).
    pub image: String,
    pub trigger: &'static str,
    /// When the first deployment was queued.
    pub started_at: i64,
    /// When the last deployment finished, once every one has.
    pub finished_at: Option<i64>,
    /// One deployment per node, by node name.
    pub deployments: Vec<DeploymentDto>,
}

impl RolloutDto {
    #[must_use]
    pub fn new(rollout: &Rollout, release: &Release, service: &ServiceRef) -> Self {
        let status = rollout.status();
        let all = || rollout.deployments.iter().map(|d| &d.deployment);
        Self {
            id: rollout.id.to_string(),
            status: status.as_str(),
            service: service.into(),
            release_id: release.id.to_string(),
            image: release.pinned_image().to_string(),
            trigger: rollout.first().map_or("manual", |d| d.trigger.as_str()),
            started_at: all().map(|d| d.started_at.as_millis()).min().unwrap_or(0),
            finished_at: if status.is_finished() {
                all()
                    .filter_map(|d| d.finished_at.map(Timestamp::as_millis))
                    .max()
            } else {
                None
            },
            deployments: rollout
                .deployments
                .iter()
                .map(|d| DeploymentDto {
                    node: d.node.as_ref().map(ToString::to_string),
                    ..DeploymentDto::from(&d.deployment)
                })
                .collect(),
        }
    }
}

/// A deployment progress event.
#[derive(Debug, Serialize)]
pub struct EventDto {
    pub status: &'static str,
    pub message: String,
    /// The redacted tail of a failed container's output; `null` otherwise.
    pub output: Option<String>,
    pub at: i64,
}

impl From<&DeploymentEvent> for EventDto {
    fn from(e: &DeploymentEvent) -> Self {
        Self {
            status: e.status.as_str(),
            message: e.message.clone(),
            output: e.output.clone(),
            at: e.at.as_millis(),
        }
    }
}

/// A release.
#[derive(Debug, Serialize)]
pub struct ReleaseDto {
    pub id: String,
    pub image: String,
    pub digest: Option<String>,
    pub created_at: i64,
    pub deployed_at: Option<i64>,
}

impl From<&Release> for ReleaseDto {
    fn from(r: &Release) -> Self {
        Self {
            id: r.id.to_string(),
            image: r.image.to_string(),
            digest: r.digest.as_ref().map(ToString::to_string),
            created_at: r.created_at.as_millis(),
            deployed_at: r.deployed_at.map(zefir_domain::Timestamp::as_millis),
        }
    }
}

/// An API token's metadata (never its value).
#[derive(Debug, Serialize)]
pub struct TokenDto {
    pub id: String,
    pub name: String,
    pub scopes: Vec<&'static str>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
    /// Who created it; `null` for `zefir-control token create`.
    pub user_id: Option<String>,
}

impl From<&ApiToken> for TokenDto {
    fn from(t: &ApiToken) -> Self {
        Self {
            id: t.id.to_string(),
            name: t.name.clone(),
            scopes: t.scopes.iter().map(|s| s.as_str()).collect(),
            created_at: t.created_at.as_millis(),
            expires_at: t.expires_at.map(zefir_domain::Timestamp::as_millis),
            last_used_at: t.last_used_at.map(zefir_domain::Timestamp::as_millis),
            user_id: t.user_id.map(|id| id.to_string()),
        }
    }
}

/// A node enrollment token's metadata (never its value nor its hash).
#[derive(Debug, Serialize)]
pub struct EnrollTokenDto {
    pub id: String,
    /// The enrolled node's name; `null` lets the agent choose it.
    pub node_name: Option<String>,
    /// The enrolled node's tags; empty lets the agent choose them.
    pub tags: Vec<String>,
    /// Who created it; `null` for `zefir-control node token create`.
    pub created_by: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub used_at: Option<i64>,
    /// The node it enrolled, if it was redeemed.
    pub node_id: Option<String>,
}

impl From<&EnrollToken> for EnrollTokenDto {
    fn from(t: &EnrollToken) -> Self {
        Self {
            id: t.id.to_string(),
            node_name: t.node_name.as_ref().map(|n| n.as_str().to_owned()),
            tags: t.tags.iter().map(|t| t.as_str().to_owned()).collect(),
            created_by: t.created_by.map(|id| id.to_string()),
            created_at: t.created_at.as_millis(),
            expires_at: t.expires_at.as_millis(),
            used_at: t.used_at.map(zefir_domain::Timestamp::as_millis),
            node_id: t.node_id.map(|id| id.to_string()),
        }
    }
}

/// A node of the fleet, as stored (registration, status and certificate).
#[derive(Debug, Serialize)]
pub struct NodeDto {
    pub id: String,
    pub name: String,
    pub tags: Vec<String>,
    pub status: &'static str,
    pub local: bool,
    pub agent_version: Option<String>,
    pub last_seen_at: Option<i64>,
    /// SHA-256 fingerprint of its current certificate.
    pub cert_fingerprint: Option<String>,
    pub cert_not_after: Option<i64>,
    pub created_at: i64,
}

impl From<&NodeRecord> for NodeDto {
    fn from(r: &NodeRecord) -> Self {
        Self {
            id: r.node.id.to_string(),
            name: r.node.name.as_str().to_owned(),
            tags: r
                .node
                .tags
                .iter()
                .map(NodeTag::as_str)
                .map(str::to_owned)
                .collect(),
            status: r.status.as_str(),
            local: r.local,
            agent_version: r.agent_version.clone(),
            last_seen_at: r.last_seen_at.map(zefir_domain::Timestamp::as_millis),
            cert_fingerprint: r.certificate.as_ref().map(|c| c.fingerprint.clone()),
            cert_not_after: r.certificate.as_ref().map(|c| c.not_after.as_millis()),
            created_at: r.node.created_at.as_millis(),
        }
    }
}

/// A node as `GET /nodes` lists it: its record plus what the Control Plane
/// sees now.
#[derive(Debug, Serialize)]
pub struct NodeInfoDto {
    #[serde(flatten)]
    pub node: NodeDto,
    /// The Control Plane reaches the node now (embedded agent, or a remote
    /// node holding a session).
    pub connected: bool,
    /// The monitoring hub's view of its heartbeats; `null` without monitoring
    /// or before the first one.
    pub heartbeat: Option<HeartbeatDto>,
}

/// Heartbeat liveness of a node.
#[derive(Debug, Serialize)]
pub struct HeartbeatDto {
    /// `online` or `lost`.
    pub status: &'static str,
    pub last_seen: i64,
}

impl From<&NodeInfo> for NodeInfoDto {
    fn from(i: &NodeInfo) -> Self {
        Self {
            node: (&i.record).into(),
            connected: i.connected,
            heartbeat: i.heartbeat.map(|l| HeartbeatDto {
                status: if l.lost { "lost" } else { "online" },
                last_seen: l.last_seen.as_millis(),
            }),
        }
    }
}

/// `GET /nodes/{node}`: [`NodeInfoDto`] plus the services placed on it.
#[derive(Debug, Serialize)]
pub struct NodeDetailDto {
    #[serde(flatten)]
    pub node: NodeInfoDto,
    pub services: Vec<ServiceRefDto>,
}

impl From<&NodeDetail> for NodeDetailDto {
    fn from(d: &NodeDetail) -> Self {
        Self {
            node: (&d.info).into(),
            services: d.services.iter().map(Into::into).collect(),
        }
    }
}

/// A dashboard user (never its password hash).
#[derive(Debug, Serialize)]
pub struct UserDto {
    pub id: String,
    pub username: String,
    pub role: &'static str,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<&User> for UserDto {
    fn from(u: &User) -> Self {
        Self {
            id: u.id.to_string(),
            username: u.username.to_string(),
            role: u.role.as_str(),
            created_at: u.created_at.as_millis(),
            updated_at: u.updated_at.as_millis(),
        }
    }
}

/// An audit log entry.
#[derive(Debug, Serialize)]
pub struct AuditDto {
    pub id: i64,
    pub at: i64,
    pub actor: ActorDto,
    pub action: String,
    pub target: String,
    pub ip: Option<String>,
    pub status: Option<u16>,
    pub details: serde_json::Value,
}

/// Who performed an audited action.
#[derive(Debug, Serialize)]
pub struct ActorDto {
    pub kind: &'static str,
    pub id: Option<String>,
    pub name: Option<String>,
}

impl From<&AuditEntry> for AuditDto {
    fn from(e: &AuditEntry) -> Self {
        Self {
            id: e.id,
            at: e.at.as_millis(),
            actor: ActorDto {
                kind: e.actor.kind.as_str(),
                id: e.actor.id.clone(),
                name: e.actor.name.clone(),
            },
            action: e.action.clone(),
            target: e.target.clone(),
            ip: e.ip.clone(),
            status: e.status,
            details: serde_json::from_str(&e.details)
                .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new())),
        }
    }
}

/// The response of `POST /templates/{id}/instantiate`: the only response
/// that carries the generated secrets in plaintext.
#[derive(Debug, Serialize)]
pub struct InstantiationDto {
    pub project: ProjectDto,
    pub services: Vec<ServiceDto>,
    /// Generated values, shown once.
    pub secrets: Vec<GeneratedSecretDto>,
    /// Service names by dependency level, in deployment order.
    pub deploy_order: Vec<Vec<String>>,
}

/// A generated secret, in plaintext (instantiation response only).
#[derive(Serialize)]
pub struct GeneratedSecretDto {
    pub name: String,
    pub value: String,
    /// `<service>/<VARIABLE>` holding it.
    pub used_by: Vec<String>,
}

impl std::fmt::Debug for GeneratedSecretDto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedSecretDto")
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl From<&crate::app::Instantiation> for InstantiationDto {
    fn from(i: &crate::app::Instantiation) -> Self {
        Self {
            project: ProjectDto::from(&i.project),
            services: i
                .services
                .iter()
                .map(|(s, domains)| ServiceDto::new(s, domains))
                .collect(),
            secrets: i
                .secrets
                .iter()
                .map(|s| GeneratedSecretDto {
                    name: s.name.clone(),
                    value: s.value.as_str().to_owned(),
                    used_by: s.used_by.clone(),
                })
                .collect(),
            deploy_order: i.deploy_order.clone(),
        }
    }
}

/// A catalog template (`GET /templates`).
#[derive(Debug, Serialize)]
pub struct TemplateDto {
    pub id: String,
    pub name: String,
    pub category: &'static str,
    pub description: crate::templates::Localized,
    pub notes: Option<crate::templates::Localized>,
    pub website: String,
    pub docs: String,
    /// Where the dashboard loads the template's logo (an SVG).
    pub logo_url: String,
    pub tags: Vec<String>,
    /// Whether instantiating asks for a domain (the template has a public
    /// service).
    pub needs_domain: bool,
    pub inputs: Vec<TemplateInputDto>,
    /// Names of the secrets generated at instantiation.
    pub secrets: Vec<String>,
    pub services: Vec<TemplateServiceDto>,
}

/// A value a template asks for.
#[derive(Debug, Serialize)]
pub struct TemplateInputDto {
    pub key: String,
    /// `text` or `email`.
    pub kind: &'static str,
    pub label: crate::templates::Localized,
    pub required: bool,
    pub default: Option<String>,
}

/// A service of a template.
#[derive(Debug, Serialize)]
pub struct TemplateServiceDto {
    pub name: String,
    pub image: String,
    pub port: u16,
    pub public: bool,
    pub depends_on: Vec<String>,
    /// Whether clients get connection details (databases).
    pub connection: Option<String>,
}

impl From<&crate::templates::Template> for TemplateDto {
    fn from(t: &crate::templates::Template) -> Self {
        Self {
            id: t.id.clone(),
            name: t.name.clone(),
            category: t.category.as_str(),
            description: t.description.clone(),
            notes: t.notes.clone(),
            website: t.website.clone(),
            docs: t.docs.clone(),
            logo_url: format!("/api/v1/templates/{}/logo", t.id),
            tags: t.tags.clone(),
            needs_domain: t.public_service().is_some(),
            inputs: t
                .inputs
                .iter()
                .map(|i| TemplateInputDto {
                    key: i.key.clone(),
                    kind: match i.kind {
                        crate::templates::InputKind::Text => "text",
                        crate::templates::InputKind::Email => "email",
                    },
                    label: i.label.clone(),
                    required: i.default.is_none(),
                    default: i.default.clone(),
                })
                .collect(),
            secrets: t.secrets.keys().cloned().collect(),
            services: t
                .services
                .iter()
                .map(|s| TemplateServiceDto {
                    name: s.name.clone(),
                    image: s.image.clone(),
                    port: s.port,
                    public: s.public,
                    depends_on: s.depends_on.clone(),
                    connection: s.connection.as_ref().map(|c| c.scheme.clone()),
                })
                .collect(),
        }
    }
}
