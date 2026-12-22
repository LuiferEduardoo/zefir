//! Discovery against a real Docker daemon: an unmanaged Compose-labeled
//! container with a volume, environment and a published port, and `nginx -T`
//! inside an nginx container.
//!
//! The tests are `#[ignore]`d: run them with
//! `cargo test -p zefir-adapters --test docker_discovery -- --ignored`. They only
//! create `zefir-test-*` resources labeled `dev.zefir.test=true` (pulling
//! `nginx:1.27-alpine` if missing), only inspect and exec into their own
//! containers (discovery is filtered by the run's labels), and remove everything
//! they created when they end.
#![cfg(feature = "discovery")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::time::Duration;

use bollard::models::{
    ContainerCreateBody, HostConfig, Mount, MountType, PortBinding, VolumeCreateRequest,
};
use bollard::query_parameters::{CreateContainerOptions, StartContainerOptions};
use zefir_adapters::discovery::{ContainerNginx, DockerDiscovery, load};
use zefir_adapters::test_support::{CADDY, TestScope};
use zefir_domain::migration::{
    COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, Classification, DiscoveredRestart, MountSource,
    Planner,
};
use zefir_domain::ports::{
    ContainerDiscovery, ContainerRuntime, ContainerSpec, Labels, NetworkAttachment, NetworkSpec,
    NginxConfigSource, RestartPolicy,
};
use zefir_domain::{EnvVars, ImageRef};

const NGINX: &str = "nginx:1.27-alpine";

/// Creates and starts an unmanaged container (raw bollard, no
/// `dev.zefir.managed` label) carrying the run's labels plus `extra`.
async fn unmanaged(
    scope: &TestScope,
    name: &str,
    image: &str,
    cmd: Option<Vec<String>>,
    env: Vec<String>,
    extra: Labels,
    host_config: HostConfig,
) {
    let mut labels: HashMap<String, String> = scope.labels().into_iter().collect();
    labels.extend(extra);
    scope
        .docker
        .create_container(
            Some(CreateContainerOptions {
                name: Some(name.to_owned()),
                ..Default::default()
            }),
            ContainerCreateBody {
                image: Some(image.to_owned()),
                cmd,
                env: Some(env),
                labels: Some(labels),
                host_config: Some(host_config),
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

/// Creates a managed container (through the runtime) on an internal network.
async fn managed(scope: &TestScope) {
    let net = scope.name("net");
    scope
        .runtime
        .ensure_network(&NetworkSpec {
            name: net.clone(),
            internal: true,
            labels: Labels::new(),
        })
        .await
        .unwrap();
    scope
        .runtime
        .create_container(&ContainerSpec {
            name: scope.name("managed"),
            image: ImageRef::new(CADDY).unwrap(),
            cmd: Some(vec!["true".into()]),
            env: EnvVars::new(),
            labels: Labels::new(),
            networks: vec![NetworkAttachment {
                network: net,
                aliases: vec![],
            }],
            published_ports: vec![],
            mounts: vec![],
            volumes: vec![],
            restart_policy: RestartPolicy::No,
            stop_grace: Duration::from_secs(1),
            memory_limit_bytes: None,
        })
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs a Docker daemon"]
async fn discovers_an_unmanaged_compose_container() {
    TestScope::new()
        .run(async |scope| {
            scope.ensure_image(CADDY).await;
            let volume = scope.name("data");
            scope
                .docker
                .create_volume(VolumeCreateRequest {
                    name: Some(volume.clone()),
                    labels: Some(scope.labels().into_iter().collect()),
                    ..Default::default()
                })
                .await
                .unwrap();
            let project = scope.prefix.clone();
            let name = scope.name("web-1");
            unmanaged(
                scope,
                &name,
                CADDY,
                Some(vec!["sleep".into(), "300".into()]),
                vec!["APP_MODE=test".into(), "API_TOKEN=not-a-real-token".into()],
                Labels::from([
                    (COMPOSE_PROJECT_LABEL.to_owned(), project.clone()),
                    (COMPOSE_SERVICE_LABEL.to_owned(), "web".to_owned()),
                ]),
                HostConfig {
                    mounts: Some(vec![Mount {
                        typ: Some(MountType::VOLUME),
                        source: Some(volume.clone()),
                        target: Some("/data".into()),
                        ..Default::default()
                    }]),
                    port_bindings: Some(HashMap::from([(
                        "80/tcp".to_owned(),
                        Some(vec![PortBinding {
                            host_ip: Some("127.0.0.1".into()),
                            host_port: Some(String::new()),
                        }]),
                    )])),
                    restart_policy: Some(bollard::models::RestartPolicy {
                        name: Some(bollard::models::RestartPolicyNameEnum::UNLESS_STOPPED),
                        maximum_retry_count: None,
                    }),
                    ..Default::default()
                },
            )
            .await;

            // A managed container of the same run is not discovered.
            managed(scope).await;

            let discovery =
                DockerDiscovery::new(scope.docker.clone()).with_label_filter(scope.labels());
            let found = discovery.unmanaged_containers().await.unwrap();
            assert_eq!(found.len(), 1, "{found:#?}");
            let c = &found[0];
            assert_eq!(c.name, name);
            assert_eq!(c.image, CADDY);
            assert_eq!(c.image_in_registry, Some(true));
            assert!(c.running);
            assert_eq!(c.compose_project(), Some(project.as_str()));
            assert_eq!(c.compose_service(), Some("web"));
            let env: Vec<(&str, &str)> = c.env.iter().collect();
            assert_eq!(
                env,
                [("APP_MODE", "test"), ("API_TOKEN", "not-a-real-token")]
            );
            assert_eq!(c.command, Some(vec!["sleep".to_owned(), "300".to_owned()]));
            assert_eq!(c.entrypoint, None);
            assert_eq!(c.restart, DiscoveredRestart::UnlessStopped);
            assert_eq!(c.mounts.len(), 1);
            assert_eq!(c.mounts[0].source, MountSource::Volume(volume.clone()));
            assert_eq!(c.mounts[0].target, "/data");
            assert!(!c.mounts[0].read_only);
            let port = c
                .ports
                .iter()
                .find(|p| p.container_port.get() == 80)
                .unwrap();
            assert_eq!(port.host_ip, Some("127.0.0.1".parse().unwrap()));
            assert!(port.host_port.is_some_and(|p| p > 0));
            assert!(
                c.networks
                    .iter()
                    .any(|n| n.name == "bridge" && n.ip.is_some())
            );

            let plan = Planner::new().plan(&found, None);
            let candidate = &plan.candidates[0];
            assert_eq!(candidate.project.as_str(), project);
            assert_eq!(candidate.service.as_str(), "web");
            assert_eq!(candidate.volumes[0].to_string(), format!("{volume}:/data"));
            assert_eq!(candidate.secret_candidates().count(), 1);
            // The command override and the unused published port need review.
            assert_eq!(candidate.classification, Classification::NeedsReview);
        })
        .await;
}

#[tokio::test]
#[ignore = "needs a Docker daemon"]
async fn dumps_nginx_inside_a_container() {
    TestScope::new()
        .run(async |scope| {
            scope.ensure_image(NGINX).await;
            let name = scope.name("nginx");
            unmanaged(
                scope,
                &name,
                NGINX,
                None,
                Vec::new(),
                Labels::new(),
                HostConfig::default(),
            )
            .await;

            let config = load(&ContainerNginx::new(scope.docker.clone(), &name))
                .await
                .unwrap();
            let default = config
                .sites
                .iter()
                .find(|s| s.server_names == ["localhost"])
                .expect("the image's default server");
            assert!(default.listens.iter().any(|l| l.port == Some(80)));
            assert!(
                default
                    .origin
                    .as_deref()
                    .unwrap()
                    .starts_with("/etc/nginx/conf.d/default.conf:")
            );

            // nginx's own container is not a candidate.
            let found = DockerDiscovery::new(scope.docker.clone())
                .with_label_filter(scope.labels())
                .unmanaged_containers()
                .await
                .unwrap();
            let plan = Planner::new()
                .with_nginx_container(&name)
                .plan(&found, Some(&config));
            assert_eq!(plan.nginx_container.as_deref(), Some(name.as_str()));
            assert_eq!(plan.candidates.len(), 0);

            // A container without nginx fails cleanly.
            let err = ContainerNginx::new(scope.docker.clone(), scope.name("missing"))
                .dump()
                .await
                .unwrap_err();
            assert!(
                matches!(err, zefir_domain::ports::DiscoveryError::Failed(_)),
                "{err}"
            );
        })
        .await;
}
