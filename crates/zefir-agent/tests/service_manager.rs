//! End-to-end test of the service use cases against real Docker and Caddy.
//!
//! Run with `cargo test -p zefir-agent -- --ignored`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use zefir_adapters::caddy::CaddyGateway;
use zefir_adapters::test_support::{TestScope, WHOAMI, wait_for_https};
use zefir_agent::{ServiceDefinition, ServiceManager};
use zefir_domain::ports::{ContainerRuntime, ContainerState, Labels, NetworkSpec, ProxyGateway};
use zefir_domain::{
    DomainId, EnvKey, Exposure, Hostname, ImageRef, Project, ProjectId, ProjectName, Service,
    ServiceDomain, ServiceId, ServiceName, Timestamp,
};

const HOST: &str = "shop.zefir.test";

fn whoami(project: &Project, name: &str) -> Service {
    let mut svc = Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new(name).unwrap(),
        ImageRef::new(WHOAMI).unwrap(),
        Timestamp::EPOCH,
    );
    svc.env.insert(EnvKey::new("WHOAMI_NAME").unwrap(), name);
    svc.stop_grace = Duration::from_secs(2);
    svc
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn services_are_isolated_routed_and_controllable() {
    TestScope::new()
        .run(async |scope| {
            scope.ensure_image(WHOAMI).await;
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
            let manager = ServiceManager::new(
                Arc::new(scope.runtime.clone()),
                Arc::new(gateway.clone()),
                naming.clone(),
            );

            let project = Project::new(
                ProjectId::generate(),
                ProjectName::new("shop").unwrap(),
                Timestamp::EPOCH,
            );
            let project_net = naming.project_network(&project.name);

            // An internal "database" and a public API.
            let db = ServiceDefinition::new(project.clone(), whoami(&project, "db"));
            let mut api_svc = whoami(&project, "api");
            api_svc.exposure = Exposure::Public {
                port: NonZeroU16::new(80).unwrap(),
            };
            let mut api = ServiceDefinition::new(project.clone(), api_svc);
            api.domains.push(ServiceDomain {
                id: DomainId::generate(),
                service_id: api.service.id,
                hostname: Hostname::new(HOST).unwrap(),
                created_at: Timestamp::EPOCH,
            });

            manager.create_service(&db).await.unwrap();
            manager.create_service(&api).await.unwrap();
            wait_for_https(caddy.https_port, HOST, |s, b| {
                s == 200 && b.contains("Name: api")
            })
            .await;

            // Isolation: the database only joins the project network and publishes nothing.
            let db_info = manager.status(&db).await.unwrap().unwrap();
            assert_eq!(db_info.state, ContainerState::Running);
            assert_eq!(db_info.networks, vec![project_net.clone()]);
            let api_info = manager.status(&api).await.unwrap().unwrap();
            let mut expected = vec![edge.clone(), project_net.clone()];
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
            manager.stop_service(&api).await.unwrap();
            wait_for_https(caddy.https_port, HOST, |s, _| s == 503).await;
            assert_eq!(
                manager.status(&api).await.unwrap().unwrap().state,
                ContainerState::Exited
            );

            manager.start_service(&api).await.unwrap();
            wait_for_https(caddy.https_port, HOST, |s, b| {
                s == 200 && b.contains("Name: api")
            })
            .await;

            manager.restart_service(&api).await.unwrap();
            wait_for_https(caddy.https_port, HOST, |s, b| {
                s == 200 && b.contains("Name: api")
            })
            .await;

            // Re-creating is idempotent (replaces the container).
            manager.create_service(&api).await.unwrap();
            wait_for_https(caddy.https_port, HOST, |s, b| {
                s == 200 && b.contains("Name: api")
            })
            .await;

            // Remove: route and container are gone, the database keeps running.
            manager.remove_service(&api).await.unwrap();
            assert!(manager.status(&api).await.unwrap().is_none());
            assert_eq!(gateway.list_route_ids().await.unwrap(), vec![]);
            assert_eq!(
                manager.status(&db).await.unwrap().unwrap().state,
                ContainerState::Running
            );
            manager.remove_service(&db).await.unwrap();
        })
        .await;
}
