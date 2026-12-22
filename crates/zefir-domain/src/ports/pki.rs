//! The certificate issuer port: the Control Plane's internal CA, which signs
//! node certificates (implemented with rcgen in `zefir_adapters::pki`).

use thiserror::Error;

use crate::{NodeCertificate, NodeId, NodeName, Validity};

/// A certificate could not be issued. Never carries key material.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IssueError {
    /// The certificate signing request is malformed, its signature does not
    /// verify, or its key type is not accepted.
    #[error("invalid certificate signing request: {0}")]
    InvalidRequest(String),
    /// Signing failed.
    #[error("cannot issue the certificate: {0}")]
    Signing(String),
}

/// A certificate the CA issued to a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedCertificate {
    /// The certificate, PEM-encoded (it carries no private key: the node keeps
    /// its own).
    pub pem: String,
    /// SHA-256 fingerprint of the DER certificate, lowercase hex.
    pub fingerprint: String,
    /// Its validity, as written in the certificate (whole seconds).
    pub validity: Validity,
}

impl IssuedCertificate {
    /// The identity the Control Plane records for the node
    /// (`nodes.cert_fingerprint`, `nodes.cert_not_after`).
    #[must_use]
    pub fn identity(&self) -> NodeCertificate {
        NodeCertificate {
            fingerprint: self.fingerprint.clone(),
            not_after: self.validity.not_after,
        }
    }
}

/// The internal certificate authority of the fleet.
///
/// Nodes generate their key pair locally and send a certificate signing
/// request (CSR); only the CSR's public key is used. Identity comes from the
/// Control Plane: the certificate's common name is the node's name and its
/// subject alternative name is `urn:zefir:node:<id>`. Signing is CPU-bound
/// and fast, so the port is synchronous.
#[cfg_attr(feature = "mocks", mockall::automock)]
pub trait CertificateIssuer: Send + Sync {
    /// The CA certificate, PEM-encoded: the trust anchor of every agent.
    fn ca_certificate_pem(&self) -> String;

    /// SHA-256 fingerprint of the DER CA certificate, lowercase hex: what an
    /// agent pins on first contact.
    fn ca_fingerprint(&self) -> String;

    /// Issues a client certificate for node `id` named `name`, valid for
    /// `validity`, to the public key of `csr_pem`.
    ///
    /// # Errors
    ///
    /// [`IssueError::InvalidRequest`] for an unusable CSR,
    /// [`IssueError::Signing`] if signing fails.
    fn issue_node_certificate(
        &self,
        id: NodeId,
        name: &NodeName,
        csr_pem: &str,
        validity: Validity,
    ) -> Result<IssuedCertificate, IssueError>;
}
