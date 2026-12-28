//! Deployer tests against in-memory Docker/Caddy/prober doubles and in-memory
//! SQLite repositories.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteDeploymentRepository, SqliteInstanceRepository, SqliteProjectRepository,
    SqliteReleaseRepository, SqliteServiceRepository,
};
use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::{
    ContainerState, DeploymentRepository, InstanceRepository, ManualClock, ProjectRepository,
    ReleaseRepository, RouteTarget, SecretCipher, ServiceRepository, Upstream,
};
use zefir_domain::{
    DeployStrategy, DeployTrigger, Deployment, DeploymentId, DeploymentStatus, DomainId, EnvKey,
    Exposure, Hostname, ImageRef, Project, ProjectId, ProjectName, RegistryAuth, RegistryHost,
    Release, ReleaseId, Secret, SecretId, SecretRef, SecretScope, SecretValue, Service,
    ServiceDomain, ServiceId, ServiceInstance, ServiceName, Timestamp,
};

use super::{DeployOptions, DeployPorts, DeployRequest, Deployer, PullPolicy};
use crate::testing::{FakeProber, FakeProxy, FakeRuntime, OpLog};
use crate::{AgentError, ServiceDefinition, ServiceManager};

const ROUTE: &str = "zefir-svc-shop--api";

struct Harness {
    ops: OpLog,
    runtime: Arc<FakeRuntime>,
    proxy: Arc<FakeProxy>,
    prober: Arc<FakeProber>,
    deployments: Arc<SqliteDeploymentRepository>,
    releases: Arc<SqliteReleaseRepository>,
    instances: Arc<SqliteInstanceRepository>,
    deployer: Deployer,
    manager: ServiceManager,
    clock: Arc<ManualClock>,
    def: ServiceDefinition,
}

fn options() -> DeployOptions {
    DeployOptions {
        pull_policy: PullPolicy::IfMissing,
        readiness_timeout: Duration::from_millis(300),
        probe_interval: Duration::from_millis(1),
        drain_delay: Duration::from_millis(1),
        retained_releases: 5,
    }
}

/// A public `api` service (port 8080, one domain, one sealed secret).
fn definition(cipher: &dyn SecretCipher) -> ServiceDefinition {
    let project = Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    );
    let mut service = Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new("api").unwrap(),
        ImageRef::new("acme/api:1").unwrap(),
        Timestamp::EPOCH,
    );
    service.exposure = Exposure::Public {
        port: NonZeroU16::new(8080).unwrap(),
    };
    service.env.insert(EnvKey::new("RUST_LOG").unwrap(), "info");
    let key = EnvKey::new("DATABASE_URL").unwrap();
    service.secrets = vec![SecretRef { key: key.clone() }];
    let scope = SecretScope::Service(service.id);
    let secret = Secret {
        id: SecretId::generate(),
        sealed: cipher
            .seal(
                &SecretValue::new("postgres://u:hunter2@db/app"),
                &scope.associated_data(&key),
            )
            .unwrap(),
        scope,
        key,
        created_at: Timestamp::EPOCH,
        updated_at: Timestamp::EPOCH,
    };
    let domain = ServiceDomain {
        id: DomainId::generate(),
        service_id: service.id,
        hostname: Hostname::new("shop.example").unwrap(),
        path: None,
        created_at: Timestamp::EPOCH,
    };
    let mut def = ServiceDefinition::new(project, service).with_secrets([secret]);
    def.domains.push(domain);
    def
}

async fn harness_with(customize: impl FnOnce(&mut ServiceDefinition)) -> Harness {
    let ops = OpLog::default();
    let runtime = Arc::new(FakeRuntime::new(Arc::clone(&ops)));
    let proxy = Arc::new(FakeProxy::new(Arc::clone(&ops)));
    let prober = Arc::new(FakeProber::new(Arc::clone(&runtime)));
    let cipher = Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap()));
    let mut def = definition(cipher.as_ref());
    customize(&mut def);

    let cp = sqlite::open_in_memory(Schema::Control).await.unwrap();
    SqliteProjectRepository::new(cp.clone())
        .insert(&def.project)
        .await
        .unwrap();
    SqliteServiceRepository::new(cp.clone())
        .insert(&def.service)
        .await
        .unwrap();
    let agent = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let deployments = Arc::new(SqliteDeploymentRepository::new(cp.clone()));
    let releases = Arc::new(SqliteReleaseRepository::new(cp));
    let instances = Arc::new(SqliteInstanceRepository::new(agent));

    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_000)));
    let manager = ServiceManager::new(
        runtime.clone(),
        proxy.clone(),
        instances.clone(),
        ResourceNaming::default(),
    );
    let deployer = Deployer::new(
        manager.clone(),
        DeployPorts {
            prober: prober.clone(),
            cipher,
            releases: releases.clone(),
            deployments: deployments.clone(),
            clock: clock.clone(),
        },
        options(),
    );
    Harness {
        ops,
        runtime,
        proxy,
        prober,
        deployments,
        releases,
        instances,
        deployer,
        manager,
        clock,
        def,
    }
}

async fn harness() -> Harness {
    harness_with(|_| {}).await
}

impl Harness {
    /// Records a release and a queued deployment, like the Control Plane does.
    async fn queue(&self, image: &str) -> DeployRequest {
        let release = Release::new(
            ReleaseId::generate(),
            self.def.service.id,
            ImageRef::new(image).unwrap(),
            Timestamp::from_millis(1_000),
        );
        self.releases.insert(&release).await.unwrap();
        self.queue_release(release, DeployTrigger::Webhook).await
    }

    async fn queue_release(&self, release: Release, trigger: DeployTrigger) -> DeployRequest {
        let deployment = Deployment {
            id: DeploymentId::generate(),
            service_id: self.def.service.id,
            release_id: release.id,
            node_id: None,
            rollout_id: None,
            status: DeploymentStatus::Queued,
            trigger,
            started_at: Timestamp::from_millis(1_000),
            finished_at: None,
            error: None,
        };
        self.deployments.insert(&deployment).await.unwrap();
        DeployRequest {
            deployment,
            release,
            definition: self.def.clone(),
            registry_auth: None,
        }
    }

    async fn deploy(&self, image: &str) -> Deployment {
        self.clock.advance(Duration::from_secs(1));
        let request = self.queue(image).await;
        self.deployer.run(request).await.unwrap()
    }

    fn take_ops(&self) -> Vec<String> {
        std::mem::take(&mut *self.ops.lock().unwrap())
    }

    async fn live(&self) -> ServiceInstance {
        self.instances
            .get(self.def.service.id)
            .await
            .unwrap()
            .expect("a live instance")
    }

    async fn status_path(&self, id: DeploymentId) -> Vec<DeploymentStatus> {
        let mut path: Vec<_> = self
            .deployments
            .events(id)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.status)
            .collect();
        path.dedup();
        path
    }

    fn upstream(&self) -> RouteTarget {
        self.proxy.route(ROUTE).unwrap().target
    }
}

fn upstream_to(container: &str) -> RouteTarget {
    RouteTarget::Upstreams(vec![Upstream::new(
        container,
        NonZeroU16::new(8080).unwrap(),
    )])
}

fn position(ops: &[String], prefix: &str) -> usize {
    ops.iter()
        .position(|op| op.starts_with(prefix))
        .unwrap_or_else(|| panic!("no `{prefix}` in {ops:#?}"))
}

#[tokio::test]
async fn first_deploy_starts_a_candidate_routes_it_and_records_the_release() {
    let h = harness().await;
    h.runtime
        .state
        .lock()
        .unwrap()
        .digests
        .insert("acme/api:1".into(), "acme/api@sha256:aa".into());

    let done = h.deploy("acme/api:1").await;

    assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
    assert!(done.finished_at.is_some());
    assert_eq!(
        h.status_path(done.id).await,
        [
            DeploymentStatus::Pulling,
            DeploymentStatus::StartingCandidate,
            DeploymentStatus::Probing,
            DeploymentStatus::CuttingOver,
            DeploymentStatus::Draining,
            DeploymentStatus::Succeeded,
        ]
    );
    assert_eq!(
        h.deployments.get(done.id).await.unwrap().unwrap(),
        done,
        "every transition is persisted"
    );

    let live = h.live().await;
    assert!(live.container.starts_with("zefir-shop--api-"));
    assert_eq!(live.release_id, done.release_id);
    assert_eq!(h.upstream(), upstream_to(&live.container));
    assert!(
        *h.prober.probes.lock().unwrap() >= 3,
        "3 consecutive probes"
    );

    let release = h.releases.get(done.release_id).await.unwrap().unwrap();
    assert!(release.deployed_at.is_some());
    assert_eq!(
        release.digest.as_ref().map(ImageRef::as_str),
        Some("acme/api@sha256:aa")
    );

    // Networks: project network plus edge for a public service.
    let networks: Vec<_> = h
        .runtime
        .state
        .lock()
        .unwrap()
        .networks
        .iter()
        .map(|n| n.name.clone())
        .collect();
    assert_eq!(networks, ["zefir-p-shop", "zefir-edge"]);

    let container = h.runtime.container(&live.container).unwrap();
    let spec = &container.spec;
    assert_eq!(container.state, ContainerState::Running);
    let attached: Vec<_> = spec.networks.iter().map(|n| n.network.as_str()).collect();
    assert_eq!(attached, ["zefir-p-shop", "zefir-edge"]);
    assert_eq!(spec.networks[0].aliases, ["api"]);
    assert!(
        spec.published_ports.is_empty(),
        "never publishes host ports"
    );
    assert_eq!(
        spec.labels.get(labels::DEPLOYMENT),
        Some(&done.id.to_string())
    );
    assert_eq!(
        spec.labels.get(labels::ROLE).map(String::as_str),
        Some(labels::ROLE_SERVICE)
    );
    // The secret was decrypted into the environment, and never shows in `Debug`.
    let env: Vec<_> = spec.env.iter().collect();
    assert!(env.contains(&(
        &EnvKey::new("DATABASE_URL").unwrap(),
        "postgres://u:hunter2@db/app"
    )));
    assert!(!format!("{spec:?}").contains("hunter2"));
}

#[tokio::test]
async fn update_cuts_over_before_draining_the_old_container() {
    let h = harness().await;
    let v1 = h.deploy("acme/api:1").await;
    let old = h.live().await.container;
    h.take_ops();

    let v2 = h.deploy("acme/api:2").await;
    assert_eq!(v2.status, DeploymentStatus::Succeeded, "{:?}", v2.error);
    let new = h.live().await.container;
    assert_ne!(old, new);

    let ops = h.take_ops();
    let start_new = position(&ops, &format!("start {new}"));
    let switch = position(&ops, &format!("switch {new}:8080"));
    let stop_old = position(&ops, &format!("stop {old} grace=20s"));
    let remove_old = position(&ops, &format!("remove {old}"));
    assert!(
        start_new < switch && switch < stop_old && stop_old < remove_old,
        "{ops:#?}"
    );
    assert!(
        !ops.iter().any(|op| op.starts_with("route ")),
        "an existing route is switched, not replaced: {ops:#?}"
    );
    assert_eq!(h.upstream(), upstream_to(&new));
    assert_eq!(h.runtime.names(), [new]);

    let deployed = h.releases.list_deployed(h.def.service.id, 5).await.unwrap();
    assert_eq!(
        deployed.iter().map(|r| r.id).collect::<Vec<_>>(),
        [v2.release_id, v1.release_id]
    );
}

#[tokio::test]
async fn failed_probe_removes_the_candidate_and_leaves_the_old_release_untouched() {
    let h = harness().await;
    h.deploy("acme/api:1").await;
    let old = h.live().await;
    h.prober
        .unhealthy_images
        .lock()
        .unwrap()
        .insert("acme/api:2".into());
    h.take_ops();

    let failed = h.deploy("acme/api:2").await;

    assert_eq!(failed.status, DeploymentStatus::Failed);
    let error = failed.error.clone().unwrap();
    assert!(
        error.contains("not ready") && error.contains("503"),
        "{error}"
    );
    assert_eq!(
        h.status_path(failed.id).await,
        [
            DeploymentStatus::Pulling,
            DeploymentStatus::StartingCandidate,
            DeploymentStatus::Probing,
            DeploymentStatus::RollingBack,
            DeploymentStatus::Failed,
        ]
    );
    let ops = h.take_ops();
    assert!(
        !ops.iter().any(|op| op.contains(&old.container)),
        "the old container is never touched: {ops:#?}"
    );
    assert!(!ops.iter().any(|op| op.starts_with("switch")), "{ops:#?}");
    assert_eq!(h.runtime.names(), std::slice::from_ref(&old.container));
    assert_eq!(
        h.runtime.container(&old.container).unwrap().state,
        ContainerState::Running
    );
    assert_eq!(h.live().await, old);
    assert_eq!(h.upstream(), upstream_to(&old.container));
    let release = h.releases.get(failed.release_id).await.unwrap().unwrap();
    assert_eq!(release.deployed_at, None, "never a rollback target");
}

#[tokio::test]
async fn candidate_that_exits_fails_fast() {
    let h = harness().await;
    h.runtime
        .state
        .lock()
        .unwrap()
        .crashing_images
        .insert("acme/api:1".into());
    let failed = h.deploy("acme/api:1").await;
    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert!(failed.error.unwrap().contains("exited with code 1"));
    assert_eq!(h.runtime.names(), Vec::<String>::new());
    assert_eq!(h.instances.get(h.def.service.id).await.unwrap(), None);
    assert_eq!(*h.prober.probes.lock().unwrap(), 0);
}

#[tokio::test]
async fn migrations_run_to_completion_before_the_candidate_starts() {
    let h = harness_with(|def| {
        def.service.migrate_cmd = Some(vec!["./migrate".into(), "up".into()]);
    })
    .await;
    let done = h.deploy("acme/api:1").await;
    assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
    assert!(
        h.status_path(done.id)
            .await
            .contains(&DeploymentStatus::Migrating)
    );

    let ops = h.take_ops();
    let migration = ops
        .iter()
        .find_map(|op| op.strip_prefix("create "))
        .unwrap()
        .to_owned();
    assert!(migration.starts_with("zefir-shop--api-m"), "{migration}");
    let candidate = h.live().await.container;
    assert!(
        position(&ops, &format!("wait {migration}"))
            < position(&ops, &format!("remove {migration}"))
            && position(&ops, &format!("remove {migration}"))
                < position(&ops, &format!("create {candidate}")),
        "{ops:#?}"
    );
    assert_eq!(h.runtime.names(), [candidate]);
}

#[tokio::test]
async fn migration_specs_share_image_environment_and_networks() {
    let h = harness_with(|def| {
        def.service.migrate_cmd = Some(vec!["./migrate".into()]);
    })
    .await;
    let request = h.queue("acme/api:1").await;
    let def = request.definition.clone();
    let spec = crate::spec::container_spec(
        &ResourceNaming::default(),
        h.deployer.cipher.as_ref(),
        &def,
        &crate::spec::ContainerPlan {
            name: "zefir-shop--api-mx",
            image: &request.release.image,
            role: crate::ContainerRole::Migration,
            deployment: request.deployment.id,
            release: request.release.id,
        },
    )
    .unwrap();
    assert_eq!(spec.cmd, Some(vec!["./migrate".to_owned()]));
    assert_eq!(spec.image.as_str(), "acme/api:1");
    assert_eq!(spec.networks.len(), 2);
    assert!(spec.env.iter().any(|(k, _)| k.as_str() == "DATABASE_URL"));
    assert_eq!(
        spec.labels.get(labels::ROLE).map(String::as_str),
        Some(labels::ROLE_MIGRATION)
    );
}

#[tokio::test]
async fn service_containers_run_the_command_and_migrations_keep_their_own() {
    let h = harness_with(|def| {
        def.service.command = Some(vec!["serve".into(), "--port=8080".into()]);
        def.service.migrate_cmd = Some(vec!["./migrate".into()]);
    })
    .await;
    let done = h.deploy("acme/api:1").await;
    assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
    let specs: Vec<_> = h
        .runtime
        .state
        .lock()
        .unwrap()
        .containers
        .values()
        .map(|c| c.spec.clone())
        .collect();
    let live = specs
        .iter()
        .find(|s| s.labels.get(labels::ROLE).map(String::as_str) == Some(labels::ROLE_SERVICE))
        .expect("a service container");
    assert_eq!(
        live.cmd,
        Some(vec!["serve".to_owned(), "--port=8080".to_owned()])
    );
    assert!(
        specs
            .iter()
            .filter(
                |s| s.labels.get(labels::ROLE).map(String::as_str) == Some(labels::ROLE_MIGRATION)
            )
            .all(|s| s.cmd == Some(vec!["./migrate".to_owned()])),
        "migrations run the migration command"
    );
}

#[tokio::test]
async fn candidates_and_migrations_mount_the_service_volumes() {
    let volumes = vec![
        zefir_domain::Volume {
            source: "pgdata".parse().unwrap(),
            target: "/var/lib/data".parse().unwrap(),
            read_only: false,
        },
        zefir_domain::Volume {
            source: "/srv/acme/config".parse().unwrap(),
            target: "/config".parse().unwrap(),
            read_only: true,
        },
    ];
    let expected = volumes.clone();
    let h = harness_with(move |def| {
        def.service.migrate_cmd = Some(vec!["./migrate".into()]);
        def.service.volumes = volumes;
    })
    .await;
    let done = h.deploy("acme/api:1").await;
    assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
    let candidate = h.runtime.container(&h.live().await.container).unwrap();
    assert_eq!(candidate.spec.volumes, expected);
    assert_eq!(
        candidate.spec.mounts,
        Vec::new(),
        "no infrastructure mounts"
    );

    let request = h.queue("acme/api:2").await;
    let migration = crate::spec::container_spec(
        &ResourceNaming::default(),
        h.deployer.cipher.as_ref(),
        &request.definition,
        &crate::spec::ContainerPlan {
            name: "zefir-shop--api-mx",
            image: &request.release.image,
            role: crate::ContainerRole::Migration,
            deployment: request.deployment.id,
            release: request.release.id,
        },
    )
    .unwrap();
    assert_eq!(migration.volumes, expected);
}

#[tokio::test]
async fn a_refused_bind_mount_fails_the_deployment_before_any_container() {
    let h = harness_with(|def| {
        def.service.volumes = vec![zefir_domain::Volume {
            source: "/var/run/docker.sock".parse().unwrap(),
            target: "/var/run/docker.sock".parse().unwrap(),
            read_only: true,
        }];
    })
    .await;
    let failed = h.deploy("acme/api:1").await;
    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert!(
        failed
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("never mounted"),
        "{:?}",
        failed.error
    );
    assert_eq!(h.runtime.names(), Vec::<String>::new());
}

#[tokio::test]
async fn failed_migration_aborts_before_any_candidate() {
    let h = harness_with(|def| {
        def.service.migrate_cmd = Some(vec!["./migrate".into()]);
    })
    .await;
    h.runtime.state.lock().unwrap().migration_exit = 3;
    let failed = h.deploy("acme/api:1").await;
    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert!(
        failed
            .error
            .unwrap()
            .contains("migration command exited with code 3")
    );
    let ops = h.take_ops();
    assert_eq!(
        ops.iter().filter(|op| op.starts_with("create ")).count(),
        1,
        "only the migration container: {ops:#?}"
    );
    assert_eq!(h.runtime.names(), Vec::<String>::new());
    assert_eq!(h.proxy.route(ROUTE), None, "the route was never touched");
}

fn output_lines(lines: &[&str]) -> Vec<zefir_domain::ports::LogLine> {
    lines
        .iter()
        .map(|line| zefir_domain::ports::LogLine {
            stream: zefir_domain::ports::LogStream::Stderr,
            message: format!("{line}\n"),
            at: None,
        })
        .collect()
}

impl Harness {
    fn set_role_output(&self, role: &str, lines: &[&str]) {
        self.runtime
            .state
            .lock()
            .unwrap()
            .role_logs
            .insert(role.to_owned(), output_lines(lines));
    }

    /// The output attached to the deployment's events, by status.
    async fn outputs(&self, id: DeploymentId) -> Vec<(DeploymentStatus, String)> {
        self.deployments
            .events(id)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|e| e.output.map(|o| (e.status, o)))
            .collect()
    }
}

#[tokio::test]
async fn a_failed_migration_attaches_its_redacted_output() {
    let h = harness_with(|def| {
        def.service.migrate_cmd = Some(vec!["npm run migrations:run:prod".into()]);
    })
    .await;
    h.runtime.state.lock().unwrap().migration_exit = 1;
    let mut lines: Vec<String> = (1..=60).map(|i| format!("noise {i}")).collect();
    lines.push("connecting to postgres://u:hunter2@db/app".into());
    lines.push("Error: relation \"users\" does not exist".into());
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    h.set_role_output(labels::ROLE_MIGRATION, &refs);

    let failed = h.deploy("acme/api:1").await;

    assert_eq!(failed.status, DeploymentStatus::Failed);
    let outputs = h.outputs(failed.id).await;
    assert_eq!(outputs.len(), 1, "{outputs:?}");
    let (status, output) = &outputs[0];
    assert_eq!(*status, DeploymentStatus::RollingBack);
    assert!(
        output.ends_with("Error: relation \"users\" does not exist"),
        "{output}"
    );
    assert!(output.contains("connecting to ***"), "{output}");
    assert!(
        !output.contains("hunter2"),
        "the secret never appears: {output}"
    );
    assert_eq!(output.lines().count(), 50, "the last 50 lines");
    assert!(output.starts_with("noise 13\n"), "{output}");
    assert_eq!(h.runtime.names(), Vec::<String>::new(), "still removed");
}

#[tokio::test]
async fn a_successful_migration_attaches_no_output() {
    let h = harness_with(|def| {
        def.service.migrate_cmd = Some(vec!["./migrate".into()]);
    })
    .await;
    h.set_role_output(labels::ROLE_MIGRATION, &["migrated 3 tables"]);
    let ok = h.deploy("acme/api:1").await;
    assert_eq!(ok.status, DeploymentStatus::Succeeded);
    assert_eq!(h.outputs(ok.id).await, []);
}

#[tokio::test]
async fn a_candidate_that_never_gets_ready_attaches_its_output() {
    let h = harness().await;
    h.runtime
        .state
        .lock()
        .unwrap()
        .crashing_images
        .insert("acme/api:1".into());
    h.set_role_output(
        labels::ROLE_SERVICE,
        &[
            "listening",
            "panic: DATABASE_URL=postgres://u:hunter2@db/app refused",
        ],
    );
    let failed = h.deploy("acme/api:1").await;
    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert_eq!(
        h.outputs(failed.id).await,
        [(
            DeploymentStatus::RollingBack,
            "listening\npanic: DATABASE_URL=*** refused".to_owned()
        )]
    );

    let h = harness().await;
    h.prober
        .unhealthy_images
        .lock()
        .unwrap()
        .insert("acme/api:1".into());
    h.set_role_output(labels::ROLE_SERVICE, &["waiting for the database"]);
    let failed = h.deploy("acme/api:1").await;
    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert_eq!(
        h.outputs(failed.id).await,
        [(
            DeploymentStatus::RollingBack,
            "waiting for the database".to_owned()
        )]
    );
}

fn ghcr_auth(token: &str) -> RegistryAuth {
    RegistryAuth {
        host: RegistryHost::new("ghcr.io").unwrap(),
        username: "acme-bot".to_owned(),
        password: SecretValue::new(token),
    }
}

impl Harness {
    /// Deploys `image` with `auth` as the request's registry credential.
    async fn deploy_with(&self, image: &str, auth: Option<RegistryAuth>) -> Deployment {
        self.clock.advance(Duration::from_secs(1));
        let mut request = self.queue(image).await;
        request.registry_auth = auth;
        self.deployer.run(request).await.unwrap()
    }

    fn make_private(&self, image: &str, auth: RegistryAuth) {
        self.runtime
            .state
            .lock()
            .unwrap()
            .private_images
            .insert(image.to_owned(), auth);
    }

    fn pull_auths(&self) -> Vec<Option<RegistryAuth>> {
        self.runtime.state.lock().unwrap().pull_auths.clone()
    }

    async fn messages(&self, id: DeploymentId) -> String {
        self.deployments
            .events(id)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.message)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[tokio::test]
async fn private_images_are_pulled_with_the_registry_credential() {
    let h = harness().await;
    let image = "ghcr.io/acme/api:1";
    h.make_private(image, ghcr_auth("ghp_canary-token"));

    let done = h
        .deploy_with(image, Some(ghcr_auth("ghp_canary-token")))
        .await;

    assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
    assert_eq!(h.pull_auths(), [Some(ghcr_auth("ghp_canary-token"))]);
    let messages = h.messages(done.id).await;
    assert!(
        messages.contains("authenticating to registry ghcr.io"),
        "{messages}"
    );
    assert!(!messages.contains("ghp_canary-token"), "{messages}");
    assert!(!messages.contains("acme-bot"), "{messages}");
}

#[tokio::test]
async fn private_images_fail_without_a_credential_and_touch_nothing() {
    let h = harness().await;
    let image = "ghcr.io/acme/api:1";
    h.make_private(image, ghcr_auth("ghp_token"));

    let failed = h.deploy_with(image, None).await;

    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert!(failed.error.unwrap().contains("unauthorized"));
    assert_eq!(h.pull_auths(), [None]);
    assert_eq!(h.runtime.names(), Vec::<String>::new());
}

#[tokio::test]
async fn a_credential_for_another_registry_is_never_sent() {
    let h = harness().await;
    let image = "ghcr.io/acme/api:1";
    h.make_private(image, ghcr_auth("ghp_token"));
    let hub = RegistryAuth {
        host: RegistryHost::docker_hub(),
        ..ghcr_auth("hub-token")
    };

    let failed = h.deploy_with(image, Some(hub.clone())).await;
    assert_eq!(failed.status, DeploymentStatus::Failed);
    // A public Docker Hub image gets the Docker Hub credential.
    let done = h.deploy_with("acme/api:2", Some(hub.clone())).await;
    assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);

    assert_eq!(h.pull_auths(), [None, Some(hub)]);
}

#[tokio::test]
async fn nothing_is_pulled_when_the_image_is_present_or_the_policy_forbids_it() {
    let h = harness().await;
    let image = "ghcr.io/acme/api:1";
    h.runtime
        .state
        .lock()
        .unwrap()
        .images
        .insert(image.to_owned());
    // `if-missing` and a local image: the credential is not needed.
    let done = h.deploy_with(image, Some(ghcr_auth("ghp_token"))).await;
    assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
    assert_eq!(h.pull_auths(), Vec::<Option<RegistryAuth>>::new());
}

#[tokio::test]
async fn pull_failures_touch_nothing() {
    let h = harness().await;
    h.runtime
        .state
        .lock()
        .unwrap()
        .unpullable
        .insert("acme/api:404".into());
    let failed = h.deploy("acme/api:404").await;
    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert!(failed.error.unwrap().contains("not found"));
    assert_eq!(h.runtime.names(), Vec::<String>::new());
}

#[tokio::test]
async fn proxy_failure_during_cutover_rolls_back_to_the_old_container() {
    let h = harness().await;
    h.deploy("acme/api:1").await;
    let old = h.live().await;
    *h.proxy.fail_switch.lock().unwrap() = true;

    let failed = h.deploy("acme/api:2").await;

    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert!(failed.error.unwrap().contains("caddy is down"));
    assert_eq!(h.live().await, old);
    assert_eq!(h.runtime.names(), std::slice::from_ref(&old.container));
    assert_eq!(h.upstream(), upstream_to(&old.container));
}

#[tokio::test]
async fn old_release_images_are_pruned_beyond_the_retention_window() {
    let h = harness().await;
    for version in 1..=7 {
        let done = h.deploy(&format!("acme/api:{version}")).await;
        assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
    }
    let removed: Vec<_> = h
        .take_ops()
        .into_iter()
        .filter_map(|op| op.strip_prefix("remove-image ").map(str::to_owned))
        .collect();
    assert_eq!(removed, ["acme/api:1", "acme/api:2"]);
    let images = h.runtime.state.lock().unwrap().images.clone();
    assert_eq!(
        images.into_iter().collect::<Vec<_>>(),
        [
            "acme/api:3",
            "acme/api:4",
            "acme/api:5",
            "acme/api:6",
            "acme/api:7"
        ]
    );
}

#[tokio::test]
async fn pruning_never_removes_live_images_and_only_targets_zefir_dangling_images() {
    let h = harness().await;
    let done = h.deploy("acme/api:1").await;
    let ops = h.take_ops();
    assert!(
        ops.iter()
            .any(|op| op.contains("dev.zefir.managed") && op.contains("dangling=true")),
        "{ops:#?}"
    );

    // Even with a retention window of zero, the live image is kept.
    let deployer = Deployer {
        options: DeployOptions {
            retained_releases: 0,
            ..options()
        },
        ..h.deployer.clone()
    };
    deployer.prune(&h.def, &done).await.unwrap();
    assert!(
        !h.take_ops().iter().any(|op| op.starts_with("remove-image")),
        "the live image is retained"
    );
    assert!(
        h.runtime
            .state
            .lock()
            .unwrap()
            .images
            .contains("acme/api:1")
    );
}

#[tokio::test]
async fn manual_rollback_deploys_the_previous_release_digest() {
    let h = harness().await;
    h.runtime
        .state
        .lock()
        .unwrap()
        .digests
        .insert("acme/api:1".into(), "acme/api@sha256:aa".into());
    let v1 = h.deploy("acme/api:1").await;
    h.deploy("acme/api:2").await;

    let previous = h.releases.get(v1.release_id).await.unwrap().unwrap();
    h.runtime
        .state
        .lock()
        .unwrap()
        .images
        .insert("acme/api@sha256:aa".into());
    h.clock.advance(Duration::from_secs(1));
    let request = h.queue_release(previous, DeployTrigger::Rollback).await;
    let rolled_back = h.deployer.run(request).await.unwrap();

    assert_eq!(rolled_back.status, DeploymentStatus::Succeeded);
    let live = h.live().await;
    assert_eq!(live.image.as_str(), "acme/api@sha256:aa");
    assert_eq!(live.release_id, v1.release_id);
    let latest = h.releases.list_deployed(h.def.service.id, 1).await.unwrap();
    assert_eq!(
        latest[0].id, v1.release_id,
        "the rollback target is live again"
    );
}

#[tokio::test]
async fn invalid_requests_touch_nothing() {
    let h = harness().await;
    let mut request = h.queue("acme/api:1").await;
    request.definition.secrets.clear();
    let failed = h.deployer.run(request.clone()).await.unwrap();
    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert!(failed.error.unwrap().contains("DATABASE_URL"));
    assert_eq!(
        h.deployments.list_active().await.unwrap(),
        [],
        "lock released"
    );

    // A deployment that is not queued is refused outright.
    request.deployment.status = DeploymentStatus::Pulling;
    let err = h.deployer.run(request).await.unwrap_err();
    assert!(matches!(err, AgentError::Invalid(_)), "{err:?}");
    assert_eq!(h.take_ops(), Vec::<String>::new());
}

#[tokio::test]
async fn a_deployment_fails_while_the_service_has_a_backup_running() {
    let h = harness().await;
    h.deploy("acme/api:1").await;
    let live = h.live().await;
    h.take_ops();
    let request = h.queue("acme/api:2").await;
    let job = h.manager.try_begin_job(h.def.service.id).unwrap();
    let failed = h.deployer.run(request).await.unwrap();
    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert!(failed.error.unwrap().contains("backup or restore"));
    assert_eq!(h.live().await.container, live.container);
    assert!(!h.manager.is_deploying(h.def.service.id));
    drop(job);
    h.deploy("acme/api:2").await;
}

#[tokio::test]
async fn recovery_removes_orphans_and_fails_interrupted_deployments() {
    let h = harness().await;
    h.deploy("acme/api:1").await;
    let live = h.live().await;

    // Simulate a crash while probing a candidate.
    let mut request = h.queue("acme/api:2").await;
    for status in [
        DeploymentStatus::Pulling,
        DeploymentStatus::StartingCandidate,
        DeploymentStatus::Probing,
    ] {
        request
            .deployment
            .transition(status, Timestamp::from_millis(2_000), None)
            .unwrap();
    }
    h.deployments.update(&request.deployment).await.unwrap();
    let orphan = {
        let mut spec = h.runtime.container(&live.container).unwrap().spec;
        spec.name = "zefir-shop--api-orphan0001".into();
        spec
    };
    h.runtime.insert(orphan, ContainerState::Running);

    let recovered = h
        .deployer
        .recover(request.deployment, &h.def)
        .await
        .unwrap();

    assert_eq!(recovered.status, DeploymentStatus::Failed);
    assert_eq!(
        recovered.error.as_deref(),
        Some("interrupted by an agent restart")
    );
    assert_eq!(h.runtime.names(), std::slice::from_ref(&live.container));
    assert_eq!(h.upstream(), upstream_to(&live.container));
    assert_eq!(h.deployments.list_active().await.unwrap(), []);
}

#[tokio::test]
async fn recovery_completes_deployments_that_already_cut_over() {
    let h = harness().await;
    h.deploy("acme/api:1").await;
    let old = h.live().await;

    // Simulate a crash while draining: the candidate is already live.
    let mut request = h.queue("acme/api:2").await;
    for status in [
        DeploymentStatus::Pulling,
        DeploymentStatus::StartingCandidate,
        DeploymentStatus::Probing,
        DeploymentStatus::CuttingOver,
        DeploymentStatus::Draining,
    ] {
        request
            .deployment
            .transition(status, Timestamp::from_millis(2_000), None)
            .unwrap();
    }
    h.deployments.update(&request.deployment).await.unwrap();
    let mut spec = h.runtime.container(&old.container).unwrap().spec;
    spec.name = "zefir-shop--api-new0000001".into();
    h.runtime.insert(spec, ContainerState::Running);
    let new = ServiceInstance {
        container: "zefir-shop--api-new0000001".into(),
        release_id: request.release.id,
        ..old.clone()
    };
    h.instances.put(&new).await.unwrap();

    let recovered = h
        .deployer
        .recover(request.deployment, &h.def)
        .await
        .unwrap();

    assert_eq!(recovered.status, DeploymentStatus::Succeeded);
    assert_eq!(
        h.runtime.names(),
        std::slice::from_ref(&new.container),
        "old drained"
    );
}

async fn stop_first() -> Harness {
    harness_with(|def| def.service.deploy_strategy = DeployStrategy::StopFirst).await
}

#[tokio::test]
async fn stop_first_stops_the_old_container_before_starting_the_new_one() {
    let h = stop_first().await;
    h.deploy("acme/api:1").await;
    let old = h.live().await.container;
    h.take_ops();

    let v2 = h.deploy("acme/api:2").await;
    assert_eq!(v2.status, DeploymentStatus::Succeeded, "{:?}", v2.error);
    let new = h.live().await.container;
    let ops = h.take_ops();
    let stop_old = position(&ops, &format!("stop {old} grace=20s"));
    let create_new = position(&ops, &format!("create {new}"));
    let switch = position(&ops, &format!("switch {new}:8080"));
    let remove_old = position(&ops, &format!("remove {old}"));
    assert!(
        stop_old < create_new && create_new < switch && switch < remove_old,
        "{ops:#?}"
    );
    assert_eq!(h.runtime.names(), std::slice::from_ref(&new));
    assert_eq!(h.upstream(), upstream_to(&new));
    let events: Vec<String> = h
        .deployments
        .events(v2.id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.message)
        .collect();
    assert!(
        events.iter().any(|m| m.starts_with("stop-first: stopping")),
        "{events:#?}"
    );
}

#[tokio::test]
async fn stop_first_without_a_live_container_just_starts() {
    let h = stop_first().await;
    let done = h.deploy("acme/api:1").await;
    assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
    assert!(!h.take_ops().iter().any(|op| op.starts_with("stop ")));
}

#[tokio::test]
async fn a_failed_stop_first_deployment_starts_the_old_container_again() {
    let h = stop_first().await;
    h.deploy("acme/api:1").await;
    let old = h.live().await;
    h.prober
        .unhealthy_images
        .lock()
        .unwrap()
        .insert("acme/api:2".into());
    h.take_ops();

    let failed = h.deploy("acme/api:2").await;

    assert_eq!(failed.status, DeploymentStatus::Failed);
    let ops = h.take_ops();
    let stop_old = position(&ops, &format!("stop {}", old.container));
    let start_old = ops
        .iter()
        .rposition(|op| *op == format!("start {}", old.container))
        .unwrap_or_else(|| panic!("old container not started again: {ops:#?}"));
    assert!(stop_old < start_old, "{ops:#?}");
    assert_eq!(h.runtime.names(), std::slice::from_ref(&old.container));
    assert_eq!(
        h.runtime.container(&old.container).unwrap().state,
        ContainerState::Running
    );
    assert_eq!(h.live().await, old);
    assert_eq!(h.upstream(), upstream_to(&old.container));
}

#[tokio::test]
async fn recovery_starts_a_live_container_a_stop_first_deployment_stopped() {
    let h = stop_first().await;
    h.deploy("acme/api:1").await;
    let live = h.live().await;
    // Crash after stopping the live container, while probing the candidate.
    let mut request = h.queue("acme/api:2").await;
    for status in [
        DeploymentStatus::Pulling,
        DeploymentStatus::StartingCandidate,
        DeploymentStatus::Probing,
    ] {
        request
            .deployment
            .transition(status, Timestamp::from_millis(2_000), None)
            .unwrap();
    }
    h.deployments.update(&request.deployment).await.unwrap();
    {
        let mut state = h.runtime.state.lock().unwrap();
        let container = state.containers.get_mut(&live.container).unwrap();
        container.state = ContainerState::Exited;
    }

    let recovered = h
        .deployer
        .recover(request.deployment, &h.def)
        .await
        .unwrap();

    assert_eq!(recovered.status, DeploymentStatus::Failed);
    assert_eq!(
        h.runtime.container(&live.container).unwrap().state,
        ContainerState::Running
    );
    let events: Vec<String> = h
        .deployments
        .events(recovered.id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.message)
        .collect();
    assert!(
        events
            .iter()
            .any(|m| m.contains("started") && m.contains("stop-first")),
        "{events:#?}"
    );
}

/// A release of an image built on this node: the tag as the requested image,
/// the image id as its digest (what the Control Plane records, plan 0009).
fn built_release(def: &ServiceDefinition, id: &str) -> Release {
    let mut release = Release::new(
        ReleaseId::generate(),
        def.service.id,
        ImageRef::new("zefir-build/shop/api:0123456789ab").unwrap(),
        Timestamp::from_millis(1_000),
    );
    release.digest = Some(ImageRef::image_id(id).unwrap());
    release
}

#[tokio::test]
async fn locally_built_images_are_never_pulled() {
    let h = harness().await;
    let id = format!("sha256:{}", "ab".repeat(32));
    h.runtime.state.lock().unwrap().images.insert(id.clone());
    let release = built_release(&h.def, &id);
    h.releases.insert(&release).await.unwrap();
    h.clock.advance(Duration::from_secs(1));
    let request = h
        .queue_release(release.clone(), DeployTrigger::Webhook)
        .await;

    let done = h.deployer.run(request).await.unwrap();

    assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
    assert!(
        !h.take_ops().iter().any(|op| op.starts_with("pull ")),
        "a local build must not be pulled"
    );
    assert_eq!(h.live().await.image.as_str(), id);
    let stored = h.releases.get(release.id).await.unwrap().unwrap();
    assert_eq!(
        stored.digest.as_ref().map(ImageRef::as_str),
        Some(id.as_str())
    );
    assert!(h.messages(done.id).await.contains("not pulled"));
}

#[tokio::test]
async fn a_missing_local_build_fails_without_pulling() {
    let h = harness().await;
    let release = built_release(&h.def, &format!("sha256:{}", "cd".repeat(32)));
    h.releases.insert(&release).await.unwrap();
    h.clock.advance(Duration::from_secs(1));
    let request = h.queue_release(release, DeployTrigger::Manual).await;

    let failed = h.deployer.run(request).await.unwrap();

    assert_eq!(failed.status, DeploymentStatus::Failed);
    assert!(failed.error.unwrap().contains("missing on this node"));
    assert!(!h.take_ops().iter().any(|op| op.starts_with("pull ")));
    assert_eq!(h.runtime.names(), Vec::<String>::new());
}
