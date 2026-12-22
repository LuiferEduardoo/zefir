//! The fleet's internal certificate authority (rcgen with aws-lc-rs).
//!
//! - [`CertificateAuthority`] is the Control Plane's CA: an ECDSA P-256 key and
//!   a self-signed CA certificate ([`CA_LIFETIME`], 10 years). It implements
//!   [`CertificateIssuer`]: it signs node client certificates from a CSR's
//!   public key, and issues the Control Plane's own gRPC server certificate
//!   ([`CertificateAuthority::issue_server_certificate`]). Its key is stored
//!   sealed with the master key (`zefir_adapters::sqlite::SqlitePkiStore`).
//! - [`node_csr`] is the agent's side: a fresh ECDSA P-256 key pair and a CSR
//!   for it. The private key never leaves the node.
//!
//! Only the CSR's public key is used: the subject, extensions and validity of
//! a node certificate come from the Control Plane (common name = node name,
//! subject alternative name `urn:zefir:node:<id>`, client authentication only,
//! not a CA). Fingerprints and validity are read back from the issued
//! certificate with [`crate::tls`]. Errors never carry key material.

use std::fmt;

use rcgen::string::Ia5String;
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName,
    DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, PublicKeyData as _, SanType, SerialNumber,
};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use thiserror::Error;
use time::OffsetDateTime;
use zefir_domain::ports::{CertificateIssuer, IssueError, IssuedCertificate};
use zefir_domain::{NodeId, NodeName, Timestamp, Validity};
use zeroize::Zeroizing;

use crate::tls;

/// How long the CA certificate lives: 10 years.
pub const CA_LIFETIME: std::time::Duration = std::time::Duration::from_hours(10 * 365 * 24);

/// The common name of the CA certificate.
pub const CA_COMMON_NAME: &str = "Zefir fleet CA";

/// The subject alternative name (URI) of a node certificate.
#[must_use]
pub fn node_uri(id: NodeId) -> String {
    format!("urn:zefir:node:{id}")
}

/// A CA, a CSR or a certificate that cannot be generated, loaded or issued.
/// Never carries key material.
#[derive(Debug, Error)]
pub enum PkiError {
    /// Key generation, parsing or signing failed.
    #[error("certificate authority: {0}")]
    Crypto(String),
    /// A stored certificate is unusable.
    #[error("invalid CA certificate: {0}")]
    Certificate(String),
    /// The stored key does not belong to the stored CA certificate.
    #[error("the CA key does not match the CA certificate")]
    KeyMismatch,
    /// The operating system's random number generator failed.
    #[error("random number generator failure: {0}")]
    Random(String),
}

fn crypto(err: impl fmt::Display) -> PkiError {
    PkiError::Crypto(err.to_string())
}

/// A server certificate and its private key, issued by the CA.
pub struct ServerCertificate {
    /// The certificate, PEM-encoded.
    pub certificate_pem: String,
    /// Its private key (PKCS#8 PEM), zeroed on drop.
    pub key_pem: Zeroizing<String>,
    /// SHA-256 fingerprint of the DER certificate, lowercase hex.
    pub fingerprint: String,
    /// Its validity, as written in the certificate.
    pub validity: Validity,
}

impl fmt::Debug for ServerCertificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerCertificate")
            .field("fingerprint", &self.fingerprint)
            .field("validity", &self.validity)
            .finish_non_exhaustive()
    }
}

/// A node's fresh key pair and the CSR it sends to enroll or renew.
pub struct NodeCsr {
    /// The CSR, PEM-encoded (common name = the node's name).
    pub csr_pem: String,
    /// The private key (PKCS#8 PEM), zeroed on drop. Stays on the node.
    pub key_pem: Zeroizing<String>,
}

impl fmt::Debug for NodeCsr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeCsr")
            .field("csr_pem", &self.csr_pem)
            .finish_non_exhaustive()
    }
}

/// Generates a node's ECDSA P-256 key pair and a CSR for it, named `name`.
///
/// # Errors
///
/// [`PkiError::Crypto`] if key generation or signing fails.
pub fn node_csr(name: &NodeName) -> Result<NodeCsr, PkiError> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(crypto)?;
    let mut params = CertificateParams::default();
    params.distinguished_name = common_name(name.as_str());
    let csr = params.serialize_request(&key).map_err(crypto)?;
    Ok(NodeCsr {
        csr_pem: csr.pem().map_err(crypto)?,
        key_pem: Zeroizing::new(key.serialize_pem()),
    })
}

/// The fleet's certificate authority.
pub struct CertificateAuthority {
    issuer: Issuer<'static, KeyPair>,
    certificate_pem: String,
    fingerprint: String,
    validity: Validity,
}

impl fmt::Debug for CertificateAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CertificateAuthority")
            .field("fingerprint", &self.fingerprint)
            .field("validity", &self.validity)
            .finish_non_exhaustive()
    }
}

impl CertificateAuthority {
    /// Generates a new CA at `now`: an ECDSA P-256 key and a self-signed
    /// certificate ([`CA_COMMON_NAME`], may sign end-entity certificates only)
    /// valid from `now` for [`CA_LIFETIME`].
    ///
    /// # Errors
    ///
    /// [`PkiError`] if key generation, signing or the RNG fails.
    pub fn generate(now: Timestamp) -> Result<Self, PkiError> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(crypto)?;
        let mut params = CertificateParams::default();
        params.distinguished_name = common_name(CA_COMMON_NAME);
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        set_validity(
            &mut params,
            Validity {
                not_before: now,
                not_after: now.saturating_add(CA_LIFETIME),
            },
        )?;
        params.serial_number = Some(random_serial()?);
        let certificate = params.self_signed(&key).map_err(crypto)?;
        let validity = tls::validity(certificate.der()).map_err(certificate_error)?;
        Ok(Self {
            fingerprint: tls::fingerprint(certificate.der()),
            certificate_pem: certificate.pem(),
            issuer: Issuer::new(params, key),
            validity,
        })
    }

    /// Loads a stored CA from its certificate and its private key (PEM).
    ///
    /// # Errors
    ///
    /// [`PkiError::Certificate`] if the certificate is not a CA certificate,
    /// [`PkiError::Crypto`] if the key cannot be parsed,
    /// [`PkiError::KeyMismatch`] if they do not belong together.
    pub fn from_pem(certificate_pem: &str, key_pem: &str) -> Result<Self, PkiError> {
        let der = CertificateDer::from_pem_slice(certificate_pem.as_bytes())
            .map_err(certificate_error)?;
        let (_, parsed) =
            x509_parser::parse_x509_certificate(der.as_ref()).map_err(certificate_error)?;
        if !parsed.is_ca() {
            return Err(PkiError::Certificate("not a CA certificate".to_owned()));
        }
        // The key's error is about its structure, never its bytes.
        let key = KeyPair::from_pem(key_pem).map_err(crypto)?;
        if key.der_bytes() != parsed.public_key().subject_public_key.data.as_ref() {
            return Err(PkiError::KeyMismatch);
        }
        let issuer = Issuer::from_ca_cert_der(&der, key).map_err(certificate_error)?;
        Ok(Self {
            fingerprint: tls::fingerprint(&der),
            validity: tls::validity(&der).map_err(certificate_error)?,
            certificate_pem: certificate_pem.to_owned(),
            issuer,
        })
    }

    /// The CA certificate, PEM-encoded.
    #[must_use]
    pub fn certificate_pem(&self) -> &str {
        &self.certificate_pem
    }

    /// SHA-256 fingerprint of the DER CA certificate, lowercase hex.
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The CA certificate's validity.
    #[must_use]
    pub fn validity(&self) -> Validity {
        self.validity
    }

    /// The CA's private key (PKCS#8 PEM), to be sealed for storage.
    #[must_use]
    pub fn key_pem(&self) -> Zeroizing<String> {
        Zeroizing::new(self.issuer.key().serialize_pem())
    }

    /// Issues the Control Plane's gRPC server certificate for `hostnames`
    /// (DNS names or IP addresses agents dial), with a fresh ECDSA P-256 key,
    /// valid for `validity` (cut at the CA's expiry).
    ///
    /// # Errors
    ///
    /// [`PkiError::Crypto`] for an invalid host name or a signing failure.
    pub fn issue_server_certificate(
        &self,
        hostnames: &[String],
        validity: Validity,
    ) -> Result<ServerCertificate, PkiError> {
        if hostnames.is_empty() {
            return Err(PkiError::Crypto(
                "a server certificate needs at least one host name".to_owned(),
            ));
        }
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(crypto)?;
        let mut params = CertificateParams::new(hostnames.to_vec()).map_err(crypto)?;
        params.distinguished_name = common_name(&hostnames[0]);
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        set_validity(&mut params, self.bounded(validity))?;
        params.serial_number = Some(random_serial()?);
        let certificate = params.signed_by(&key, &self.issuer).map_err(crypto)?;
        Ok(ServerCertificate {
            fingerprint: tls::fingerprint(certificate.der()),
            validity: tls::validity(certificate.der()).map_err(certificate_error)?,
            certificate_pem: certificate.pem(),
            key_pem: Zeroizing::new(key.serialize_pem()),
        })
    }

    /// `validity` cut at the CA certificate's expiry: a certificate cannot
    /// outlive its issuer.
    fn bounded(&self, validity: Validity) -> Validity {
        Validity {
            not_before: validity.not_before,
            not_after: validity.not_after.min(self.validity.not_after),
        }
    }
}

impl CertificateIssuer for CertificateAuthority {
    fn ca_certificate_pem(&self) -> String {
        self.certificate_pem.clone()
    }

    fn ca_fingerprint(&self) -> String {
        self.fingerprint.clone()
    }

    fn issue_node_certificate(
        &self,
        id: NodeId,
        name: &NodeName,
        csr_pem: &str,
        validity: Validity,
    ) -> Result<IssuedCertificate, IssueError> {
        let invalid = |err: &dyn fmt::Display| IssueError::InvalidRequest(err.to_string());
        let signing = |err: &dyn fmt::Display| IssueError::Signing(err.to_string());
        // Parses the CSR and verifies its signature (proof of possession).
        let csr = CertificateSigningRequestParams::from_pem(csr_pem).map_err(|e| invalid(&e))?;
        if *csr.public_key.algorithm() != PKCS_ECDSA_P256_SHA256 {
            return Err(IssueError::InvalidRequest(
                "only ECDSA P-256 (SHA-256) keys are accepted".to_owned(),
            ));
        }
        let mut params = CertificateParams::default();
        params.distinguished_name = common_name(name.as_str());
        params.subject_alt_names = vec![SanType::URI(
            Ia5String::try_from(node_uri(id)).map_err(|e| signing(&e))?,
        )];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.use_authority_key_identifier_extension = true;
        set_validity(&mut params, self.bounded(validity)).map_err(|e| signing(&e))?;
        params.serial_number = Some(random_serial().map_err(|e| signing(&e))?);
        let certificate = params
            .signed_by(&csr.public_key, &self.issuer)
            .map_err(|e| signing(&e))?;
        Ok(IssuedCertificate {
            fingerprint: tls::fingerprint(certificate.der()),
            validity: tls::validity(certificate.der()).map_err(|e| signing(&e))?,
            pem: certificate.pem(),
        })
    }
}

fn certificate_error(err: impl fmt::Display) -> PkiError {
    PkiError::Certificate(err.to_string())
}

fn common_name(name: &str) -> DistinguishedName {
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, name);
    dn
}

/// A random, positive 128-bit serial number (RFC 5280 allows up to 20 bytes).
fn random_serial() -> Result<SerialNumber, PkiError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| PkiError::Random(e.to_string()))?;
    bytes[0] &= 0x7f;
    Ok(SerialNumber::from_slice(&bytes))
}

fn set_validity(params: &mut CertificateParams, validity: Validity) -> Result<(), PkiError> {
    params.not_before = datetime(validity.not_before)?;
    params.not_after = datetime(validity.not_after)?;
    Ok(())
}

/// A timestamp in whole seconds (X.509 times have no fractions).
fn datetime(at: Timestamp) -> Result<OffsetDateTime, PkiError> {
    OffsetDateTime::from_unix_timestamp(at.as_millis().div_euclid(1_000)).map_err(crypto)
}
