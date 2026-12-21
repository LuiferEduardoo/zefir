//! Credentials for the Control Plane API.

use std::fmt;

use crate::{ApiTokenId, Timestamp};

/// A bearer token for the Control Plane API. Only a hash of the token is stored;
/// the plaintext is shown once, when the token is created.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiToken {
    /// Identifier.
    pub id: ApiTokenId,
    /// Human-readable name (for example `github-actions`).
    pub name: String,
    /// SHA-256 of the token (tokens are 256-bit random values, so a fast hash is
    /// sufficient).
    pub token_hash: Vec<u8>,
    /// Creation time.
    pub created_at: Timestamp,
    /// The token is rejected from this time on.
    pub expires_at: Option<Timestamp>,
    /// Last successful authentication.
    pub last_used_at: Option<Timestamp>,
}

impl ApiToken {
    /// Returns `true` if the token may be used at `now`.
    #[must_use]
    pub fn is_valid_at(&self, now: Timestamp) -> bool {
        self.expires_at.is_none_or(|expiry| now < expiry)
    }
}

impl fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiToken")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .field("last_used_at", &self.last_used_at)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_and_redacted_debug() {
        let mut token = ApiToken {
            id: ApiTokenId::generate(),
            name: "ci".into(),
            token_hash: vec![0xab; 32],
            created_at: Timestamp::EPOCH,
            expires_at: None,
            last_used_at: None,
        };
        assert!(token.is_valid_at(Timestamp::from_millis(i64::MAX)));
        token.expires_at = Some(Timestamp::from_millis(10));
        assert!(token.is_valid_at(Timestamp::from_millis(9)));
        assert!(!token.is_valid_at(Timestamp::from_millis(10)));
        assert!(!format!("{token:?}").contains("171"));
    }
}
