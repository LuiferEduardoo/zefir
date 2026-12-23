//! The migration executor against a real Docker daemon: an nginx container
//! (the source) proxies `app.zefir.test` to an app container and serves
//! `kept.zefir.test` itself; the app is migrated behind a test Caddy, then
//! the migration is rolled back.
//!
//! What is real: discovery, `nginx -T`, the planner, the nginx rewrite written
//! into the nginx container (`docker exec`), `nginx -t` and reloads, stopping
//! and starting the old container and its restart policy, the edge network
//! join, the backup on disk, and Caddy (its fallback route to nginx and the
//! new service's route, served over HTTPS with Caddy's internal CA). What is
//! faked: the Control Plane, whose "deployment" starts a new `zefir-test-`
//! container and routes the domain to it through Caddy's Admin API.
//!
//! A second test migrates in two steps (two apps, one per `zefir install
//! --migrate`): the second migration must find the first one's hand-over,
//! keep nginx serving the site it keeps, and its rollback must restore what
//! the first one left.
//!
//! The tests are `#[ignore]`d: run them with `cargo test -p zefir-cli --test
//! migrate_docker -- --ignored`. It only creates `zefir-test-*` resources
//! labeled `dev.zefir.test=true` (pulling `nginx:1.27-alpine`, `caddy:2.11` and
//! `traefik/whoami` if missing), publishes nothing but Caddy's ports on random
//! `127.0.0.1` ports (never 80/443), never touches a host nginx, and removes
//! everything it created when it ends.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::HashMap;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bollard::models::{ContainerCreateBody, HostConfig};
use bollard::query_parameters::{
    CreateContainerOptions, InspectContainerOptions, RemoveContainerOptions, StartContainerOptions,
};
use zefir_adapters::caddy::CaddyGateway;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::discovery::{ContainerNginx, DockerDiscovery, load};
use zefir_adapters::migration::DockerHost;
use zefir_adapters::test_support::{TestScope, WHOAMI, https_get, wait_for_https};
use zefir_cli::migrate::manifest::Manifest;
use zefir_cli::migrate::ports::{Backups, ControlPlane, Edge, ImportSpec, StepError};
use zefir_cli::migrate::system::{DirBackups, FALLBACK_ROUTE, SystemContainers, SystemNginx};
use zefir_cli::migrate::{Executor, Ports, rollback};
use zefir_domain::migration::{MigrationSelection, NginxHost, Planner};
use zefir_domain::ports::{
    ContainerDiscovery, ContainerRuntime, Labels, MigrationEvent, MigrationExecutor,
    MigrationProgress, NetworkSpec, ProxyGateway, ProxyRoute, RouteId, RouteTarget, Upstream,
};
use zefir_domain::{Hostname, ProjectName, ServiceName};

const NGINX: &str = "nginx:1.27-alpine";

/// Creates and starts an unmanaged container on `network`.
async fn container(scope: &TestScope, name: &str, image: &str, network: &str) {
    let labels: HashMap<String, String> = scope.labels().into_iter().collect();
    scope
        .docker
        .create_container(
            Some(CreateContainerOptions {
                name: Some(name.to_owned()),
                ..Default::default()
            }),
            ContainerCreateBody {
                image: Some(image.to_owned()),
                labels: Some(labels),
                host_config: Some(HostConfig {
                    network_mode: Some(network.to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    scope
        .docker
        .start_container(name, None::<StartContainerOptions>)
        .await
        .unwrap();
}

/// Runs `cmd` in `container`; returns its output, panicking on failure.
async fn exec(container: &str, cmd: &[&str], stdin: Option<&str>) -> String {
    let host = DockerHost::connect_local().unwrap();
    let output = host
        .exec(container, cmd, stdin.map(str::as_bytes))
        .await
        .unwrap();
    assert_eq!(
        output.code,
        0,
        "{cmd:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// Caddy, as the executor sees it (already running: the test started it).
struct TestEdge(CaddyGateway);

#[async_trait]
impl Edge for TestEdge {
    async fn start(&self) -> Result<bool, StepError> {
        self.0
            .bootstrap()
            .await
            .map_err(|e| StepError::new(e.to_string()))?;
        Ok(false)
    }

    async fn stop(&self) -> Result<(), StepError> {
        Ok(())
    }

    async fn set_fallback(&self, hosts: &[Hostname], dial: &str) -> Result<(), StepError> {
        self.0
            .set_fallback(FALLBACK_ROUTE, hosts, dial)
            .await
            .map_err(|e| StepError::new(e.to_string()))
    }

    async fn remove_fallback(&self) -> Result<(), StepError> {
        self.0
            .remove_fallback(FALLBACK_ROUTE)
            .await
            .map_err(|e| StepError::new(e.to_string()))
    }

    async fn serves(&self, host: &Hostname) -> Result<bool, StepError> {
        self.0
            .proxies_host(host)
            .await
            .map_err(|e| StepError::new(e.to_string()))
    }
}

/// The Control Plane's part, faked: a deployment starts a new container on
/// the edge network, routing its domains goes straight to Caddy.
struct TestApi {
    scope_labels: Labels,
    docker: bollard::Docker,
    gateway: CaddyGateway,
    edge: String,
    new_container: String,
    route: RouteId,
    log: Mutex<Vec<String>>,
}

#[async_trait]
impl ControlPlane for TestApi {
    async fn check(&self) -> Result<(), StepError> {
        Ok(())
    }

    async fn connect(&self) -> Result<(), StepError> {
        Ok(())
    }

    async fn ensure_project(&self, _project: &ProjectName) -> Result<(), StepError> {
        Ok(())
    }

    async fn create_service(&self, spec: &ImportSpec) -> Result<(), StepError> {
        self.log
            .lock()
            .unwrap()
            .push(format!("create {}", spec.name()));
        Ok(())
    }

    async fn set_secrets(&self, _spec: &ImportSpec) -> Result<(), StepError> {
        Ok(())
    }

    async fn deploy(&self, spec: &ImportSpec) -> Result<(), StepError> {
        let labels: HashMap<String, String> = self.scope_labels.clone().into_iter().collect();
        self.docker
            .create_container(
                Some(CreateContainerOptions {
                    name: Some(self.new_container.clone()),
                    ..Default::default()
                }),
                ContainerCreateBody {
                    image: Some(spec.image.clone()),
                    labels: Some(labels),
                    host_config: Some(HostConfig {
                        network_mode: Some(self.edge.clone()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| StepError::new(e.to_string()))?;
        self.docker
            .start_container(&self.new_container, None::<StartContainerOptions>)
            .await
            .map_err(|e| StepError::new(e.to_string()))?;
        self.log
            .lock()
            .unwrap()
            .push(format!("deploy {}", spec.name()));
        Ok(())
    }

    async fn route_domains(&self, spec: &ImportSpec) -> Result<(), StepError> {
        let port = spec.exposure.port().unwrap_or(NonZeroU16::MIN);
        self.gateway
            .upsert_route(&ProxyRoute {
                id: self.route.clone(),
                hosts: spec.domains.clone(),
                target: RouteTarget::Upstreams(vec![Upstream::new(&self.new_container, port)]),
            })
            .await
            .map_err(|e| StepError::new(e.to_string()))
    }

    async fn runs(
        &self,
        _project: &ProjectName,
        _service: &ServiceName,
    ) -> Result<bool, StepError> {
        Ok(true)
    }

    async fn registry_hosts(&self) -> Result<Vec<zefir_domain::RegistryHost>, StepError> {
        Ok(Vec::new())
    }

    async fn add_registry(&self, _auth: &zefir_domain::RegistryAuth) -> Result<(), StepError> {
        Err(StepError::new("this test imports no registry credential"))
    }

    async fn delete_service(
        &self,
        _project: &ProjectName,
        _service: &ServiceName,
    ) -> Result<(), StepError> {
        self.gateway
            .remove_route(&self.route)
            .await
            .map_err(|e| StepError::new(e.to_string()))?;
        let _ = self
            .docker
            .remove_container(
                &self.new_container,
                Some(RemoveContainerOptions {
                    force: true,
                    ..Default::default()
                }),
            )
            .await;
        self.log.lock().unwrap().push("delete".to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl MigrationProgress for Lines {
    fn report(&self, event: MigrationEvent) {
        self.0.lock().unwrap().push(event.to_string());
    }
}

fn site_config(app: &str) -> String {
    format!(
        "server {{\n    listen 80;\n    server_name app.zefir.test;\n    location / {{\n        proxy_pass http://{app}:80;\n    }}\n}}\n\nserver {{\n    listen 80;\n    server_name kept.zefir.test;\n    location / {{\n        return 200 \"kept\\n\";\n    }}\n}}\n"
    )
}

#[tokio::test]
#[ignore = "needs a Docker daemon"]
async fn migrates_a_site_out_of_an_nginx_container_and_rolls_back() {
    TestScope::new()
        .run(async |scope| {
            for image in [NGINX, WHOAMI] {
                scope.ensure_image(image).await;
            }
            // The old world: nginx and the app on their own network.
            let app_net = scope.name("appnet");
            let edge = scope.name("edge");
            for name in [&app_net, &edge] {
                scope
                    .runtime
                    .ensure_network(&NetworkSpec {
                        name: name.clone(),
                        internal: false,
                        labels: Labels::new(),
                    })
                    .await
                    .unwrap();
            }
            let app = scope.name("app");
            let nginx = scope.name("nginx");
            container(scope, &app, WHOAMI, &app_net).await;
            container(scope, &nginx, NGINX, &app_net).await;
            let original = site_config(&app);
            exec(
                &nginx,
                &["sh", "-c", "cat > /etc/nginx/conf.d/default.conf"],
                Some(&original),
            )
            .await;
            exec(&nginx, &["nginx", "-s", "reload"], None).await;
            // nginx answers `host` on its port 80, from inside its container
            // (retried: a reload takes a moment).
            let served = |host: &'static str, expect: &'static str| {
                let nginx = nginx.clone();
                async move {
                    let header = format!("Host: {host}");
                    let mut last = String::new();
                    for _ in 0..50 {
                        let output = DockerHost::connect_local()
                            .unwrap()
                            .exec(
                                &nginx,
                                &["wget", "-qO-", "--header", &header, "http://127.0.0.1/"],
                                None,
                            )
                            .await
                            .unwrap();
                        last = format!(
                            "{} {}",
                            String::from_utf8_lossy(&output.stdout),
                            String::from_utf8_lossy(&output.stderr)
                        );
                        if output.code == 0 && last.contains(expect) {
                            return last;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                    panic!("nginx never served `{expect}` for {host}: {last}");
                }
            };
            served("app.zefir.test", "Hostname: ").await;

            // Zefir's side: a Caddy on the edge network.
            let caddy = scope.start_caddy(&edge).await;
            let gateway = CaddyGateway::new(caddy.gateway_config(&scope.naming)).unwrap();
            gateway.bootstrap().await.unwrap();

            // Discover and plan, as `zefir install` does.
            let found = DockerDiscovery::new(scope.docker.clone())
                .with_label_filter(scope.labels())
                .unmanaged_containers()
                .await
                .unwrap();
            let config = load(&ContainerNginx::new(scope.docker.clone(), &nginx))
                .await
                .unwrap();
            let plan = Planner::new()
                .with_nginx_container(&nginx)
                .plan(&found, Some(&config));
            let index = plan
                .candidates
                .iter()
                .position(|c| c.container_name == app)
                .expect("the app is a candidate");
            assert!(plan.candidates[index].is_importable());
            assert_eq!(
                plan.candidates[index].domains,
                [Hostname::new("app.zefir.test").unwrap()]
            );
            let selection = MigrationSelection::new(
                plan,
                [index],
                Some(NginxHost::Container(nginx.clone())),
                NonZeroU16::new(8080).unwrap(),
            )
            .unwrap();

            let backups_dir = tempfile::tempdir().unwrap();
            let new_container = scope.name("new");
            let api = Arc::new(TestApi {
                scope_labels: scope.labels(),
                docker: scope.docker.clone(),
                gateway: gateway.clone(),
                edge: edge.clone(),
                new_container: new_container.clone(),
                route: RouteId::new(format!("{}imported--app", scope.naming.route_prefix()))
                    .unwrap(),
                log: Mutex::new(Vec::new()),
            });
            let backups = Arc::new(DirBackups::new(backups_dir.path()));
            let ports = Ports {
                containers: Arc::new(SystemContainers::connect().unwrap()),
                nginx: Arc::new(SystemNginx::connect(edge.clone()).unwrap()),
                edge: Arc::new(TestEdge(gateway.clone())),
                api: api.clone(),
                backups: backups.clone(),
                clock: Arc::new(SystemClock),
                // No `docker login` credential on this host.
                logins: Arc::new(zefir_cli::migrate::registries::DockerConfigFile(
                    backups_dir.path().join("no-docker-config.json"),
                )),
            };
            let executor = Executor::new(ports.clone());
            executor.preflight(&selection).await.unwrap();
            let lines = Lines::default();
            let outcome = executor.migrate(&selection, &lines).await;
            let outcome = outcome.unwrap_or_else(|e| panic!("{e}: {:#?}", lines.0.lock().unwrap()));
            assert_eq!(outcome.migrated.len(), 1, "{outcome:?}");
            assert!(outcome.rolled_back.is_empty(), "{outcome:?}");

            // The app is served by its new container through Caddy...
            let (_, body) = wait_for_https(caddy.https_port, "app.zefir.test", |status, body| {
                status == 200 && body.contains("Host: app.zefir.test")
            })
            .await;
            let new_id = scope
                .docker
                .inspect_container(&new_container, None::<InspectContainerOptions>)
                .await
                .unwrap()
                .id
                .unwrap();
            assert!(
                body.contains(&format!("Hostname: {}", &new_id[..12])),
                "{body}"
            );
            // ...the kept site by nginx, behind Caddy's fallback route...
            wait_for_https(caddy.https_port, "kept.zefir.test", |status, body| {
                status == 200 && body == "kept\n"
            })
            .await;
            // ...and the old app is stopped, with no restart policy, not removed.
            let docker = DockerHost::connect_local().unwrap();
            let old = docker.inspect(&app).await.unwrap().expect("never removed");
            assert!(!old.running);
            assert_eq!(old.restart_policy, "no");
            // nginx: the app's site is commented out, the kept one moved to 8080.
            let written = exec(&nginx, &["cat", "/etc/nginx/conf.d/default.conf"], None).await;
            assert!(written.contains("# zefir-migrate: "), "{written}");
            let dump = load(&ContainerNginx::new(scope.docker.clone(), &nginx))
                .await
                .unwrap();
            let names: Vec<&str> = dump
                .sites
                .iter()
                .flat_map(|s| s.server_names.iter().map(String::as_str))
                .collect();
            assert!(!names.contains(&"app.zefir.test"), "{names:?}");
            let kept = dump
                .sites
                .iter()
                .find(|s| s.server_names == ["kept.zefir.test"])
                .unwrap();
            assert_eq!(kept.listens[0].port, Some(8080));
            let nginx_networks = docker.inspect(&nginx).await.unwrap().unwrap().networks;
            assert!(nginx_networks.contains(&edge), "{nginx_networks:?}");

            // The backup holds the original file and the record.
            let dir = backups.latest().unwrap().expect("a backup");
            let saved = backups
                .read(&dir, "files/etc/nginx/conf.d/default.conf")
                .unwrap();
            assert_eq!(String::from_utf8(saved).unwrap(), original);
            assert!(
                backups
                    .read(&dir, &format!("containers/{app}.json"))
                    .is_ok()
            );

            // Roll back.
            let mut manifest = Manifest::load(backups.as_ref(), &dir).unwrap();
            let problems = rollback::undo(&ports, &dir, &mut manifest, &Lines::default()).await;
            assert_eq!(problems, Vec::<String>::new());
            let old = docker.inspect(&app).await.unwrap().unwrap();
            assert!(old.running);
            assert_eq!(old.restart_policy, "no", "its original policy");
            assert_eq!(
                exec(&nginx, &["cat", "/etc/nginx/conf.d/default.conf"], None).await,
                original
            );
            served("app.zefir.test", "Hostname: ").await;
            served("kept.zefir.test", "kept").await;
            assert!(docker.inspect(&new_container).await.unwrap().is_none());
            let nginx_networks = docker.inspect(&nginx).await.unwrap().unwrap().networks;
            assert!(!nginx_networks.contains(&edge), "{nginx_networks:?}");
            assert!(
                !gateway
                    .proxies_host(&Hostname::new("app.zefir.test").unwrap())
                    .await
                    .unwrap()
            );
            let after = https_get(caddy.https_port, "kept.zefir.test").await;
            assert!(
                !matches!(&after, Ok((_, body)) if body == "kept\n"),
                "the fallback route is gone: {after:?}"
            );
            assert_eq!(
                api.log.lock().unwrap().as_slice(),
                [
                    format!("create {}", outcome.migrated[0]),
                    format!("deploy {}", outcome.migrated[0]),
                    "delete".to_owned()
                ]
            );
        })
        .await;
}

/// nginx's configuration for two apps and a site it keeps.
fn two_apps_config(app: &str, app2: &str) -> String {
    format!(
        "server {{\n    listen 80;\n    server_name app.zefir.test;\n    location / {{\n        proxy_pass http://{app}:80;\n    }}\n}}\n\nserver {{\n    listen 80;\n    server_name app2.zefir.test;\n    location / {{\n        proxy_pass http://{app2}:80;\n    }}\n}}\n\nserver {{\n    listen 80;\n    server_name kept.zefir.test;\n    location / {{\n        return 200 \"kept\\n\";\n    }}\n}}\n"
    )
}

#[tokio::test]
#[ignore = "needs a Docker daemon"]
async fn a_second_migration_keeps_nginx_serving_what_it_keeps() {
    TestScope::new()
        .run(async |scope| {
            for image in [NGINX, WHOAMI] {
                scope.ensure_image(image).await;
            }
            let app_net = scope.name("appnet");
            let edge = scope.name("edge");
            for name in [&app_net, &edge] {
                scope
                    .runtime
                    .ensure_network(&NetworkSpec {
                        name: name.clone(),
                        internal: false,
                        labels: Labels::new(),
                    })
                    .await
                    .unwrap();
            }
            let app = scope.name("app");
            let app2 = scope.name("app2");
            let nginx = scope.name("nginx");
            container(scope, &app, WHOAMI, &app_net).await;
            container(scope, &app2, WHOAMI, &app_net).await;
            container(scope, &nginx, NGINX, &app_net).await;
            exec(
                &nginx,
                &["sh", "-c", "cat > /etc/nginx/conf.d/default.conf"],
                Some(&two_apps_config(&app, &app2)),
            )
            .await;
            exec(&nginx, &["nginx", "-s", "reload"], None).await;

            let caddy = scope.start_caddy(&edge).await;
            let gateway = CaddyGateway::new(caddy.gateway_config(&scope.naming)).unwrap();
            gateway.bootstrap().await.unwrap();
            let docker = DockerHost::connect_local().unwrap();

            // One `zefir install --migrate <name>`: discover, plan, migrate.
            let migrate = async |name: &str, new_container: &str, backups_dir: &std::path::Path| {
                let found = DockerDiscovery::new(scope.docker.clone())
                    .with_label_filter(scope.labels())
                    .unmanaged_containers()
                    .await
                    .unwrap();
                let config = load(&ContainerNginx::new(scope.docker.clone(), &nginx))
                    .await
                    .unwrap();
                let plan = Planner::new()
                    .with_nginx_container(&nginx)
                    .plan(&found, Some(&config));
                let index = plan
                    .candidates
                    .iter()
                    .position(|c| c.container_name == name)
                    .expect("a candidate");
                let selection = MigrationSelection::new(
                    plan,
                    [index],
                    Some(NginxHost::Container(nginx.clone())),
                    NonZeroU16::new(8080).unwrap(),
                )
                .unwrap();
                let api = Arc::new(TestApi {
                    scope_labels: scope.labels(),
                    docker: scope.docker.clone(),
                    gateway: gateway.clone(),
                    edge: edge.clone(),
                    new_container: new_container.to_owned(),
                    route: RouteId::new(format!(
                        "{}imported--{}",
                        scope.naming.route_prefix(),
                        new_container
                    ))
                    .unwrap(),
                    log: Mutex::new(Vec::new()),
                });
                let backups = Arc::new(DirBackups::new(backups_dir));
                let ports = Ports {
                    containers: Arc::new(SystemContainers::connect().unwrap()),
                    nginx: Arc::new(SystemNginx::connect(edge.clone()).unwrap()),
                    edge: Arc::new(TestEdge(gateway.clone())),
                    api,
                    backups: backups.clone(),
                    clock: Arc::new(SystemClock),
                    logins: Arc::new(zefir_cli::migrate::registries::DockerConfigFile(
                        backups_dir.join("no-docker-config.json"),
                    )),
                };
                let executor = Executor::new(ports.clone());
                executor.preflight(&selection).await.unwrap();
                let lines = Lines::default();
                let outcome = executor.migrate(&selection, &lines).await;
                let outcome =
                    outcome.unwrap_or_else(|e| panic!("{e}: {:#?}", lines.0.lock().unwrap()));
                assert_eq!(outcome.migrated.len(), 1, "{outcome:?}");
                let lines = lines.0.lock().unwrap().clone();
                (ports, backups, lines)
            };
            let new = scope.name("new");
            let new2 = scope.name("new2");
            let first_dir = tempfile::tempdir().unwrap();
            let second_dir = tempfile::tempdir().unwrap();

            // First migration: the app; app2 and the kept site stay in nginx.
            migrate(&app, &new, first_dir.path()).await;
            let after_first = exec(&nginx, &["cat", "/etc/nginx/conf.d/default.conf"], None).await;
            for host in ["app2.zefir.test", "kept.zefir.test"] {
                wait_for_https(caddy.https_port, host, |status, _| status == 200).await;
            }

            // Second migration: app2, planned from what the first one left.
            let (ports, backups, lines) = migrate(&app2, &new2, second_dir.path()).await;
            assert!(
                lines.iter().any(|l| l.contains("nothing to hand over")),
                "{lines:#?}"
            );
            assert!(
                !lines.iter().any(|l| l.contains("serves no domain")),
                "{lines:#?}"
            );
            // nginx still runs and serves the kept site behind Caddy.
            assert!(docker.inspect(&nginx).await.unwrap().unwrap().running);
            wait_for_https(caddy.https_port, "kept.zefir.test", |status, body| {
                status == 200 && body == "kept\n"
            })
            .await;
            for (host, container) in [("app.zefir.test", &new), ("app2.zefir.test", &new2)] {
                let id = scope
                    .docker
                    .inspect_container(container, None::<InspectContainerOptions>)
                    .await
                    .unwrap()
                    .id
                    .unwrap();
                wait_for_https(caddy.https_port, host, |status, body| {
                    status == 200 && body.contains(&format!("Hostname: {}", &id[..12]))
                })
                .await;
            }
            let dump = load(&ContainerNginx::new(scope.docker.clone(), &nginx))
                .await
                .unwrap();
            let names: Vec<&str> = dump
                .sites
                .iter()
                .flat_map(|s| s.server_names.iter().map(String::as_str))
                .collect();
            assert_eq!(names, ["kept.zefir.test"]);
            assert_eq!(
                dump.sites[0]
                    .handed_over_listen()
                    .map(zefir_domain::migration::NginxListen::endpoint)
                    .as_deref(),
                Some("8080")
            );

            // Rolling the second migration back restores what the first left.
            let dir = backups.latest().unwrap().expect("a backup");
            let mut manifest = Manifest::load(backups.as_ref(), &dir).unwrap();
            let problems = rollback::undo(&ports, &dir, &mut manifest, &Lines::default()).await;
            assert_eq!(problems, Vec::<String>::new());
            assert_eq!(
                exec(&nginx, &["cat", "/etc/nginx/conf.d/default.conf"], None).await,
                after_first
            );
            assert!(docker.inspect(&new2).await.unwrap().is_none());
            assert!(docker.inspect(&app2).await.unwrap().unwrap().running);
            let old2 = scope
                .docker
                .inspect_container(&app2, None::<InspectContainerOptions>)
                .await
                .unwrap()
                .id
                .unwrap();
            // app2 is served by its old container, through nginx again.
            wait_for_https(caddy.https_port, "app2.zefir.test", |status, body| {
                status == 200 && body.contains(&format!("Hostname: {}", &old2[..12]))
            })
            .await;
            wait_for_https(caddy.https_port, "kept.zefir.test", |status, body| {
                status == 200 && body == "kept\n"
            })
            .await;
            // The edge network stays joined: the first migration joined it.
            let nginx_networks = docker.inspect(&nginx).await.unwrap().unwrap().networks;
            assert!(nginx_networks.contains(&edge), "{nginx_networks:?}");
        })
        .await;
}
