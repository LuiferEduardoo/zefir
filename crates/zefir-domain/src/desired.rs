//! Desired state on a remote node: the services the Control Plane wants this node
//! to run, cached locally so the agent keeps working while the Control Plane is
//! unreachable.
//!
//! The Control Plane sends a [`DesiredSnapshot`] after every `Hello` and whenever
//! its intent changes. Secrets arrive in plaintext ([`DesiredSecret`]) inside the
//! mTLS stream and are re-sealed with the node key before they are persisted; what
//! the agent reads back ([`CachedService`]) only holds sealed [`Secret`]s.

use std::collections::BTreeSet;

use crate::{
    EnvKey, Project, Secret, SecretScope, SecretValue, Service, ServiceDomain, ServiceId,
    ValidationError,
};

/// Everything about a desired service except its secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredSpec {
    /// The owning project.
    pub project: Project,
    /// The service.
    pub service: Service,
    /// Hostnames routed to the service (public services only).
    pub domains: Vec<ServiceDomain>,
    /// The revision of this definition (the service's `updated_at` on the Control
    /// Plane). Reported back in `Hello` so the Control Plane can tell what the
    /// agent holds.
    pub revision: i64,
}

impl DesiredSpec {
    /// Checks that the parts belong together and are valid.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if the service belongs to another project, if
    /// the service is invalid ([`Service::validate`]) or if its domains cannot be
    /// routed to it ([`Service::validate_domains`]).
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.service.project_id != self.project.id {
            return Err(ValidationError::new(
                "desired service",
                self.service.name.as_str(),
                format!("does not belong to project `{}`", self.project.name),
            ));
        }
        self.service.validate()?;
        self.service.validate_domains(&self.domains)
    }

    /// Returns `true` if a secret with this scope belongs to this service (its
    /// project or itself).
    #[must_use]
    pub fn owns(&self, scope: SecretScope) -> bool {
        match scope {
            SecretScope::Project(id) => id == self.project.id,
            SecretScope::Service(id) => id == self.service.id,
        }
    }
}

/// A plaintext secret received with the desired state. Its `Debug` output never
/// shows the value (see [`SecretValue`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredSecret {
    /// Who the secret belongs to (decides precedence and the sealing associated
    /// data, [`SecretScope::associated_data`]).
    pub scope: SecretScope,
    /// Environment variable name.
    pub key: EnvKey,
    /// The plaintext value; sealed with the node key before persistence.
    pub value: SecretValue,
}

/// One service of a [`DesiredSnapshot`], with plaintext secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredService {
    /// The definition.
    pub spec: DesiredSpec,
    /// The secrets the service references, from its project and itself.
    pub secrets: Vec<DesiredSecret>,
}

impl DesiredService {
    /// The service id.
    #[must_use]
    pub fn id(&self) -> ServiceId {
        self.spec.service.id
    }

    /// Checks the definition and that every secret belongs to it, once.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if [`DesiredSpec::validate`] fails, if a secret
    /// belongs to another project or service, or if a (scope, key) pair repeats.
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.spec.validate()?;
        let mut seen = BTreeSet::new();
        for secret in &self.secrets {
            if !self.spec.owns(secret.scope) {
                return Err(ValidationError::new(
                    "desired secret",
                    secret.key.as_str(),
                    format!("belongs to {}, not to this service", secret.scope),
                ));
            }
            if !seen.insert((secret.scope.to_string(), &secret.key)) {
                return Err(ValidationError::new(
                    "desired secret",
                    secret.key.as_str(),
                    format!("is listed twice for {}", secret.scope),
                ));
            }
        }
        Ok(())
    }
}

/// A desired service as stored on the node: its secrets are sealed with the node
/// key. The agent builds its service definitions from these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedService {
    /// The definition.
    pub spec: DesiredSpec,
    /// The sealed secrets, from the service's project and the service itself.
    pub secrets: Vec<Secret>,
}

/// The desired state the Control Plane sends to a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredSnapshot {
    /// The services, each replacing the stored definition and secrets of the same
    /// service.
    pub services: Vec<DesiredService>,
    /// `true` when `services` is the complete set: any stored service not listed
    /// is dropped from the desired state. `false` for an upsert of the listed
    /// services only. The repository only changes the desired state; the agent
    /// also removes the containers of the services a complete snapshot drops
    /// (`CommandExecutor::apply_snapshot` in `zefir-agent`).
    pub complete: bool,
}

impl DesiredSnapshot {
    /// Checks every service and that no service is listed twice.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if a service is invalid
    /// ([`DesiredService::validate`]) or listed twice.
    pub fn validate(&self) -> Result<(), ValidationError> {
        let mut seen = BTreeSet::new();
        for service in &self.services {
            service.validate()?;
            if !seen.insert(service.id()) {
                return Err(ValidationError::new(
                    "desired snapshot",
                    service.id().to_string(),
                    "lists the service twice",
                ));
            }
        }
        Ok(())
    }

    /// The stored services that applying this snapshot drops from the desired
    /// state: none for an upsert; for a complete snapshot, every stored service it
    /// does not list. Returned in ascending id order, without duplicates.
    #[must_use]
    pub fn removals(&self, stored: impl IntoIterator<Item = ServiceId>) -> Vec<ServiceId> {
        if !self.complete {
            return Vec::new();
        }
        let listed: BTreeSet<_> = self.services.iter().map(DesiredService::id).collect();
        stored
            .into_iter()
            .filter(|id| !listed.contains(id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        DomainId, Exposure, Hostname, ImageRef, ProjectId, ProjectName, SecretRef, ServiceName,
        Timestamp,
    };

    fn spec() -> DesiredSpec {
        let project = Project::new(
            ProjectId::generate(),
            ProjectName::new("shop").unwrap(),
            Timestamp::EPOCH,
        );
        let mut service = Service::new(
            ServiceId::generate(),
            project.id,
            ServiceName::new("api").unwrap(),
            ImageRef::new("ghcr.io/acme/api:1").unwrap(),
            Timestamp::EPOCH,
        );
        service.secrets.push(SecretRef {
            key: EnvKey::new("TOKEN").unwrap(),
        });
        DesiredSpec {
            project,
            service,
            domains: Vec::new(),
            revision: 42,
        }
    }

    fn secret(scope: SecretScope, key: &str) -> DesiredSecret {
        DesiredSecret {
            scope,
            key: EnvKey::new(key).unwrap(),
            value: SecretValue::new("hunter2"),
        }
    }

    fn desired() -> DesiredService {
        let spec = spec();
        let secrets = vec![
            secret(SecretScope::Project(spec.project.id), "TOKEN"),
            secret(SecretScope::Service(spec.service.id), "TOKEN"),
        ];
        DesiredService { spec, secrets }
    }

    #[test]
    fn a_consistent_service_is_valid() {
        assert!(desired().validate().is_ok());
    }

    #[test]
    fn the_service_must_belong_to_the_project() {
        let mut service = desired();
        service.spec.service.project_id = ProjectId::generate();
        let err = service.validate().unwrap_err();
        assert_eq!(err.kind, "desired service");
    }

    #[test]
    fn domains_must_be_routable() {
        let mut service = desired();
        service.spec.domains.push(ServiceDomain {
            id: DomainId::generate(),
            service_id: service.id(),
            hostname: Hostname::new("api.example.com").unwrap(),
            path: None,
            created_at: Timestamp::EPOCH,
        });
        assert!(
            service.validate().is_err(),
            "internal services have no domains"
        );
        service.spec.service.exposure = Exposure::Public {
            port: std::num::NonZeroU16::new(8080).unwrap(),
        };
        assert!(service.validate().is_ok());
    }

    #[test]
    fn secrets_must_belong_to_the_service() {
        let mut service = desired();
        service
            .secrets
            .push(secret(SecretScope::Service(ServiceId::generate()), "OTHER"));
        assert_eq!(service.validate().unwrap_err().kind, "desired secret");

        let mut service = desired();
        service
            .secrets
            .push(secret(SecretScope::Project(ProjectId::generate()), "OTHER"));
        assert!(service.validate().is_err());
    }

    #[test]
    fn a_secret_is_listed_once_per_scope() {
        let mut service = desired();
        let duplicate = service.secrets[0].clone();
        service.secrets.push(duplicate);
        let err = service.validate().unwrap_err();
        assert!(err.reason.contains("twice"), "{err}");
    }

    #[test]
    fn plaintext_secrets_are_never_printed() {
        let printed = format!("{:?}", desired());
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(printed.contains("TOKEN"));
    }

    #[test]
    fn a_snapshot_lists_each_service_once() {
        let service = desired();
        let snapshot = DesiredSnapshot {
            services: vec![service.clone(), service],
            complete: true,
        };
        assert_eq!(snapshot.validate().unwrap_err().kind, "desired snapshot");
    }

    #[test]
    fn an_upsert_removes_nothing() {
        let snapshot = DesiredSnapshot {
            services: vec![desired()],
            complete: false,
        };
        assert!(snapshot.validate().is_ok());
        assert_eq!(
            snapshot.removals([ServiceId::generate()]),
            Vec::<ServiceId>::new()
        );
    }

    #[test]
    fn a_complete_snapshot_replaces_the_set() {
        let kept = desired();
        let snapshot = DesiredSnapshot {
            services: vec![kept.clone()],
            complete: true,
        };
        let gone_a = ServiceId::generate();
        let gone_b = ServiceId::generate();
        let removals = snapshot.removals([gone_b, kept.id(), gone_a, gone_b]);
        assert_eq!(removals, vec![gone_a, gone_b]);
    }

    #[test]
    fn an_empty_complete_snapshot_removes_everything() {
        let snapshot = DesiredSnapshot {
            services: Vec::new(),
            complete: true,
        };
        let stored = ServiceId::generate();
        assert_eq!(snapshot.removals([stored]), vec![stored]);
    }
}
