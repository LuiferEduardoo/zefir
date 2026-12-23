//! The dashboard published through a real Caddy (`zefir-test-*` container,
//! internal issuer): the `zefir-dashboard` route dials the Control Plane's
//! proxy socket in a directory mounted into Caddy, sets HSTS, replaces the
//! client's `X-Forwarded-For`, streams Server-Sent Events unbuffered, and is
//! restored after Caddy restarts with an empty configuration.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::convert::Infallible;
use std::net::{IpAddr, TcpListener};
use std::num::NonZeroU16;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::response::sse::{Event, Sse};
use axum::routing::get;
use futures_util::stream::{self, StreamExt as _};
use tokio_util::sync::CancellationToken;
use zefir_adapters::caddy::{AdminEndpoint, CaddyConfig, CaddyGateway, RouteChange, TlsIssuer};
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteNodeRepository, SqliteProjectRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_adapters::test_support::{CADDY, TestScope, https_client};
use zefir_control::app::{ControlOptions, ControlPlane, Repositories};
use zefir_control::edge::{DashboardRoute, HSTS, dashboard_route};
use zefir_control::http::auth::Client;
use zefir_control::http::dashboard::Dashboard;
use zefir_control::server::{bind_proxy_socket, serve_proxy};
use zefir_domain::ports::{
    BindMount, ContainerRuntime as _, ContainerSpec, NetworkAttachment, NetworkSpec, PortProtocol,
    ProxyGateway as _, PublishedPort, RestartPolicy,
};
use zefir_domain::{EnvKey, EnvVars, Hostname, ImageRef};

const HOST: &str = "dashboard.zefir.test";
const ADMIN: &str = "unix//run/zefir/caddy-admin.sock|0666";

async fn control_plane() -> Arc<ControlPlane> {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        registries: Arc::new(
            zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(pool.clone()),
        ),
        releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
        deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: Arc::new(SqliteNodeRepository::new(pool.clone())),
    };
    Arc::new(ControlPlane::new(
        repos,
        Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
        Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
        Arc::new(zefir_adapters::clock::SystemClock),
        ControlOptions::default(),
    ))
}

/// The Control Plane's router plus two probes: the client address handlers
/// see, and an event stream that sends one event and stays open.
async fn router() -> Router {
    let probes = Router::new()
        .route(
            "/test/client",
            get(|Client(client): Client| async move { client.ip.unwrap_or_default() }),
        )
        .route(
            "/test/events",
            get(|| async {
                let first =
                    stream::once(async { Ok::<_, Infallible>(Event::default().data("hello")) });
                Sse::new(first.chain(stream::pending()))
            }),
        );
    zefir_control::http::router(control_plane().await).merge(probes)
}

/// A free TCP port on 127.0.0.1 (published at a fixed port so it survives
/// the container's restart).
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn wait_for_admin(gateway: &CaddyGateway, socket: &Path) {
    for _ in 0..100 {
        if socket.exists() && gateway.bootstrap().await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the Caddy Admin API never answered on {}", socket.display());
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn caddy_publishes_the_dashboard_and_the_route_survives_a_restart() {
    TestScope::new()
        .run(async |scope| {
            scope.ensure_image(CADDY).await;
            let edge = scope.naming.edge_network();
            scope
                .runtime
                .ensure_network(&NetworkSpec {
                    name: edge.clone(),
                    internal: false,
                    labels: scope.labels(),
                })
                .await
                .unwrap();

            // The host directory mounted at /run/zefir in Caddy, like
            // /run/zefir/caddy in production, with the proxy socket under
            // control/.
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("control")).unwrap();
            let https_port = free_port();
            let mut env = EnvVars::new();
            env.insert(EnvKey::new("CADDY_ADMIN").unwrap(), ADMIN);
            let name = scope.name("caddy-dashboard");
            scope
                .runtime
                .create_container(&ContainerSpec {
                    name: name.clone(),
                    image: ImageRef::new(CADDY).unwrap(),
                    cmd: Some(vec!["caddy".into(), "run".into()]),
                    env,
                    labels: scope.labels(),
                    networks: vec![NetworkAttachment {
                        network: edge.clone(),
                        aliases: vec![],
                    }],
                    published_ports: vec![PublishedPort {
                        host_ip: IpAddr::from([127, 0, 0, 1]),
                        host_port: https_port,
                        container_port: NonZeroU16::new(443).unwrap(),
                        protocol: PortProtocol::Tcp,
                    }],
                    mounts: vec![BindMount {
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

            let admin_socket = dir.path().join("caddy-admin.sock");
            let mut caddy = CaddyConfig::new(
                AdminEndpoint::Unix(admin_socket.clone()),
                scope.naming.route_prefix(),
            );
            caddy.server.tls = TlsIssuer::Internal;
            caddy.server.admin_listen = Some(ADMIN.to_owned());
            let gateway = Arc::new(CaddyGateway::new(caddy).unwrap());
            wait_for_admin(&gateway, &admin_socket).await;

            let shutdown = CancellationToken::new();
            let listener = bind_proxy_socket(&dir.path().join("control/http.sock")).unwrap();
            tokio::spawn(serve_proxy(listener, router().await, shutdown.clone()));

            let keeper = DashboardRoute::new(
                gateway.clone(),
                dashboard_route(
                    Hostname::new(HOST).unwrap(),
                    "unix//run/zefir/control/http.sock",
                ),
            );
            assert_eq!(keeper.reconcile().await.unwrap(), RouteChange::Created);
            assert_eq!(
                keeper.reconcile().await.unwrap(),
                RouteChange::Unchanged,
                "Caddy returns the route as it was written: no reload per tick"
            );

            let client = https_client(https_port, HOST, false).unwrap();
            let base = format!("https://{HOST}:{https_port}");
            let healthz = async || client.get(format!("{base}/healthz")).send().await;

            // The API, with HSTS.
            let mut response = None;
            for _ in 0..100 {
                match healthz().await {
                    Ok(r) if r.status().is_success() => {
                        response = Some(r);
                        break;
                    }
                    _ => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
            let response = response.expect("the dashboard route never answered");
            assert_eq!(
                response.headers()["strict-transport-security"]
                    .to_str()
                    .unwrap(),
                HSTS
            );
            assert_eq!(response.text().await.unwrap(), "ok");

            // The dashboard: the built one, or the 503 placeholder page when
            // `web/build` was missing at compile time (as in the CI
            // integration job, which builds no dashboard).
            let page = client.get(format!("{base}/")).send().await.unwrap();
            let expected = if Dashboard::embedded().is_built() {
                200
            } else {
                503
            };
            assert_eq!(page.status().as_u16(), expected);
            assert!(
                page.headers()["content-type"]
                    .to_str()
                    .unwrap()
                    .starts_with("text/html")
            );

            // Caddy replaces the client's X-Forwarded-For with the peer it saw.
            let seen = client
                .get(format!("{base}/test/client"))
                .header("X-Forwarded-For", "198.51.100.66")
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            let seen: IpAddr = seen
                .parse()
                .unwrap_or_else(|_| panic!("not an IP: {seen:?}"));
            assert_ne!(
                seen,
                IpAddr::from([198, 51, 100, 66]),
                "spoofed address trusted"
            );

            // Server-Sent Events are flushed while the stream stays open.
            let mut events = client
                .get(format!("{base}/test/events"))
                .send()
                .await
                .unwrap();
            assert_eq!(events.status().as_u16(), 200);
            let chunk = tokio::time::timeout(Duration::from_secs(5), events.chunk())
                .await
                .expect("the first event was buffered")
                .unwrap()
                .unwrap();
            assert!(
                String::from_utf8_lossy(&chunk).contains("data: hello"),
                "{chunk:?}"
            );
            drop(events);

            // A restart starts Caddy from an empty configuration: the route
            // is gone until the Control Plane asserts it again.
            scope
                .runtime
                .stop_container(&name, Duration::from_secs(1))
                .await
                .unwrap();
            scope.runtime.start_container(&name).await.unwrap();
            let fresh = CaddyGateway::new({
                let mut caddy = CaddyConfig::new(
                    AdminEndpoint::Unix(admin_socket.clone()),
                    scope.naming.route_prefix(),
                );
                caddy.server.tls = TlsIssuer::Internal;
                caddy
            })
            .unwrap();
            let mut empty = false;
            for _ in 0..100 {
                if admin_socket.exists() && fresh.list_route_ids().await.is_ok() {
                    empty = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(empty, "Caddy did not come back");
            assert!(
                !healthz().await.is_ok_and(|r| r.status().is_success()),
                "the route survived the restart (then this test proves nothing)"
            );
            assert_eq!(keeper.reconcile().await.unwrap(), RouteChange::Created);
            let mut healed = false;
            for _ in 0..100 {
                if healthz().await.is_ok_and(|r| r.status().is_success()) {
                    healed = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(healed, "the dashboard did not come back after the restart");
            shutdown.cancel();
        })
        .await;
}
