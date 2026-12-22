//! The `[grpc]` listener: the [`FleetServer`] served to remote agents over
//! TCP and mutual TLS (rustls, TLS 1.3 only, HTTP/2 with keepalive pings).
//!
//! - [`GrpcTls`]: the server configuration: the Control Plane's certificate
//!   (operator-provided PEM files, or a [`SelfIssuedCertificate`] the internal
//!   CA issues and renews in memory) and the CAs that issue node certificates.
//!   A client certificate is optional at the TLS layer (`Enroll` has none);
//!   one that is presented must chain to a trusted CA, or the handshake fails.
//! - [`serve_grpc`]: accepts connections, completes each TLS handshake off the
//!   accept loop (bounded, with a timeout) and hands the streams to tonic.
//!   Every request carries the connection's [`TlsConnectInfo`].
//! - [`CertificateAuthenticator`]: the [`Authenticate`] of this transport. A
//!   node is identified only by the SHA-256 fingerprint of its client
//!   certificate, looked up in `nodes` (its current certificate, or its
//!   previous one until it expires); revoked nodes are refused.
//!
//! See `docs/multi-server.md` and `docs/security.md#transport`.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::CertificateDer;
use tokio_rustls::rustls::server::{ClientHello, ResolvesServerCert};
use tokio_rustls::rustls::sign::CertifiedKey;
use tokio_rustls::server::TlsStream;
use tokio_util::sync::CancellationToken;
use tonic::Status;
use tonic::transport::Server;
use tonic::transport::server::Connected;
use tracing::{debug, info, warn};
use zefir_adapters::pki::{CertificateAuthority, PkiError};
use zefir_adapters::tls::{
    self, TlsError, TlsFiles, certified_key, fingerprint, parse_certificates,
};
use zefir_agent::wire::proto::agent_service_server::AgentServiceServer;
use zefir_domain::ports::{Clock, NodeRepository};
use zefir_domain::{CertificatePolicy, NodeId, Validity};

use crate::fleet::{Authenticate, FleetServer};

/// Default address of the `[grpc]` listener.
pub const DEFAULT_GRPC_LISTEN: &str = "0.0.0.0:8444";

/// Time between HTTP/2 pings on an open connection.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
/// How long a ping may wait for its answer before the connection is closed.
pub const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a client may take to complete its TLS handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// TLS handshakes in progress at once; further connections wait to be
/// accepted.
const MAX_HANDSHAKES: usize = 64;
/// Handshaken connections waiting for tonic.
const ACCEPTED_QUEUE: usize = 64;

/// A failure of the `[grpc]` listener.
#[derive(Debug, Error)]
pub enum GrpcError {
    /// The PEM files could not be loaded.
    #[error("cannot load the [grpc] TLS files: {0}")]
    Tls(#[from] TlsError),
    /// The internal CA could not issue the server certificate.
    #[error("cannot issue the gRPC server certificate: {0}")]
    Pki(#[from] PkiError),
    /// Serving failed.
    #[error("the gRPC listener failed: {0}")]
    Serve(#[from] tonic::transport::Error),
}

/// The TLS configuration of the `[grpc]` listener.
#[derive(Clone)]
pub struct GrpcTls(Arc<ServerConfig>);

impl std::fmt::Debug for GrpcTls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrpcTls").finish_non_exhaustive()
    }
}

impl GrpcTls {
    /// Loads the Control Plane's certificate and key and the fleet CA (see
    /// [`TlsFiles::server_config`]).
    ///
    /// # Errors
    ///
    /// [`GrpcError::Tls`] for unreadable, malformed or too permissive files.
    pub fn from_files(files: &TlsFiles) -> Result<Self, GrpcError> {
        Ok(Self(files.server_config()?))
    }

    /// Presents the certificate `certificates` resolves (operator files or a
    /// [`SelfIssuedCertificate`]) and accepts client certificates issued by
    /// any of `client_cas` (see [`tls::server_config`]).
    ///
    /// # Errors
    ///
    /// [`GrpcError::Tls`] if a CA certificate is unusable or none is given.
    pub fn new(
        certificates: Arc<dyn ResolvesServerCert>,
        client_cas: Vec<CertificateDer<'static>>,
    ) -> Result<Self, GrpcError> {
        Ok(Self(tls::server_config(certificates, client_cas)?))
    }
}

/// How often a [`SelfIssuedCertificate`] checks whether it is due for renewal.
pub const SERVER_CERTIFICATE_CHECK: Duration = Duration::from_hours(1);

/// The current certificate of a [`SelfIssuedCertificate`].
struct IssuedServerCertificate {
    key: Arc<CertifiedKey>,
    fingerprint: String,
    validity: Validity,
}

/// The Control Plane's gRPC server certificate when `[grpc]` names no
/// certificate file: issued by the internal CA for the configured host names,
/// with [`CertificatePolicy::default`] (30 days), reissued at every start and
/// renewed in memory at two thirds of its lifetime
/// ([`Self::renew_periodically`]), without a restart. New handshakes present
/// the renewed certificate; open connections keep theirs.
///
/// The chain it presents is the certificate followed by the CA certificate,
/// so an agent that pins the CA's SHA-256 fingerprint (`zefir-agent enroll
/// --ca-sha256`) finds it in the handshake.
pub struct SelfIssuedCertificate {
    ca: Arc<CertificateAuthority>,
    names: Vec<String>,
    policy: CertificatePolicy,
    clock: Arc<dyn Clock>,
    current: RwLock<Arc<IssuedServerCertificate>>,
}

impl std::fmt::Debug for SelfIssuedCertificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let current = self.current();
        f.debug_struct("SelfIssuedCertificate")
            .field("names", &self.names)
            .field("fingerprint", &current.fingerprint)
            .field("validity", &current.validity)
            .finish_non_exhaustive()
    }
}

impl SelfIssuedCertificate {
    /// Issues the first certificate for `names` (DNS names or IP addresses
    /// agents dial) at the time of `clock`.
    ///
    /// # Errors
    ///
    /// [`GrpcError::Pki`] for an invalid name or a signing failure.
    pub fn issue(
        ca: Arc<CertificateAuthority>,
        names: Vec<String>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, GrpcError> {
        let policy = CertificatePolicy::default();
        let current = Self::issue_with(&ca, &names, policy, clock.now())?;
        Ok(Self {
            ca,
            names,
            policy,
            clock,
            current: RwLock::new(Arc::new(current)),
        })
    }

    fn issue_with(
        ca: &CertificateAuthority,
        names: &[String],
        policy: CertificatePolicy,
        now: zefir_domain::Timestamp,
    ) -> Result<IssuedServerCertificate, GrpcError> {
        let issued = ca.issue_server_certificate(names, policy.validity(now))?;
        let mut chain = parse_certificates(&issued.certificate_pem)?;
        chain.extend(parse_certificates(ca.certificate_pem())?);
        Ok(IssuedServerCertificate {
            key: certified_key(chain, &issued.key_pem)?,
            fingerprint: issued.fingerprint,
            validity: issued.validity,
        })
    }

    fn current(&self) -> Arc<IssuedServerCertificate> {
        // The value is replaced whole: a poisoned lock still holds a valid one.
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// SHA-256 fingerprint of the current certificate, lowercase hex.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        self.current().fingerprint.clone()
    }

    /// The validity of the current certificate.
    #[must_use]
    pub fn validity(&self) -> Validity {
        self.current().validity
    }

    /// Issues a new certificate if the current one reached two thirds of its
    /// lifetime ([`Validity::needs_renewal`]). Returns whether it did.
    ///
    /// # Errors
    ///
    /// [`GrpcError::Pki`] if issuing fails; the current certificate stays.
    pub fn renew_if_due(&self) -> Result<bool, GrpcError> {
        let now = self.clock.now();
        if !self.current().validity.needs_renewal(now) {
            return Ok(false);
        }
        let renewed = Self::issue_with(&self.ca, &self.names, self.policy, now)?;
        info!(fingerprint = %renewed.fingerprint, not_after = renewed.validity.not_after.as_millis(), "gRPC server certificate renewed");
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(renewed);
        Ok(true)
    }

    /// Calls [`Self::renew_if_due`] every `every` until `shutdown`; a failure
    /// is logged and retried at the next check.
    pub async fn renew_periodically(self: Arc<Self>, every: Duration, shutdown: CancellationToken) {
        let mut interval = tokio::time::interval(every);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = interval.tick() => {
                    if let Err(err) = self.renew_if_due() {
                        warn!(error = %err, "cannot renew the gRPC server certificate");
                    }
                }
            }
        }
    }
}

impl ResolvesServerCert for SelfIssuedCertificate {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.current().key))
    }
}

/// What a request knows about its connection: the client's address and the
/// leaf certificate it presented, if any (already verified against the CA).
#[derive(Debug, Clone)]
pub struct TlsConnectInfo {
    /// The client's address.
    pub remote_addr: Option<SocketAddr>,
    /// The client's leaf certificate.
    pub client_certificate: Option<CertificateDer<'static>>,
}

/// A handshaken connection.
struct TlsIo {
    stream: TlsStream<TcpStream>,
    info: TlsConnectInfo,
}

impl Connected for TlsIo {
    type ConnectInfo = TlsConnectInfo;

    fn connect_info(&self) -> TlsConnectInfo {
        self.info.clone()
    }
}

impl AsyncRead for TlsIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for TlsIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}

/// Serves `fleet` on `listener` over mutual TLS until `shutdown` is cancelled;
/// then every agent session is closed and the listener stops.
///
/// # Errors
///
/// [`GrpcError::Serve`] if the server fails.
pub async fn serve_grpc(
    listener: TcpListener,
    fleet: Arc<FleetServer>,
    tls: GrpcTls,
    shutdown: CancellationToken,
) -> Result<(), GrpcError> {
    let (accepted, queue) = mpsc::channel(ACCEPTED_QUEUE);
    let acceptor = tokio::spawn(accept_loop(
        listener,
        TlsAcceptor::from(tls.0),
        accepted,
        shutdown.clone(),
    ));
    let incoming = futures_util::stream::unfold(queue, |mut queue| async move {
        queue.recv().await.map(|io| (Ok::<_, io::Error>(io), queue))
    });
    let signal = {
        let fleet = Arc::clone(&fleet);
        async move {
            shutdown.cancelled().await;
            // Open `Connect` streams would hold the graceful shutdown forever.
            fleet.shutdown();
        }
    };
    let served = Server::builder()
        .http2_keepalive_interval(Some(KEEPALIVE_INTERVAL))
        .http2_keepalive_timeout(Some(KEEPALIVE_TIMEOUT))
        .add_service(AgentServiceServer::from_arc(fleet))
        .serve_with_incoming_shutdown(incoming, signal)
        .await;
    acceptor.abort();
    Ok(served?)
}

/// Accepts TCP connections and completes their handshakes concurrently (at
/// most [`MAX_HANDSHAKES`] at once, each within [`HANDSHAKE_TIMEOUT`]), so a
/// slow or silent client never blocks the others.
async fn accept_loop(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    accepted: mpsc::Sender<TlsIo>,
    shutdown: CancellationToken,
) {
    let handshakes = Arc::new(Semaphore::new(MAX_HANDSHAKES));
    loop {
        let Ok(permit) = Arc::clone(&handshakes).acquire_owned().await else {
            return;
        };
        let (tcp, remote) = tokio::select! {
            () = shutdown.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok(connection) => connection,
                Err(err) => {
                    // Usually out of file descriptors: back off instead of
                    // spinning.
                    warn!(error = %err, "cannot accept a gRPC connection");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let acceptor = acceptor.clone();
        let accepted = accepted.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(err) = tcp.set_nodelay(true) {
                debug!(peer = %remote, error = %err, "cannot set TCP_NODELAY");
            }
            let stream = match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await {
                Ok(Ok(stream)) => stream,
                Ok(Err(err)) => {
                    warn!(peer = %remote, error = %err, "gRPC TLS handshake failed");
                    return;
                }
                Err(_) => {
                    warn!(peer = %remote, "gRPC TLS handshake timed out");
                    return;
                }
            };
            let client_certificate = stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(<[_]>::first)
                .map(|certificate| certificate.clone().into_owned());
            let io = TlsIo {
                stream,
                info: TlsConnectInfo {
                    remote_addr: Some(remote),
                    client_certificate,
                },
            };
            // Fails only once the server stopped.
            let _ = accepted.send(io).await;
        });
    }
}

/// Identifies a node by its client certificate (see the [module docs](self)).
pub struct CertificateAuthenticator {
    nodes: Arc<dyn NodeRepository>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for CertificateAuthenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertificateAuthenticator")
            .finish_non_exhaustive()
    }
}

impl CertificateAuthenticator {
    /// Looks certificates up in `nodes`; `clock` decides whether a previous
    /// certificate expired.
    #[must_use]
    pub fn new(nodes: Arc<dyn NodeRepository>, clock: Arc<dyn Clock>) -> Self {
        Self { nodes, clock }
    }
}

#[async_trait]
impl Authenticate for CertificateAuthenticator {
    fn peer(&self, extensions: &tonic::Extensions) -> Option<IpAddr> {
        extensions
            .get::<TlsConnectInfo>()
            .and_then(|info| info.remote_addr)
            .map(|addr| addr.ip())
    }

    async fn authenticate(&self, extensions: &tonic::Extensions) -> Result<NodeId, Status> {
        let info = extensions.get::<TlsConnectInfo>();
        let peer = info.and_then(|info| info.remote_addr);
        let Some(certificate) = info.and_then(|info| info.client_certificate.as_ref()) else {
            warn!(peer = ?peer, "refused an agent without a client certificate");
            return Err(Status::unauthenticated("a client certificate is required"));
        };
        let fingerprint = fingerprint(certificate);
        let record = self
            .nodes
            .find_by_fingerprint(&fingerprint)
            .await
            .map_err(|err| {
                warn!(error = %err, "cannot look a client certificate up");
                Status::internal("cannot read the node")
            })?;
        match record {
            Some(record) if record.authenticates(&fingerprint, self.clock.now()) => {
                Ok(record.node.id)
            }
            Some(record) => {
                warn!(peer = ?peer, node = %record.node.name, status = %record.status, %fingerprint, "refused a revoked node or an expired certificate");
                Err(Status::permission_denied("certificate not accepted"))
            }
            None => {
                warn!(peer = ?peer, %fingerprint, "refused an unknown client certificate");
                Err(Status::permission_denied("unknown certificate"))
            }
        }
    }
}
