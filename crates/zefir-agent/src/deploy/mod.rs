//! Zero-downtime blue-green deployments.
//!
//! A [`Deployer`] drives one [`Deployment`] through the domain's
//! [`DeployMachine`], persisting every transition (and a progress event) so the
//! history is visible while it runs and a crashed agent can [`Deployer::recover`]:
//!
//! 1. **Pulling**: ensure networks, pull the image (per [`PullPolicy`], with
//!    the request's registry credential when it is for the image's registry) and resolve
//!    its registry digest. An image built on this node
//!    ([`ImageRef::is_local_build`]) is never pulled: it must be present.
//! 2. **Migrating** (only with `migrate_cmd`): run the command to completion in an
//!    ephemeral container of the new image, with the service's environment and
//!    networks. A non-zero exit aborts the deployment.
//! 3. **`StartingCandidate`**: start the new release in a container with a distinct
//!    name, next to the live one, on the same networks.
//! 4. **Probing**: require N consecutive successful readiness probes (HTTP status
//!    or TCP connect) within an overall timeout.
//! 5. **`CuttingOver`**: atomically switch the proxy upstream to the candidate,
//!    then record it as the live instance and the release as deployed.
//! 6. **Draining**: wait a short delay for in-flight requests, stop the previous
//!    container gracefully (`SIGTERM`, then `SIGKILL` after the service's grace
//!    period) and remove it.
//! 7. **Succeeded**, followed by best-effort image pruning.
//!
//! Any failure before the cutover completes goes to **`RollingBack`**: the candidate
//! (and migration container) is removed, the route is pointed back at the previous
//! container, which was never touched, and the deployment ends **Failed**.
//!
//! A service with the [`DeployStrategy::StopFirst`] strategy (exclusive state,
//! such as a database's data directory) stops the live container gracefully
//! before step 3, so two containers never mount its volumes at once; the
//! service is down until the candidate passes its probes. A failure starts
//! the stopped container again, and draining only removes it.

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::TryStreamExt;
use tokio::time::Instant;
use tracing::{info, warn};
use zefir_domain::naming::labels;
use zefir_domain::output::{OUTPUT_TAIL_BYTES, OUTPUT_TAIL_LINES, output_tail};
use zefir_domain::ports::{
    Clock, ContainerState, DeploymentRepository, ImagePruneFilter, Labels, LogOptions,
    ProbeOutcome, ProbeTarget, Prober, ProxyError, ReleaseRepository, RouteTarget, RuntimeError,
    SecretCipher, Upstream,
};
use zefir_domain::{
    DeployMachine, DeployStrategy, Deployment, DeploymentEvent, DeploymentStatus, DesiredState,
    ImageRef, ProbeSpec, RegistryAuth, Release, ServiceInstance, ValidationError,
};

use crate::spec::{ContainerPlan, ContainerRole, container_spec};
use crate::{AgentError, ServiceDefinition, ServiceManager};

/// How long reading a failed container's output may take before it is skipped.
const OUTPUT_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// When to pull an image before a deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PullPolicy {
    /// Always pull (picks up moved tags such as `latest`; a no-op for digests).
    #[default]
    Always,
    /// Pull only if the image is not present locally.
    IfMissing,
    /// Never pull; fail if the image is missing.
    Never,
}

/// Tunables of the deploy pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployOptions {
    /// Image pull policy.
    pub pull_policy: PullPolicy,
    /// Overall time the candidate has to become ready.
    pub readiness_timeout: Duration,
    /// Time between two readiness probes.
    pub probe_interval: Duration,
    /// Time between the cutover and stopping the previous container, so requests
    /// already proxied to it can complete.
    pub drain_delay: Duration,
    /// Deployed releases kept per service as rollback targets; older images are
    /// pruned.
    pub retained_releases: usize,
}

impl Default for DeployOptions {
    fn default() -> Self {
        Self {
            pull_policy: PullPolicy::Always,
            readiness_timeout: Duration::from_secs(120),
            probe_interval: Duration::from_secs(1),
            drain_delay: Duration::from_secs(2),
            retained_releases: Release::DEFAULT_RETAINED,
        }
    }
}

/// A queued deployment and everything needed to execute it.
#[derive(Debug, Clone)]
pub struct DeployRequest {
    /// The deployment, in `Queued`, already persisted (holding the deploy lock).
    pub deployment: Deployment,
    /// The release to roll out.
    pub release: Release,
    /// The service to deploy. The deployment runs it regardless of its desired
    /// state: deploying implies running.
    pub definition: ServiceDefinition,
    /// The credential of the image's registry, when the Control Plane has
    /// one (private images). Used for the pull only when its host matches the
    /// image's registry; never persisted.
    pub registry_auth: Option<RegistryAuth>,
}

/// Executes blue-green deployments on this node.
#[derive(Clone)]
pub struct Deployer {
    manager: ServiceManager,
    prober: Arc<dyn Prober>,
    cipher: Arc<dyn SecretCipher>,
    releases: Arc<dyn ReleaseRepository>,
    deployments: Arc<dyn DeploymentRepository>,
    clock: Arc<dyn Clock>,
    options: DeployOptions,
}

impl std::fmt::Debug for Deployer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Deployer")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// The ports a [`Deployer`] needs besides the [`ServiceManager`].
#[derive(Clone)]
pub struct DeployPorts {
    /// Readiness probes.
    pub prober: Arc<dyn Prober>,
    /// Opens sealed secrets while building container environments.
    pub cipher: Arc<dyn SecretCipher>,
    /// Release history.
    pub releases: Arc<dyn ReleaseRepository>,
    /// Deployment state and events.
    pub deployments: Arc<dyn DeploymentRepository>,
    /// Timestamps.
    pub clock: Arc<dyn Clock>,
}

impl Deployer {
    /// Wires a deployer.
    #[must_use]
    pub fn new(manager: ServiceManager, ports: DeployPorts, options: DeployOptions) -> Self {
        Self {
            manager,
            prober: ports.prober,
            cipher: ports.cipher,
            releases: ports.releases,
            deployments: ports.deployments,
            clock: ports.clock,
            options,
        }
    }

    /// The options in use.
    #[must_use]
    pub fn options(&self) -> &DeployOptions {
        &self.options
    }

    /// Runs a queued deployment to completion and returns it in its terminal state
    /// (`Succeeded` or `Failed`; the reason is in [`Deployment::error`]).
    ///
    /// # Errors
    ///
    /// Returns an error only if the deployment is not `Queued` (nothing is touched)
    /// or its state can no longer be persisted. Any other invalid request (for
    /// example a missing secret) fails the deployment without touching the node.
    pub async fn run(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        let DeployRequest {
            deployment,
            release,
            definition,
            registry_auth,
        } = request;
        if deployment.status != DeploymentStatus::Queued {
            return Err(AgentError::Invalid(ValidationError::new(
                "deploy request",
                deployment.id.to_string(),
                "the deployment must be queued",
            )));
        }
        let deploying = self.manager.try_begin_deploy(&definition);
        let invalid = if deploying.is_none() {
            // Replacing the container would break the dump or the restore.
            Some(AgentError::Unavailable(
                "a backup or restore of this service is running; deploy it again when it ends"
                    .to_owned(),
            ))
        } else {
            validate_request(&deployment, &release, &definition).err()
        };
        let mut run = Run {
            deployer: self,
            machine: DeployMachine::new(definition.service.migrate_cmd.is_some()),
            deployment,
            release,
            def: definition,
            registry_auth,
            previous: None,
            digest: None,
            candidate: None,
            migration: None,
            failure_output: None,
            route_touched: false,
            instance_updated: false,
            previous_stopped: false,
        };
        if let Some(invalid) = invalid {
            // Release the deploy lock: the queued deployment can never run.
            run.roll_back(&invalid).await?;
            return Ok(run.deployment);
        }
        info!(deployment = %run.deployment.id, service = %run.def.service.name, image = %run.release.pinned_image(), "deployment started");
        match run.execute().await {
            Ok(()) => {
                if let Err(err) = self.prune(&run.def, &run.deployment).await {
                    warn!(deployment = %run.deployment.id, error = %err, "image pruning failed");
                }
                info!(deployment = %run.deployment.id, "deployment succeeded");
            }
            Err(err) => {
                warn!(deployment = %run.deployment.id, error = %err, "deployment failed; rolling back");
                run.roll_back(&err).await?;
            }
        }
        Ok(run.deployment)
    }

    /// Cleans up after a deployment that was interrupted (agent crash or restart).
    /// Must run before new deployments are accepted.
    ///
    /// Every container of the service other than the live one (candidates,
    /// migrations) is removed. If traffic had already been cut over to the new
    /// release, the deployment is completed as `Succeeded`; otherwise the route is
    /// pointed back at the live container and the deployment ends `Failed`.
    ///
    /// # Errors
    ///
    /// Returns the failing port's error.
    pub async fn recover(
        &self,
        mut deployment: Deployment,
        def: &ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        let _deploying = self.manager.begin_deploy(def);
        let live = self.manager.instance(def).await?;
        for container in self.manager.service_containers(def).await? {
            if live.as_ref().is_some_and(|l| l.container == container.name) {
                continue;
            }
            self.manager
                .runtime()
                .remove_container(&container.name, true)
                .await?;
            self.event(
                &deployment,
                format!("recovery removed leftover container {}", container.name),
            )
            .await?;
        }

        let cut_over = deployment.status == DeploymentStatus::Draining
            || (deployment.status == DeploymentStatus::CuttingOver
                && live
                    .as_ref()
                    .is_some_and(|l| l.release_id == deployment.release_id));
        if cut_over {
            if deployment.status == DeploymentStatus::CuttingOver {
                self.transition(&mut deployment, DeploymentStatus::Draining, None, "")
                    .await?;
            }
            self.transition(
                &mut deployment,
                DeploymentStatus::Succeeded,
                None,
                "completed by recovery after an agent restart",
            )
            .await?;
        } else {
            self.restart_stopped_live(&deployment, def, live.as_ref())
                .await?;
            self.manager.sync_route(def).await?;
            let reason = "interrupted by an agent restart".to_owned();
            self.transition(
                &mut deployment,
                DeploymentStatus::RollingBack,
                Some(reason.clone()),
                &reason,
            )
            .await?;
            self.transition(
                &mut deployment,
                DeploymentStatus::Failed,
                None,
                "rolled back by recovery; the previous release keeps serving",
            )
            .await?;
        }
        info!(deployment = %deployment.id, status = %deployment.status, "recovered interrupted deployment");
        Ok(deployment)
    }

    /// A [`DeployStrategy::StopFirst`] deployment interrupted before its
    /// cutover may have stopped the live container: start it again unless the
    /// service is meant to be stopped (or is shed).
    async fn restart_stopped_live(
        &self,
        deployment: &Deployment,
        def: &ServiceDefinition,
        live: Option<&ServiceInstance>,
    ) -> Result<(), AgentError> {
        let Some(live) = live else {
            return Ok(());
        };
        if def.service.deploy_strategy != DeployStrategy::StopFirst
            || def.service.desired_state != DesiredState::Running
            || def.service.shed
        {
            return Ok(());
        }
        let runtime = self.manager.runtime();
        let stopped = runtime
            .inspect_container(&live.container)
            .await?
            .is_some_and(|info| info.state != ContainerState::Running);
        if stopped {
            runtime.start_container(&live.container).await?;
            self.event(
                deployment,
                format!("recovery started {} again (stop-first)", live.container),
            )
            .await?;
        }
        Ok(())
    }

    async fn event(&self, deployment: &Deployment, message: String) -> Result<(), AgentError> {
        self.event_with_output(deployment, message, None).await
    }

    async fn event_with_output(
        &self,
        deployment: &Deployment,
        message: String,
        output: Option<String>,
    ) -> Result<(), AgentError> {
        self.deployments
            .append_event(&DeploymentEvent {
                deployment_id: deployment.id,
                status: deployment.status,
                message,
                output,
                at: self.clock.now(),
            })
            .await?;
        Ok(())
    }

    async fn transition(
        &self,
        deployment: &mut Deployment,
        to: DeploymentStatus,
        error: Option<String>,
        message: &str,
    ) -> Result<(), AgentError> {
        self.transition_with_output(deployment, to, error, message, None)
            .await
    }

    async fn transition_with_output(
        &self,
        deployment: &mut Deployment,
        to: DeploymentStatus,
        error: Option<String>,
        message: &str,
        output: Option<String>,
    ) -> Result<(), AgentError> {
        deployment.transition(to, self.clock.now(), error)?;
        self.deployments.update(deployment).await?;
        self.event_with_output(deployment, message.to_owned(), output)
            .await
    }

    /// Removes images of this service's old releases that no service retains, and
    /// dangling Zefir-labeled images. Only references Zefir itself deployed are
    /// ever removed, and never while a container uses them.
    async fn prune(
        &self,
        def: &ServiceDefinition,
        deployment: &Deployment,
    ) -> Result<(), AgentError> {
        let mut retained: BTreeSet<String> = self
            .releases
            .retained_images(self.options.retained_releases)
            .await?
            .into_iter()
            .map(|i| i.as_str().to_owned())
            .collect();
        retained.extend(
            self.manager
                .instances()
                .list()
                .await?
                .into_iter()
                .map(|i| i.image.as_str().to_owned()),
        );
        let runtime = self.manager.runtime();
        let mut removed = Vec::new();
        for image in self.releases.images_of_service(def.service.id).await? {
            if retained.contains(image.as_str()) {
                continue;
            }
            match runtime.remove_image(&image).await {
                Ok(true) => removed.push(image.to_string()),
                Ok(false) | Err(RuntimeError::Conflict(_)) => {}
                Err(err) => warn!(image = %image, error = %err, "could not remove image"),
            }
        }
        let filter = ImagePruneFilter::new(
            Labels::from([(labels::MANAGED.to_owned(), "true".to_owned())]),
            true,
        )?;
        let dangling = runtime.prune_images(&filter).await?;
        if !removed.is_empty() || !dangling.deleted.is_empty() {
            self.event(
                deployment,
                format!(
                    "pruned {} old release image(s) and {} dangling image(s): {}",
                    removed.len(),
                    dangling.deleted.len(),
                    removed.join(", ")
                ),
            )
            .await?;
        }
        Ok(())
    }
}

fn validate_request(
    deployment: &Deployment,
    release: &Release,
    def: &ServiceDefinition,
) -> Result<(), AgentError> {
    def.validate()?;
    let invalid = |reason: &str| {
        Err(AgentError::Invalid(ValidationError::new(
            "deploy request",
            deployment.id.to_string(),
            reason,
        )))
    };
    if deployment.service_id != def.service.id || release.service_id != def.service.id {
        return invalid("the deployment, release and service do not match");
    }
    if deployment.release_id != release.id {
        return invalid("the deployment targets another release");
    }
    if def.service.shed {
        return invalid("the service is shed to protect the node; deploy after recovery");
    }
    Ok(())
}

/// The mutable state of one deployment run.
struct Run<'a> {
    deployer: &'a Deployer,
    machine: DeployMachine,
    deployment: Deployment,
    release: Release,
    def: ServiceDefinition,
    /// The credential of the image's registry, if any (memory only).
    registry_auth: Option<RegistryAuth>,
    /// The live instance when the deployment started.
    previous: Option<ServiceInstance>,
    digest: Option<ImageRef>,
    candidate: Option<String>,
    migration: Option<String>,
    /// The redacted output tail of the container whose failure ends the run,
    /// attached to the `rolling_back` event.
    failure_output: Option<String>,
    /// The proxy route may point at the candidate.
    route_touched: bool,
    /// The live-instance record points at the candidate.
    instance_updated: bool,
    /// The previous container was stopped before the candidate started
    /// ([`DeployStrategy::StopFirst`]).
    previous_stopped: bool,
}

impl Run<'_> {
    fn manager(&self) -> &ServiceManager {
        &self.deployer.manager
    }

    fn image(&self) -> ImageRef {
        self.release.pinned_image().clone()
    }

    /// A short, random-looking suffix that makes container names unique per
    /// deployment (the random tail of the `UUIDv7`).
    fn instance_suffix(&self) -> String {
        let id = self.deployment.id.as_uuid().simple().to_string();
        id[id.len() - 10..].to_owned()
    }

    async fn step(&mut self, to: DeploymentStatus, message: String) -> Result<(), AgentError> {
        self.machine.transition(to)?;
        self.deployer
            .transition(&mut self.deployment, to, None, &message)
            .await?;
        info!(deployment = %self.deployment.id, status = %to, "{message}");
        Ok(())
    }

    async fn note(&self, message: String) -> Result<(), AgentError> {
        self.deployer.event(&self.deployment, message).await
    }

    async fn execute(&mut self) -> Result<(), AgentError> {
        self.previous = self.manager().instance(&self.def).await?;
        let image = self.image();

        self.step(DeploymentStatus::Pulling, format!("pulling {image}"))
            .await?;
        self.manager().ensure_networks(&self.def).await?;
        self.pull(&image).await?;

        if self.def.service.migrate_cmd.is_some() {
            self.step(DeploymentStatus::Migrating, "running migrations".to_owned())
                .await?;
            self.migrate(&image).await?;
        }

        let name = self.deployer.manager.naming().container_name(
            &self.def.project.name,
            &self.def.service.name,
            Some(&self.instance_suffix()),
        )?;
        if self.def.service.deploy_strategy == DeployStrategy::StopFirst {
            self.stop_previous().await?;
        }
        self.step(
            DeploymentStatus::StartingCandidate,
            format!("starting candidate container {name}"),
        )
        .await?;
        self.start_candidate(&name, &image).await?;

        self.step(
            DeploymentStatus::Probing,
            "waiting for the candidate to become ready".to_owned(),
        )
        .await?;
        let report = match self.wait_ready(&name).await {
            Ok(report) => report,
            Err(err) => {
                self.failure_output = self.capture_output(&name).await;
                return Err(err);
            }
        };
        self.note(report).await?;

        self.step(
            DeploymentStatus::CuttingOver,
            format!("switching traffic to {name}"),
        )
        .await?;
        self.cut_over(&name).await?;

        self.step(
            DeploymentStatus::Draining,
            match &self.previous {
                Some(old) => format!("traffic switched; draining {}", old.container),
                None => "traffic switched; nothing to drain".to_owned(),
            },
        )
        .await?;
        self.drain(&name).await?;

        self.step(
            DeploymentStatus::Succeeded,
            format!("{image} is live in {name}"),
        )
        .await
    }

    async fn pull(&mut self, image: &ImageRef) -> Result<(), AgentError> {
        let runtime = self.manager().runtime();
        if image.is_local_build() {
            return self.use_local_build(image).await;
        }
        let pull = match self.deployer.options.pull_policy {
            PullPolicy::Always => true,
            PullPolicy::IfMissing => !runtime.image_exists(image).await?,
            PullPolicy::Never => false,
        };
        if pull {
            // Defence in depth: a credential only ever goes to its registry.
            let auth = self
                .registry_auth
                .as_ref()
                .filter(|auth| auth.matches(image));
            match (&self.registry_auth, auth) {
                (_, Some(auth)) => {
                    self.note(format!("authenticating to registry {}", auth.host))
                        .await?;
                }
                (Some(other), None) => {
                    warn!(image = %image, registry = %other.host, "registry credential ignored: it is for another registry");
                }
                (None, None) => {}
            }
            runtime.pull_image(image, auth).await?;
        }
        self.digest = if image.has_digest() {
            Some(image.clone())
        } else {
            match runtime.image_digest(image).await {
                Ok(digest) => digest,
                Err(err) => {
                    warn!(image = %image, error = %err, "could not resolve the image digest");
                    None
                }
            }
        };
        if let Some(digest) = &self.digest {
            self.note(format!("resolved {image} to {digest}")).await?;
        }
        Ok(())
    }

    /// An image built on this node (plan 0009) is never pulled, whatever the
    /// pull policy: no registry has it. It must be present; a bare image id
    /// is the release's digest, so rollbacks run exactly that image.
    async fn use_local_build(&mut self, image: &ImageRef) -> Result<(), AgentError> {
        if !self.manager().runtime().image_exists(image).await? {
            return Err(AgentError::Step(format!(
                "built image {image} is missing on this node; build the commit again"
            )));
        }
        self.note(format!("using {image} built on this node (not pulled)"))
            .await?;
        self.digest = ImageRef::image_id(image.as_str()).ok();
        Ok(())
    }

    async fn migrate(&mut self, image: &ImageRef) -> Result<(), AgentError> {
        let name = self.deployer.manager.naming().container_name(
            &self.def.project.name,
            &self.def.service.name,
            Some(&format!("m{}", self.instance_suffix())),
        )?;
        let spec = container_spec(
            self.manager().naming(),
            self.deployer.cipher.as_ref(),
            &self.def,
            &ContainerPlan {
                name: &name,
                image,
                role: ContainerRole::Migration,
                deployment: self.deployment.id,
                release: self.release.id,
            },
        )?;
        let runtime = Arc::clone(self.manager().runtime());
        runtime.create_container(&spec).await?;
        self.migration = Some(name.clone());
        runtime.start_container(&name).await?;
        let code = runtime.wait_container(&name).await?;
        let output = if code == 0 {
            None
        } else {
            self.capture_output(&name).await
        };
        runtime.remove_container(&name, true).await?;
        self.migration = None;
        if code != 0 {
            self.failure_output = output;
            return Err(AgentError::Step(format!(
                "migration command exited with code {code}"
            )));
        }
        self.note("migrations completed".to_owned()).await
    }

    /// Reads the last lines of a container's output (bounded in lines, bytes and
    /// time) with the service's secret values redacted, for the failure event.
    /// Never fails the deployment: an unreadable output is logged and skipped.
    async fn capture_output(&self, container: &str) -> Option<String> {
        let runtime = Arc::clone(self.manager().runtime());
        let options = LogOptions {
            follow: false,
            tail: Some(u32::try_from(OUTPUT_TAIL_LINES).unwrap_or(u32::MAX)),
            since: None,
        };
        let read = runtime
            .logs(container, options)
            .map_ok(|line| line.message)
            .try_collect::<Vec<String>>();
        let lines = match tokio::time::timeout(OUTPUT_READ_TIMEOUT, read).await {
            Ok(Ok(lines)) => lines,
            Ok(Err(err)) => {
                warn!(deployment = %self.deployment.id, container, error = %err, "could not read the container output");
                return None;
            }
            Err(_) => {
                warn!(deployment = %self.deployment.id, container, "reading the container output timed out");
                return None;
            }
        };
        let secrets = self.secret_values();
        let output = output_tail(&lines, &secrets, OUTPUT_TAIL_LINES, OUTPUT_TAIL_BYTES)?;
        warn!(deployment = %self.deployment.id, container, output = %output, "output of the failed container (secrets redacted)");
        Some(output)
    }

    /// The plaintext values of the service's secrets, only to redact them from
    /// captured output; wiped from memory when dropped. A secret that cannot be
    /// opened never reached the container either.
    fn secret_values(&self) -> Vec<zeroize::Zeroizing<String>> {
        self.def
            .secrets
            .iter()
            .filter_map(|(key, secret)| {
                let value = self
                    .deployer
                    .cipher
                    .open(&secret.sealed, &secret.scope.associated_data(key))
                    .ok()?;
                std::str::from_utf8(value.expose())
                    .ok()
                    .map(|v| zeroize::Zeroizing::new(v.to_owned()))
            })
            .collect()
    }

    /// Stops the live container before the candidate starts
    /// ([`DeployStrategy::StopFirst`]); a failure later starts it again.
    async fn stop_previous(&mut self) -> Result<(), AgentError> {
        let Some(old) = self.previous.clone() else {
            return Ok(());
        };
        let runtime = Arc::clone(self.manager().runtime());
        let running = runtime
            .inspect_container(&old.container)
            .await?
            .is_some_and(|info| info.state == ContainerState::Running);
        if !running {
            return Ok(());
        }
        self.note(format!(
            "stop-first: stopping {} before starting the new release",
            old.container
        ))
        .await?;
        self.previous_stopped = true;
        runtime
            .stop_container(&old.container, self.def.service.stop_grace)
            .await?;
        Ok(())
    }

    async fn start_candidate(&mut self, name: &str, image: &ImageRef) -> Result<(), AgentError> {
        let spec = container_spec(
            self.manager().naming(),
            self.deployer.cipher.as_ref(),
            &self.def,
            &ContainerPlan {
                name,
                image,
                role: ContainerRole::Service,
                deployment: self.deployment.id,
                release: self.release.id,
            },
        )?;
        let runtime = Arc::clone(self.manager().runtime());
        runtime.create_container(&spec).await?;
        self.candidate = Some(name.to_owned());
        runtime.start_container(name).await?;
        Ok(())
    }

    /// The probe used for readiness: the service's probe, a TCP probe on the public
    /// port for public services without one, or none (running is enough).
    fn readiness_probe(&self) -> Option<ProbeSpec> {
        match (
            &self.def.service.probe,
            self.def.service.exposure.is_public(),
        ) {
            (Some(probe), _) => Some(probe.clone()),
            (None, true) => Some(ProbeSpec::tcp()),
            (None, false) => None,
        }
    }

    async fn wait_ready(&self, name: &str) -> Result<String, AgentError> {
        let options = &self.deployer.options;
        let probe = self.readiness_probe();
        let port = probe
            .as_ref()
            .and_then(|p| p.port)
            .or_else(|| self.def.service.exposure.port());
        let threshold = probe
            .as_ref()
            .map_or(ProbeSpec::DEFAULT_THRESHOLD, |p| p.healthy_threshold)
            .get();
        let project_network = self
            .manager()
            .naming()
            .project_network(&self.def.project.name);
        let deadline = Instant::now() + options.readiness_timeout;
        let mut successes = 0;
        let mut last_failure = String::from("no probe completed");
        loop {
            let info = self
                .manager()
                .runtime()
                .inspect_container(name)
                .await?
                .ok_or_else(|| AgentError::Step(format!("candidate {name} disappeared")))?;
            if matches!(info.state, ContainerState::Exited | ContainerState::Dead) {
                return Err(AgentError::Step(format!(
                    "candidate exited with code {} before becoming ready",
                    info.exit_code
                        .map_or_else(|| "?".to_owned(), |c| c.to_string())
                )));
            }
            let address = info
                .addresses
                .get(&project_network)
                .or_else(|| info.addresses.values().next())
                .copied();
            let outcome = if info.state == ContainerState::Running {
                match (&probe, address, port) {
                    (None, _, _) => ProbeOutcome::Healthy,
                    (Some(spec), Some(address), Some(port)) => {
                        self.deployer
                            .prober
                            .probe(ProbeTarget { address, port }, spec)
                            .await
                    }
                    (Some(_), None, _) => {
                        ProbeOutcome::Unhealthy("container has no address yet".to_owned())
                    }
                    (Some(_), _, None) => {
                        return Err(AgentError::Step("the probe has no port".to_owned()));
                    }
                }
            } else {
                ProbeOutcome::Unhealthy(format!("container is {:?}", info.state))
            };
            match outcome {
                ProbeOutcome::Healthy => {
                    successes += 1;
                    if successes >= threshold {
                        return Ok(format!(
                            "candidate passed {successes} consecutive readiness checks"
                        ));
                    }
                }
                ProbeOutcome::Unhealthy(reason) => {
                    successes = 0;
                    last_failure = reason;
                }
            }
            if Instant::now() >= deadline {
                return Err(AgentError::Step(format!(
                    "candidate not ready after {}s: {last_failure}",
                    options.readiness_timeout.as_secs()
                )));
            }
            tokio::time::sleep(options.probe_interval).await;
        }
    }

    async fn cut_over(&mut self, name: &str) -> Result<(), AgentError> {
        let manager = self.manager().clone();
        let proxy = manager.proxy();
        let route_id = manager.route_id(&self.def)?;
        self.route_touched = true;
        let write = manager.route_write(self.def.service.id).await;
        if let Some(port) = ServiceManager::routing(&self.def) {
            let upstreams = vec![Upstream::new(name, port)];
            let switched = self.previous.is_some()
                && match proxy.switch_upstreams(&route_id, &upstreams).await {
                    Ok(()) => true,
                    // No route yet, or in maintenance: replace the whole route.
                    Err(ProxyError::RouteNotFound(_) | ProxyError::Rejected { .. }) => false,
                    Err(err) => return Err(err.into()),
                };
            if !switched {
                proxy
                    .upsert_route(&manager.route_to(&self.def, RouteTarget::Upstreams(upstreams))?)
                    .await?;
            }
        } else {
            proxy.remove_route(&route_id).await?;
        }
        drop(write);

        let now = self.deployer.clock.now();
        self.instance_updated = true;
        manager
            .instances()
            .put(&ServiceInstance {
                service_id: self.def.service.id,
                container: name.to_owned(),
                release_id: self.release.id,
                image: self.image(),
                updated_at: now,
            })
            .await?;
        self.deployer
            .releases
            .mark_deployed(self.release.id, self.digest.clone(), now)
            .await?;
        Ok(())
    }

    /// Stops and removes the previous container. Failures are reported but never
    /// undo the cutover.
    async fn drain(&mut self, candidate: &str) -> Result<(), AgentError> {
        let Some(old) = self.previous.clone() else {
            return Ok(());
        };
        if old.container == candidate {
            return Ok(());
        }
        if !self.previous_stopped {
            tokio::time::sleep(self.deployer.options.drain_delay).await;
        }
        let runtime = Arc::clone(self.manager().runtime());
        if let Err(err) = runtime
            .stop_container(&old.container, self.def.service.stop_grace)
            .await
        {
            self.note(format!("could not stop {}: {err}", old.container))
                .await?;
        }
        if let Err(err) = runtime.remove_container(&old.container, true).await {
            self.note(format!("could not remove {}: {err}", old.container))
                .await?;
        }
        Ok(())
    }

    /// Undoes everything after a failure and marks the deployment `Failed`.
    async fn roll_back(&mut self, cause: &AgentError) -> Result<(), AgentError> {
        let reason = cause.to_string();
        if self.machine.fail().is_err() {
            // Already past the cutover (or the failure was persisting a terminal
            // state): there is nothing to undo.
            return Err(AgentError::Step(reason));
        }
        let output = self.failure_output.take();
        self.deployer
            .transition_with_output(
                &mut self.deployment,
                DeploymentStatus::RollingBack,
                Some(reason.clone()),
                &reason,
                output,
            )
            .await?;

        let runtime = Arc::clone(self.manager().runtime());
        for name in [self.migration.take(), self.candidate.take()]
            .into_iter()
            .flatten()
        {
            if let Err(err) = runtime.remove_container(&name, true).await {
                self.note(format!("could not remove {name}: {err}")).await?;
            }
        }
        if self.previous_stopped
            && let Some(previous) = &self.previous
        {
            match runtime.start_container(&previous.container).await {
                Ok(()) => {
                    self.previous_stopped = false;
                    self.note(format!("started {} again", previous.container))
                        .await?;
                }
                Err(err) => {
                    self.note(format!("could not start {}: {err}", previous.container))
                        .await?;
                }
            }
        }
        if self.instance_updated {
            let instances = Arc::clone(self.manager().instances());
            let restored = match &self.previous {
                Some(previous) => instances.put(previous).await,
                None => instances.delete(self.def.service.id).await,
            };
            if let Err(err) = restored {
                self.note(format!("could not restore the live instance: {err}"))
                    .await?;
            }
        }
        if self.route_touched {
            let manager = self.manager().clone();
            if let Err(err) = manager.sync_route(&self.def).await {
                self.note(format!("could not restore the route: {err}"))
                    .await?;
            }
        }

        self.machine.transition(DeploymentStatus::Failed)?;
        let message = match &self.previous {
            Some(previous) => format!("rolled back; {} keeps serving", previous.container),
            None => "rolled back; the service was not running before".to_owned(),
        };
        self.deployer
            .transition(
                &mut self.deployment,
                DeploymentStatus::Failed,
                None,
                &message,
            )
            .await
    }
}
