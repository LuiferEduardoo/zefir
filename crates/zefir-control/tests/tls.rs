//! The API listener: HTTPS with a throwaway certificate generated per test, plain
//! HTTP, and certificate loading errors.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::extract::ConnectInfo;
use axum::routing::get;
use rcgen::{CertifiedKey, KeyPair, generate_simple_self_signed};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_util::sync::CancellationToken;
use zefir_control::server::{ServerError, TlsConfig, serve};

/// Answers `/peer` with the client's IP, as handlers see it.
fn router() -> Router {
    Router::new().route(
        "/peer",
        get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
    )
}

/// A self-signed certificate for `localhost` written as PEM files.
struct Pki {
    _dir: TempDir,
    der: CertificateDer<'static>,
    cert: PathBuf,
    key: PathBuf,
}

fn throwaway_pki() -> Pki {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cert_path = dir.path().join("cert.pem");
    let key_path = dir.path().join("key.pem");
    std::fs::write(&cert_path, cert.pem()).unwrap();
    std::fs::write(&key_path, signing_key.serialize_pem()).unwrap();
    Pki {
        der: cert.der().clone(),
        _dir: dir,
        cert: cert_path,
        key: key_path,
    }
}

async fn start(tls: Option<TlsConfig>) -> (SocketAddr, CancellationToken, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(serve(listener, router(), tls, shutdown.clone()));
    let task = tokio::spawn(async move { server.await.unwrap().unwrap() });
    (addr, shutdown, task)
}

/// Sends `GET /peer` and returns whatever the server answered.
async fn get_peer(mut stream: impl AsyncRead + AsyncWrite + Unpin) -> String {
    stream
        .write_all(b"GET /peer HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = Vec::new();
    // A peer closing without `close_notify` is not what is under test.
    let _ = stream.read_to_end(&mut response).await;
    String::from_utf8_lossy(&response).into_owned()
}

fn connector(trusted: &CertificateDer<'static>) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.add(trusted.clone()).unwrap();
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

fn localhost() -> ServerName<'static> {
    ServerName::try_from("localhost").unwrap()
}

#[tokio::test]
async fn serves_https_with_the_configured_certificate() {
    let pki = throwaway_pki();
    let tls = TlsConfig::from_pem_files(&pki.cert, &pki.key)
        .await
        .unwrap();
    let (addr, shutdown, task) = start(Some(tls)).await;

    let tcp = TcpStream::connect(addr).await.unwrap();
    let stream = connector(&pki.der).connect(localhost(), tcp).await.unwrap();
    let response = get_peer(stream).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(
        response.ends_with("127.0.0.1"),
        "handlers see the client address: {response}"
    );

    // A client that does not trust the certificate fails the handshake.
    let other = throwaway_pki();
    let tcp = TcpStream::connect(addr).await.unwrap();
    let err = connector(&other.der)
        .connect(localhost(), tcp)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("certificate"), "{err}");

    // Plain HTTP is not served on a TLS listener.
    let response = get_peer(TcpStream::connect(addr).await.unwrap()).await;
    assert!(!response.contains("200 OK"), "{response}");

    shutdown.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn serves_plain_http_without_tls() {
    let (addr, shutdown, task) = start(None).await;
    let response = get_peer(TcpStream::connect(addr).await.unwrap()).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.ends_with("127.0.0.1"), "{response}");
    shutdown.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn unusable_certificates_are_reported() {
    let pki = throwaway_pki();
    let missing = pki.cert.with_file_name("missing.pem");
    let garbage = pki.cert.with_file_name("garbage.pem");
    std::fs::write(&garbage, "not a pem file").unwrap();
    let foreign_key = pki.cert.with_file_name("foreign.pem");
    std::fs::write(&foreign_key, KeyPair::generate().unwrap().serialize_pem()).unwrap();

    let cases: [(&Path, &Path); 4] = [
        (&missing, &pki.key),
        (&pki.cert, &missing),
        (&garbage, &pki.key),
        (&pki.cert, &garbage),
    ];
    for (cert, key) in cases {
        let err = TlsConfig::from_pem_files(cert, key).await.unwrap_err();
        assert!(matches!(err, ServerError::Tls { .. }), "{err:?}");
        let message = err.to_string();
        assert!(
            message.contains(&cert.display().to_string()),
            "names the files: {message}"
        );
    }
    // A key that does not belong to the certificate is refused too.
    let err = TlsConfig::from_pem_files(&pki.cert, &foreign_key).await;
    assert!(err.is_err(), "mismatched key accepted");
}
