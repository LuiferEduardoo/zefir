//! Integration tests for `CaddyGateway` against a real Caddy container.
//!
//! Run with `cargo test -p zefir-adapters -- --ignored`.
#![cfg(feature = "test-support")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::num::NonZeroU16;
use std::time::Duration;

use serde_json::json;
use zefir_adapters::caddy::{CaddyGateway, HostRoute};
use zefir_adapters::test_support::{TestScope, WHOAMI, wait_for_https};
use zefir_domain::ports::{
    ContainerRuntime, ContainerSpec, Labels, NetworkAttachment, NetworkSpec, ProxyError,
    ProxyGateway, ProxyRoute, RestartPolicy, RouteId, RouteTarget, Upstream,
};
use zefir_domain::{EnvKey, EnvVars, Hostname, ImageRef};

const HOST: &str = "whoami.zefir.test";

/// Starts a whoami container on `network` that reports `Name: <label>`.
async fn start_whoami(scope: &TestScope, network: &str, label: &str) -> Upstream {
    let mut env = EnvVars::new();
    env.insert(EnvKey::new("WHOAMI_NAME").unwrap(), label);
    let name = scope.name(label);
    scope
        .runtime
        .create_container(&ContainerSpec {
            name: name.clone(),
            image: ImageRef::new(WHOAMI).unwrap(),
            cmd: None,
            env,
            labels: Labels::new(),
            networks: vec![NetworkAttachment {
                network: network.to_owned(),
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
    scope.runtime.start_container(&name).await.unwrap();
    Upstream::new(name, NonZeroU16::new(80).unwrap())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn routes_tls_and_atomic_upstream_switching() {
    TestScope::new()
        .run(async |scope| {
            scope.ensure_image(WHOAMI).await;
            let edge = scope.naming.edge_network();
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
            let gateway = CaddyGateway::new(caddy.gateway_config(&scope.naming)).unwrap();

            gateway.bootstrap().await.unwrap();
            gateway.bootstrap().await.unwrap(); // idempotent
            assert_eq!(gateway.list_route_ids().await.unwrap(), vec![]);

            let blue = start_whoami(scope, &edge, "blue").await;
            let green = start_whoami(scope, &edge, "green").await;
            let id = RouteId::new(format!("{}whoami", scope.naming.route_prefix())).unwrap();
            let route = |target| ProxyRoute {
                id: id.clone(),
                hosts: vec![Hostname::new(HOST).unwrap()],
                target,
            };

            // 1. Route creation, served over HTTPS with the internal issuer.
            gateway
                .upsert_route(&route(RouteTarget::Upstreams(vec![blue.clone()])))
                .await
                .unwrap();
            gateway
                .upsert_route(&route(RouteTarget::Upstreams(vec![blue.clone()])))
                .await
                .unwrap();
            assert_eq!(gateway.list_route_ids().await.unwrap(), vec![id.clone()]);
            wait_for_https(caddy.https_port, HOST, |s, b| {
                s == 200 && b.contains("Name: blue")
            })
            .await;

            // 2. Atomic upstream switch.
            gateway
                .switch_upstreams(&id, std::slice::from_ref(&green))
                .await
                .unwrap();
            wait_for_https(caddy.https_port, HOST, |s, b| {
                s == 200 && b.contains("Name: green")
            })
            .await;

            // 3. Bootstrap again keeps the routes.
            gateway.bootstrap().await.unwrap();
            assert_eq!(gateway.list_route_ids().await.unwrap(), vec![id.clone()]);
            wait_for_https(caddy.https_port, HOST, |s, b| {
                s == 200 && b.contains("Name: green")
            })
            .await;

            // 4. Maintenance mode answers 503 and cannot be switched.
            gateway
                .upsert_route(&route(RouteTarget::Maintenance))
                .await
                .unwrap();
            wait_for_https(caddy.https_port, HOST, |s, _| s == 503).await;
            let err = gateway
                .switch_upstreams(&id, std::slice::from_ref(&blue))
                .await
                .unwrap_err();
            assert!(
                matches!(err, ProxyError::Rejected { status: 409, .. }),
                "{err:?}"
            );

            // 5. Back to proxying.
            gateway
                .upsert_route(&route(RouteTarget::Upstreams(vec![blue.clone()])))
                .await
                .unwrap();
            wait_for_https(caddy.https_port, HOST, |s, b| {
                s == 200 && b.contains("Name: blue")
            })
            .await;

            // 6. Errors for unknown or foreign routes.
            let missing = RouteId::new(format!("{}missing", scope.naming.route_prefix())).unwrap();
            let err = gateway
                .switch_upstreams(&missing, std::slice::from_ref(&blue))
                .await
                .unwrap_err();
            assert!(matches!(err, ProxyError::RouteNotFound(_)), "{err:?}");
            let foreign = ProxyRoute {
                id: RouteId::new("someone-else").unwrap(),
                ..route(RouteTarget::Maintenance)
            };
            assert!(matches!(
                gateway.upsert_route(&foreign).await,
                Err(ProxyError::Invalid(_))
            ));

            // 7. Reconcile removes stale managed routes but never foreign ones.
            let client = reqwest::Client::new();
            let routes_url = format!("{}/config/apps/http/servers/zefir/routes", caddy.admin_url);
            client
                .post(&routes_url)
                .json(&json!({
                    "@id": "foreign-route",
                    "match": [{ "host": ["foreign.zefir.test"] }],
                    "handle": [{ "handler": "static_response", "status_code": 204 }],
                }))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            let report = gateway.reconcile(&[]).await.unwrap();
            assert_eq!(report.removed, vec![id.clone()]);
            assert_eq!(gateway.list_route_ids().await.unwrap(), vec![]);
            let remaining: serde_json::Value = client
                .get(&routes_url)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(remaining.as_array().unwrap().len(), 1);
            assert_eq!(remaining[0]["@id"], "foreign-route");

            gateway.remove_route(&id).await.unwrap(); // removing a missing route succeeds
        })
        .await;
}

/// The production setup: the Admin API listens only on a Unix socket in a host
/// directory mounted into the Caddy container. Nothing on `zefir-edge` can reach it,
/// and no admin port is published.
#[tokio::test]
#[ignore = "requires Docker"]
async fn admin_api_over_a_unix_socket() {
    TestScope::new()
        .run(async |scope| {
            scope
                .ensure_image(zefir_adapters::test_support::CADDY)
                .await;
            scope.ensure_image(WHOAMI).await;
            let edge = scope.naming.edge_network();
            scope
                .runtime
                .ensure_network(&NetworkSpec {
                    name: edge.clone(),
                    internal: false,
                    labels: Labels::new(),
                })
                .await
                .unwrap();
            let dir = tempfile::tempdir().unwrap();
            let listen = "unix//run/zefir/caddy-admin.sock|0666";
            let mut env = EnvVars::new();
            env.insert(EnvKey::new("CADDY_ADMIN").unwrap(), listen);
            let name = scope.name("caddy-unix");
            scope
                .runtime
                .create_container(&ContainerSpec {
                    name: name.clone(),
                    image: ImageRef::new(zefir_adapters::test_support::CADDY).unwrap(),
                    cmd: Some(vec!["caddy".into(), "run".into()]),
                    env,
                    labels: Labels::new(),
                    networks: vec![NetworkAttachment {
                        network: edge.clone(),
                        aliases: vec![],
                    }],
                    published_ports: vec![],
                    mounts: vec![zefir_domain::ports::BindMount {
                        source: dir.path().to_owned(),
                        target: "/run/zefir".into(),
                        read_only: false,
                    }],
                    volumes: vec![],
                    restart_policy: RestartPolicy::No,
                    stop_grace: Duration::from_secs(1),
                    memory_limit_bytes: None,
                })
                .await
                .unwrap();
            scope.runtime.start_container(&name).await.unwrap();

            let socket = dir.path().join("caddy-admin.sock");
            let mut config = zefir_adapters::caddy::CaddyConfig::new(
                zefir_adapters::caddy::AdminEndpoint::Unix(socket.clone()),
                scope.naming.route_prefix(),
            );
            config.server.tls = zefir_adapters::caddy::TlsIssuer::Internal;
            config.server.admin_listen = Some(listen.to_owned());
            let gateway = CaddyGateway::new(config).unwrap();

            let mut ready = false;
            for _ in 0..100 {
                if socket.exists() && gateway.bootstrap().await.is_ok() {
                    ready = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(ready, "admin socket never answered");

            let upstream = start_whoami(scope, &edge, "unix").await;
            let id = RouteId::new(format!("{}unix", scope.naming.route_prefix())).unwrap();
            gateway
                .upsert_route(&ProxyRoute {
                    id: id.clone(),
                    hosts: vec![Hostname::new(HOST).unwrap()],
                    target: RouteTarget::Upstreams(vec![upstream.clone()]),
                })
                .await
                .unwrap();
            gateway.switch_upstreams(&id, &[upstream]).await.unwrap();
            assert_eq!(gateway.list_route_ids().await.unwrap(), vec![id]);

            // No TCP admin listener exists inside the container.
            let raw = scope
                .docker
                .inspect_container(
                    &name,
                    None::<bollard::query_parameters::InspectContainerOptions>,
                )
                .await
                .unwrap();
            let published = raw
                .host_config
                .and_then(|h| h.port_bindings)
                .unwrap_or_default();
            assert!(published.is_empty(), "{published:?}");
            scope.runtime.remove_container(&name, true).await.unwrap();
        })
        .await;
}

/// A service on `*.zefir.test` whose route was published first (Caddy lost its
/// configuration, say) must not take the traffic of the dashboard's host.
#[tokio::test]
#[ignore = "requires Docker"]
async fn a_wildcard_service_never_takes_the_dashboard_host() {
    TestScope::new()
        .run(async |scope| {
            scope.ensure_image(WHOAMI).await;
            let edge = scope.naming.edge_network();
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
            let gateway = CaddyGateway::new(caddy.gateway_config(&scope.naming)).unwrap();
            gateway.bootstrap().await.unwrap();
            let service = start_whoami(scope, &edge, "service").await;
            let dashboard = start_whoami(scope, &edge, "dashboard").await;

            let id = RouteId::new(format!("{}wild", scope.naming.route_prefix())).unwrap();
            gateway
                .upsert_route(&ProxyRoute::new(
                    id,
                    vec![Hostname::new("*.zefir.test").unwrap()],
                    RouteTarget::Upstreams(vec![service]),
                ))
                .await
                .unwrap();
            let route = HostRoute {
                id: "zefir-dashboard".into(),
                hosts: vec![Hostname::new("panel.zefir.test").unwrap()],
                dial: dashboard.dial(),
                response_headers: vec![],
            };
            gateway.ensure_host_route(&route).await.unwrap();

            wait_for_https(caddy.https_port, "other.zefir.test", |s, b| {
                s == 200 && b.contains("Name: service")
            })
            .await;
            let (_, body) =
                wait_for_https(caddy.https_port, "panel.zefir.test", |s, _| s == 200).await;
            assert!(body.contains("Name: dashboard"), "{body}");
        })
        .await;
}
