//! Service definitions and desired state.

use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

use zefir_domain::{
    DeployStrategy, DesiredSecret, DesiredService, DesiredSnapshot, DesiredSpec, DesiredState,
    EnvKey, EnvVars, Exposure, ProbeKind, ProbeSpec, Project, SecretRef, SecretScope, SecretValue,
    Service, ServiceDomain, Tier, Volume, VolumeSource,
};
use zefir_proto::v1 as pb;

use super::{FromProto, IntoProto, WireError, at, decode_all, encode_all, enum_mapping, millis};
use super::{parse, required};

enum_mapping! {
    /// [`Tier`].
    decode_tier, encode_tier, pb::Tier => Tier {
        Critical <=> Tier::Critical,
        Normal <=> Tier::Normal,
        Expendable <=> Tier::Expendable,
    }
}

enum_mapping! {
    /// [`DesiredState`].
    decode_desired_state, encode_desired_state, pb::DesiredState => DesiredState {
        Running <=> DesiredState::Running,
        Stopped <=> DesiredState::Stopped,
    }
}

/// Decodes a [`DeployStrategy`]; unspecified (an older Control Plane) is
/// blue-green.
fn decode_deploy_strategy(value: i32) -> Result<DeployStrategy, WireError> {
    match pb::DeployStrategy::try_from(value) {
        Ok(pb::DeployStrategy::Unspecified | pb::DeployStrategy::BlueGreen) => {
            Ok(DeployStrategy::BlueGreen)
        }
        Ok(pb::DeployStrategy::StopFirst) => Ok(DeployStrategy::StopFirst),
        Err(_) => Err(WireError::UnknownEnum {
            field: "service.deploy_strategy",
            value,
        }),
    }
}

/// Encodes a [`DeployStrategy`].
fn encode_deploy_strategy(strategy: DeployStrategy) -> i32 {
    match strategy {
        DeployStrategy::BlueGreen => pb::DeployStrategy::BlueGreen as i32,
        DeployStrategy::StopFirst => pb::DeployStrategy::StopFirst as i32,
    }
}

/// Everything an agent needs to run one service, with **plaintext** secrets: the
/// payload of the `Deploy`, `Recover` and lifecycle commands
/// (`zefir.agent.v1.ServiceDefinition`).
///
/// The Control Plane opens its sealed secrets to build one; the agent re-seals
/// them with the node key before it keeps them (see
/// [`crate::ServiceDefinition`], which only holds sealed secrets). `Debug` never
/// shows a secret value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainDefinition {
    /// The owning project.
    pub project: Project,
    /// The service.
    pub service: Service,
    /// Domains routed to the service (public services only). On the wire the ones
    /// with a path go after the others.
    pub domains: Vec<ServiceDomain>,
    /// The secrets the service references, from its project and itself.
    pub secrets: Vec<DesiredSecret>,
}

impl PlainDefinition {
    /// The definition as one service of a desired-state snapshot, at `revision`.
    #[must_use]
    pub fn into_desired(self, revision: i64) -> DesiredService {
        DesiredService {
            spec: DesiredSpec {
                project: self.project,
                service: self.service,
                domains: self.domains,
                revision,
            },
            secrets: self.secrets,
        }
    }
}

impl From<DesiredService> for PlainDefinition {
    /// Drops the revision.
    fn from(desired: DesiredService) -> Self {
        Self {
            project: desired.spec.project,
            service: desired.spec.service,
            domains: desired.spec.domains,
            secrets: desired.secrets,
        }
    }
}

impl FromProto<pb::ServiceDefinition> for PlainDefinition {
    fn from_proto(proto: pb::ServiceDefinition) -> Result<Self, WireError> {
        Ok(Self {
            project: Project::from_proto(required("definition.project", proto.project)?)?,
            service: Service::from_proto(required("definition.service", proto.service)?)?,
            domains: decode_domains(proto.domains, proto.path_domains)?,
            secrets: decode_all(proto.secrets)?,
        })
    }
}

impl IntoProto<pb::ServiceDefinition> for PlainDefinition {
    fn into_proto(self) -> pb::ServiceDefinition {
        let (domains, path_domains) = encode_domains(self.domains);
        pb::ServiceDefinition {
            project: Some(self.project.into_proto()),
            service: Some(self.service.into_proto()),
            domains,
            path_domains,
            secrets: encode_all(self.secrets),
        }
    }
}

impl FromProto<pb::Project> for Project {
    fn from_proto(proto: pb::Project) -> Result<Self, WireError> {
        Ok(Self {
            id: parse("project.id", &proto.id)?,
            name: parse("project.name", &proto.name)?,
            // The display name is Control Plane metadata: it is not on the wire.
            display_name: None,
            internal_network: proto.internal_network,
            created_at: at(proto.created_at),
        })
    }
}

impl IntoProto<pb::Project> for Project {
    fn into_proto(self) -> pb::Project {
        pb::Project {
            id: self.id.to_string(),
            name: self.name.to_string(),
            internal_network: self.internal_network,
            created_at: self.created_at.as_millis(),
        }
    }
}

impl FromProto<pb::Service> for Service {
    fn from_proto(proto: pb::Service) -> Result<Self, WireError> {
        let env = proto
            .env
            .into_iter()
            .map(|(key, value)| Ok((parse::<EnvKey>("service.env", &key)?, value)))
            .collect::<Result<EnvVars, WireError>>()?;
        let secrets = proto
            .secret_keys
            .iter()
            .map(|key| {
                Ok(SecretRef {
                    key: parse("service.secret_keys", key)?,
                })
            })
            .collect::<Result<_, WireError>>()?;
        Ok(Self {
            id: parse("service.id", &proto.id)?,
            project_id: parse("service.project_id", &proto.project_id)?,
            name: parse("service.name", &proto.name)?,
            image: parse("service.image", &proto.image)?,
            tier: decode_tier("service.tier", proto.tier)?,
            exposure: Exposure::from_proto(required("service.exposure", proto.exposure)?)?,
            env,
            secrets,
            volumes: decode_all(proto.volumes)?,
            deploy_strategy: decode_deploy_strategy(proto.deploy_strategy)?,
            probe: proto.probe.map(ProbeSpec::from_proto).transpose()?,
            migrate_cmd: proto.migrate_cmd.map(|argv| argv.args),
            command: proto.command.map(|argv| argv.args),
            stop_grace: Duration::from_millis(proto.stop_grace_ms),
            desired_state: decode_desired_state("service.desired_state", proto.desired_state)?,
            shed: proto.shed,
            // Control Plane intent: agents run what they are sent.
            placement: None,
            connection: None,
            created_at: at(proto.created_at),
            updated_at: at(proto.updated_at),
        })
    }
}

impl IntoProto<pb::Service> for Service {
    fn into_proto(self) -> pb::Service {
        pb::Service {
            id: self.id.to_string(),
            project_id: self.project_id.to_string(),
            name: self.name.to_string(),
            image: self.image.to_string(),
            tier: encode_tier(self.tier),
            exposure: Some(self.exposure.into_proto()),
            env: self
                .env
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_owned()))
                .collect(),
            secret_keys: self.secrets.iter().map(|r| r.key.to_string()).collect(),
            probe: self.probe.map(IntoProto::into_proto),
            migrate_cmd: self.migrate_cmd.map(|args| pb::service::Argv { args }),
            command: self.command.map(|args| pb::service::Argv { args }),
            stop_grace_ms: millis(self.stop_grace),
            desired_state: encode_desired_state(self.desired_state),
            shed: self.shed,
            created_at: self.created_at.as_millis(),
            updated_at: self.updated_at.as_millis(),
            volumes: encode_all(self.volumes),
            deploy_strategy: encode_deploy_strategy(self.deploy_strategy),
        }
    }
}

impl FromProto<pb::Volume> for Volume {
    fn from_proto(proto: pb::Volume) -> Result<Self, WireError> {
        let source = match required("volume.source", proto.source)? {
            pb::volume::Source::Name(name) => VolumeSource::Named(parse("volume.name", &name)?),
            pb::volume::Source::HostPath(path) => {
                VolumeSource::Bind(parse("volume.host_path", &path)?)
            }
        };
        Ok(Self {
            source,
            target: parse("volume.target", &proto.target)?,
            read_only: proto.read_only,
        })
    }
}

impl IntoProto<pb::Volume> for Volume {
    fn into_proto(self) -> pb::Volume {
        pb::Volume {
            source: Some(match self.source {
                VolumeSource::Named(name) => pb::volume::Source::Name(name.to_string()),
                VolumeSource::Bind(path) => pb::volume::Source::HostPath(path.to_string()),
            }),
            target: self.target.to_string(),
            read_only: self.read_only,
        }
    }
}

/// A TCP/HTTP port: 1 to 65535.
fn port(field: &'static str, value: u32) -> Result<NonZeroU16, WireError> {
    u16::try_from(value)
        .ok()
        .and_then(NonZeroU16::new)
        .ok_or(WireError::OutOfRange {
            field,
            value: u64::from(value),
            expected: "1-65535",
        })
}

/// A count of at least one.
fn at_least_one(field: &'static str, value: u32) -> Result<NonZeroU32, WireError> {
    NonZeroU32::new(value).ok_or(WireError::OutOfRange {
        field,
        value: 0,
        expected: ">= 1",
    })
}

impl FromProto<pb::Exposure> for Exposure {
    fn from_proto(proto: pb::Exposure) -> Result<Self, WireError> {
        match required("exposure.kind", proto.kind)? {
            pb::exposure::Kind::Internal(pb::Empty {}) => Ok(Self::Internal),
            pb::exposure::Kind::PublicPort(value) => Ok(Self::Public {
                port: port("exposure.public_port", value)?,
            }),
        }
    }
}

impl IntoProto<pb::Exposure> for Exposure {
    fn into_proto(self) -> pb::Exposure {
        let kind = match self {
            Self::Internal => pb::exposure::Kind::Internal(pb::Empty {}),
            Self::Public { port } => pb::exposure::Kind::PublicPort(u32::from(port.get())),
        };
        pb::Exposure { kind: Some(kind) }
    }
}

impl FromProto<pb::ProbeSpec> for ProbeSpec {
    fn from_proto(proto: pb::ProbeSpec) -> Result<Self, WireError> {
        let kind = match required("probe.kind", proto.kind)? {
            pb::probe_spec::Kind::HttpPath(path) => ProbeKind::Http { path },
            pb::probe_spec::Kind::Tcp(pb::Empty {}) => ProbeKind::Tcp,
        };
        Ok(Self {
            kind,
            port: proto.port.map(|p| port("probe.port", p)).transpose()?,
            interval: Duration::from_millis(proto.interval_ms),
            timeout: Duration::from_millis(proto.timeout_ms),
            healthy_threshold: at_least_one("probe.healthy_threshold", proto.healthy_threshold)?,
            unhealthy_threshold: at_least_one(
                "probe.unhealthy_threshold",
                proto.unhealthy_threshold,
            )?,
        })
    }
}

impl IntoProto<pb::ProbeSpec> for ProbeSpec {
    fn into_proto(self) -> pb::ProbeSpec {
        let kind = match self.kind {
            ProbeKind::Http { path } => pb::probe_spec::Kind::HttpPath(path),
            ProbeKind::Tcp => pb::probe_spec::Kind::Tcp(pb::Empty {}),
        };
        pb::ProbeSpec {
            kind: Some(kind),
            port: self.port.map(|p| u32::from(p.get())),
            interval_ms: millis(self.interval),
            timeout_ms: millis(self.timeout),
            healthy_threshold: self.healthy_threshold.get(),
            unhealthy_threshold: self.unhealthy_threshold.get(),
        }
    }
}

/// Joins the domains of a definition: whole hosts, then the ones with a path.
fn decode_domains(
    hosts: Vec<pb::ServiceDomain>,
    paths: Vec<pb::ServicePathDomain>,
) -> Result<Vec<ServiceDomain>, WireError> {
    let hosts = hosts.into_iter().map(|proto| {
        Ok(ServiceDomain {
            id: parse("domain.id", &proto.id)?,
            service_id: parse("domain.service_id", &proto.service_id)?,
            hostname: parse("domain.hostname", &proto.hostname)?,
            path: None,
            created_at: at(proto.created_at),
        })
    });
    let paths = paths.into_iter().map(|proto| {
        Ok(ServiceDomain {
            id: parse("path_domain.id", &proto.id)?,
            service_id: parse("path_domain.service_id", &proto.service_id)?,
            hostname: parse("path_domain.hostname", &proto.hostname)?,
            path: Some(parse("path_domain.path", &proto.path)?),
            created_at: at(proto.created_at),
        })
    });
    hosts.chain(paths).collect()
}

/// Splits the domains of a definition. There is deliberately no conversion of a
/// single [`ServiceDomain`] to `pb::ServiceDomain`: it would drop the path, and
/// the node would route the whole host.
fn encode_domains(
    domains: Vec<ServiceDomain>,
) -> (Vec<pb::ServiceDomain>, Vec<pb::ServicePathDomain>) {
    let (mut hosts, mut paths) = (Vec::new(), Vec::new());
    for domain in domains {
        let id = domain.id.to_string();
        let service_id = domain.service_id.to_string();
        let hostname = domain.hostname.to_string();
        let created_at = domain.created_at.as_millis();
        match domain.path {
            None => hosts.push(pb::ServiceDomain {
                id,
                service_id,
                hostname,
                created_at,
            }),
            Some(path) => paths.push(pb::ServicePathDomain {
                id,
                service_id,
                hostname,
                path: path.to_string(),
                created_at,
            }),
        }
    }
    (hosts, paths)
}

impl FromProto<pb::Secret> for DesiredSecret {
    fn from_proto(proto: pb::Secret) -> Result<Self, WireError> {
        // Wrap the plaintext first, so it is zeroed on every error path below.
        let value = SecretValue::new(proto.value);
        let scope = match required("secret.scope", proto.scope)? {
            pb::secret::Scope::ProjectId(id) => {
                SecretScope::Project(parse("secret.project_id", &id)?)
            }
            pb::secret::Scope::ServiceId(id) => {
                SecretScope::Service(parse("secret.service_id", &id)?)
            }
        };
        Ok(Self {
            scope,
            key: parse("secret.key", &proto.key)?,
            value,
        })
    }
}

impl IntoProto<pb::Secret> for DesiredSecret {
    fn into_proto(self) -> pb::Secret {
        let scope = match self.scope {
            SecretScope::Project(id) => pb::secret::Scope::ProjectId(id.to_string()),
            SecretScope::Service(id) => pb::secret::Scope::ServiceId(id.to_string()),
        };
        pb::Secret {
            scope: Some(scope),
            key: self.key.to_string(),
            value: self.value.expose().to_vec(),
        }
    }
}

impl FromProto<pb::DesiredService> for DesiredService {
    fn from_proto(proto: pb::DesiredService) -> Result<Self, WireError> {
        let definition =
            PlainDefinition::from_proto(required("desired.definition", proto.definition)?)?;
        Ok(definition.into_desired(proto.revision))
    }
}

impl IntoProto<pb::DesiredService> for DesiredService {
    fn into_proto(self) -> pb::DesiredService {
        let revision = self.spec.revision;
        pb::DesiredService {
            definition: Some(PlainDefinition::from(self).into_proto()),
            revision,
        }
    }
}

impl FromProto<pb::DesiredSnapshot> for DesiredSnapshot {
    fn from_proto(proto: pb::DesiredSnapshot) -> Result<Self, WireError> {
        Ok(Self {
            services: decode_all(proto.services)?,
            complete: proto.complete,
        })
    }
}

impl IntoProto<pb::DesiredSnapshot> for DesiredSnapshot {
    fn into_proto(self) -> pb::DesiredSnapshot {
        pb::DesiredSnapshot {
            services: encode_all(self.services),
            complete: self.complete,
        }
    }
}
