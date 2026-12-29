//! Integration tests for `CaddyGateway` against a real Caddy container.
//!
//! Run with `cargo test -p zefir-adapters -- --ignored`.
#![cfg(feature = "test-support")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::num::NonZeroU16;
use std::time::Duration;

use serde_json::json;
use zefir_adapters::caddy::{CaddyGateway, HostRoute};
use zefir_adapters::test_support::{TestScope, WHOAMI, https_client, wait_for_https};
use zefir_domain::ports::{
    ContainerExec as _, ContainerRuntime, ContainerSpec, ExecEvent, ExecSpec, Labels,
    NetworkAttachment, NetworkSpec, ProxyError, ProxyGateway, ProxyRoute, RestartPolicy, RouteId,
    RouteTarget, Upstream,
};
use zefir_domain::{EnvKey, EnvVars, Hostname, ImageRef, RouteMatch};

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
            let route =
                |target| ProxyRoute::new(id.clone(), [Hostname::new(HOST).unwrap()], target);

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
                .upsert_route(&ProxyRoute::new(
                    id.clone(),
                    [Hostname::new(HOST).unwrap()],
                    RouteTarget::Upstreams(vec![upstream.clone()]),
                ))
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
                    [Hostname::new("*.zefir.test").unwrap()],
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

/// Runs `argv` in a container and returns what it prints.
async fn exec(scope: &TestScope, container: &str, argv: &[&str]) -> String {
    use futures_util::StreamExt as _;
    let spec = ExecSpec {
        argv: argv.iter().map(ToString::to_string).collect(),
        env: vec![],
    };
    let mut output = scope.runtime.exec(container, spec, None).await.unwrap();
    let mut printed = Vec::new();
    while let Some(event) = output.next().await {
        if let ExecEvent::Stdout(bytes) = event.unwrap() {
            printed.extend(bytes);
        }
    }
    String::from_utf8(printed).unwrap()
}

/// Starts a server that answers `<label> <request target>`, exactly as it
/// received it (`whoami` redirects paths that are not clean).
async fn start_echo(scope: &TestScope, network: &str, label: &str) -> Upstream {
    let name = scope.name(label);
    let body = format!("{label} {{http.request.orig_uri}}");
    let cmd = ["caddy", "respond", "--listen", ":80", "--body", &body];
    scope
        .runtime
        .create_container(&ContainerSpec {
            name: name.clone(),
            image: ImageRef::new(zefir_adapters::test_support::CADDY).unwrap(),
            cmd: Some(cmd.iter().map(ToString::to_string).collect()),
            env: EnvVars::new(),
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

/// Services sharing hosts by path, against Caddy's real matcher: this is where
/// a change of its behaviour shows.
#[tokio::test]
#[ignore = "requires Docker"]
async fn services_share_a_host_by_path() {
    TestScope::new()
        .run(async |scope| {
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

            // Crossed: each service has the root of one host and a path of the
            // other, so no order of two routes would do.
            let route = |name: &str, domains: &[&str], up: &Upstream| {
                ProxyRoute::new(
                    RouteId::new(format!("{}{name}", scope.naming.route_prefix())).unwrap(),
                    domains.iter().map(|d| d.parse::<RouteMatch>().unwrap()),
                    RouteTarget::Upstreams(vec![up.clone()]),
                )
            };
            let web_up = start_echo(scope, &edge, "web").await;
            let api_up = start_echo(scope, &edge, "api").await;
            let deep_up = start_echo(scope, &edge, "deep").await;
            let web = route("web", &["x.zefir.test", "y.zefir.test/api"], &web_up);
            let api = route("api", &["y.zefir.test", "x.zefir.test/api"], &api_up);
            let deep = route("deep", &["x.zefir.test/api/v2"], &deep_up);
            for route in [&deep, &api, &web] {
                gateway.upsert_route(route).await.unwrap();
            }
            wait_for_https(caddy.https_port, "x.zefir.test", |s, _| s == 200).await;
            wait_for_https(caddy.https_port, "y.zefir.test", |s, _| s == 200).await;

            // Sends the path as it is written (an HTTP client library would
            // clean it): the service that answers, and the path it received.
            let ask = async |host: &str, path: &str| {
                let resolve = format!("{host}:443:127.0.0.1");
                let url = format!("https://{host}{path}");
                let argv = ["curl", "-sk", "--path-as-is", "--resolve", &resolve, &url];
                let body = exec(scope, &caddy.container, &argv).await;
                let (name, received) = body
                    .split_once(' ')
                    .unwrap_or_else(|| panic!("{url}: {body:?}"));
                (name.to_owned(), received.to_owned())
            };
            let check = async || {
                for (host, path, service) in [
                    ("x.zefir.test", "/", "web"),
                    ("x.zefir.test", "/api", "api"),
                    ("x.zefir.test", "/api/", "api"),
                    ("x.zefir.test", "/api/x", "api"),
                    ("x.zefir.test", "/api?x=1", "api"),
                    ("x.zefir.test", "/API/X", "api"),
                    ("x.zefir.test", "/%61pi/x", "api"),
                    ("x.zefir.test", "//api/x", "api"),
                    ("x.zefir.test", "/admin/../api/x", "api"),
                    ("x.zefir.test", "/api/v2", "deep"),
                    ("x.zefir.test", "/api/v2/x", "deep"),
                    ("x.zefir.test", "/api/v20", "api"),
                    ("x.zefir.test", "/apix", "web"),
                    ("x.zefir.test", "/api;v=1", "web"),
                    ("x.zefir.test", "/api.", "web"),
                    ("x.zefir.test", "/api%20", "web"),
                    ("x.zefir.test", "/api/../admin", "web"),
                    ("x.zefir.test", "/api/%2e%2e/admin", "web"),
                    ("x.zefir.test", "/api/..%5cadmin", "api"),
                    ("y.zefir.test", "/", "api"),
                    ("y.zefir.test", "/api/x", "web"),
                ] {
                    let (name, received) = ask(host, path).await;
                    assert_eq!(name, service, "{host}{path}");
                    // The prefix stays, and the path is not cleaned (Go prints
                    // escapes in uppercase).
                    assert_eq!(received.to_lowercase(), path.to_lowercase(), "{host}{path}");
                }
                for (path, service) in [
                    ("/api%2Fx", "api"),
                    ("/api%2f..%2fadmin", "web"),
                    ("/foo%2f..%2fapi/x", "api"),
                ] {
                    assert_eq!(ask("x.zefir.test", path).await.0, service, "{path}");
                }
            };
            check().await;

            // One service redeployed: the order does not change.
            gateway.remove_route(&web.id).await.unwrap();
            gateway.upsert_route(&web).await.unwrap();
            gateway
                .switch_upstreams(&api.id, std::slice::from_ref(&api_up))
                .await
                .unwrap();
            check().await;

            // Shuffled by hand: noticed, and one write puts everything back.
            let client = reqwest::Client::new();
            let url = format!("{}/config/apps/http/servers/zefir/routes", caddy.admin_url);
            let mut list: Vec<serde_json::Value> =
                client.get(&url).send().await.unwrap().json().await.unwrap();
            assert_eq!(list.len(), 5);
            list.reverse();
            let shuffled = client.patch(&url).json(&list).send().await.unwrap();
            assert!(shuffled.status().is_success());
            let seen = gateway.list_routes().await.unwrap();
            assert!(seen.iter().any(|r| r.route.is_none()), "{seen:?}");
            gateway.upsert_route(&deep).await.unwrap();
            let seen = gateway.list_routes().await.unwrap();
            let read: Vec<_> = seen.into_iter().map(|r| r.route.unwrap()).collect();
            assert_eq!(read, [api.clone(), deep.clone(), web.clone()]);
            check().await;

            // A service in maintenance answers 503 on its own paths only.
            gateway
                .upsert_route(&ProxyRoute {
                    target: RouteTarget::Maintenance,
                    ..api.clone()
                })
                .await
                .unwrap();
            let http = https_client(caddy.https_port, "x.zefir.test", false).unwrap();
            for (path, status) in [("/api/x", 503), ("/", 200), ("/api/v2/x", 200)] {
                let url = format!("https://x.zefir.test:{}{path}", caddy.https_port);
                let response = http.get(&url).send().await.unwrap();
                assert_eq!(response.status().as_u16(), status, "{path}");
            }

            // Three services, two hosts, two certificates.
            let certificates = exec(
                scope,
                &caddy.container,
                &["ls", "/data/caddy/certificates/local"],
            )
            .await;
            assert_eq!(
                certificates.split_whitespace().collect::<Vec<_>>(),
                ["x.zefir.test", "y.zefir.test"]
            );
        })
        .await;
}
