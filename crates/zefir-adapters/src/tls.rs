//! TLS material of the agent ↔ Control Plane gRPC link (mutual TLS, rustls with
//! aws-lc-rs, TLS 1.3 only, hybrid post-quantum key exchange
//! `X25519MLKEM768`): PEM files, certificate fingerprints and the rustls
//! configurations of both ends.
//!
//! - The Control Plane presents its server certificate and accepts client
//!   certificates issued by the fleet CA ([`TlsFiles::server_config`], or
//!   [`server_config`] for a certificate kept in memory and rotated without a
//!   restart). A client certificate is optional at the TLS layer (enrollment
//!   has none); the `AgentService` decides per call.
//! - An agent trusts only the fleet CA and presents its node certificate
//!   ([`TlsFiles::client_config`]).
//! - A node is identified by the [`fingerprint`] of its certificate (lowercase
//!   hex SHA-256 of the DER bytes).
//! - On its first contact (enrollment) an agent trusts only the fingerprint of
//!   the fleet CA ([`PinnedCaVerifier`]).
//! - A node's files are replaced atomically after enrollment or renewal
//!   ([`TlsFiles::install`], [`TlsFiles::finish_pending`]).
//!
//! Private key files must not grant any permission to group or others (on
//! Unix): they are refused otherwise. Errors never carry key material.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ResolvesServerCert, WebPkiClientVerifier};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use sha2::{Digest as _, Sha256};
use thiserror::Error;
use zefir_domain::{Timestamp, Validity};
use zeroize::Zeroizing;

pub use rustls;

/// The ALPN protocol of gRPC.
const ALPN_H2: &[u8] = b"h2";

/// TLS material that cannot be loaded or used.
#[derive(Debug, Error)]
pub enum TlsError {
    /// A file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A file holds no usable PEM section of the expected kind.
    #[error("{path}: {reason}")]
    Pem {
        /// The file.
        path: PathBuf,
        /// What is wrong (never the file contents).
        reason: String,
    },
    /// A private key file is readable by group or others.
    #[error(
        "{path} has mode {mode:o}: a private key must not be accessible to group or others (chmod 600)"
    )]
    InsecurePermissions {
        /// The file.
        path: PathBuf,
        /// Its permission bits.
        mode: u32,
    },
    /// A certificate could not be parsed.
    #[error("invalid certificate: {0}")]
    Certificate(String),
    /// rustls refused the material (for example a key that does not match its
    /// certificate).
    #[error("invalid TLS configuration: {0}")]
    Config(String),
}

/// The lowercase hex SHA-256 fingerprint of a DER certificate: how the Control
/// Plane recognizes a node.
#[must_use]
pub fn fingerprint(certificate: &CertificateDer<'_>) -> String {
    hex::encode(Sha256::digest(certificate.as_ref()))
}

/// When a DER certificate expires.
///
/// # Errors
///
/// [`TlsError::Certificate`] if it is not a valid X.509 certificate.
pub fn not_after(certificate: &CertificateDer<'_>) -> Result<Timestamp, TlsError> {
    validity(certificate).map(|validity| validity.not_after)
}

/// The validity period of a DER certificate.
///
/// # Errors
///
/// [`TlsError::Certificate`] if it is not a valid X.509 certificate.
pub fn validity(certificate: &CertificateDer<'_>) -> Result<Validity, TlsError> {
    let (_, parsed) = x509_parser::parse_x509_certificate(certificate.as_ref())
        .map_err(|e| TlsError::Certificate(e.to_string()))?;
    let at = |time: x509_parser::time::ASN1Time| {
        Timestamp::from_millis(time.timestamp().saturating_mul(1_000))
    };
    Ok(Validity {
        not_before: at(parsed.validity().not_before),
        not_after: at(parsed.validity().not_after),
    })
}

/// Reads every certificate of a PEM file, in order (a chain: leaf first).
///
/// # Errors
///
/// [`TlsError::Read`] or [`TlsError::Pem`] if the file is unreadable, malformed
/// or holds no certificate.
pub fn read_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, TlsError> {
    let pem = std::fs::read(path).map_err(|source| TlsError::Read {
        path: path.to_owned(),
        source,
    })?;
    let certificates = CertificateDer::pem_slice_iter(&pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| pem_error(path, &e))?;
    if certificates.is_empty() {
        return Err(TlsError::Pem {
            path: path.to_owned(),
            reason: "no CERTIFICATE section".to_owned(),
        });
    }
    Ok(certificates)
}

/// Reads the private key of a PEM file (PKCS#8, PKCS#1 or SEC1). On Unix the
/// file must not grant any permission to group or others.
///
/// # Errors
///
/// [`TlsError::InsecurePermissions`], [`TlsError::Read`] or [`TlsError::Pem`].
pub fn read_private_key(path: &Path) -> Result<PrivateKeyDer<'static>, TlsError> {
    check_private(path)?;
    let pem = Zeroizing::new(std::fs::read(path).map_err(|source| TlsError::Read {
        path: path.to_owned(),
        source,
    })?);
    PrivateKeyDer::from_pem_slice(&pem).map_err(|e| pem_error(path, &e))
}

#[cfg(unix)]
fn check_private(path: &Path) -> Result<(), TlsError> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(path)
        .map_err(|source| TlsError::Read {
            path: path.to_owned(),
            source,
        })?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        return Err(TlsError::InsecurePermissions {
            path: path.to_owned(),
            mode,
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_private(_path: &Path) -> Result<(), TlsError> {
    Ok(())
}

fn pem_error(path: &Path, err: &rustls::pki_types::pem::Error) -> TlsError {
    // The pem error describes the structure (missing section, bad base64),
    // never the bytes.
    TlsError::Pem {
        path: path.to_owned(),
        reason: err.to_string(),
    }
}

/// The crypto provider of every configuration here: rustls' aws-lc-rs
/// default provider. Its key exchange groups are, in order of preference,
/// `X25519MLKEM768` (hybrid post-quantum: X25519 + ML-KEM-768), `secp384r1`,
/// `X25519` and `secp256r1`, so two Zefir ends always negotiate the hybrid
/// group and a classical peer still gets X25519. The adapter tests pin the
/// negotiated group; a rustls upgrade that changes the default fails them.
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn config_error(err: impl std::fmt::Display) -> TlsError {
    TlsError::Config(err.to_string())
}

fn roots(ca: Vec<CertificateDer<'static>>) -> Result<RootCertStore, TlsError> {
    let mut roots = RootCertStore::empty();
    for certificate in ca {
        roots.add(certificate).map_err(config_error)?;
    }
    Ok(roots)
}

/// Parses every certificate of a PEM document, in order (a chain: leaf
/// first).
///
/// # Errors
///
/// [`TlsError::Certificate`] if the document is malformed or holds no
/// certificate.
pub fn parse_certificates(pem: &str) -> Result<Vec<CertificateDer<'static>>, TlsError> {
    let certificates = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| TlsError::Certificate(e.to_string()))?;
    if certificates.is_empty() {
        return Err(TlsError::Certificate("no CERTIFICATE section".to_owned()));
    }
    Ok(certificates)
}

/// A certificate chain (leaf first) and the PEM private key of its leaf, ready
/// to be presented by a server.
///
/// # Errors
///
/// [`TlsError::Config`] if the key cannot be parsed or does not match the
/// leaf certificate. The error never carries key material.
pub fn certified_key(
    chain: Vec<CertificateDer<'static>>,
    key_pem: &str,
) -> Result<Arc<CertifiedKey>, TlsError> {
    let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .map_err(|e| TlsError::Config(format!("invalid private key: {e}")))?;
    certified(chain, key)
}

/// Loads a certificate chain (leaf first) and the private key of its leaf
/// from PEM files, checked to match. The key file must not grant any
/// permission to group or others (on Unix).
///
/// # Errors
///
/// Any [`TlsError`] of the files, or a key that does not match the
/// certificate.
pub fn load_certified_key(
    cert_file: &Path,
    key_file: &Path,
) -> Result<Arc<CertifiedKey>, TlsError> {
    certified(read_certificates(cert_file)?, read_private_key(key_file)?)
}

fn certified(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<Arc<CertifiedKey>, TlsError> {
    Ok(Arc::new(
        CertifiedKey::from_der(chain, key, &provider()).map_err(config_error)?,
    ))
}

/// The Control Plane's configuration: TLS 1.3 only, ALPN `h2`, the server
/// certificate `certificates` resolves (a fixed one or one rotated in memory),
/// and client certificates verified, when presented, against any of
/// `client_cas` (they are optional at this layer).
///
/// # Errors
///
/// [`TlsError::Config`] if a CA certificate is unusable or `client_cas` is
/// empty.
pub fn server_config(
    certificates: Arc<dyn ResolvesServerCert>,
    client_cas: Vec<CertificateDer<'static>>,
) -> Result<Arc<ServerConfig>, TlsError> {
    let roots = roots(client_cas)?;
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider())
        .allow_unauthenticated()
        .build()
        .map_err(config_error)?;
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(config_error)?
        .with_client_cert_verifier(verifier)
        .with_cert_resolver(certificates);
    config.alpn_protocols = vec![ALPN_H2.to_vec()];
    Ok(Arc::new(config))
}

/// The three PEM files of one end of the mutual TLS link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsFiles {
    /// The fleet CA: the Control Plane accepts client certificates it issued;
    /// an agent accepts only a server certificate it issued.
    pub ca_file: PathBuf,
    /// This end's certificate chain, leaf first.
    pub cert_file: PathBuf,
    /// This end's private key (mode `0600`).
    pub key_file: PathBuf,
}

impl TlsFiles {
    /// The Control Plane's configuration: TLS 1.3 only, ALPN `h2`, its
    /// certificate and key, and client certificates verified against the CA
    /// when presented (they are optional at this layer).
    ///
    /// # Errors
    ///
    /// Any [`TlsError`] of the files, or a key that does not match the
    /// certificate.
    pub fn server_config(&self) -> Result<Arc<ServerConfig>, TlsError> {
        let certificate = self.certified_key()?;
        server_config(
            Arc::new(SingleCertAndKey::from(certificate)),
            read_certificates(&self.ca_file)?,
        )
    }

    /// This end's certificate chain and private key, checked to match.
    ///
    /// # Errors
    ///
    /// Any [`TlsError`] of the certificate or key file, or a key that does
    /// not match the certificate.
    pub fn certified_key(&self) -> Result<Arc<CertifiedKey>, TlsError> {
        load_certified_key(&self.cert_file, &self.key_file)
    }

    /// An agent's configuration: TLS 1.3 only, ALPN `h2`, only the CA as trust
    /// anchor (no system roots), and its node certificate as client
    /// certificate.
    ///
    /// # Errors
    ///
    /// Any [`TlsError`] of the files, or a key that does not match the
    /// certificate.
    pub fn client_config(&self) -> Result<Arc<ClientConfig>, TlsError> {
        let chain = read_certificates(&self.cert_file)?;
        let key = read_private_key(&self.key_file)?;
        let roots = roots(read_certificates(&self.ca_file)?)?;
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(config_error)?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, key)
            .map_err(config_error)?;
        config.alpn_protocols = vec![ALPN_H2.to_vec()];
        Ok(Arc::new(config))
    }

    /// The fingerprint and expiry of this end's (leaf) certificate.
    ///
    /// # Errors
    ///
    /// [`TlsError`] if the certificate file is unreadable or invalid.
    pub fn leaf(&self) -> Result<(String, Timestamp), TlsError> {
        certificate_identity(&self.cert_file)
    }
}

/// The fingerprint and expiry of the first certificate of a PEM file (a node
/// certificate the operator registers).
///
/// # Errors
///
/// [`TlsError`] if the file is unreadable or holds no valid certificate.
pub fn certificate_identity(path: &Path) -> Result<(String, Timestamp), TlsError> {
    let chain = read_certificates(path)?;
    let leaf = chain.first().ok_or_else(|| TlsError::Pem {
        path: path.to_owned(),
        reason: "no CERTIFICATE section".to_owned(),
    })?;
    Ok((fingerprint(leaf), not_after(leaf)?))
}

/// Parses a pinned CA fingerprint as an operator types it: 64 hex digits, in
/// either case, optionally separated by colons. Returns it in the form
/// [`fingerprint`] produces (lowercase, no separators).
///
/// # Errors
///
/// [`TlsError::Config`] if it is not a SHA-256 fingerprint.
pub fn parse_fingerprint(text: &str) -> Result<String, TlsError> {
    let hex: String = text.trim().chars().filter(|c| *c != ':').collect();
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(TlsError::Config(
            "a CA fingerprint is a SHA-256 digest: 64 hexadecimal digits".to_owned(),
        ));
    }
    Ok(hex.to_ascii_lowercase())
}

/// The server certificate verifier of an agent's first contact with the
/// Control Plane (enrollment), when it trusts nothing but the SHA-256
/// fingerprint of the fleet CA the administrator gave it.
///
/// The chain the server presents must contain a certificate with that
/// fingerprint after the leaf; the leaf is then verified against it as the
/// only trust anchor, with the usual checks (signature, validity, server
/// name). A chain without the pinned CA is refused during the handshake, so
/// nothing (no enrollment token) is ever sent to that server;
/// [`Self::mismatch_seen`] then reports why.
#[derive(Debug)]
pub struct PinnedCaVerifier {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
    mismatch: std::sync::atomic::AtomicBool,
}

/// The server's chain does not contain the pinned CA certificate.
#[derive(Debug, Error)]
#[error("the server's certificate chain does not contain the pinned CA")]
struct PinnedCaMissing;

impl PinnedCaVerifier {
    /// A verifier pinning `fingerprint` (see [`parse_fingerprint`]).
    ///
    /// # Errors
    ///
    /// [`TlsError::Config`] if `fingerprint` is not a SHA-256 fingerprint.
    pub fn new(fingerprint: &str) -> Result<Arc<Self>, TlsError> {
        Ok(Arc::new(Self {
            fingerprint: parse_fingerprint(fingerprint)?,
            provider: provider(),
            mismatch: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    /// The pinned fingerprint (lowercase hex).
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// `true` once a server presented a chain without the pinned CA.
    #[must_use]
    pub fn mismatch_seen(&self) -> bool {
        self.mismatch.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A client configuration verifying servers with this verifier: TLS 1.3
    /// only, ALPN `h2`, no client certificate (an agent before it enrolls).
    ///
    /// # Errors
    ///
    /// [`TlsError::Config`] if rustls refuses the protocol versions.
    pub fn client_config(self: &Arc<Self>) -> Result<Arc<ClientConfig>, TlsError> {
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(config_error)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::clone(self) as _)
            .with_no_client_auth();
        config.alpn_protocols = vec![ALPN_H2.to_vec()];
        Ok(Arc::new(config))
    }
}

impl rustls::client::danger::ServerCertVerifier for PinnedCaVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let Some(ca) = intermediates
            .iter()
            .find(|certificate| fingerprint(certificate) == self.fingerprint)
        else {
            self.mismatch
                .store(true, std::sync::atomic::Ordering::SeqCst);
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::Other(rustls::OtherError(Arc::new(PinnedCaMissing))),
            ));
        };
        let mut roots = RootCertStore::empty();
        roots.add(ca.clone().into_owned())?;
        let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::clone(&self.provider),
        )
        .build()
        .map_err(|e| rustls::Error::General(e.to_string()))?;
        verifier.verify_server_cert(end_entity, &[], server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl TlsFiles {
    /// Installs a new certificate (leaf first) and its private key, and the CA
    /// certificate when given, replacing the current files without ever
    /// leaving a half-written one: each file is written beside its target
    /// (`<name>.new`, mode `0600`, synced) and then renamed over it, the key
    /// before the certificate. Missing directories are created with mode
    /// `0700`. A crash between the two renames is completed by
    /// [`Self::finish_pending`] at the next start.
    ///
    /// # Errors
    ///
    /// [`TlsError::Config`] or [`TlsError::Certificate`] if the key does not
    /// match the certificate or either is malformed (nothing is written then),
    /// [`TlsError::Read`] for an I/O failure. Errors never carry key material.
    pub fn install(
        &self,
        ca_pem: Option<&str>,
        cert_pem: &str,
        key_pem: &str,
    ) -> Result<(), TlsError> {
        certified_key(parse_certificates(cert_pem)?, key_pem)?;
        if let Some(ca_pem) = ca_pem {
            parse_certificates(ca_pem)?;
            write_private(&pending(&self.ca_file), ca_pem.as_bytes())?;
            rename(&pending(&self.ca_file), &self.ca_file)?;
        }
        write_private(&pending(&self.key_file), key_pem.as_bytes())?;
        write_private(&pending(&self.cert_file), cert_pem.as_bytes())?;
        rename(&pending(&self.key_file), &self.key_file)?;
        rename(&pending(&self.cert_file), &self.cert_file)
    }

    /// Completes or discards an [`Self::install`] that a crash interrupted:
    /// a pending certificate that matches the pending (or, once renamed, the
    /// current) key is moved into place; incomplete leftovers are removed.
    /// Returns `true` if a pending certificate was installed.
    ///
    /// # Errors
    ///
    /// [`TlsError::Read`] for an I/O failure.
    pub fn finish_pending(&self) -> Result<bool, TlsError> {
        let (cert_new, key_new) = (pending(&self.cert_file), pending(&self.key_file));
        let installed = if cert_new.exists() {
            if key_new.exists() {
                if load_certified_key(&cert_new, &key_new).is_ok() {
                    rename(&key_new, &self.key_file)?;
                    rename(&cert_new, &self.cert_file)?;
                    true
                } else {
                    false
                }
            } else if load_certified_key(&cert_new, &self.key_file).is_ok() {
                rename(&cert_new, &self.cert_file)?;
                true
            } else {
                false
            }
        } else {
            false
        };
        for leftover in [cert_new, key_new, pending(&self.ca_file)] {
            match std::fs::remove_file(&leftover) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(TlsError::Read {
                        path: leftover,
                        source,
                    });
                }
            }
        }
        Ok(installed)
    }
}

/// Where [`TlsFiles::install`] writes `path` before renaming it.
fn pending(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".new");
    path.with_file_name(name)
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> TlsError + '_ {
    move |source| TlsError::Read {
        path: path.to_owned(),
        source,
    }
}

/// Writes `contents` to `path` (created or truncated) with mode `0600`, and
/// syncs it. Its directory is created with mode `0700` when missing.
fn write_private(path: &Path, contents: &[u8]) -> Result<(), TlsError> {
    use std::io::Write as _;
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir).map_err(io_error(dir))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).map_err(io_error(path))?;
    // A file left by an earlier attempt keeps its mode: set it again.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(io_error(path))?;
    }
    file.write_all(contents).map_err(io_error(path))?;
    file.sync_all().map_err(io_error(path))
}

/// Renames `from` over `to`, then syncs the directory so the rename survives
/// a crash.
fn rename(from: &Path, to: &Path) -> Result<(), TlsError> {
    std::fs::rename(from, to).map_err(io_error(to))?;
    #[cfg(unix)]
    if let Some(dir) = to.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::File::open(dir)
            .and_then(|dir| dir.sync_all())
            .map_err(io_error(dir))?;
    }
    Ok(())
}
