//! The API and dashboard listener: plain HTTP, or HTTPS with rustls when `[tls]`
//! is configured (see `docs/security.md#transport`).

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use axum::Router;
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// A listener failure.
#[derive(Debug, Error)]
pub enum ServerError {
    /// The certificate or key could not be read or used.
    #[error("cannot load the TLS certificate {cert} and key {key}: {source}")]
    Tls {
        /// The certificate file.
        cert: PathBuf,
        /// The key file.
        key: PathBuf,
        /// Why (never the key material).
        #[source]
        source: io::Error,
    },
    /// Serving failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A loaded certificate and key, ready to serve HTTPS.
#[derive(Clone)]
pub struct TlsConfig(RustlsConfig);

impl std::fmt::Debug for TlsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsConfig").finish_non_exhaustive()
    }
}

impl TlsConfig {
    /// Loads a PEM certificate chain (leaf first) and its PEM private key.
    ///
    /// # Errors
    ///
    /// [`ServerError::Tls`] if a file is unreadable, holds no certificate or key,
    /// or the key does not suit the certificate.
    pub async fn from_pem_files(cert: &Path, key: &Path) -> Result<Self, ServerError> {
        RustlsConfig::from_pem_file(cert, key)
            .await
            .map(Self)
            .map_err(|source| ServerError::Tls {
                cert: cert.to_owned(),
                key: key.to_owned(),
                source,
            })
    }
}

/// Serves `router` on `listener` until `shutdown` is cancelled, then stops
/// accepting connections and waits for the open ones to finish (live streams end
/// on the same token). With `tls`, every connection must complete a TLS
/// handshake (HTTP/1.1 or HTTP/2 over ALPN); without, it speaks plain HTTP.
/// Handlers see the client's address as `ConnectInfo<SocketAddr>`.
///
/// # Errors
///
/// I/O failures of the listener.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    tls: Option<TlsConfig>,
    shutdown: CancellationToken,
) -> Result<(), ServerError> {
    let service = router.into_make_service_with_connect_info::<SocketAddr>();
    match tls {
        None => {
            axum::serve(listener, service)
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await?;
        }
        Some(TlsConfig(config)) => {
            let handle = axum_server::Handle::<SocketAddr>::new();
            let stopper = handle.clone();
            tokio::spawn(async move {
                shutdown.cancelled().await;
                stopper.graceful_shutdown(None);
            });
            axum_server::Server::from_listener(listener)
                .acceptor(RustlsAcceptor::new(config))
                .handle(handle)
                .serve(service)
                .await?;
        }
    }
    Ok(())
}
