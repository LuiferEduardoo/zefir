//! The audit log: who changed what, from where, with which outcome. Entries never
//! contain request bodies or secret values.

use serde_json::Value;
use tracing::error;
use zefir_domain::{Actor, ActorKind, AuditEntry};

use super::{AppError, ControlPlane, Principal};

/// The longest attempted username kept for an anonymous actor.
const MAX_ANONYMOUS_NAME: usize = 64;

/// Something to record in the audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEvent {
    /// Who did it.
    pub actor: Actor,
    /// `<resource>.<verb>`, for example `service.deploy`.
    pub action: String,
    /// What it was done to (usually the request path).
    pub target: String,
    /// Client address, if known.
    pub ip: Option<String>,
    /// HTTP status of the request, if any.
    pub status: Option<u16>,
    /// Extra non-secret details (a JSON object).
    pub details: Value,
}

impl Principal {
    /// The principal as an audit actor.
    #[must_use]
    pub fn actor(&self) -> Actor {
        match self {
            Self::Token(token) => Actor {
                kind: ActorKind::Token,
                id: Some(token.id.to_string()),
                name: Some(token.name.clone()),
            },
            Self::Session { user, .. } => Actor {
                kind: ActorKind::User,
                id: Some(user.id.to_string()),
                name: Some(user.username.to_string()),
            },
        }
    }
}

/// An unauthenticated actor, named after the username it claimed (truncated).
#[must_use]
pub fn anonymous(claimed: Option<&str>) -> Actor {
    Actor {
        kind: ActorKind::Anonymous,
        id: None,
        name: claimed
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| name.chars().take(MAX_ANONYMOUS_NAME).collect()),
    }
}

impl ControlPlane {
    /// Appends an entry to the audit log. A storage failure is logged, never
    /// returned: auditing must not undo or fail the audited action.
    pub async fn record(&self, event: AuditEvent) {
        let details = if event.details.is_object() {
            event.details.to_string()
        } else {
            "{}".to_owned()
        };
        let entry = AuditEntry {
            id: 0,
            at: self.clock.now(),
            actor: event.actor,
            action: event.action,
            target: event.target,
            ip: event.ip,
            status: event.status,
            details,
        };
        if let Err(err) = self.repos.audit.record(&entry).await {
            error!(error = %err, action = %entry.action, "cannot record an audit entry");
        }
    }

    /// The last `limit` audit entries with an id below `before` (all when
    /// `None`), newest first.
    ///
    /// # Errors
    ///
    /// `Internal` storage failure.
    pub async fn audit_log(
        &self,
        limit: usize,
        before: Option<i64>,
    ) -> Result<Vec<AuditEntry>, AppError> {
        Ok(self.repos.audit.list(limit, before).await?)
    }
}
