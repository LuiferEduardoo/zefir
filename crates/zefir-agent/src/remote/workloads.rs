//! The services of a remote node, read from its cached desired state.

use std::sync::Arc;

use async_trait::async_trait;
use zefir_domain::ports::DesiredStateRepository;
use zefir_domain::{CachedService, ServiceId};

use crate::monitor::WorkloadSource;
use crate::{AgentError, ServiceDefinition};

/// The [`WorkloadSource`] of a remote node: every service of the desired state
/// stored in `agent.db`, with its secrets sealed by the node key.
///
/// The Control Plane keeps the desired state up to date
/// ([`DesiredStateRepository::apply`]); while it is unreachable the node keeps
/// running, probing and shedding the last services it was given.
#[derive(Clone)]
pub struct LocalWorkloads {
    desired: Arc<dyn DesiredStateRepository>,
}

impl std::fmt::Debug for LocalWorkloads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalWorkloads").finish_non_exhaustive()
    }
}

impl LocalWorkloads {
    /// Reads services from `desired`.
    #[must_use]
    pub fn new(desired: Arc<dyn DesiredStateRepository>) -> Self {
        Self { desired }
    }

    /// The definition of one desired service, if this node holds it.
    ///
    /// # Errors
    ///
    /// The repository's error.
    pub async fn definition(
        &self,
        service: ServiceId,
    ) -> Result<Option<ServiceDefinition>, AgentError> {
        Ok(self.desired.get(service).await?.map(definition))
    }
}

/// Builds the definition of a cached service: the referenced secrets are
/// resolved with the usual precedence (service over project).
fn definition(cached: CachedService) -> ServiceDefinition {
    let CachedService { spec, secrets } = cached;
    let mut definition = ServiceDefinition::new(spec.project, spec.service).with_secrets(secrets);
    definition.domains = spec.domains;
    definition
}

#[async_trait]
impl WorkloadSource for LocalWorkloads {
    async fn services(&self) -> Result<Vec<ServiceDefinition>, AgentError> {
        Ok(self
            .desired
            .list()
            .await?
            .into_iter()
            .map(definition)
            .collect())
    }
}
