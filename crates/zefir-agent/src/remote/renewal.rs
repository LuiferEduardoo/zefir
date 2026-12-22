//! [`CertificateRenewer`]: an enrolled node renews its certificate before it
//! expires (decision 5: at two thirds of its 30-day lifetime), from
//! `zefir-agent run`.
//!
//! A renewal generates a fresh key and CSR, calls `RenewCertificate`
//! (authenticated by the current certificate), installs the new certificate
//! and key atomically ([`TlsFiles::install`]) and reloads the [`TlsDial`], so
//! the next connection presents the new certificate without a restart. The
//! open session keeps its connection; the Control Plane keeps accepting the
//! previous certificate until it expires. Failures are retried with backoff
//! while the current certificate keeps working.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use zefir_adapters::pki::node_csr;
use zefir_adapters::tls::{self, TlsError, TlsFiles, parse_certificates};
use zefir_domain::monitor::Backoff;
use zefir_domain::ports::Clock;
use zefir_domain::{NodeName, Validity};

use super::{Dial as _, TlsDial};
use crate::wire::proto;
use crate::wire::proto::agent_service_client::AgentServiceClient;

/// A certificate renewal that failed. Never carries key material.
#[derive(Debug, Error)]
pub enum RenewError {
    /// The Control Plane could not be reached.
    #[error("cannot reach the Control Plane: {0}")]
    Unreachable(String),
    /// The Control Plane refused the renewal (an expired or revoked
    /// certificate is `PermissionDenied`).
    #[error("the Control Plane refused the renewal ({code:?}): {message}")]
    Refused {
        /// The gRPC status code.
        code: tonic::Code,
        /// The Control Plane's message.
        message: String,
    },
    /// The key or CSR could not be generated.
    #[error("cannot generate a key: {0}")]
    Key(String),
    /// The certificate files could not be read, checked or written.
    #[error(transparent)]
    Tls(#[from] TlsError),
}

/// Asks the Control Plane to sign a CSR: the `RenewCertificate` call.
#[async_trait]
pub trait CertificateRenewal: Send + Sync {
    /// Sends `csr_pem` and returns the new certificate (PEM).
    ///
    /// # Errors
    ///
    /// [`RenewError::Unreachable`] or [`RenewError::Refused`].
    async fn renew(&self, csr_pem: String) -> Result<String, RenewError>;
}

/// [`CertificateRenewal`] over the node's mutual TLS dial: the current
/// certificate authenticates the call.
#[derive(Debug, Clone)]
pub struct GrpcRenewal {
    dial: Arc<TlsDial>,
}

impl GrpcRenewal {
    /// Renews through `dial` (the same dial the session uses).
    #[must_use]
    pub fn new(dial: Arc<TlsDial>) -> Self {
        Self { dial }
    }
}

#[async_trait]
impl CertificateRenewal for GrpcRenewal {
    async fn renew(&self, csr_pem: String) -> Result<String, RenewError> {
        let channel = self
            .dial
            .dial()
            .await
            .map_err(|e| RenewError::Unreachable(e.to_string()))?;
        let response = AgentServiceClient::new(channel)
            .renew_certificate(proto::RenewRequest { csr_pem })
            .await
            .map_err(|status| RenewError::Refused {
                code: status.code(),
                message: status.message().to_owned(),
            })?;
        Ok(response.into_inner().certificate_pem)
    }
}

/// When the renewer checks and retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenewalConfig {
    /// Time between checks of the current certificate (hourly).
    pub check_interval: Duration,
    /// The first wait after a failed renewal (1 minute), doubled after each
    /// failure up to [`Self::retry_max`].
    pub retry_initial: Duration,
    /// The longest wait between attempts (1 hour).
    pub retry_max: Duration,
}

impl Default for RenewalConfig {
    fn default() -> Self {
        Self {
            check_interval: Duration::from_hours(1),
            retry_initial: Duration::from_mins(1),
            retry_max: Duration::from_hours(1),
        }
    }
}

/// The ports of a [`CertificateRenewer`].
pub struct RenewerPorts {
    /// The dial reloaded with each new certificate.
    pub dial: Arc<TlsDial>,
    /// The `RenewCertificate` call.
    pub renewal: Arc<dyn CertificateRenewal>,
    /// The node's clock (decides when a renewal is due).
    pub clock: Arc<dyn Clock>,
}

/// Renews an enrolled node's certificate (see the module docs).
pub struct CertificateRenewer {
    files: TlsFiles,
    name: NodeName,
    ports: RenewerPorts,
    config: RenewalConfig,
    validity: Mutex<Validity>,
}

impl std::fmt::Debug for CertificateRenewer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CertificateRenewer")
            .field("cert_file", &self.files.cert_file)
            .field("validity", &self.validity())
            .finish_non_exhaustive()
    }
}

impl CertificateRenewer {
    /// A renewer of the certificate in `files`; `name` is the CSR's common
    /// name (informative: the Control Plane keeps the node's name).
    ///
    /// # Errors
    ///
    /// [`RenewError::Tls`] if the current certificate cannot be read.
    pub fn new(
        files: TlsFiles,
        name: NodeName,
        ports: RenewerPorts,
        config: RenewalConfig,
    ) -> Result<Self, RenewError> {
        let validity = tls::validity(&tls::read_certificates(&files.cert_file)?[0])?;
        Ok(Self {
            files,
            name,
            ports,
            config,
            validity: Mutex::new(validity),
        })
    }

    /// The validity of the current certificate.
    #[must_use]
    pub fn validity(&self) -> Validity {
        *self.validity.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Renews the certificate if it is due ([`Validity::needs_renewal`] on
    /// the node's clock). Returns `true` if it was renewed.
    ///
    /// # Errors
    ///
    /// Any [`RenewError`]; the current certificate and key are unchanged.
    pub async fn renew_if_due(&self) -> Result<bool, RenewError> {
        if !self.validity().needs_renewal(self.ports.clock.now()) {
            return Ok(false);
        }
        self.renew().await?;
        Ok(true)
    }

    /// Renews the certificate now: a fresh key and CSR, `RenewCertificate`,
    /// then the new files are installed and the dial reloaded.
    ///
    /// # Errors
    ///
    /// Any [`RenewError`]; the current certificate and key are unchanged.
    pub async fn renew(&self) -> Result<(), RenewError> {
        let csr = node_csr(&self.name).map_err(|e| RenewError::Key(e.to_string()))?;
        let certificate_pem = self.ports.renewal.renew(csr.csr_pem.clone()).await?;
        let leaf = parse_certificates(&certificate_pem)?;
        let validity = tls::validity(&leaf[0])?;
        self.files.install(None, &certificate_pem, &csr.key_pem)?;
        self.ports.dial.reload(self.files.client_config()?);
        *self.validity.lock().unwrap_or_else(PoisonError::into_inner) = validity;
        info!(
            fingerprint = %tls::fingerprint(&leaf[0]),
            not_after = validity.not_after.as_millis(),
            "node certificate renewed"
        );
        Ok(())
    }

    /// Checks every [`RenewalConfig::check_interval`] (at once on start) and
    /// renews when due; a failure is retried with backoff until it succeeds
    /// or `shutdown` is cancelled.
    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        let mut backoff = Backoff::new(self.config.retry_initial, self.config.retry_max);
        loop {
            let wait = match self.renew_if_due().await {
                Ok(_) => {
                    backoff.reset();
                    self.config.check_interval
                }
                Err(err) => {
                    let now = self.ports.clock.now();
                    let wait = backoff.record_attempt(now);
                    if self.validity().not_after <= now {
                        error!(
                            error = %err,
                            "the node certificate has expired and cannot be renewed; \
                             enroll the node again (zefir-agent enroll --force)"
                        );
                    } else {
                        warn!(
                            error = %err,
                            retry_in_secs = wait.as_secs(),
                            "cannot renew the node certificate; the current one stays in use"
                        );
                    }
                    wait
                }
            };
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::atomic::{AtomicU32, Ordering};

    use zefir_adapters::pki::CertificateAuthority;
    use zefir_adapters::tls::rustls::{ClientConfig, RootCertStore};
    use zefir_domain::ports::{CertificateIssuer as _, ManualClock};
    use zefir_domain::{CertificatePolicy, NodeId, Timestamp};

    use super::*;

    /// A Control Plane that signs CSRs with an in-test CA, after failing
    /// `failures` times.
    struct FakeRenewal {
        ca: CertificateAuthority,
        clock: Arc<ManualClock>,
        failures: AtomicU32,
        calls: AtomicU32,
        /// Signs for this CSR instead of the one sent (a broken answer).
        substitute: Option<String>,
    }

    impl FakeRenewal {
        fn issue(&self, csr_pem: &str) -> String {
            self.ca
                .issue_node_certificate(
                    NodeId::generate(),
                    &NodeName::new("edge-1").unwrap(),
                    csr_pem,
                    CertificatePolicy::default().validity(self.clock.now()),
                )
                .unwrap()
                .pem
        }
    }

    #[async_trait]
    impl CertificateRenewal for FakeRenewal {
        async fn renew(&self, csr_pem: String) -> Result<String, RenewError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            // Calls are sequential: a load then a store is enough.
            let failures = self.failures.load(Ordering::SeqCst);
            if failures > 0 {
                self.failures.store(failures - 1, Ordering::SeqCst);
                return Err(RenewError::Unreachable("connection refused".to_owned()));
            }
            Ok(self.issue(self.substitute.as_deref().unwrap_or(&csr_pem)))
        }
    }

    fn real_now() -> Timestamp {
        Timestamp::from_millis(
            i64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis(),
            )
            .unwrap(),
        )
    }

    struct Harness {
        _dir: tempfile::TempDir,
        files: TlsFiles,
        clock: Arc<ManualClock>,
        renewal: Arc<FakeRenewal>,
        renewer: Arc<CertificateRenewer>,
    }

    fn harness(failures: u32, substitute: bool, config: RenewalConfig) -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let tls = dir.path().join("tls");
        let files = TlsFiles {
            ca_file: tls.join("ca.pem"),
            cert_file: tls.join("node.pem"),
            key_file: tls.join("node.key"),
        };
        let clock = Arc::new(ManualClock::new(real_now()));
        let renewal = Arc::new(FakeRenewal {
            ca: CertificateAuthority::generate(clock.now()).unwrap(),
            clock: clock.clone(),
            failures: AtomicU32::new(failures),
            calls: AtomicU32::new(0),
            substitute: substitute
                .then(|| node_csr(&NodeName::new("other").unwrap()).unwrap().csr_pem),
        });
        let csr = node_csr(&NodeName::new("edge-1").unwrap()).unwrap();
        files
            .install(
                Some(renewal.ca.certificate_pem()),
                &renewal.issue(&csr.csr_pem),
                &csr.key_pem,
            )
            .unwrap();
        let roots = RootCertStore::empty();
        let provider = Arc::new(zefir_adapters::tls::rustls::crypto::aws_lc_rs::default_provider());
        let anonymous = Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let renewer = Arc::new(
            CertificateRenewer::new(
                files.clone(),
                NodeName::new("edge-1").unwrap(),
                RenewerPorts {
                    dial: Arc::new(TlsDial::new("https://cp.example.com", anonymous).unwrap()),
                    renewal: renewal.clone(),
                    clock: clock.clone(),
                },
                config,
            )
            .unwrap(),
        );
        Harness {
            _dir: dir,
            files,
            clock,
            renewal,
            renewer,
        }
    }

    fn contents(files: &TlsFiles) -> (String, String) {
        (
            std::fs::read_to_string(&files.cert_file).unwrap(),
            std::fs::read_to_string(&files.key_file).unwrap(),
        )
    }

    #[tokio::test]
    async fn the_certificate_is_renewed_at_two_thirds_of_its_lifetime() {
        let h = harness(0, false, RenewalConfig::default());
        let before = contents(&h.files);
        let validity = h.renewer.validity();

        h.clock.advance(Duration::from_hours(19 * 24));
        assert!(!h.renewer.renew_if_due().await.unwrap());
        assert_eq!(h.renewal.calls.load(Ordering::SeqCst), 0);

        h.clock.advance(Duration::from_hours(2 * 24));
        assert!(h.renewer.renew_if_due().await.unwrap());
        let after = contents(&h.files);
        assert_ne!(after.0, before.0, "new certificate");
        assert_ne!(after.1, before.1, "new key");
        h.files
            .certified_key()
            .expect("the key matches the certificate");
        h.files.client_config().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for path in [&h.files.cert_file, &h.files.key_file] {
                let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{}", path.display());
            }
        }
        let renewed = h.renewer.validity();
        assert!(renewed.not_after > validity.not_after);
        assert!(!h.renewer.renew_if_due().await.unwrap(), "renewed once");
        assert_eq!(h.renewal.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_failed_renewal_keeps_the_current_certificate() {
        let h = harness(1, false, RenewalConfig::default());
        let before = (contents(&h.files), h.renewer.validity());
        h.clock.advance(Duration::from_hours(21 * 24));
        let err = h.renewer.renew_if_due().await.unwrap_err();
        assert!(matches!(err, RenewError::Unreachable(_)), "{err}");
        assert_eq!((contents(&h.files), h.renewer.validity()), before);
    }

    #[tokio::test]
    async fn a_certificate_for_another_key_is_refused() {
        let h = harness(0, true, RenewalConfig::default());
        let before = (contents(&h.files), h.renewer.validity());
        h.clock.advance(Duration::from_hours(21 * 24));
        let err = h.renewer.renew_if_due().await.unwrap_err();
        assert!(matches!(err, RenewError::Tls(_)), "{err}");
        assert_eq!((contents(&h.files), h.renewer.validity()), before);
    }

    #[tokio::test]
    async fn the_loop_retries_with_backoff_until_it_renews() {
        let h = harness(
            2,
            false,
            RenewalConfig {
                check_interval: Duration::from_hours(1),
                retry_initial: Duration::from_millis(10),
                retry_max: Duration::from_millis(20),
            },
        );
        let validity = h.renewer.validity();
        h.clock.advance(Duration::from_hours(21 * 24));
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(Arc::clone(&h.renewer).run(shutdown.clone()));
        tokio::time::timeout(Duration::from_secs(10), async {
            while h.renewer.validity() == validity {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("renewed after the retries");
        assert_eq!(h.renewal.calls.load(Ordering::SeqCst), 3);
        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }
}
