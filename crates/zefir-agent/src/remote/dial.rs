//! [`TlsDial`]: the mutual TLS [`Dial`] of a real node.

use std::io;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use hyper_util::rt::TokioIo;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;
use tonic::transport::{Channel, Endpoint, Uri};

use super::{Dial, SessionError};

/// The port of the Control Plane's `[grpc]` listener when the URL has none.
pub const DEFAULT_GRPC_PORT: u16 = 8444;

/// How long a TCP connection plus TLS handshake may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Time between HTTP/2 pings on an open connection, even when idle.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
/// How long a ping may wait for its answer before the connection is dropped.
pub const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(20);

/// A Control Plane URL that cannot be dialed.
#[derive(Debug, Error)]
#[error("invalid control plane URL `{url}`: {reason}")]
pub struct DialConfigError {
    url: String,
    reason: String,
}

/// Dials the Control Plane over TCP and mutual TLS (rustls, TLS 1.3), HTTP/2
/// with keepalive pings, so a half-open connection is noticed within
/// [`KEEPALIVE_INTERVAL`] + [`KEEPALIVE_TIMEOUT`] and the session reconnects.
///
/// The Control Plane's certificate must chain to the fleet CA of the
/// [`ClientConfig`] and name the URL's host; the node presents its own
/// certificate, which is its only identity. [`Self::reload`] swaps the
/// configuration (a renewed certificate) for the next dials; open
/// connections keep theirs.
pub struct TlsDial {
    endpoint: Endpoint,
    connector: RwLock<TlsConnector>,
    host: String,
    port: u16,
    server_name: ServerName<'static>,
}

impl std::fmt::Debug for TlsDial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsDial")
            .field("host", &self.host)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl TlsDial {
    /// A dial to `url` (`https://host[:port]`, port [`DEFAULT_GRPC_PORT`] when
    /// omitted) with `tls`, an mTLS client configuration (see
    /// `zefir_adapters::tls::TlsFiles::client_config`).
    ///
    /// # Errors
    ///
    /// [`DialConfigError`] if the URL is not `https://` with a host.
    pub fn new(url: &str, tls: Arc<ClientConfig>) -> Result<Self, DialConfigError> {
        let invalid = |reason: &str| DialConfigError {
            url: url.to_owned(),
            reason: reason.to_owned(),
        };
        let uri: Uri = url.parse().map_err(|_| invalid("not a URL"))?;
        if uri.scheme_str() != Some("https") {
            return Err(invalid("expected https://"));
        }
        let host = uri
            .host()
            .ok_or_else(|| invalid("no host"))?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let port = uri.port_u16().unwrap_or(DEFAULT_GRPC_PORT);
        let server_name =
            ServerName::try_from(host.clone()).map_err(|_| invalid("invalid host name"))?;
        let endpoint = Endpoint::from_shared(url.to_owned())
            .map_err(|_| invalid("not a URL"))?
            .connect_timeout(CONNECT_TIMEOUT)
            .http2_keep_alive_interval(KEEPALIVE_INTERVAL)
            .keep_alive_timeout(KEEPALIVE_TIMEOUT)
            .keep_alive_while_idle(true);
        Ok(Self {
            endpoint,
            connector: RwLock::new(TlsConnector::from(tls)),
            host,
            port,
            server_name,
        })
    }

    /// Uses `tls` for every later dial (hot reload after a certificate
    /// renewal, without a restart). Connections already open are unaffected.
    pub fn reload(&self, tls: Arc<ClientConfig>) {
        // The lock only guards a clone or a swap: a poisoned one still holds
        // a valid connector.
        *self
            .connector
            .write()
            .unwrap_or_else(PoisonError::into_inner) = TlsConnector::from(tls);
    }

    fn connector(&self) -> TlsConnector {
        self.connector
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Dial for TlsDial {
    async fn dial(&self) -> Result<Channel, SessionError> {
        let connector = self.connector();
        let host = self.host.clone();
        let port = self.port;
        let server_name = self.server_name.clone();
        self.endpoint
            .connect_with_connector(tower::service_fn(move |_: Uri| {
                let connector = connector.clone();
                let host = host.clone();
                let server_name = server_name.clone();
                async move {
                    let tcp = TcpStream::connect((host.as_str(), port)).await?;
                    tcp.set_nodelay(true)?;
                    let tls = connector.connect(server_name, tcp).await?;
                    Ok::<_, io::Error>(TokioIo::new(tls))
                }
            }))
            .await
            .map_err(|err| SessionError::Dial(chain(&err)))
    }
}

/// An error and its sources on one line (tonic's transport error alone says
/// only "transport error"; the TLS reason is in its sources).
fn chain(err: &dyn std::error::Error) -> String {
    let mut message = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn tls() -> Arc<ClientConfig> {
        let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
        Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(tokio_rustls::rustls::RootCertStore::empty())
                .with_no_client_auth(),
        )
    }

    #[test]
    fn urls_need_https_and_a_host() {
        let dial = TlsDial::new("https://cp.example.com", tls()).unwrap();
        assert_eq!((dial.host.as_str(), dial.port), ("cp.example.com", 8444));
        let dial = TlsDial::new("https://[::1]:9000", tls()).unwrap();
        assert_eq!((dial.host.as_str(), dial.port), ("::1", 9000));
        assert!(matches!(dial.server_name, ServerName::IpAddress(_)));
        for url in ["http://cp.example.com", "cp.example.com", "https://", "::"] {
            assert!(TlsDial::new(url, tls()).is_err(), "{url}");
        }
    }

    #[tokio::test]
    async fn an_unreachable_control_plane_is_a_dial_error() {
        // Bound then dropped: nothing listens on the port.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dial = TlsDial::new(&format!("https://127.0.0.1:{port}"), tls()).unwrap();
        let err = dial.dial().await.unwrap_err();
        assert!(matches!(err, SessionError::Dial(_)), "{err}");
    }
}
