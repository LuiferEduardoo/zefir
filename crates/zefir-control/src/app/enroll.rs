//! Node enrollment: one-time tokens an administrator creates, their
//! redemption by a new node's agent (`Enroll`), and certificate renewal
//! (`RenewCertificate`). See `docs/multi-server.md#enrollment`.
//!
//! - A token is `zfe_` + 256 random bits; only its SHA-256 is stored, and the
//!   plaintext is shown once, when it is created ([`CreatedEnrollToken`]).
//! - Redemption runs [`EnrollPolicy::redeem`], signs the node's CSR with the
//!   internal CA ([`CertificatePolicy::default`]: 30 days) and records the node
//!   with its certificate while marking the token used, in one transaction
//!   ([`EnrollTokenRepository::redeem`]). The node joins the fleet at once.
//! - An unknown, expired or used token gets one answer
//!   ([`EnrollmentError::Refused`]); the audit log keeps the reason. Those
//!   failures are throttled per client address with the login throttle;
//!   throttled attempts are logged, not audited, so the audit log cannot be
//!   flooded.

use std::net::IpAddr;
use std::sync::{Arc, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use tracing::{info, warn};
use zefir_domain::ports::{
    CertificateIssuer, EnrollTokenRepository, IssueError, IssuedCertificate, RepositoryError,
};
use zefir_domain::{
    Actor, ActorKind, CertificatePolicy, EnrollError, EnrollGrant, EnrollPolicy, EnrollToken,
    EnrollTokenId, NodeName, NodeRecord, NodeTag, UserId,
};
use zeroize::Zeroizing;

use super::{AppError, AuditEvent, ControlPlane};
use crate::fleet::{Enrolled, Enrollment, EnrollmentError, EnrollmentRequest};
use crate::tokens::{generate_enroll_token, hash_token};

/// What node enrollment needs (enabled with `[grpc]`).
#[derive(Clone)]
pub struct EnrollmentPorts {
    /// Enrollment tokens.
    pub tokens: Arc<dyn EnrollTokenRepository>,
    /// The internal CA.
    pub issuer: Arc<dyn CertificateIssuer>,
    /// The URL agents dial (`https://host:port`), shown in the install
    /// command; `None` if unknown.
    pub grpc_url: Option<String>,
    /// The dashboard's public `https://` origin (`auth.public_url`), where a
    /// new node downloads `install.sh`; `None` if unknown or not HTTPS.
    pub public_url: Option<String>,
    /// The default token lifetime.
    pub policy: EnrollPolicy,
}

impl std::fmt::Debug for EnrollmentPorts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollmentPorts")
            .field("grpc_url", &self.grpc_url)
            .field("public_url", &self.public_url)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

/// A request to create an enrollment token.
#[derive(Debug, Clone, Default)]
pub struct NewEnrollToken {
    /// The enrolled node's name; `None` lets the agent choose it.
    pub node_name: Option<String>,
    /// The enrolled node's tags; empty lets the agent choose them.
    pub tags: Vec<String>,
    /// The token's lifetime; `None` for the default (15 minutes).
    pub ttl: Option<Duration>,
    /// The user creating it (`None` on the server's command line).
    pub created_by: Option<UserId>,
}

/// A new enrollment token, with its plaintext: the only time it is available.
pub struct CreatedEnrollToken {
    /// The stored token (its hash, never the plaintext).
    pub token: EnrollToken,
    /// The token itself.
    pub plaintext: Zeroizing<String>,
    /// SHA-256 fingerprint of the internal CA, lowercase hex: what the agent
    /// pins (`--ca-sha256`).
    pub ca_fingerprint: String,
    /// The URL agents dial, if known.
    pub grpc_url: Option<String>,
    /// Where `install.sh` is served (the dashboard's public origin), if known.
    pub public_url: Option<String>,
}

impl std::fmt::Debug for CreatedEnrollToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedEnrollToken")
            .field("token", &self.token)
            .field("ca_fingerprint", &self.ca_fingerprint)
            .field("grpc_url", &self.grpc_url)
            .field("public_url", &self.public_url)
            .finish_non_exhaustive()
    }
}

impl CreatedEnrollToken {
    /// The command that enrolls a node with this token, if the gRPC URL is
    /// known. It contains the token: show it once, never log it.
    ///
    /// With a public `https://` URL it downloads `install.sh` from the
    /// Control Plane and runs it as root (it installs the agent, enrolls the
    /// node and starts the service), the token passed through the
    /// environment so it never appears in a command line; otherwise it is
    /// the bare `zefir-agent enroll` for a node where the agent is installed.
    #[must_use]
    pub fn install_command(&self) -> Option<String> {
        let url = self.grpc_url.as_ref()?;
        let token = self.plaintext.as_str();
        let ca = &self.ca_fingerprint;
        Some(match &self.public_url {
            Some(public) => format!(
                "curl -fsSL {}/install.sh | ZEFIR_ENROLL_TOKEN={token} sh -s -- --cp {url} \
                 --ca-sha256 {ca}",
                public.trim_end_matches('/')
            ),
            None => format!("zefir-agent enroll --cp {url} --token {token} --ca-sha256 {ca}"),
        })
    }
}

/// Why a redemption was refused, as recorded in the audit log.
fn reason(err: &EnrollError) -> &'static str {
    match err {
        EnrollError::Unknown => "unknown_token",
        EnrollError::Expired => "expired_token",
        EnrollError::Used => "used_token",
        EnrollError::NameRequired => "name_required",
        EnrollError::NameMismatch { .. } => "name_mismatch",
        EnrollError::TagsMismatch => "tags_mismatch",
    }
}

/// The throttle key of failed enrollments from `peer`.
fn throttle_key(peer: Option<IpAddr>) -> String {
    peer.map_or_else(
        || "enroll:unknown".to_owned(),
        |ip| format!("enroll:ip:{ip}"),
    )
}

/// An agent as an audit actor: unauthenticated (it holds a token or a node
/// certificate, not an account), named after the node it is or asks to be.
fn agent_actor(node: Option<&NodeName>, id: Option<String>) -> Actor {
    Actor {
        kind: ActorKind::Anonymous,
        id,
        name: node.map(|name| name.as_str().to_owned()),
    }
}

fn internal(err: &RepositoryError) -> EnrollmentError {
    EnrollmentError::Internal(err.to_string())
}

fn issue_error(err: IssueError) -> EnrollmentError {
    match err {
        IssueError::InvalidRequest(message) => {
            EnrollmentError::Invalid(format!("invalid certificate signing request: {message}"))
        }
        IssueError::Signing(message) => EnrollmentError::Internal(message),
    }
}

impl ControlPlane {
    /// Enables node enrollment and certificate renewal with `ports`.
    #[must_use]
    pub fn with_enrollment(mut self, ports: EnrollmentPorts) -> Self {
        self.enrollment = Some(ports);
        self
    }

    fn enrollment_ports(&self) -> Result<&EnrollmentPorts, AppError> {
        self.enrollment.as_ref().ok_or_else(|| {
            AppError::Unavailable(
                "node enrollment is not enabled: configure the [grpc] listener".to_owned(),
            )
        })
    }

    /// The `Enroll`/`RenewCertificate` use cases for the fleet server
    /// ([`crate::fleet::FleetServer::with_enrollment`]). They hold the Control
    /// Plane weakly, so the server does not keep it alive.
    #[must_use]
    pub fn enrollment_service(self: &Arc<Self>) -> Arc<dyn Enrollment> {
        Arc::new(EnrollmentService(Arc::downgrade(self)))
    }

    /// Creates a one-time enrollment token for `input`'s node.
    ///
    /// # Errors
    ///
    /// `Unavailable` without enrollment, `Invalid` for a malformed name or
    /// tag or a lifetime outside 1 minute to 24 hours, `Conflict` if a node
    /// already has the name, persistence failures.
    pub async fn create_enroll_token(
        &self,
        input: NewEnrollToken,
    ) -> Result<CreatedEnrollToken, AppError> {
        let ports = self.enrollment_ports()?;
        let node_name = input
            .node_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(NodeName::new)
            .transpose()?;
        let tags = input
            .tags
            .iter()
            .map(|tag| NodeTag::new(tag.trim()))
            .collect::<Result<_, _>>()?;
        let policy = match input.ttl {
            Some(ttl) => EnrollPolicy::new(ttl)?,
            None => ports.policy,
        };
        if let Some(name) = &node_name
            && self
                .repos
                .nodes
                .list()
                .await?
                .iter()
                .any(|record| record.node.name == *name)
        {
            return Err(AppError::Conflict(format!("node `{name}` already exists")));
        }
        let plaintext = generate_enroll_token().map_err(|e| AppError::Internal(e.to_string()))?;
        let token = policy.issue(
            hash_token(&plaintext),
            EnrollGrant { node_name, tags },
            input.created_by,
            self.clock.now(),
        );
        ports.tokens.insert(&token).await?;
        info!(token = %token.id, node = ?token.node_name, expires_at = token.expires_at.as_millis(), "enrollment token created");
        Ok(CreatedEnrollToken {
            token,
            plaintext,
            ca_fingerprint: ports.issuer.ca_fingerprint(),
            grpc_url: ports.grpc_url.clone(),
            public_url: ports.public_url.clone(),
        })
    }

    /// Every enrollment token, newest first (never their plaintext).
    ///
    /// # Errors
    ///
    /// `Unavailable` without enrollment; persistence failures.
    pub async fn enroll_tokens(&self) -> Result<Vec<EnrollToken>, AppError> {
        Ok(self.enrollment_ports()?.tokens.list().await?)
    }

    /// Withdraws an unused token.
    ///
    /// # Errors
    ///
    /// `Unavailable` without enrollment, `NotFound` if no unused token has
    /// this id; persistence failures.
    pub async fn delete_enroll_token(&self, id: EnrollTokenId) -> Result<(), AppError> {
        if self.enrollment_ports()?.tokens.delete_unused(id).await? {
            info!(token = %id, "enrollment token withdrawn");
            Ok(())
        } else {
            Err(AppError::NotFound(format!(
                "unused enrollment token `{id}`"
            )))
        }
    }

    /// Deletes the unused tokens that expired; redeemed ones are kept (they
    /// record who enrolled each node). Returns how many were deleted; `0`
    /// without enrollment.
    ///
    /// # Errors
    ///
    /// Persistence failures.
    pub async fn purge_enroll_tokens(&self) -> Result<u64, AppError> {
        match &self.enrollment {
            Some(ports) => Ok(ports.tokens.delete_expired(self.clock.now()).await?),
            None => Ok(0),
        }
    }

    /// The internal CA's SHA-256 fingerprint (what agents pin).
    ///
    /// # Errors
    ///
    /// `Unavailable` without enrollment.
    pub fn ca_fingerprint(&self) -> Result<String, AppError> {
        Ok(self.enrollment_ports()?.issuer.ca_fingerprint())
    }

    /// Enrolls a node (see the [module docs](self)).
    async fn enroll_node(&self, request: EnrollmentRequest) -> Result<Enrolled, EnrollmentError> {
        let ports = self
            .enrollment
            .as_ref()
            .ok_or_else(|| EnrollmentError::Unavailable("enrollment is not enabled".to_owned()))?;
        let now = self.clock.now();
        let key = throttle_key(request.peer);
        let wait = self
            .throttle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retry_after(&key, now);
        if let Some(wait) = wait {
            warn!(peer = ?request.peer, "enrollment throttled");
            return Err(EnrollmentError::Throttled(wait));
        }

        let hash = hash_token(&request.token);
        let found = ports
            .tokens
            .find_by_hash(&hash)
            .await
            .map_err(|e| internal(&e))?;
        let (token, node) = match found {
            Some(token) => match ports
                .policy
                .redeem(Some(&token), request.claim.clone(), now)
            {
                Ok(node) => (token, node),
                Err(err) => return Err(self.refuse(&key, Some(&token), &request, &err).await),
            },
            None => {
                return Err(self
                    .refuse(&key, None, &request, &EnrollError::Unknown)
                    .await);
            }
        };

        // A bad CSR does not consume the token.
        let certificate = ports
            .issuer
            .issue_node_certificate(
                node.id,
                &node.name,
                &request.csr_pem,
                CertificatePolicy::default().validity(now),
            )
            .map_err(issue_error)?;
        match ports
            .tokens
            .redeem(token.id, &node, &certificate.identity(), now)
            .await
        {
            Ok(()) => {}
            Err(RepositoryError::Conflict(_)) => {
                // Either a concurrent redemption won (or the token expired
                // meanwhile), or the node's name is taken.
                let again = ports
                    .tokens
                    .find_by_hash(&hash)
                    .await
                    .map_err(|e| internal(&e))?;
                if let Err(err) = ports
                    .policy
                    .redeem(again.as_ref(), request.claim.clone(), now)
                {
                    return Err(self.refuse(&key, again.as_ref(), &request, &err).await);
                }
                self.record_refusal(&request, Some(&token), "name_taken")
                    .await;
                return Err(EnrollmentError::Conflict(format!(
                    "node name `{}` is already taken",
                    node.name
                )));
            }
            Err(err) => return Err(internal(&err)),
        }

        self.attach_remote(&node);
        info!(node = %node.name, id = %node.id, fingerprint = %certificate.fingerprint, peer = ?request.peer, "node enrolled");
        self.record(AuditEvent {
            actor: agent_actor(Some(&node.name), Some(node.id.to_string())),
            action: "node.enroll".to_owned(),
            target: "grpc:Enroll".to_owned(),
            ip: request.peer.map(|ip| ip.to_string()),
            status: None,
            details: json!({
                "node_id": node.id.to_string(),
                "name": node.name.as_str(),
                "tags": node.tags.iter().map(NodeTag::as_str).collect::<Vec<_>>(),
                "token_id": token.id.to_string(),
                "fingerprint": certificate.fingerprint,
                "agent_version": request.agent_version,
            }),
        })
        .await;
        Ok(Enrolled {
            node,
            certificate,
            ca_certificate_pem: ports.issuer.ca_certificate_pem(),
        })
    }

    /// Answers a refused redemption: unknown, expired and used tokens get one
    /// generic error and count as a failed attempt of the client's address;
    /// a claim the token does not allow is explained (the caller holds a
    /// valid token). Both are audited with their exact reason.
    async fn refuse(
        &self,
        key: &str,
        token: Option<&EnrollToken>,
        request: &EnrollmentRequest,
        err: &EnrollError,
    ) -> EnrollmentError {
        let answer = match err {
            EnrollError::Unknown | EnrollError::Expired | EnrollError::Used => {
                self.throttle
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .record_failure(key, self.clock.now());
                EnrollmentError::Refused
            }
            EnrollError::NameRequired
            | EnrollError::NameMismatch { .. }
            | EnrollError::TagsMismatch => EnrollmentError::Invalid(err.to_string()),
        };
        self.record_refusal(request, token, reason(err)).await;
        answer
    }

    async fn record_refusal(
        &self,
        request: &EnrollmentRequest,
        token: Option<&EnrollToken>,
        reason: &str,
    ) {
        warn!(peer = ?request.peer, reason, "enrollment refused");
        self.record(AuditEvent {
            actor: agent_actor(request.claim.node_name.as_ref(), None),
            action: "node.enroll_refused".to_owned(),
            target: "grpc:Enroll".to_owned(),
            ip: request.peer.map(|ip| ip.to_string()),
            status: None,
            details: json!({
                "reason": reason,
                "token_id": token.map(|token| token.id.to_string()),
            }),
        })
        .await;
    }

    /// Issues a new certificate for `node` from its fresh CSR and records it
    /// as current, keeping the current one as the previous certificate.
    async fn renew_node_certificate(
        &self,
        node: &NodeRecord,
        csr_pem: &str,
        peer: Option<IpAddr>,
    ) -> Result<IssuedCertificate, EnrollmentError> {
        let ports = self
            .enrollment
            .as_ref()
            .ok_or_else(|| EnrollmentError::Unavailable("enrollment is not enabled".to_owned()))?;
        let now = self.clock.now();
        let id = node.node.id;
        let certificate = ports
            .issuer
            .issue_node_certificate(
                id,
                &node.node.name,
                csr_pem,
                CertificatePolicy::default().validity(now),
            )
            .map_err(issue_error)?;
        self.repos
            .nodes
            .renew_certificate(id, &certificate.identity())
            .await
            .map_err(|err| match err {
                // Revoked since the request was authenticated.
                RepositoryError::Conflict(message) => EnrollmentError::Conflict(message),
                other => internal(&other),
            })?;
        info!(node = %node.node.name, %id, fingerprint = %certificate.fingerprint, "node certificate renewed");
        self.record(AuditEvent {
            actor: agent_actor(Some(&node.node.name), Some(id.to_string())),
            action: "node.renew_certificate".to_owned(),
            target: "grpc:RenewCertificate".to_owned(),
            ip: peer.map(|ip| ip.to_string()),
            status: None,
            details: json!({
                "node_id": id.to_string(),
                "fingerprint": certificate.fingerprint,
                "previous_fingerprint": node.certificate.as_ref().map(|c| c.fingerprint.clone()),
            }),
        })
        .await;
        Ok(certificate)
    }
}

/// [`Enrollment`] over a weakly held [`ControlPlane`].
struct EnrollmentService(Weak<ControlPlane>);

impl EnrollmentService {
    fn app(&self) -> Result<Arc<ControlPlane>, EnrollmentError> {
        self.0.upgrade().ok_or_else(|| {
            EnrollmentError::Unavailable("the control plane is shutting down".to_owned())
        })
    }
}

#[async_trait]
impl Enrollment for EnrollmentService {
    async fn enroll(&self, request: EnrollmentRequest) -> Result<Enrolled, EnrollmentError> {
        let result = self.app()?.enroll_node(request).await;
        if let Err(EnrollmentError::Internal(details)) = &result {
            warn!(error = %details, "enrollment failed");
        }
        result
    }

    async fn renew(
        &self,
        node: &NodeRecord,
        csr_pem: &str,
        peer: Option<IpAddr>,
    ) -> Result<IssuedCertificate, EnrollmentError> {
        let result = self
            .app()?
            .renew_node_certificate(node, csr_pem, peer)
            .await;
        if let Err(err) = &result {
            let details = match err {
                EnrollmentError::Internal(details) => details.clone(),
                other => other.to_string(),
            };
            warn!(node = %node.node.name, error = %details, "certificate renewal failed");
        }
        result
    }
}
