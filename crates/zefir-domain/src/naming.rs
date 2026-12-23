//! Naming and labeling conventions for every resource Zefir creates.
//!
//! All Docker resources created by Zefir carry the [`labels::MANAGED`] label. Adapters
//! refuse to modify resources without it, so Zefir never touches containers, networks
//! or images it does not own.

use crate::ports::RouteId;
use crate::{ProjectName, ServiceName, ValidationError};

/// Docker label keys used by Zefir.
pub mod labels {
    /// Marks a resource as owned by Zefir (`"true"`).
    pub const MANAGED: &str = "dev.zefir.managed";
    /// Name of the project a container belongs to.
    pub const PROJECT: &str = "dev.zefir.project";
    /// Name of the service a container runs.
    pub const SERVICE: &str = "dev.zefir.service";
    /// Id of the service a container runs.
    pub const SERVICE_ID: &str = "dev.zefir.service-id";
    /// Shedding tier of the service a container runs.
    pub const TIER: &str = "dev.zefir.tier";
    /// Release (or instance) a container runs.
    pub const RELEASE: &str = "dev.zefir.release";
    /// Deployment that created a container.
    pub const DEPLOYMENT: &str = "dev.zefir.deployment";
    /// What a container is for: [`ROLE_SERVICE`] or [`ROLE_MIGRATION`].
    pub const ROLE: &str = "dev.zefir.role";
    /// [`ROLE`] value of a long-running service container.
    pub const ROLE_SERVICE: &str = "service";
    /// [`ROLE`] value of an ephemeral migration container.
    pub const ROLE_MIGRATION: &str = "migration";
    /// The build that produced an image (built on the server, plan 0009).
    pub const BUILD: &str = "dev.zefir.build";
    /// Marks resources created by automated tests (`"true"`).
    pub const TEST: &str = "dev.zefir.test";
}

/// Maximum length of a container name: it must remain a valid DNS label because
/// Caddy reaches upstreams by container name through Docker's embedded DNS.
pub const MAX_CONTAINER_NAME_LEN: usize = 63;

/// Builds names for networks, containers and proxy routes from a common prefix.
///
/// Production uses the prefix `zefir`, which yields:
///
/// | Resource | Name |
/// |---|---|
/// | Edge network (Caddy + public services) | `zefir-edge` |
/// | Project network | `zefir-p-<project>` |
/// | Service container | `zefir-<project>--<service>[-<instance>]` |
/// | Caddy route `@id` | `zefir-svc-<project>--<service>` |
///
/// Tests use a unique prefix such as `zefir-test-1a2b3c` so they never collide with
/// real resources. Because slugs cannot contain `--`, the double hyphen separates the
/// project and service names unambiguously.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceNaming {
    prefix: String,
}

impl Default for ResourceNaming {
    fn default() -> Self {
        Self {
            prefix: Self::DEFAULT_PREFIX.to_owned(),
        }
    }
}

impl ResourceNaming {
    /// The production prefix.
    pub const DEFAULT_PREFIX: &'static str = "zefir";

    /// Creates a naming scheme with a custom prefix.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] unless the prefix is 1 to 24 lowercase letters,
    /// digits and single hyphens, starting with a letter.
    pub fn new(prefix: impl Into<String>) -> Result<Self, ValidationError> {
        let prefix = prefix.into();
        let valid = !prefix.is_empty()
            && prefix.len() <= 24
            && prefix.starts_with(|c: char| c.is_ascii_lowercase())
            && !prefix.ends_with('-')
            && !prefix.contains("--")
            && prefix
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid {
            return Err(ValidationError::new(
                "resource prefix",
                prefix,
                "must be 1-24 lowercase letters, digits and single hyphens",
            ));
        }
        Ok(Self { prefix })
    }

    /// The configured prefix.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Name of the shared edge network joined by Caddy and every public service.
    #[must_use]
    pub fn edge_network(&self) -> String {
        format!("{}-edge", self.prefix)
    }

    /// Name of a project's private network.
    #[must_use]
    pub fn project_network(&self, project: &ProjectName) -> String {
        format!("{}-p-{project}", self.prefix)
    }

    /// Name of a service container. `instance` distinguishes concurrent containers of
    /// the same service (blue-green candidates, M2).
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if the name would exceed
    /// [`MAX_CONTAINER_NAME_LEN`] or `instance` is not lowercase alphanumeric.
    pub fn container_name(
        &self,
        project: &ProjectName,
        service: &ServiceName,
        instance: Option<&str>,
    ) -> Result<String, ValidationError> {
        let mut name = format!("{}-{project}--{service}", self.prefix);
        if let Some(instance) = instance {
            if instance.is_empty()
                || !instance
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            {
                return Err(ValidationError::new(
                    "container instance",
                    instance,
                    "must be non-empty lowercase alphanumeric",
                ));
            }
            name.push('-');
            name.push_str(instance);
        }
        if name.len() > MAX_CONTAINER_NAME_LEN {
            return Err(ValidationError::new(
                "container name",
                name,
                "must be at most 63 characters (a DNS label)",
            ));
        }
        Ok(name)
    }

    /// The prefix shared by every proxy route this naming scheme owns.
    #[must_use]
    pub fn route_prefix(&self) -> String {
        format!("{}-svc-", self.prefix)
    }

    /// The Caddy route `@id` of a service.
    ///
    /// # Errors
    ///
    /// Never fails for valid names; the `Result` mirrors [`RouteId::new`].
    pub fn route_id(
        &self,
        project: &ProjectName,
        service: &ServiceName,
    ) -> Result<RouteId, ValidationError> {
        RouteId::new(format!("{}{project}--{service}", self.route_prefix()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> (ProjectName, ServiceName) {
        (
            ProjectName::new("shop").unwrap(),
            ServiceName::new("api").unwrap(),
        )
    }

    #[test]
    fn production_names() {
        let naming = ResourceNaming::default();
        let (project, service) = names();
        assert_eq!(naming.edge_network(), "zefir-edge");
        assert_eq!(naming.project_network(&project), "zefir-p-shop");
        assert_eq!(
            naming.container_name(&project, &service, None).unwrap(),
            "zefir-shop--api"
        );
        assert_eq!(
            naming
                .container_name(&project, &service, Some("a1b2c3"))
                .unwrap(),
            "zefir-shop--api-a1b2c3"
        );
        assert_eq!(
            naming.route_id(&project, &service).unwrap().as_str(),
            "zefir-svc-shop--api"
        );
    }

    #[test]
    fn longest_production_names_fit_in_a_dns_label() {
        let naming = ResourceNaming::default();
        let project = ProjectName::new("a".repeat(20)).unwrap();
        let service = ServiceName::new("b".repeat(20)).unwrap();
        let name = naming
            .container_name(&project, &service, Some("0123456789ab"))
            .unwrap();
        assert!(name.len() <= MAX_CONTAINER_NAME_LEN);
    }

    #[test]
    fn rejects_bad_prefixes_instances_and_overlong_names() {
        for bad in ["", "Zefir", "zefir-", "-z", "z--t", "z_t", &"z".repeat(25)] {
            assert!(ResourceNaming::new(bad).is_err(), "{bad:?}");
        }
        let (project, service) = names();
        let naming = ResourceNaming::default();
        assert!(naming.container_name(&project, &service, Some("")).is_err());
        assert!(
            naming
                .container_name(&project, &service, Some("A-1"))
                .is_err()
        );

        let long = ResourceNaming::new("z".repeat(24)).unwrap();
        let project = ProjectName::new("a".repeat(20)).unwrap();
        let service = ServiceName::new("b".repeat(20)).unwrap();
        assert!(long.container_name(&project, &service, None).is_err());
    }
}
