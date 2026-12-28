//! End-to-end tests of deployments and service operations against real Docker and
//! Caddy.
//!
//! Run with `cargo test -p zefir-agent -- --ignored`. Every resource is scoped to a
//! `zefir-test-*` prefix and labeled `dev.zefir.test=true`; images are local tags
//! under that prefix, so pruning can only ever remove this run's tags.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use zefir_adapters::caddy::{CaddyGateway, HostRoute, RouteChange};
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, Schema, SqliteDeploymentRepository, SqliteInstanceRepository, SqliteProjectRepository,
    SqliteReleaseRepository, SqliteServiceRepository,
};
use zefir_adapters::test_support::{
    CADDY, CaddyHarness, TestScope, WHOAMI, https_client, wait_for_https,
};
use zefir_agent::routes::RouteKeeper;
use zefir_agent::testing::FakeWorkloads;
use zefir_agent::{
    DeployOptions, DeployPorts, DeployRequest, Deployer, PullPolicy, ServiceDefinition,
    ServiceManager,
};
use zefir_domain::ports::{
    Clock, ContainerRuntime, ContainerState, DeploymentRepository, Labels, NetworkSpec,
    ProjectRepository, ProxyGateway, ReleaseRepository, ServiceRepository,
};
use zefir_domain::routing::ExpectedRoute;
use zefir_domain::{
    DeployTrigger, Deployment, DeploymentId, DeploymentStatus, DesiredState, DomainId, EnvKey,
    Exposure, Hostname, ImageRef, ProbeSpec, Project, ProjectId, ProjectName, Release, ReleaseId,
    Service, ServiceDomain, ServiceId, ServiceName, Timestamp,
};

const HOST: &str = "shop.zefir.test";

/// The system clock (the domain only ships a manual one).
struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        Timestamp::from_millis(i64::try_from(millis).unwrap())
    }
}

struct Stack {
    caddy: CaddyHarness,
    gateway: CaddyGateway,
    manager: ServiceManager,
    deployer: Deployer,
    releases: Arc<SqliteReleaseRepository>,
    deployments: Arc<SqliteDeploymentRepository>,
    services: SqliteServiceRepository,
    project: Project,
}

async fn stack(scope: &TestScope, readiness_timeout: Duration) -> Stack {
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
    let agent = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let releases = Arc::new(SqliteReleaseRepository::new(cp.clone()));
    let deployments = Arc::new(SqliteDeploymentRepository::new(cp.clone()));
    let manager = ServiceManager::new(
        Arc::new(scope.runtime.clone()),
        Arc::new(gateway.clone()),
        Arc::new(SqliteInstanceRepository::new(agent)),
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
            pull_policy: PullPolicy::IfMissing,
            readiness_timeout,
            probe_interval: Duration::from_millis(200),
            drain_delay: Duration::from_secs(1),
            retained_releases: 5,
        },
    );
    let project = Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    );
    SqliteProjectRepository::new(cp.clone())
        .insert(&project)
        .await
        .unwrap();
    Stack {
        caddy,
        gateway,
        manager,
        deployer,
        releases,
        deployments,
        services: SqliteServiceRepository::new(cp),
        project,
    }
}

impl Stack {
    async fn service(&self, name: &str, image: &ImageRef, public: bool) -> ServiceDefinition {
        let mut service = Service::new(
            ServiceId::generate(),
            self.project.id,
            ServiceName::new(name).unwrap(),
            image.clone(),
            Timestamp::EPOCH,
        );
        service
            .env
            .insert(EnvKey::new("WHOAMI_NAME").unwrap(), name);
        service.stop_grace = Duration::from_secs(2);
        let mut def = ServiceDefinition::new(self.project.clone(), service);
        if public {
            def.service.exposure = Exposure::Public {
                port: NonZeroU16::new(80).unwrap(),
            };
            def.service.probe = Some(ProbeSpec::http("/health").unwrap());
            def.domains.push(ServiceDomain {
                id: DomainId::generate(),
                service_id: def.service.id,
                hostname: Hostname::new(HOST).unwrap(),
                path: None,
                created_at: Timestamp::EPOCH,
            });
        }
        self.services.insert(&def.service).await.unwrap();
        def
    }

    async fn deploy(&self, def: &ServiceDefinition, image: &ImageRef) -> Deployment {
        let now = SystemClock.now();
        let release = Release::new(ReleaseId::generate(), def.service.id, image.clone(), now);
        self.releases.insert(&release).await.unwrap();
        let deployment = Deployment {
            id: DeploymentId::generate(),
            service_id: def.service.id,
            release_id: release.id,
            node_id: None,
            rollout_id: None,
            status: DeploymentStatus::Queued,
            trigger: DeployTrigger::Manual,
            started_at: now,
            finished_at: None,
            error: None,
        };
        self.deployments.insert(&deployment).await.unwrap();
        self.deployer
            .run(DeployRequest {
                deployment,
                release,
                definition: def.clone(),
                registry_auth: None,
            })
            .await
            .unwrap()
    }
}

/// Sends requests from `workers` concurrent HTTP/2 keep-alive clients (like
/// browsers) until stopped and counts successes and failures (non-2xx or transport
/// errors).
///
/// HTTP/1.1 clients are not used: Caddy (2.11) resets a few in-flight HTTP/1.1
/// connections on every configuration reload, which no deploy strategy driven by
/// the Admin API can avoid. See `docs/deployments.md`.
struct Load {
    stop: Arc<AtomicBool>,
    ok: Arc<AtomicU64>,
    failures: Arc<std::sync::Mutex<Vec<String>>>,
    hostnames: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Load {
    fn start(https_port: u16, workers: usize) -> Self {
        Self::on(https_port, workers, "/")
    }

    fn on(https_port: u16, workers: usize, path: &'static str) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let ok = Arc::new(AtomicU64::new(0));
        let failures = Arc::new(std::sync::Mutex::new(Vec::new()));
        let hostnames = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let tasks = (0..workers)
            .map(|_| {
                let (stop, ok, failures, hostnames) = (
                    Arc::clone(&stop),
                    Arc::clone(&ok),
                    Arc::clone(&failures),
                    Arc::clone(&hostnames),
                );
                tokio::spawn(async move {
                    let client = https_client(https_port, HOST, true).unwrap();
                    let url = format!("https://{HOST}:{https_port}{path}");
                    while !stop.load(Ordering::Relaxed) {
                        match client.get(&url).send().await {
                            Ok(response) if response.status().is_success() => {
                                let body = response.text().await.unwrap_or_default();
                                if let Some(host) =
                                    body.lines().find_map(|l| l.strip_prefix("Hostname: "))
                                {
                                    hostnames.lock().unwrap().insert(host.to_owned());
                                }
                                ok.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(response) => failures
                                .lock()
                                .unwrap()
                                .push(format!("status {}", response.status())),
                            Err(e) => failures.lock().unwrap().push(format!("error {e:?}")),
                        }
                    }
                })
            })
            .collect();
        Self {
            stop,
            ok,
            failures,
            hostnames,
            tasks,
        }
    }

    async fn finish(self) -> (u64, Vec<String>, usize) {
        self.stop.store(true, Ordering::Relaxed);
        for task in self.tasks {
            task.await.unwrap();
        }
        let failures = self.failures.lock().unwrap().clone();
        let hostnames = self.hostnames.lock().unwrap().len();
        (self.ok.load(Ordering::Relaxed), failures, hostnames)
    }
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn blue_green_deploys_have_zero_downtime_and_broken_releases_never_go_live() {
    TestScope::new()
        .run(async |scope| {
            let v1 = scope.tag_image(WHOAMI, "app", "v1").await;
            let v2 = scope.tag_image(WHOAMI, "app", "v2").await;
            // Caddy's default config answers 404 on /health: never ready.
            let broken = scope.tag_image(CADDY, "app", "broken").await;
            let s = stack(scope, Duration::from_secs(8)).await;
            let api = s.service("api", &v1, true).await;

            let first = s.deploy(&api, &v1).await;
            assert_eq!(
                first.status,
                DeploymentStatus::Succeeded,
                "{:?}",
                first.error
            );
            let v1_container = s.manager.instance(&api).await.unwrap().unwrap().container;
            wait_for_https(s.caddy.https_port, HOST, |status, body| {
                status == 200 && body.contains("Name: api")
            })
            .await;

            // v1 → v2 under load: not a single failed request.
            let load = Load::start(s.caddy.https_port, 8);
            tokio::time::sleep(Duration::from_millis(500)).await;
            let second = s.deploy(&api, &v2).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let (ok, failures, hostnames) = load.finish().await;
            assert_eq!(
                second.status,
                DeploymentStatus::Succeeded,
                "{:?}",
                second.error
            );
            assert!(
                failures.is_empty(),
                "{} failures: {failures:?}",
                failures.len()
            );
            assert!(ok > 50, "only {ok} requests completed");
            assert_eq!(hostnames, 2, "traffic moved from v1 to v2");

            let v2_instance = s.manager.instance(&api).await.unwrap().unwrap();
            assert_ne!(v2_instance.container, v1_container);
            assert_eq!(v2_instance.image, v2);
            assert!(
                scope
                    .runtime
                    .inspect_container(&v1_container)
                    .await
                    .unwrap()
                    .is_none(),
                "v1 was drained and removed"
            );

            // A broken release fails readiness and never receives traffic.
            let load = Load::start(s.caddy.https_port, 4);
            let failed = s.deploy(&api, &broken).await;
            let (ok, failures, hostnames) = load.finish().await;
            assert_eq!(failed.status, DeploymentStatus::Failed);
            assert!(failed.error.unwrap().contains("not ready"));
            assert!(failures.is_empty(), "{failures:?}");
            assert!(ok > 0);
            assert_eq!(hostnames, 1, "only v2 ever answered");
            assert_eq!(
                s.manager.instance(&api).await.unwrap().unwrap(),
                v2_instance
            );
            let containers = s
                .manager
                .status(&api)
                .await
                .unwrap()
                .expect("v2 is still there");
            assert_eq!(containers.state, ContainerState::Running);
            let (status, body) = wait_for_https(s.caddy.https_port, HOST, |s, _| s == 200).await;
            assert_eq!(status, 200);
            assert!(body.contains("Name: api"));

            // Manual rollback: redeploy the v1 release.
            let previous = s
                .releases
                .list_deployed(api.service.id, 5)
                .await
                .unwrap()
                .into_iter()
                .find(|r| r.image == v1)
                .unwrap();
            let rollback = s.deploy(&api, previous.pinned_image()).await;
            assert_eq!(rollback.status, DeploymentStatus::Succeeded);
            // The rollback runs the pinned image: the bare tag with the classic image
            // store, a `<repo>@sha256:` reference with the containerd image store,
            // which lists a digest even for local-only tags.
            assert_eq!(
                &s.manager.instance(&api).await.unwrap().unwrap().image,
                previous.pinned_image()
            );

            s.manager.remove_service(&api).await.unwrap();
            assert_eq!(s.gateway.list_route_ids().await.unwrap(), vec![]);
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn services_are_isolated_routed_and_controllable() {
    TestScope::new()
        .run(async |scope| {
            let image = scope.tag_image(WHOAMI, "app", "v1").await;
            let s = stack(scope, Duration::from_secs(30)).await;
            let project_net = scope.naming.project_network(&s.project.name);
            let edge = scope.naming.edge_network();

            let db = s.service("db", &image, false).await;
            let api = s.service("api", &image, true).await;
            for def in [&db, &api] {
                let done = s.deploy(def, &image).await;
                assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
            }
            wait_for_https(s.caddy.https_port, HOST, |st, b| {
                st == 200 && b.contains("Name: api")
            })
            .await;

            // Isolation: the database only joins the project network; nothing
            // publishes host ports.
            let db_info = s.manager.status(&db).await.unwrap().unwrap();
            assert_eq!(db_info.state, ContainerState::Running);
            assert_eq!(db_info.networks, vec![project_net.clone()]);
            let api_info = s.manager.status(&api).await.unwrap().unwrap();
            let mut expected = vec![edge, project_net];
            expected.sort();
            assert_eq!(api_info.networks, expected);
            for name in [&db_info.name, &api_info.name] {
                let raw = scope.docker.inspect_container(name, None).await.unwrap();
                let bindings = raw
                    .host_config
                    .and_then(|h| h.port_bindings)
                    .unwrap_or_default();
                assert!(
                    bindings.values().all(Option::is_none),
                    "{name} publishes ports: {bindings:?}"
                );
            }

            // Stop: maintenance page. Start: traffic again. Restart keeps routing.
            s.manager.stop_service(&api).await.unwrap();
            wait_for_https(s.caddy.https_port, HOST, |st, _| st == 503).await;
            assert_eq!(
                s.manager.status(&api).await.unwrap().unwrap().state,
                ContainerState::Exited
            );
            s.manager.start_service(&api).await.unwrap();
            wait_for_https(s.caddy.https_port, HOST, |st, b| {
                st == 200 && b.contains("Name: api")
            })
            .await;
            s.manager.restart_service(&api).await.unwrap();
            wait_for_https(s.caddy.https_port, HOST, |st, b| {
                st == 200 && b.contains("Name: api")
            })
            .await;

            // Remove: route and container are gone, the database keeps running.
            s.manager.remove_service(&api).await.unwrap();
            assert!(s.manager.status(&api).await.unwrap().is_none());
            assert_eq!(s.gateway.list_route_ids().await.unwrap(), vec![]);
            assert_eq!(
                s.manager.status(&db).await.unwrap().unwrap().state,
                ContainerState::Running
            );
            s.manager.remove_service(&db).await.unwrap();
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn the_route_keeper_restores_routes_after_caddy_loses_its_configuration() {
    TestScope::new()
        .run(async |scope| {
            let v1 = scope.tag_image(WHOAMI, "app", "v1").await;
            let v2 = scope.tag_image(WHOAMI, "app", "v2").await;
            let s = stack(scope, Duration::from_secs(30)).await;
            let mut api = s.service("api", &v1, true).await;
            for image in [&v1, &v2] {
                let done = s.deploy(&api, image).await;
                assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
            }
            wait_for_https(s.caddy.https_port, HOST, |st, b| {
                st == 200 && b.contains("Name: api")
            })
            .await;

            let workloads = Arc::new(FakeWorkloads::default());
            *workloads.0.lock().unwrap() = vec![api.clone()];
            let keeper = Arc::new(RouteKeeper::new(s.manager.clone(), workloads.clone()));

            // Routes written by the agent read back unchanged: nothing to do.
            let check = keeper.check().await.unwrap();
            assert!(check.repaired.is_empty(), "{check:?}");

            let shutdown = CancellationToken::new();
            let task =
                tokio::spawn(Arc::clone(&keeper).run(Duration::from_millis(500), shutdown.clone()));

            // Caddy loses its configuration: the route to the live colour is
            // back within a few ticks, without a redeploy.
            s.caddy.reset_config().await;
            wait_for_https(s.caddy.https_port, HOST, |st, b| {
                st == 200 && b.contains("Name: api")
            })
            .await;
            // To the v2 container (the live colour), exactly as the agent writes it.
            let routes = s.gateway.list_routes().await.unwrap();
            assert_eq!(routes.len(), 1, "{routes:?}");
            assert_eq!(
                s.manager.desired_route(&api).await.unwrap(),
                ExpectedRoute::Present(routes[0].route.clone().unwrap())
            );

            // A stopped service comes back in maintenance, not proxying.
            api.service.desired_state = DesiredState::Stopped;
            s.manager.stop_service(&api).await.unwrap();
            *workloads.0.lock().unwrap() = vec![api.clone()];
            s.caddy.reset_config().await;
            wait_for_https(s.caddy.https_port, HOST, |st, _| st == 503).await;

            // A route of someone else's, outside the service prefix.
            let foreign = HostRoute {
                id: "zefir-test-foreign".to_owned(),
                hosts: vec![Hostname::new("other.zefir.test").unwrap()],
                dial: "127.0.0.1:9".to_owned(),
                response_headers: Vec::new(),
            };
            s.gateway.upsert_host_route(&foreign).await.unwrap();

            // A shed service (running container) is switched to maintenance.
            api.service.desired_state = DesiredState::Running;
            s.manager.start_service(&api).await.unwrap();
            wait_for_https(s.caddy.https_port, HOST, |st, b| {
                st == 200 && b.contains("Name: api")
            })
            .await;
            api.service.shed = true;
            *workloads.0.lock().unwrap() = vec![api.clone()];
            wait_for_https(s.caddy.https_port, HOST, |st, _| st == 503).await;

            // The foreign route was never touched.
            assert_eq!(
                s.gateway.upsert_host_route(&foreign).await.unwrap(),
                RouteChange::Unchanged
            );

            shutdown.cancel();
            task.await.unwrap();
            s.manager.remove_service(&api).await.unwrap();
        })
        .await;
}

/// Two services on one host: a cutover of one of them switches all its paths at
/// once and touches nothing of the other, and the order survives a redeploy of a
/// single service and a Caddy that lost its configuration.
#[tokio::test]
#[ignore = "requires Docker"]
async fn services_sharing_a_host_deploy_independently() {
    TestScope::new()
        .run(async |scope| {
            let v1 = scope.tag_image(WHOAMI, "app", "v1").await;
            let v2 = scope.tag_image(WHOAMI, "app", "v2").await;
            let s = stack(scope, Duration::from_secs(30)).await;
            let web = s.service("web", &v1, true).await;
            let mut api = s.service("api", &v1, true).await;
            let path = |id, path: &str| ServiceDomain {
                id,
                path: Some(path.parse().unwrap()),
                ..api.domains[0].clone()
            };
            api.domains = vec![
                path(DomainId::generate(), "/backend"),
                path(DomainId::generate(), "/hooks/in"),
            ];
            for def in [&api, &web] {
                let done = s.deploy(def, &v1).await;
                assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
            }
            let port = s.caddy.https_port;
            let client = https_client(port, HOST, false).unwrap();
            let served = async || {
                let mut seen = Vec::new();
                for path in [
                    "/",
                    "/backendx",
                    "/backend",
                    "/backend/x",
                    "/hooks/in/1",
                    "/hooks",
                ] {
                    let url = format!("https://{HOST}:{port}{path}");
                    let response = client.get(url).send().await.unwrap();
                    let status = response.status().as_u16();
                    let body = response.text().await.unwrap();
                    let name = body.lines().find_map(|l| l.strip_prefix("Name: "));
                    seen.push(name.map_or_else(|| status.to_string(), str::to_owned));
                }
                seen
            };
            let expected = ["web", "web", "api", "api", "api", "web"];
            wait_for_https(port, HOST, |st, _| st == 200).await;
            assert_eq!(served().await, expected);

            let loads = [
                Load::on(port, 3, "/backend/x"),
                Load::on(port, 3, "/hooks/in"),
                Load::on(port, 3, "/"),
            ];
            tokio::time::sleep(Duration::from_millis(500)).await;
            let done = s.deploy(&api, &v2).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
            let mut containers = Vec::new();
            for load in loads {
                let (ok, failures, hostnames) = load.finish().await;
                assert!(failures.is_empty(), "{failures:?}");
                assert!(ok > 20, "only {ok} requests completed");
                containers.push(hostnames);
            }
            assert_eq!(containers, [2, 2, 1], "only the api moved");
            assert_eq!(served().await, expected);

            // Caddy forgets everything; the keeper brings it back in order.
            let workloads = Arc::new(FakeWorkloads::default());
            *workloads.0.lock().unwrap() = vec![web.clone(), api.clone()];
            let keeper = RouteKeeper::new(s.manager.clone(), workloads.clone());
            let check = keeper.check().await.unwrap();
            assert!(check.repaired.is_empty(), "{check:?}");
            s.caddy.reset_config().await;
            assert_eq!(keeper.check().await.unwrap().repaired.len(), 2);
            wait_for_https(port, HOST, |st, _| st == 200).await;
            assert_eq!(served().await, expected);

            // Each one in maintenance leaves the other alone.
            s.manager.stop_service(&web).await.unwrap();
            assert_eq!(served().await, ["503", "503", "api", "api", "api", "503"]);
            s.manager.start_service(&web).await.unwrap();
            s.manager.stop_service(&api).await.unwrap();
            assert_eq!(served().await, ["web", "web", "503", "503", "503", "web"]);

            s.manager.remove_service(&api).await.unwrap();
            assert_eq!(served().await, ["web"; 6]);
            s.manager.remove_service(&web).await.unwrap();
            assert_eq!(s.gateway.list_route_ids().await.unwrap(), vec![]);
        })
        .await;
}
