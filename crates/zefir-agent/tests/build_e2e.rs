//! End-to-end test of a service built on the server (plan 0009): a GitHub-like
//! source archive (a local fixture, no network) is built with BuildKit and a
//! build secret, then deployed blue-green behind the test Caddy, pinned by its
//! image id and never pulled.
//!
//! Run with `cargo test -p zefir-agent --test build_e2e -- --ignored`. The
//! image is tagged under `zefir-build/<run prefix>/` and labeled with the run's
//! labels; the scope removes it, and the build cache records the build created
//! are pruned (only those).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zefir_adapters::caddy::CaddyGateway;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::docker::{BuilderMode, ClassicLimits, DockerBuilder};
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, Schema, SqliteDeploymentRepository, SqliteInstanceRepository, SqliteProjectRepository,
    SqliteReleaseRepository, SqliteServiceRepository,
};
use zefir_adapters::test_support::{
    TestScope, WHOAMI, build_cache_ids, github_archive, prune_build_cache_since, wait_for_https,
};
use zefir_agent::{
    DeployOptions, DeployPorts, DeployRequest, Deployer, PullPolicy, ServiceDefinition,
    ServiceManager,
};
use zefir_domain::naming::labels;
use zefir_domain::ports::{
    BuildLogSink, BuildSpec, Clock, ContainerRuntime, DeploymentRepository, ImageBuilder, Labels,
    NetworkSpec, ProjectRepository, ProxyGateway, ReleaseRepository, ServiceRepository,
};
use zefir_domain::{
    CommitSha, DeployTrigger, Deployment, DeploymentId, DeploymentStatus, DomainId, Exposure,
    Hostname, ProbeSpec, Project, ProjectId, ProjectName, Release, ReleaseId, RepoPath,
    SecretValue, Service, ServiceDomain, ServiceId, ServiceName, Timestamp, build_tag,
};

const HOST: &str = "built.zefir.test";
const SECRET: &str = "s3cret-build-token";

const DOCKERFILE: &str = "\
# No `# syntax=` line on purpose: no frontend image is pulled. The secret is
# checked by length so its value never appears in the Dockerfile.
FROM busybox:latest AS check
ARG GREETING=unset
RUN --mount=type=secret,id=BUILD_TOKEN \\
    test \"$(wc -c < /run/secrets/BUILD_TOKEN)\" -eq 18 \\
    && echo \"$GREETING\" > /greeting && echo secret-checked
FROM traefik/whoami:v1.10
COPY --from=check /greeting /greeting
";

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl BuildLogSink for Lines {
    fn line(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_owned());
    }
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn a_server_build_is_deployed_behind_caddy_without_a_pull() {
    let scope = TestScope::new();
    let docker = scope.docker.clone();
    let cache_before = build_cache_ids(&docker).await;
    scope
        .run(async |scope| {
            scope.ensure_image(WHOAMI).await;
            scope.ensure_image("busybox:latest").await;

            // --- Build -------------------------------------------------------
            let work = tempfile::tempdir().unwrap();
            let archive = github_archive(
                work.path(),
                &[
                    ("README.md", "not in the context"),
                    ("app/Dockerfile", DOCKERFILE),
                    ("app/index.txt", "hello"),
                ],
            );
            let project = ProjectName::new(scope.prefix.as_str()).unwrap();
            let sha = CommitSha::new("0123456789abcdef0123456789abcdef01234567").unwrap();
            let tag = build_tag(&project, &ServiceName::new("web").unwrap(), &sha).unwrap();
            let mut build_labels = scope.labels();
            build_labels.insert(labels::MANAGED.to_owned(), "true".to_owned());
            build_labels.insert(labels::BUILD.to_owned(), "e2e".to_owned());
            let spec = BuildSpec {
                source_archive: archive,
                work_dir: work.path().to_path_buf(),
                context: RepoPath::new("app").unwrap(),
                dockerfile: "Dockerfile".to_owned(),
                tag: tag.clone(),
                labels: build_labels,
                build_args: BTreeMap::from([("GREETING".to_owned(), "hi there".to_owned())]),
                max_context_bytes: 1 << 20,
            };
            let builder = DockerBuilder::new(
                scope.docker.clone(),
                BuilderMode::BuildKit,
                ClassicLimits::default(),
            );
            let secrets = BTreeMap::from([("BUILD_TOKEN".to_owned(), SecretValue::new(SECRET))]);
            let log = Lines::default();
            let built = builder.build(&spec, &secrets, &log).await;
            let lines = log.0.lock().unwrap().clone();
            let image_id = built.unwrap_or_else(|e| panic!("build failed: {e}\n{lines:#?}"));
            assert!(image_id.is_local_build());
            assert!(
                lines.iter().any(|l| l.contains("secret-checked")),
                "{lines:#?}"
            );
            assert!(
                !lines.iter().any(|l| l.contains(SECRET)),
                "the secret leaked"
            );
            let inspect = scope
                .docker
                .inspect_image(
                    tag.as_str(),
                    None::<bollard::query_parameters::InspectImageOptions>,
                )
                .await
                .unwrap();
            assert_eq!(inspect.id.as_deref(), Some(image_id.as_str()));
            let image_labels = inspect.config.and_then(|c| c.labels).unwrap_or_default();
            assert_eq!(
                image_labels.get(labels::BUILD).map(String::as_str),
                Some("e2e")
            );

            // --- Deploy (pull policy `always`: a local build is never pulled) --
            let naming = scope.naming.clone();
            let edge = naming.edge_network();
            scope
                .runtime
                .ensure_network(&NetworkSpec {
                    name: edge.clone(),
                    internal: false,
                    labels: Labels::new(),
                })
                .await
                .unwrap();
            let caddy = scope.start_caddy(&edge).await;
            let gateway = CaddyGateway::new(caddy.gateway_config(&naming)).unwrap();
            gateway.bootstrap().await.unwrap();
            let cp = sqlite::open_in_memory(Schema::Control).await.unwrap();
            let releases = Arc::new(SqliteReleaseRepository::new(cp.clone()));
            let deployments = Arc::new(SqliteDeploymentRepository::new(cp.clone()));
            let manager = ServiceManager::new(
                Arc::new(scope.runtime.clone()),
                Arc::new(gateway.clone()),
                Arc::new(SqliteInstanceRepository::new(
                    sqlite::open_in_memory(Schema::Agent).await.unwrap(),
                )),
                naming,
            );
            let deployer = Deployer::new(
                manager.clone(),
                DeployPorts {
                    prober: Arc::new(NetworkProber::new().unwrap()),
                    cipher: Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
                    releases: releases.clone(),
                    deployments: deployments.clone(),
                    clock: Arc::new(SystemClock),
                },
                DeployOptions {
                    pull_policy: PullPolicy::Always,
                    readiness_timeout: Duration::from_secs(30),
                    probe_interval: Duration::from_millis(200),
                    drain_delay: Duration::from_secs(1),
                    retained_releases: 5,
                },
            );
            let project = Project::new(ProjectId::generate(), project, Timestamp::EPOCH);
            SqliteProjectRepository::new(cp.clone())
                .insert(&project)
                .await
                .unwrap();
            let mut service = Service::new(
                ServiceId::generate(),
                project.id,
                ServiceName::new("web").unwrap(),
                tag.clone(),
                Timestamp::EPOCH,
            );
            service.exposure = Exposure::Public {
                port: NonZeroU16::new(80).unwrap(),
            };
            service.probe = Some(ProbeSpec::http("/health").unwrap());
            service.stop_grace = Duration::from_secs(2);
            SqliteServiceRepository::new(cp.clone())
                .insert(&service)
                .await
                .unwrap();
            let mut def = ServiceDefinition::new(project, service);
            def.domains.push(ServiceDomain {
                id: DomainId::generate(),
                service_id: def.service.id,
                hostname: Hostname::new(HOST).unwrap(),
                path: None,
                created_at: Timestamp::EPOCH,
            });
            let now = SystemClock.now();
            let mut release = Release::new(ReleaseId::generate(), def.service.id, tag.clone(), now);
            release.digest = Some(image_id.clone());
            releases.insert(&release).await.unwrap();
            let deployment = Deployment {
                id: DeploymentId::generate(),
                service_id: def.service.id,
                release_id: release.id,
                node_id: None,
                rollout_id: None,
                status: DeploymentStatus::Queued,
                trigger: DeployTrigger::Webhook,
                started_at: now,
                finished_at: None,
                error: None,
            };
            deployments.insert(&deployment).await.unwrap();
            let done = deployer
                .run(DeployRequest {
                    deployment,
                    release: release.clone(),
                    definition: def.clone(),
                    registry_auth: None,
                })
                .await
                .unwrap();
            assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
            let live = manager.instance(&def).await.unwrap().unwrap();
            assert_eq!(
                live.image, image_id,
                "the deployment runs the pinned image id"
            );
            let (status, body) = wait_for_https(caddy.https_port, HOST, |status, body| {
                status == 200 && body.contains("Hostname:")
            })
            .await;
            assert_eq!(status, 200, "{body}");
            let stored = releases.get(release.id).await.unwrap().unwrap();
            assert_eq!(stored.digest, Some(image_id.clone()));
            assert!(scope.runtime.image_exists(&image_id).await.unwrap());

            manager.remove_service(&def).await.unwrap();
        })
        .await;
    // Once the scope removed the image: only this build's cache records.
    prune_build_cache_since(&docker, &cache_before).await;
    assert!(
        build_cache_ids(&docker)
            .await
            .difference(&cache_before)
            .next()
            .is_none(),
        "build cache records left behind"
    );
}
