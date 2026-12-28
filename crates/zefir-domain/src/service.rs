//! Services: long-running containers managed by Zefir, and the domains routed to them.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU16;
use std::str::FromStr;
use std::time::Duration;

use crate::{
    DomainId, EnvKey, Hostname, ImageRef, Placement, ProbeSpec, ProjectId, RouteMatch, RoutePath,
    SecretRef, ServiceConnection, ServiceId, ServiceName, Timestamp, ValidationError, Volume,
};

/// Priority of a service when the node runs out of resources (Priority Shedding, M4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Tier {
    /// Tier 1: never stopped by shedding.
    Critical,
    /// Tier 2: stopped only under severe, sustained pressure.
    #[default]
    Normal,
    /// Tier 3: the first to be stopped.
    Expendable,
}

impl Tier {
    /// Every tier, from most to least important.
    pub const ALL: [Self; 3] = [Self::Critical, Self::Normal, Self::Expendable];

    /// Stable string form, used for persistence.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::Normal => "normal",
            Self::Expendable => "expendable",
        }
    }

    /// Returns `true` if shedding may ever stop services of this tier.
    #[must_use]
    pub const fn is_sheddable(self) -> bool {
        !matches!(self, Self::Critical)
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Tier {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|tier| tier.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new("tier", s, "expected critical, normal or expendable")
            })
    }
}

/// Whether a service is reachable from the internet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Exposure {
    /// Only reachable by services of the same project (databases, workers, caches).
    /// Joins only the project network: never the edge network, never a host port.
    Internal,
    /// Routed through Caddy: joins the edge network and receives traffic for its
    /// domains on `port`.
    Public {
        /// The container port that serves HTTP.
        port: NonZeroU16,
    },
}

impl Exposure {
    /// Returns `true` for [`Exposure::Public`].
    #[must_use]
    pub const fn is_public(self) -> bool {
        matches!(self, Self::Public { .. })
    }

    /// Returns the public port, if any.
    #[must_use]
    pub const fn port(self) -> Option<NonZeroU16> {
        match self {
            Self::Internal => None,
            Self::Public { port } => Some(port),
        }
    }
}

/// Whether the operator wants the service running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DesiredState {
    /// The service should be running.
    #[default]
    Running,
    /// The service was stopped on purpose.
    Stopped,
}

impl DesiredState {
    /// Stable string form, used for persistence.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
        }
    }
}

impl FromStr for DesiredState {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "running" => Ok(Self::Running),
            "stopped" => Ok(Self::Stopped),
            _ => Err(ValidationError::new(
                "desired state",
                s,
                "expected running or stopped",
            )),
        }
    }
}

/// How a deployment hands over from the live container to the new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DeployStrategy {
    /// Start and probe the new container next to the live one, switch the
    /// route, then stop the old one: no downtime, but both run (and mount the
    /// same volumes) for a moment.
    #[default]
    BlueGreen,
    /// Stop the live container before starting the new one: exclusive state
    /// (a database's data directory) is never mounted read-write by two
    /// containers at once. The service is down until the new container is
    /// ready; a failed deployment starts the old container again.
    StopFirst,
}

impl DeployStrategy {
    /// Every strategy.
    pub const ALL: [Self; 2] = [Self::BlueGreen, Self::StopFirst];

    /// Stable string form, used for persistence and the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BlueGreen => "blue-green",
            Self::StopFirst => "stop-first",
        }
    }
}

impl fmt::Display for DeployStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DeployStrategy {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|strategy| strategy.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new("deploy strategy", s, "expected blue-green or stop-first")
            })
    }
}

/// Plain (non-secret) environment variables. `Debug` prints keys only, because
/// operators sometimes put sensitive values in plain variables anyway.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct EnvVars(BTreeMap<EnvKey, String>);

impl EnvVars {
    /// Creates an empty set of variables.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets a variable, replacing any previous value.
    pub fn insert(&mut self, key: EnvKey, value: impl Into<String>) {
        self.0.insert(key, value.into());
    }

    /// The value of a variable, if it is set.
    #[must_use]
    pub fn get(&self, key: &EnvKey) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    /// Iterates over the variables in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&EnvKey, &str)> {
        self.0.iter().map(|(k, v)| (k, v.as_str()))
    }

    /// Number of variables.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns `true` if there are no variables.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for EnvVars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

impl FromIterator<(EnvKey, String)> for EnvVars {
    fn from_iter<I: IntoIterator<Item = (EnvKey, String)>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

/// A long-running containerized workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Identifier.
    pub id: ServiceId,
    /// Owning project.
    pub project_id: ProjectId,
    /// Name, unique within the project.
    pub name: ServiceName,
    /// Image currently configured for the service.
    pub image: ImageRef,
    /// Shedding priority.
    pub tier: Tier,
    /// Internet exposure.
    pub exposure: Exposure,
    /// Plain environment variables.
    pub env: EnvVars,
    /// Secrets injected as environment variables at container start.
    pub secrets: Vec<SecretRef>,
    /// Storage mounted into the service's containers (see [`Volume`]), in order.
    /// Volumes are reused in place and never deleted by Zefir; a change takes
    /// effect at the next deployment.
    pub volumes: Vec<Volume>,
    /// How deployments hand over from the live container.
    pub deploy_strategy: DeployStrategy,
    /// Optional readiness / health probe.
    pub probe: Option<ProbeSpec>,
    /// Optional migration command, run to completion in an ephemeral container of
    /// the new image (same environment and networks) before the candidate starts.
    /// A non-zero exit aborts the deployment.
    pub migrate_cmd: Option<Vec<String>>,
    /// Optional command (argv) of the service's containers, replacing the
    /// image's `CMD` (the entrypoint is kept). Plain configuration: never put a
    /// secret in it; reference one through an environment variable instead
    /// (for example `["sh", "-c", "exec server --password \"$PASSWORD\""]`).
    pub command: Option<Vec<String>>,
    /// Time given to the process between `SIGTERM` and `SIGKILL` on stop.
    pub stop_grace: Duration,
    /// Whether the operator wants the service running.
    pub desired_state: DesiredState,
    /// Set by Priority Shedding (M4): the service is stopped to protect the node and
    /// its routes answer `503`. Reconcilers must not restart a shed service.
    pub shed: bool,
    /// The nodes the service runs on; `None` for the fleet's default node
    /// (see [`crate::resolve`]). Control Plane intent only: agents receive
    /// services without it.
    pub placement: Option<Placement>,
    /// How clients connect to the service (databases created from the
    /// catalog). Control Plane metadata only: agents receive services without
    /// it.
    pub connection: Option<ServiceConnection>,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last update time.
    pub updated_at: Timestamp,
}

impl Service {
    /// Default grace period between `SIGTERM` and `SIGKILL`.
    pub const DEFAULT_STOP_GRACE: Duration = Duration::from_secs(20);
    /// Maximum allowed grace period.
    pub const MAX_STOP_GRACE: Duration = Duration::from_secs(600);

    /// Creates an internal, normal-tier, running service with default settings.
    #[must_use]
    pub fn new(
        id: ServiceId,
        project_id: ProjectId,
        name: ServiceName,
        image: ImageRef,
        created_at: Timestamp,
    ) -> Self {
        Self {
            id,
            project_id,
            name,
            image,
            tier: Tier::default(),
            exposure: Exposure::Internal,
            env: EnvVars::new(),
            secrets: Vec::new(),
            volumes: Vec::new(),
            deploy_strategy: DeployStrategy::default(),
            probe: None,
            migrate_cmd: None,
            command: None,
            stop_grace: Self::DEFAULT_STOP_GRACE,
            desired_state: DesiredState::default(),
            shed: false,
            placement: None,
            connection: None,
            created_at,
            updated_at: created_at,
        }
    }

    /// Checks cross-field invariants.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] when:
    /// - the stop grace period exceeds [`Self::MAX_STOP_GRACE`];
    /// - the probe is invalid, or has no port while the service is internal;
    /// - a secret key is referenced twice, or collides with a plain variable;
    /// - the migration command is empty or has an empty program name;
    /// - a volume is a bind mount the standard [`crate::BindPolicy`] refuses, or
    ///   two volumes share a target path.
    pub fn validate(&self) -> Result<(), ValidationError> {
        let err = |reason: String| Err(ValidationError::new("service", self.name.as_str(), reason));
        if let Some(cmd) = &self.migrate_cmd
            && cmd.first().is_none_or(String::is_empty)
        {
            return err("the migration command must name a program".into());
        }
        if let Some(connection) = &self.connection {
            connection.validate()?;
        }
        if let Some(cmd) = &self.command
            && cmd.first().is_none_or(String::is_empty)
        {
            return err("the command must not be empty or start with an empty argument".into());
        }
        if self.stop_grace > Self::MAX_STOP_GRACE {
            return err(format!(
                "stop grace period must be at most {}s",
                Self::MAX_STOP_GRACE.as_secs()
            ));
        }
        if let Some(probe) = &self.probe {
            probe.validate()?;
            if probe.port.is_none() && !self.exposure.is_public() {
                return err("an internal service's probe must set an explicit port".into());
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        for secret in &self.secrets {
            if !seen.insert(&secret.key) {
                return err(format!("secret `{}` is referenced twice", secret.key));
            }
            if self.env.0.contains_key(&secret.key) {
                return err(format!(
                    "`{}` is both a plain variable and a secret",
                    secret.key
                ));
            }
        }
        let mut targets = std::collections::BTreeSet::new();
        for volume in &self.volumes {
            volume.validate()?;
            if !targets.insert(&volume.target) {
                return err(format!("two volumes are mounted at `{}`", volume.target));
            }
        }
        Ok(())
    }

    /// Checks that `domains` can be routed to this service.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if domains are attached to an internal service or
    /// to another service.
    pub fn validate_domains(&self, domains: &[ServiceDomain]) -> Result<(), ValidationError> {
        if !domains.is_empty() && !self.exposure.is_public() {
            return Err(ValidationError::new(
                "service",
                self.name.as_str(),
                "internal services cannot have domains",
            ));
        }
        if let Some(foreign) = domains.iter().find(|d| d.service_id != self.id) {
            return Err(ValidationError::new(
                "domain",
                foreign.route_match().to_string(),
                "belongs to another service",
            ));
        }
        Ok(())
    }
}

/// A hostname, or a path of it, routed to a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDomain {
    /// Identifier.
    pub id: DomainId,
    /// Target service; must be [`Exposure::Public`].
    pub service_id: ServiceId,
    /// The routed hostname, unique together with `path` across the Control
    /// Plane.
    pub hostname: Hostname,
    /// The path below the hostname; `None` routes the whole host.
    pub path: Option<RoutePath>,
    /// Creation time.
    pub created_at: Timestamp,
}

impl ServiceDomain {
    /// What the domain matches.
    #[must_use]
    pub fn route_match(&self) -> RouteMatch {
        RouteMatch {
            host: self.hostname.clone(),
            path: self.path.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> Service {
        Service::new(
            ServiceId::generate(),
            ProjectId::generate(),
            ServiceName::new("api").unwrap(),
            ImageRef::new("traefik/whoami").unwrap(),
            Timestamp::EPOCH,
        )
    }

    fn port(p: u16) -> NonZeroU16 {
        NonZeroU16::new(p).unwrap()
    }

    #[test]
    fn defaults_are_valid_and_internal() {
        let svc = service();
        assert!(svc.validate().is_ok());
        assert_eq!(svc.exposure, Exposure::Internal);
        assert_eq!(svc.tier, Tier::Normal);
        assert_eq!(svc.desired_state, DesiredState::Running);
    }

    #[test]
    fn tier_parsing_and_sheddability() {
        for tier in Tier::ALL {
            assert_eq!(tier.as_str().parse::<Tier>().unwrap(), tier);
        }
        assert!("t1".parse::<Tier>().is_err());
        assert!(!Tier::Critical.is_sheddable());
        assert!(Tier::Expendable.is_sheddable());
        assert!(Tier::Critical < Tier::Normal && Tier::Normal < Tier::Expendable);
    }

    #[test]
    fn rejects_excessive_stop_grace() {
        let mut svc = service();
        svc.stop_grace = Service::MAX_STOP_GRACE + Duration::from_secs(1);
        assert!(svc.validate().is_err());
    }

    #[test]
    fn internal_service_probe_needs_a_port() {
        let mut svc = service();
        svc.probe = Some(ProbeSpec::tcp());
        assert!(svc.validate().is_err());
        svc.probe = Some(ProbeSpec {
            port: Some(port(5432)),
            ..ProbeSpec::tcp()
        });
        assert!(svc.validate().is_ok());
        svc.probe = Some(ProbeSpec::tcp());
        svc.exposure = Exposure::Public { port: port(80) };
        assert!(svc.validate().is_ok());
    }

    #[test]
    fn migration_commands_must_name_a_program() {
        let mut svc = service();
        svc.migrate_cmd = Some(vec![]);
        assert!(svc.validate().is_err());
        svc.migrate_cmd = Some(vec![String::new(), "up".into()]);
        assert!(svc.validate().is_err());
        svc.migrate_cmd = Some(vec!["./migrate".into(), "up".into()]);
        assert!(svc.validate().is_ok());
    }

    #[test]
    fn commands_must_name_a_program() {
        let mut svc = service();
        svc.command = Some(vec![]);
        assert!(svc.validate().is_err());
        svc.command = Some(vec![String::new()]);
        assert!(svc.validate().is_err());
        svc.command = Some(vec!["serve".into(), "--verbose".into()]);
        assert!(svc.validate().is_ok());
    }

    #[test]
    fn rejects_duplicate_or_shadowing_secrets() {
        let key = EnvKey::new("DATABASE_URL").unwrap();
        let mut svc = service();
        svc.secrets = vec![
            SecretRef { key: key.clone() },
            SecretRef { key: key.clone() },
        ];
        assert!(svc.validate().is_err());

        svc.secrets = vec![SecretRef { key: key.clone() }];
        assert!(svc.validate().is_ok());
        svc.env.insert(key, "postgres://");
        assert!(svc.validate().is_err());
    }

    #[test]
    fn domains_require_public_exposure_and_ownership() {
        let mut svc = service();
        let domain = ServiceDomain {
            id: DomainId::generate(),
            service_id: svc.id,
            hostname: Hostname::new("api.example.com").unwrap(),
            path: None,
            created_at: Timestamp::EPOCH,
        };
        assert!(svc.validate_domains(std::slice::from_ref(&domain)).is_err());
        svc.exposure = Exposure::Public { port: port(80) };
        assert!(svc.validate_domains(std::slice::from_ref(&domain)).is_ok());
        assert!(svc.validate_domains(&[]).is_ok());

        let foreign = ServiceDomain {
            service_id: ServiceId::generate(),
            ..domain
        };
        assert!(svc.validate_domains(&[foreign]).is_err());
    }

    #[test]
    fn volumes_are_validated_and_need_distinct_targets() {
        use crate::{ContainerPath, Volume, VolumeSource};
        let volume = |source: &str, target: &str, read_only: bool| Volume {
            source: source.parse::<VolumeSource>().unwrap(),
            target: ContainerPath::new(target).unwrap(),
            read_only,
        };
        let mut svc = service();
        svc.volumes = vec![
            volume("pgdata", "/var/lib/postgresql/data", false),
            volume("/srv/acme/uploads", "/app/uploads", false),
            volume("/etc/localtime", "/etc/localtime", true),
        ];
        assert!(svc.validate().is_ok());

        svc.volumes.push(volume("other", "/app/uploads", false));
        assert!(svc.validate().is_err(), "duplicate target");

        svc.volumes.pop();
        svc.volumes
            .push(volume("/var/run/docker.sock", "/var/run/docker.sock", true));
        assert!(svc.validate().is_err(), "docker socket");

        svc.volumes.pop();
        svc.volumes.push(volume("/etc/ssl", "/etc/ssl", false));
        assert!(svc.validate().is_err(), "read-write system directory");
    }

    #[test]
    fn deploy_strategies_round_trip() {
        assert_eq!(service().deploy_strategy, DeployStrategy::BlueGreen);
        for strategy in DeployStrategy::ALL {
            assert_eq!(strategy.as_str().parse::<DeployStrategy>(), Ok(strategy));
            assert_eq!(strategy.to_string(), strategy.as_str());
        }
        assert!("recreate".parse::<DeployStrategy>().is_err());
    }

    #[test]
    fn env_debug_hides_values() {
        let mut env = EnvVars::new();
        env.insert(EnvKey::new("TOKEN").unwrap(), "s3cr3t");
        let debug = format!("{env:?}");
        assert!(debug.contains("TOKEN"));
        assert!(!debug.contains("s3cr3t"));
    }
}
