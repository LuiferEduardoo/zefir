//! The proxy-only listener of `[proxy]`: a Unix socket for Caddy, on which
//! (and only on which) the client address is the last `X-Forwarded-For`
//! entry. Real sockets in a temporary directory, raw HTTP/1.1.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio_util::sync::CancellationToken;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteNodeRepository, SqliteProjectRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_control::app::{ControlOptions, ControlPlane, Repositories};
use zefir_control::http::auth::Client;
use zefir_control::server::{
    PROXY_SOCKET_MODE, ServerError, bind_proxy_socket, serve, serve_proxy,
};
use zefir_domain::Timestamp;
use zefir_domain::ports::ManualClock;

/// Answers `/client` with the client address handlers see (`none` without).
fn echo() -> Router {
    Router::new().route(
        "/client",
        get(|Client(client): Client| async move { client.ip.unwrap_or_else(|| "none".into()) }),
    )
}

/// Sends a raw HTTP/1.1 request and returns the status code and body.
async fn send(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: zefir.example.com\r\n");
    for (name, value) in headers {
        let _ = write!(request, "{name}: {value}\r\n");
    }
    let _ = write!(
        request,
        "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8_lossy(&response).into_owned();
    let status = response[9..12].parse().unwrap();
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();
    (status, body)
}

/// Both listeners of `router`: the proxy socket in `dir` and loopback TCP.
struct Listeners {
    socket: std::path::PathBuf,
    tcp: SocketAddr,
    shutdown: CancellationToken,
}

impl Listeners {
    async fn start(dir: &Path, router: Router) -> Self {
        let socket = dir.join("http.sock");
        let shutdown = CancellationToken::new();
        let proxy = bind_proxy_socket(&socket).unwrap();
        tokio::spawn(serve_proxy(proxy, router.clone(), shutdown.clone()));
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        tokio::spawn(serve(tcp, router, None, shutdown.clone()));
        Self {
            socket,
            tcp: addr,
            shutdown,
        }
    }

    async fn proxied(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let stream = UnixStream::connect(&self.socket).await.unwrap();
        send(stream, method, path, headers, body).await
    }

    async fn direct(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let stream = TcpStream::connect(self.tcp).await.unwrap();
        send(stream, method, path, headers, body).await
    }
}

impl Drop for Listeners {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

#[tokio::test]
async fn only_the_proxy_listener_trusts_x_forwarded_for() {
    let dir = TempDir::new().unwrap();
    let l = Listeners::start(dir.path(), echo()).await;
    let xff = [("X-Forwarded-For", "10.9.9.9, 203.0.113.7")];

    // The last entry is the one Caddy appended.
    assert_eq!(
        l.proxied("GET", "/client", &xff, "").await,
        (200, "203.0.113.7".into())
    );
    assert_eq!(
        l.proxied("GET", "/client", &[], "").await,
        (200, "none".into()),
        "no header, no address"
    );
    assert_eq!(
        l.direct("GET", "/client", &xff, "").await,
        (200, "127.0.0.1".into()),
        "the TCP listener keeps the peer address"
    );
}

#[tokio::test]
async fn the_socket_is_private_and_a_stale_one_is_replaced() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("http.sock");

    let first = bind_proxy_socket(&path).unwrap();
    let meta = fs::symlink_metadata(&path).unwrap();
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.permissions().mode() & 0o777, PROXY_SOCKET_MODE);
    assert_eq!(PROXY_SOCKET_MODE, 0o600);
    // A crash leaves the file behind: the next start replaces it.
    drop(first);
    assert!(path.exists());
    let second = bind_proxy_socket(&path).unwrap();
    drop(second);

    // Anything else at that path is never deleted.
    let file = dir.path().join("not-a-socket");
    fs::write(&file, "keep me").unwrap();
    let err = bind_proxy_socket(&file).unwrap_err();
    assert!(matches!(err, ServerError::Socket { .. }), "{err}");
    assert!(err.to_string().contains("not a socket"), "{err}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "keep me");

    // A missing directory is an error, not created.
    assert!(bind_proxy_socket(&dir.path().join("missing/http.sock")).is_err());
}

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
        Arc::new(ManualClock::new(Timestamp::from_millis(1_800_000_000_000))),
        ControlOptions::default(),
    ))
}

/// Five failed logins from `xff` (each for another username, so only the
/// address throttle can trigger), then one more from `next`.
async fn throttled_after_failures(
    send: impl AsyncFn(&[(&str, &str)], String) -> (u16, String),
    xff: &str,
    next: &str,
) -> u16 {
    let json = ("Content-Type", "application/json");
    for i in 0..5 {
        let body = format!(r#"{{"username":"user{i}","password":"wrong"}}"#);
        let (status, _) = send(&[json, ("X-Forwarded-For", xff)], body).await;
        assert_eq!(status, 401);
    }
    let body = r#"{"username":"other","password":"wrong"}"#.to_owned();
    send(&[json, ("X-Forwarded-For", next)], body).await.0
}

#[tokio::test]
async fn the_login_throttle_sees_the_forwarded_address() {
    let dir = TempDir::new().unwrap();
    let app = control_plane().await;
    let l = Listeners::start(dir.path(), zefir_control::http::router(app)).await;

    // Through the proxy, each client has its own address...
    let proxied = async |headers: &[(&str, &str)], body: String| {
        l.proxied("POST", "/api/v1/auth/login", headers, &body)
            .await
    };
    assert_eq!(
        throttled_after_failures(proxied, "198.51.100.1", "198.51.100.1").await,
        429,
        "the forwarded address is locked"
    );
    assert_eq!(
        throttled_after_failures(proxied, "198.51.100.2", "198.51.100.3").await,
        401,
        "another forwarded address is not"
    );

    // ...while on the loopback listener the header changes nothing: every
    // request comes from 127.0.0.1.
    let direct = async |headers: &[(&str, &str)], body: String| {
        l.direct("POST", "/api/v1/auth/login", headers, &body).await
    };
    assert_eq!(
        throttled_after_failures(direct, "198.51.100.4", "198.51.100.5").await,
        429
    );
}
