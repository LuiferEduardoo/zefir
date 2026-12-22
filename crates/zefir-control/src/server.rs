//! The API and dashboard listeners: `listen` (plain HTTP, or HTTPS with rustls
//! when `[tls]` is configured) and the optional proxy-only Unix socket of
//! `[proxy]` (see `docs/security.md#transport`).

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use axum::Router;
use axum::extract::Request;
use axum::http::HeaderMap;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use thiserror::Error;
use tokio::net::{TcpListener, UnixListener};
use tokio_util::sync::CancellationToken;

use crate::http::auth::ForwardedClient;

/// Mode of the proxy socket: its owner (the Control Plane's user) and root
/// (Caddy in its container) only. Whoever can connect can choose the client
/// address through `X-Forwarded-For`.
pub const PROXY_SOCKET_MODE: u32 = 0o600;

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
    /// The proxy socket could not be created.
    #[error("cannot listen on the Unix socket {path}: {source}")]
    Socket {
        /// The socket path.
        path: PathBuf,
        /// Why.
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

/// Binds the proxy-only listener on the Unix socket `path` with mode
/// [`PROXY_SOCKET_MODE`]. A socket file left by a previous run is replaced;
/// any other file at `path` is an error (it is never deleted). The directory
/// must exist (systemd's `RuntimeDirectory=` creates it).
///
/// # Errors
///
/// [`ServerError::Socket`] when `path` holds something else than a socket, or
/// binding or setting the mode fails.
pub fn bind_proxy_socket(path: &Path) -> Result<UnixListener, ServerError> {
    let error = |source| ServerError::Socket {
        path: path.to_owned(),
        source,
    };
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => std::fs::remove_file(path).map_err(error)?,
        Ok(_) => {
            return Err(error(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the path exists and is not a socket",
            )));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(error(err)),
    }
    let listener = UnixListener::bind(path).map_err(error)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(PROXY_SOCKET_MODE))
        .map_err(error)?;
    Ok(listener)
}

/// Serves `router` on the proxy-only `listener` (plain HTTP: Caddy terminates
/// TLS) until `shutdown` is cancelled. On this listener only, a request's
/// client address is the last `X-Forwarded-For` entry ([`ForwardedClient`]);
/// without the header the address is unknown.
///
/// # Errors
///
/// I/O failures of the listener.
pub async fn serve_proxy(
    listener: UnixListener,
    router: Router,
    shutdown: CancellationToken,
) -> Result<(), ServerError> {
    let router = router.layer(middleware::from_fn(trust_forwarded_for));
    axum::serve(listener, router.into_make_service())
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await?;
    Ok(())
}

async fn trust_forwarded_for(mut request: Request, next: Next) -> Response {
    if let Some(ip) = last_forwarded_for(request.headers()) {
        request.extensions_mut().insert(ForwardedClient(ip));
    }
    next.run(request).await
}

/// The last entry of the last `X-Forwarded-For` header: the address the proxy
/// itself saw (entries before it were sent by the client and are not trusted).
#[must_use]
pub fn last_forwarded_for(headers: &HeaderMap) -> Option<IpAddr> {
    headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()?
        .to_str()
        .ok()?
        .rsplit(',')
        .next()?
        .trim()
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append("x-forwarded-for", HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    #[test]
    fn the_proxy_appended_entry_is_the_client() {
        let ip = |values: &[&str]| last_forwarded_for(&headers(values));
        assert_eq!(ip(&["203.0.113.7"]), Some([203, 0, 113, 7].into()));
        assert_eq!(
            ip(&["10.0.0.1, 198.51.100.2"]),
            Some([198, 51, 100, 2].into()),
            "a client-sent entry comes first"
        );
        assert_eq!(
            ip(&["10.0.0.1", "2001:db8::1"]),
            Some("2001:db8::1".parse().unwrap())
        );
        assert_eq!(ip(&[]), None);
        assert_eq!(ip(&["203.0.113.7, not-an-ip"]), None);
        assert_eq!(ip(&[""]), None);
    }
}
