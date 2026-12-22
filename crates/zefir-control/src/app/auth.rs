//! API tokens, principals and their scopes, request authentication (bearer
//! tokens and session cookies) and signed deploy webhooks.

use std::collections::BTreeSet;
use std::time::Duration;

use serde::Deserialize;
use tracing::{info, warn};
use zefir_domain::{
    ApiToken, ApiTokenId, DeployTrigger, ImageRef, NodeName, NodeTag, PlacementTargets, Scope,
    SecretValue, ServiceId, Session, User, UserId, ValidationError,
};
use zeroize::Zeroizing;

use super::{AppError, ControlPlane, Rollout};
use crate::tokens::{generate_token, generate_webhook_secret, hash_token};
use crate::webhook::{self, MAX_SKEW, WebhookError};

/// Body of a deploy webhook.
#[derive(Debug, Deserialize)]
pub struct WebhookPayload {
    /// The image to deploy (`registry/repo:tag` or `registry/repo@sha256:…`).
    pub image: String,
    /// Narrows the nodes the service's placement selects (absent: all of
    /// them).
    #[serde(default)]
    pub targets: Option<WebhookTargets>,
}

/// The `targets` of a deploy webhook: they keep only some of the nodes the
/// service is placed on and never add one, so a leaked webhook secret cannot
/// push the workload onto other nodes.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookTargets {
    /// When not empty, only the nodes with one of these names.
    #[serde(default)]
    pub nodes: Vec<String>,
    /// When not empty, only the nodes that carry all of these tags.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl WebhookTargets {
    /// The validated [`PlacementTargets`].
    ///
    /// # Errors
    ///
    /// An invalid node name or tag.
    pub fn parse(&self) -> Result<PlacementTargets, ValidationError> {
        Ok(PlacementTargets {
            nodes: self
                .nodes
                .iter()
                .map(|name| NodeName::new(name.as_str()))
                .collect::<Result<_, _>>()?,
            tags: self
                .tags
                .iter()
                .map(|tag| NodeTag::new(tag.as_str()))
                .collect::<Result<_, _>>()?,
        })
    }
}

/// What a new API token is created with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewToken {
    /// A name to recognize the token by (1-64 characters).
    pub name: String,
    /// What the token may do (at least one scope).
    pub scopes: BTreeSet<Scope>,
    /// Lifetime; `None` never expires.
    pub ttl: Option<Duration>,
    /// The user creating it (`None` on the server's command line).
    pub user_id: Option<UserId>,
}

impl NewToken {
    /// A token named `name` with the `admin` scope, no expiry and no owner.
    #[must_use]
    pub fn admin(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            scopes: BTreeSet::from([Scope::Admin]),
            ttl: None,
            user_id: None,
        }
    }
}

/// Who an authenticated request acts as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// An API token, limited to its scopes.
    Token(ApiToken),
    /// A dashboard user's session. Every user is an administrator.
    Session {
        /// The signed-in user.
        user: User,
        /// The session (its CSRF token guards unsafe requests).
        session: Session,
    },
}

impl Principal {
    /// The scopes this principal holds.
    #[must_use]
    pub fn scopes(&self) -> BTreeSet<Scope> {
        match self {
            Self::Token(token) => token.scopes.clone(),
            Self::Session { .. } => BTreeSet::from([Scope::Admin]),
        }
    }

    /// `true` if the principal may do what `required` allows.
    #[must_use]
    pub fn allows(&self, required: Scope) -> bool {
        match self {
            Self::Token(token) => token.allows(required),
            Self::Session { .. } => true,
        }
    }

    /// The session, for endpoints that only make sense for a signed-in user.
    ///
    /// # Errors
    ///
    /// `Forbidden` for API tokens.
    pub fn session(&self) -> Result<(&User, &Session), AppError> {
        match self {
            Self::Session { user, session } => Ok((user, session)),
            Self::Token(_) => Err(AppError::Forbidden(
                "this endpoint requires a dashboard session".to_owned(),
            )),
        }
    }

    /// Checks that the principal holds `required`.
    ///
    /// # Errors
    ///
    /// `Forbidden` (`insufficient scope: <scope> required`) otherwise.
    pub fn require(&self, required: Scope) -> Result<(), AppError> {
        if self.allows(required) {
            Ok(())
        } else {
            Err(AppError::Forbidden(format!(
                "insufficient scope: {required} required"
            )))
        }
    }
}

/// The credentials presented by a request.
#[derive(Debug, Clone, Copy, Default)]
pub struct Credentials<'a> {
    /// The `Authorization` header value (`Bearer <token>`). When present, the
    /// session cookie is ignored.
    pub authorization: Option<&'a str>,
    /// The session cookie value.
    pub session: Option<&'a str>,
}

fn webhook_aad(service: ServiceId) -> Vec<u8> {
    format!("zefir:webhook:v1:service/{service}").into_bytes()
}

impl ControlPlane {
    /// Creates an API token and returns it with its plaintext, which is never
    /// stored and cannot be shown again.
    ///
    /// # Errors
    ///
    /// `Invalid` empty name or no scope, `Internal` RNG failure.
    pub async fn create_token(
        &self,
        input: NewToken,
    ) -> Result<(ApiToken, Zeroizing<String>), AppError> {
        let name = input.name.trim();
        if name.is_empty() || name.len() > 64 {
            return Err(zefir_domain::ValidationError::new(
                "token name",
                name,
                "must be 1-64 characters",
            )
            .into());
        }
        if input.scopes.is_empty() {
            return Err(zefir_domain::ValidationError::new(
                "scopes",
                "",
                "at least one of read, deploy or admin is required",
            )
            .into());
        }
        let plaintext = generate_token().map_err(|e| AppError::Internal(e.to_string()))?;
        let now = self.clock.now();
        let token = ApiToken {
            id: ApiTokenId::generate(),
            name: name.to_owned(),
            token_hash: hash_token(&plaintext),
            scopes: input.scopes,
            user_id: input.user_id,
            created_at: now,
            expires_at: input.ttl.map(|ttl| now.saturating_add(ttl)),
            last_used_at: None,
        };
        self.repos.tokens.insert(&token).await?;
        info!(token = %token.id, name = %token.name, scopes = ?token.scopes, "api token created");
        Ok((token, plaintext))
    }

    /// Every API token, by name.
    ///
    /// # Errors
    ///
    /// `Internal` storage failure.
    pub async fn tokens(&self) -> Result<Vec<ApiToken>, AppError> {
        Ok(self.repos.tokens.list().await?)
    }

    /// Revokes an API token.
    ///
    /// # Errors
    ///
    /// `NotFound` token.
    pub async fn delete_token(&self, id: ApiTokenId) -> Result<(), AppError> {
        if !self.repos.tokens.delete(id).await? {
            return Err(AppError::NotFound(format!("token `{id}`")));
        }
        info!(token = %id, "api token revoked");
        Ok(())
    }

    /// Authenticates a request: its bearer token if it sends an `Authorization`
    /// header, its session cookie otherwise. Records the use (`last_used_at`,
    /// `last_seen_at`).
    ///
    /// # Errors
    ///
    /// `Unauthorized` for missing, unknown or expired credentials.
    pub async fn authenticate(&self, credentials: Credentials<'_>) -> Result<Principal, AppError> {
        match (credentials.authorization, credentials.session) {
            (Some(authorization), _) => self.authenticate_token(authorization).await,
            (None, Some(cookie)) => self.authenticate_session(cookie).await,
            (None, None) => Err(AppError::Unauthorized("no credentials".to_owned())),
        }
    }

    async fn authenticate_token(&self, authorization: &str) -> Result<Principal, AppError> {
        let token = authorization
            .strip_prefix("Bearer ")
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| AppError::Unauthorized("missing bearer token".to_owned()))?;
        let now = self.clock.now();
        let found = self
            .repos
            .tokens
            .find_by_hash(&hash_token(token))
            .await?
            .filter(|t| t.is_valid_at(now))
            .ok_or_else(|| AppError::Unauthorized("unknown or expired token".to_owned()))?;
        self.repos.tokens.touch(found.id, now).await?;
        Ok(Principal::Token(found))
    }

    async fn authenticate_session(&self, cookie: &str) -> Result<Principal, AppError> {
        let now = self.clock.now();
        let session = self
            .repos
            .sessions
            .find_by_hash(&hash_token(cookie.trim()))
            .await?
            .ok_or_else(|| AppError::Unauthorized("unknown session".to_owned()))?;
        if !session.is_active_at(now, self.options.auth.session_idle) {
            self.repos.sessions.delete(session.id).await?;
            return Err(AppError::Unauthorized("expired session".to_owned()));
        }
        let user = self
            .repos
            .users
            .get(session.user_id)
            .await?
            .ok_or_else(|| AppError::Unauthorized("session of a deleted user".to_owned()))?;
        self.repos.sessions.touch(session.id, now).await?;
        let session = Session {
            last_seen_at: now,
            ..session
        };
        Ok(Principal::Session { user, session })
    }

    /// Generates (or rotates) the webhook signing secret of a service and returns
    /// it. It is stored sealed and cannot be shown again.
    ///
    /// # Errors
    ///
    /// `NotFound` service.
    pub async fn rotate_webhook_secret(
        &self,
        project: &str,
        service: &str,
    ) -> Result<Zeroizing<String>, AppError> {
        let (_, service) = self.find_service(project, service).await?;
        let secret = generate_webhook_secret().map_err(|e| AppError::Internal(e.to_string()))?;
        let sealed = self.cipher.seal(
            &SecretValue::new(secret.as_bytes()),
            &webhook_aad(service.id),
        )?;
        self.repos
            .webhooks
            .set_secret(service.id, &sealed, self.clock.now())
            .await?;
        info!(service = %service.name, "webhook secret rotated");
        Ok(secret)
    }

    /// Verifies a signed deploy webhook and queues the rollout, on the nodes
    /// the service is placed on narrowed by the payload's `targets` (signed
    /// like the rest of the body).
    ///
    /// Unknown services, services without a webhook secret, bad or expired
    /// signatures and replays are all `Unauthorized`, so the endpoint reveals
    /// nothing to unauthenticated callers.
    ///
    /// # Errors
    ///
    /// `Unauthorized` as above, `Invalid` payload, `Conflict` when the targets
    /// select none of the placed nodes, and the errors of
    /// [`Self::deploy`](ControlPlane::deploy).
    pub async fn webhook_deploy(
        &self,
        project: &str,
        service: &str,
        timestamp: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
    ) -> Result<Rollout, AppError> {
        let result = self
            .verify_webhook(project, service, timestamp, signature, body)
            .await;
        let (project, service) = match result {
            Ok(found) => found,
            Err(err) => {
                warn!(project, service, error = ?err, "deploy webhook rejected");
                return Err(err);
            }
        };
        let payload: WebhookPayload = serde_json::from_slice(body).map_err(|e| {
            zefir_domain::ValidationError::new("webhook payload", "", e.to_string())
        })?;
        let image = ImageRef::new(payload.image)?;
        let targets = payload
            .targets
            .as_ref()
            .map(WebhookTargets::parse)
            .transpose()?
            .unwrap_or_default();
        info!(project = %project.name, service = %service.name, image = %image, "deploy webhook accepted");
        self.queue_image(project, service, image, DeployTrigger::Webhook, &targets)
            .await
    }

    async fn verify_webhook(
        &self,
        project: &str,
        service: &str,
        timestamp: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
    ) -> Result<(zefir_domain::Project, zefir_domain::Service), AppError> {
        let timestamp = timestamp.ok_or(WebhookError::MissingHeader(webhook::TIMESTAMP_HEADER))?;
        let signature = signature.ok_or(WebhookError::MissingHeader(webhook::SIGNATURE_HEADER))?;
        let (project, service) = self
            .find_service(project, service)
            .await
            .map_err(|_| WebhookError::UnknownService)?;
        let sealed = self
            .repos
            .webhooks
            .secret(service.id)
            .await?
            .ok_or(WebhookError::UnknownService)?;
        let secret = self.cipher.open(&sealed, &webhook_aad(service.id))?;
        let now = self.clock.now();
        webhook::verify(secret.expose(), timestamp, signature, body, now)?;

        // Forget nonces that can no longer be replayed (outside the window).
        let horizon = zefir_domain::Timestamp::from_millis(
            now.as_millis()
                .saturating_sub(i64::try_from(2 * MAX_SKEW.as_millis()).unwrap_or(i64::MAX)),
        );
        self.repos.webhooks.purge_nonces(horizon).await?;
        let nonce = signature.trim().to_ascii_lowercase();
        if !self
            .repos
            .webhooks
            .record_nonce(&nonce, service.id, now)
            .await?
        {
            return Err(WebhookError::Replayed.into());
        }
        Ok((project, service))
    }
}
