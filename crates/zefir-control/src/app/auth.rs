//! API tokens, principals and their scopes, and signed deploy webhooks.

use std::collections::BTreeSet;
use std::time::Duration;

use serde::Deserialize;
use tracing::{info, warn};
use zefir_domain::{
    ApiToken, ApiTokenId, DeployTrigger, Deployment, ImageRef, Scope, SecretValue, ServiceId,
    UserId,
};
use zeroize::Zeroizing;

use super::{AppError, ControlPlane};
use crate::tokens::{generate_token, generate_webhook_secret, hash_token};
use crate::webhook::{self, MAX_SKEW, WebhookError};

/// Body of a deploy webhook.
#[derive(Debug, Deserialize)]
pub struct WebhookPayload {
    /// The image to deploy (`registry/repo:tag` or `registry/repo@sha256:…`).
    pub image: String,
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
}

impl Principal {
    /// The scopes this principal holds.
    #[must_use]
    pub fn scopes(&self) -> BTreeSet<Scope> {
        match self {
            Self::Token(token) => token.scopes.clone(),
        }
    }

    /// `true` if the principal may do what `required` allows.
    #[must_use]
    pub fn allows(&self, required: Scope) -> bool {
        match self {
            Self::Token(token) => token.allows(required),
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

    /// Authenticates an `Authorization` header value (`Bearer <token>`).
    ///
    /// # Errors
    ///
    /// `Unauthorized` for a missing, unknown or expired token.
    pub async fn authenticate(&self, authorization: Option<&str>) -> Result<Principal, AppError> {
        let token = authorization
            .and_then(|h| h.strip_prefix("Bearer "))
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

    /// Verifies a signed deploy webhook and queues the deployment.
    ///
    /// Unknown services, services without a webhook secret, bad or expired
    /// signatures and replays are all `Unauthorized`, so the endpoint reveals
    /// nothing to unauthenticated callers.
    ///
    /// # Errors
    ///
    /// `Unauthorized` as above, `Invalid` payload, `Conflict` if a deployment is
    /// already running, `Unavailable` without an agent.
    pub async fn webhook_deploy(
        &self,
        project: &str,
        service: &str,
        timestamp: Option<&str>,
        signature: Option<&str>,
        body: &[u8],
    ) -> Result<Deployment, AppError> {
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
        info!(project = %project.name, service = %service.name, image = %image, "deploy webhook accepted");
        self.queue_image(project, service, image, DeployTrigger::Webhook)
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
