//! [`enroll`]: a node's first contact with the Control Plane
//! (`zefir-agent enroll`).
//!
//! 1. Nothing is trusted but the SHA-256 fingerprint of the fleet CA the
//!    administrator copied from the token's output (`--ca-sha256`): the TLS
//!    handshake succeeds only if the server's chain contains that CA and its
//!    certificate chains to it ([`PinnedCaVerifier`]). Otherwise the
//!    connection is dropped before any request, so the token never reaches an
//!    impostor.
//! 2. The node's ECDSA P-256 key and its CSR are generated here; the key never
//!    leaves the node.
//! 3. `Enroll` redeems the token; the answer carries the node's id, its
//!    certificate and the CA certificate, checked against the pin once more.
//! 4. The CA, certificate and key are written under `<data_dir>/tls` (or the
//!    configured paths), mode `0600`, and the identity (node id, Control Plane
//!    URL, pinned fingerprint) is stored in `agent.db`.
//!
//! A node that is already enrolled (an identity in `agent.db`, or a
//! certificate file) is refused unless [`EnrollOptions::force`] is set.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr as _;

use thiserror::Error;
use zefir_adapters::pki::node_csr;
use zefir_adapters::sqlite::{self, AgentIdentity, Schema, SqliteIdentityStore};
use zefir_adapters::tls::{self, PinnedCaVerifier, TlsFiles, parse_certificates};
use zefir_domain::{NodeId, NodeName, NodeTag, Timestamp};
use zeroize::Zeroizing;

use super::config::{AgentConfig, validate_url};
use super::{Dial as _, SessionError, TlsDial};
use crate::wire::proto;
use crate::wire::proto::agent_service_client::AgentServiceClient;

/// The common name of the CSR when the node does not claim a name. The
/// Control Plane uses only the CSR's public key; the name comes from the token
/// or the claim.
const UNNAMED_CSR: &str = "node";

/// What `zefir-agent enroll` asks for.
pub struct EnrollOptions {
    /// The Control Plane's gRPC URL, `https://host[:port]`.
    pub control_plane_url: String,
    /// The one-time enrollment token. Zeroed on drop; never logged.
    pub token: Zeroizing<String>,
    /// The pinned SHA-256 fingerprint of the fleet CA (hex, colons allowed).
    pub ca_sha256: String,
    /// The node name, when the token does not set it (a token's name wins
    /// and a contradicting one is refused).
    pub name: Option<NodeName>,
    /// Placement tags, when the token does not set them.
    pub tags: Vec<NodeTag>,
    /// Replace an existing identity and certificate.
    pub force: bool,
    /// The version the agent reports, checked like `Hello.agent_version`
    /// (the binary sends its crate version, like
    /// [`SessionConfig::agent_version`](super::SessionConfig::agent_version)).
    pub agent_version: String,
}

impl fmt::Debug for EnrollOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrollOptions")
            .field("control_plane_url", &self.control_plane_url)
            .field("token", &"<redacted>")
            .field("ca_sha256", &self.ca_sha256)
            .field("name", &self.name)
            .field("tags", &self.tags)
            .field("force", &self.force)
            .field("agent_version", &self.agent_version)
            .finish()
    }
}

/// A successful enrollment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enrollment {
    /// The id the Control Plane assigned.
    pub node_id: NodeId,
    /// The node's name (the token's or the claimed one).
    pub node_name: String,
    /// The fingerprint of the node certificate.
    pub fingerprint: String,
    /// When the node certificate expires (it is renewed by `zefir-agent run`).
    pub not_after: Timestamp,
    /// Where the CA, certificate and key were written.
    pub files: TlsFiles,
}

/// Why a node could not enroll. Never carries the token or key material.
#[derive(Debug, Error)]
pub enum EnrollError {
    /// An option is invalid (nothing was sent).
    #[error("{0}")]
    Invalid(String),
    /// `agent.db` already holds an identity.
    #[error(
        "this node is already enrolled as {node_id}; re-run with --force to enroll it again \
         (then revoke the old node on the Control Plane)"
    )]
    AlreadyEnrolled {
        /// The current node id.
        node_id: NodeId,
    },
    /// A node certificate already exists (a manually configured node).
    #[error("{} already exists; re-run with --force to replace it", path.display())]
    CertificateExists {
        /// The certificate file.
        path: PathBuf,
    },
    /// The server's chain does not contain the pinned CA: the token was not
    /// sent.
    #[error(
        "the server at {url} does not present the CA pinned with --ca-sha256; \
         the enrollment token was not sent"
    )]
    CaMismatch {
        /// The URL dialed.
        url: String,
    },
    /// The Control Plane could not be reached (the token was not sent).
    #[error("cannot reach the Control Plane: {0}")]
    Unreachable(String),
    /// The Control Plane refused the request.
    #[error("the Control Plane refused the enrollment ({code:?}): {message}")]
    Refused {
        /// The gRPC status code (`PermissionDenied` for any invalid token).
        code: tonic::Code,
        /// The Control Plane's message.
        message: String,
    },
    /// The answer is unusable.
    #[error("invalid enrollment answer: {0}")]
    Response(String),
    /// The local files or database could not be read or written.
    #[error("{0}")]
    Storage(String),
}

/// Enrolls this node with the Control Plane (see the module docs): writes its
/// TLS files and stores its identity in `agent.db`.
///
/// # Errors
///
/// Any [`EnrollError`]. After [`EnrollError::Storage`] following a redeemed
/// token, the message names the node id to revoke.
pub async fn enroll(
    config: &AgentConfig,
    mut options: EnrollOptions,
) -> Result<Enrollment, EnrollError> {
    let url = validate_url(&options.control_plane_url)
        .map_err(|e| EnrollError::Invalid(e.to_string()))?
        .to_owned();
    let verifier = PinnedCaVerifier::new(&options.ca_sha256)
        .map_err(|e| EnrollError::Invalid(format!("--ca-sha256: {e}")))?;
    let tls = verifier
        .client_config()
        .map_err(|e| EnrollError::Invalid(e.to_string()))?;
    let dial = TlsDial::new(&url, tls).map_err(|e| EnrollError::Invalid(e.to_string()))?;
    let csr_name = match &options.name {
        Some(name) => name.clone(),
        None => NodeName::new(UNNAMED_CSR).map_err(|e| EnrollError::Invalid(e.to_string()))?,
    };

    // Local checks before anything is sent.
    let files = config.tls_files();
    let identities = open_unenrolled(config, &files, options.force).await?;
    let csr = node_csr(&csr_name).map_err(|e| EnrollError::Storage(e.to_string()))?;

    // The handshake fails unless the server presents the pinned CA.
    let channel = dial.dial().await.map_err(|err| {
        if verifier.mismatch_seen() {
            EnrollError::CaMismatch { url: url.clone() }
        } else {
            match err {
                SessionError::Dial(reason) => EnrollError::Unreachable(reason),
                other => EnrollError::Unreachable(other.to_string()),
            }
        }
    })?;
    let request = proto::EnrollRequest {
        // Moved, not copied: the only plaintext copy goes to the request.
        token: std::mem::take(&mut *options.token),
        name: options
            .name
            .as_ref()
            .map(|n| n.as_str().to_owned())
            .unwrap_or_default(),
        tags: options.tags.iter().map(|t| t.as_str().to_owned()).collect(),
        csr_pem: csr.csr_pem.clone(),
        agent_version: options.agent_version.clone(),
    };
    let response = AgentServiceClient::new(channel)
        .enroll(request)
        .await
        .map_err(|status| EnrollError::Refused {
            code: status.code(),
            message: status.message().to_owned(),
        })?
        .into_inner();

    let node_id = NodeId::from_str(&response.node_id)
        .map_err(|e| EnrollError::Response(format!("node id: {e}")))?;
    let enrolled = |reason: String| {
        EnrollError::Storage(format!(
            "the node was enrolled as {node_id} but {reason}; revoke it on the Control Plane \
             and enroll again with a new token"
        ))
    };
    let ca = parse_certificates(&response.ca_certificate_pem)
        .map_err(|e| enrolled(format!("its CA certificate is invalid: {e}")))?;
    if tls::fingerprint(&ca[0]) != verifier.fingerprint() {
        return Err(enrolled(
            "the CA certificate it returned does not match the pinned fingerprint".to_owned(),
        ));
    }
    let leaf = parse_certificates(&response.certificate_pem)
        .map_err(|e| enrolled(format!("its certificate is invalid: {e}")))?;
    let validity = tls::validity(&leaf[0])
        .map_err(|e| enrolled(format!("its certificate is invalid: {e}")))?;
    files
        .install(
            Some(&response.ca_certificate_pem),
            &response.certificate_pem,
            &csr.key_pem,
        )
        .map_err(|e| enrolled(format!("the TLS files cannot be written: {e}")))?;
    identities
        .save(&AgentIdentity {
            node_id,
            control_plane_url: url,
            ca_fingerprint: verifier.fingerprint().to_owned(),
        })
        .await
        .map_err(|e| enrolled(format!("the identity cannot be stored: {e}")))?;
    Ok(Enrollment {
        node_id,
        node_name: response.node_name,
        fingerprint: tls::fingerprint(&leaf[0]),
        not_after: validity.not_after,
        files,
    })
}

/// Opens `agent.db` and checks that this node is not enrolled yet (no
/// identity, no certificate file), unless `force`.
async fn open_unenrolled(
    config: &AgentConfig,
    files: &TlsFiles,
    force: bool,
) -> Result<SqliteIdentityStore, EnrollError> {
    std::fs::create_dir_all(&config.data_dir).map_err(|e| {
        EnrollError::Storage(format!("cannot create {}: {e}", config.data_dir.display()))
    })?;
    let db = sqlite::open(&config.agent_db(), Schema::Agent, 1)
        .await
        .map_err(|e| EnrollError::Storage(format!("cannot open the agent database: {e}")))?;
    let identities = SqliteIdentityStore::new(db);
    let current = identities
        .load()
        .await
        .map_err(|e| EnrollError::Storage(format!("cannot read the identity: {e}")))?;
    if !force {
        if let Some(identity) = current {
            return Err(EnrollError::AlreadyEnrolled {
                node_id: identity.node_id,
            });
        }
        if files.cert_file.exists() {
            return Err(EnrollError::CertificateExists {
                path: files.cert_file.clone(),
            });
        }
    }
    Ok(identities)
}
