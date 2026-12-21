//! Integration tests for `CaddyGateway` against a real Caddy container.
//!
//! Run with `cargo test -p zefir-adapters -- --ignored`.
#![cfg(feature = "test-support")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::num::NonZeroU16;
use std::time::Duration;

use serde_json::json;
use zefir_adapters::caddy::CaddyGateway;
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
