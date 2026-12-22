//! Node enrollment: one-time tokens an administrator creates so a new server
//! can join the fleet, and the [`EnrollPolicy`] that decides whether a token
//! may be redeemed.
//!
//! Only the SHA-256 of a token is stored ([`EnrollToken::token_hash`]); the
//! plaintext is shown once, when the token is created. A token is valid for a
//! short time ([`EnrollPolicy::ttl`], 15 minutes by default) and for a single
//! node: it is marked used in the same transaction that records the node
//! ([`crate::ports::EnrollTokenRepository::redeem`]).

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use thiserror::Error;

use crate::{EnrollTokenId, Node, NodeId, NodeName, NodeTag, Timestamp, UserId, ValidationError};

/// A one-time enrollment token, as the Control Plane stores it.
#[derive(Clone, PartialEq, Eq)]
pub struct EnrollToken {
    /// Identifier.
    pub id: EnrollTokenId,
    /// SHA-256 of the token (tokens are 256-bit random values, so a fast hash
    /// is sufficient and lookups stay O(1)).
    pub token_hash: Vec<u8>,
    /// The name the enrolled node gets. `None` lets the agent choose it.
    pub node_name: Option<NodeName>,
    /// The tags the enrolled node gets. Empty lets the agent choose them.
    pub tags: BTreeSet<NodeTag>,
    /// The user who created it (`None` for tokens created on the server's
    /// command line).
    pub created_by: Option<UserId>,
    /// Creation time.
    pub created_at: Timestamp,
    /// The token is refused from this time on.
    pub expires_at: Timestamp,
    /// When it was redeemed, if it was.
    pub used_at: Option<Timestamp>,
    /// The node it enrolled, if it was redeemed (and the node still exists).
    pub node_id: Option<NodeId>,
}

impl EnrollToken {
    /// Returns `true` once the token was redeemed.
    #[must_use]
    pub fn is_used(&self) -> bool {
        self.used_at.is_some()
    }

    /// Returns `true` if the token is expired at `now`.
    #[must_use]
    pub fn is_expired_at(&self, now: Timestamp) -> bool {
        now >= self.expires_at
    }
}

impl fmt::Debug for EnrollToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The hash is not a secret, but it identifies the token: keep it out of
        // logs like `ApiToken` does.
        f.debug_struct("EnrollToken")
            .field("id", &self.id)
            .field("node_name", &self.node_name)
            .field("tags", &self.tags)
            .field("created_by", &self.created_by)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .field("used_at", &self.used_at)
            .field("node_id", &self.node_id)
            .finish_non_exhaustive()
    }
}

/// Why an enrollment was refused.
///
/// The first three variants all mean "this token cannot be redeemed"; callers
/// facing an unauthenticated agent should answer them with one generic message
/// and keep the distinction for the audit log.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EnrollError {
    /// No token has this hash (a wrong or mistyped token).
    #[error("unknown enrollment token")]
    Unknown,
    /// The token's lifetime is over.
    #[error("the enrollment token expired")]
    Expired,
    /// The token already enrolled a node.
    #[error("the enrollment token was already used")]
    Used,
    /// Neither the token nor the agent named the node.
    #[error("the enrollment token names no node: the agent must provide a name")]
    NameRequired,
    /// The agent asked for another name than the one the token was created for.
    #[error("the enrollment token is for node `{expected}`, not `{requested}`")]
    NameMismatch {
        /// The token's name.
        expected: NodeName,
        /// The name the agent asked for.
        requested: NodeName,
    },
    /// The agent asked for other tags than the ones the token was created with.
    #[error("the enrollment token sets the node's tags; the agent asked for different ones")]
    TagsMismatch,
}

/// What an administrator decides when creating a token: the identity of the
/// node it will enroll. Unset parts are chosen by the agent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnrollGrant {
    /// The node's name, or `None` to let the agent choose it.
    pub node_name: Option<NodeName>,
    /// The node's tags, or empty to let the agent choose them.
    pub tags: BTreeSet<NodeTag>,
}

/// What an agent asks for when it redeems a token.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnrollClaim {
    /// The name it asks for (`--name`), if any.
    pub node_name: Option<NodeName>,
    /// The tags it asks for (`--tags`), if any.
    pub tags: BTreeSet<NodeTag>,
}

/// The rules of enrollment tokens: how long they live and when one may be
/// redeemed.
///
/// - A token expires [`Self::ttl`] after it is created.
/// - A token enrolls one node only.
/// - The token's name and tags win: an agent may only choose what the token
///   leaves unset, and a claim that contradicts the token is refused (so a
///   token created for `db-1` cannot enroll `web-1`, nor attract workloads
///   placed on tags the administrator did not grant).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnrollPolicy {
    ttl: Duration,
}

impl Default for EnrollPolicy {
    fn default() -> Self {
        Self {
            ttl: Self::DEFAULT_TTL,
        }
    }
}

impl EnrollPolicy {
    /// The default token lifetime: 15 minutes.
    pub const DEFAULT_TTL: Duration = Duration::from_mins(15);
    /// The shortest lifetime a token may have.
    pub const MIN_TTL: Duration = Duration::from_mins(1);
    /// The longest lifetime a token may have.
    pub const MAX_TTL: Duration = Duration::from_hours(24);

    /// A policy whose tokens live `ttl`.
    ///
    /// # Errors
    ///
    /// A [`ValidationError`] if `ttl` is outside [`Self::MIN_TTL`] to
    /// [`Self::MAX_TTL`].
    pub fn new(ttl: Duration) -> Result<Self, ValidationError> {
        if !(Self::MIN_TTL..=Self::MAX_TTL).contains(&ttl) {
            return Err(ValidationError::new(
                "enrollment token lifetime",
                format!("{}s", ttl.as_secs()),
                "must be between 1 minute and 24 hours",
            ));
        }
        Ok(Self { ttl })
    }

    /// How long a token lives.
    #[must_use]
    pub const fn ttl(&self) -> Duration {
        self.ttl
    }

    /// A new, unused token for `grant`, valid from `now` for [`Self::ttl`].
    /// `token_hash` is the SHA-256 of the plaintext token the caller generated.
    #[must_use]
    pub fn issue(
        &self,
        token_hash: Vec<u8>,
        grant: EnrollGrant,
        created_by: Option<UserId>,
        now: Timestamp,
    ) -> EnrollToken {
        EnrollToken {
            id: EnrollTokenId::generate(),
            token_hash,
            node_name: grant.node_name,
            tags: grant.tags,
            created_by,
            created_at: now,
            expires_at: now.saturating_add(self.ttl),
            used_at: None,
            node_id: None,
        }
    }

    /// Checks that `token` (the result of looking the presented token up by
    /// its hash) may be redeemed at `now` for `claim`, and returns the new
    /// node it enrolls: a fresh id, the name and tags the token and the claim
    /// settle on, created at `now`.
    ///
    /// The check is not atomic with the redemption:
    /// [`crate::ports::EnrollTokenRepository::redeem`] enforces "unused and
    /// unexpired" again in its transaction.
    ///
    /// # Errors
    ///
    /// [`EnrollError::Unknown`] if `token` is `None`, [`EnrollError::Used`],
    /// [`EnrollError::Expired`], or a name or tags conflict between the token
    /// and the claim.
    pub fn redeem(
        &self,
        token: Option<&EnrollToken>,
        claim: EnrollClaim,
        now: Timestamp,
    ) -> Result<Node, EnrollError> {
        let token = token.ok_or(EnrollError::Unknown)?;
        if token.is_used() {
            return Err(EnrollError::Used);
        }
        if token.is_expired_at(now) {
            return Err(EnrollError::Expired);
        }
        let name = match (&token.node_name, claim.node_name) {
            (Some(expected), Some(requested)) if *expected != requested => {
                return Err(EnrollError::NameMismatch {
                    expected: expected.clone(),
                    requested,
                });
            }
            (Some(expected), _) => expected.clone(),
            (None, Some(requested)) => requested,
            (None, None) => return Err(EnrollError::NameRequired),
        };
        let tags = if token.tags.is_empty() {
            claim.tags
        } else if claim.tags.is_empty() || claim.tags == token.tags {
            token.tags.clone()
        } else {
            return Err(EnrollError::TagsMismatch);
        };
        Ok(Node {
            id: NodeId::generate(),
            name,
            tags,
            created_at: now,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{Clock as _, ManualClock};

    const START: Timestamp = Timestamp::from_millis(1_700_000_000_000);

    fn name(raw: &str) -> NodeName {
        NodeName::new(raw).unwrap()
    }

    fn tags(raw: &[&str]) -> BTreeSet<NodeTag> {
        raw.iter().map(|t| NodeTag::new(*t).unwrap()).collect()
    }

    fn grant(node_name: Option<&str>, tag_list: &[&str]) -> EnrollGrant {
        EnrollGrant {
            node_name: node_name.map(name),
            tags: tags(tag_list),
        }
    }

    fn claim(node_name: Option<&str>, tag_list: &[&str]) -> EnrollClaim {
        EnrollClaim {
            node_name: node_name.map(name),
            tags: tags(tag_list),
        }
    }

    /// A token for `edge-1` tagged `prod`, issued at `START` with the default
    /// policy.
    fn issued(clock: &ManualClock) -> (EnrollPolicy, EnrollToken) {
        let policy = EnrollPolicy::default();
        let token = policy.issue(
            vec![7; 32],
            grant(Some("edge-1"), &["prod"]),
            None,
            clock.now(),
        );
        (policy, token)
    }

    #[test]
    fn tokens_expire_after_the_ttl() {
        let clock = ManualClock::new(START);
        let (policy, token) = issued(&clock);
        assert_eq!(policy.ttl(), Duration::from_mins(15));
        assert_eq!(token.created_at, START);
        assert_eq!(token.expires_at, START.saturating_add(policy.ttl()));
        assert!(!token.is_used());

        clock.advance(Duration::from_secs(899));
        assert!(
            policy
                .redeem(Some(&token), EnrollClaim::default(), clock.now())
                .is_ok(),
            "one second before expiry"
        );

        clock.advance(Duration::from_secs(1));
        assert_eq!(
            policy.redeem(Some(&token), EnrollClaim::default(), clock.now()),
            Err(EnrollError::Expired)
        );
        clock.advance(Duration::from_secs(3_600));
        assert_eq!(
            policy.redeem(Some(&token), EnrollClaim::default(), clock.now()),
            Err(EnrollError::Expired)
        );
    }

    #[test]
    fn a_used_token_is_refused() {
        let clock = ManualClock::new(START);
        let (policy, mut token) = issued(&clock);
        clock.advance(Duration::from_secs(10));
        let node = policy
            .redeem(Some(&token), EnrollClaim::default(), clock.now())
            .unwrap();

        // The repository records the redemption.
        token.used_at = Some(clock.now());
        token.node_id = Some(node.id);
        clock.advance(Duration::from_secs(10));
        assert_eq!(
            policy.redeem(Some(&token), EnrollClaim::default(), clock.now()),
            Err(EnrollError::Used)
        );

        // Reuse is reported as such even after expiry.
        clock.advance(Duration::from_secs(3_600));
        assert_eq!(
            policy.redeem(Some(&token), EnrollClaim::default(), clock.now()),
            Err(EnrollError::Used)
        );
    }

    #[test]
    fn a_wrong_token_is_unknown() {
        let clock = ManualClock::new(START);
        let policy = EnrollPolicy::default();
        assert_eq!(
            policy.redeem(None, claim(Some("edge-1"), &[]), clock.now()),
            Err(EnrollError::Unknown)
        );
    }

    #[test]
    fn redemption_creates_the_node_the_token_names() {
        let clock = ManualClock::new(START);
        let (policy, token) = issued(&clock);
        clock.advance(Duration::from_secs(30));
        let node = policy
            .redeem(Some(&token), claim(Some("edge-1"), &["prod"]), clock.now())
            .unwrap();
        assert_eq!(node.name, name("edge-1"));
        assert_eq!(node.tags, tags(&["prod"]));
        assert_eq!(node.created_at, clock.now());

        let other = policy
            .redeem(Some(&token), EnrollClaim::default(), clock.now())
            .unwrap();
        assert_ne!(node.id, other.id, "every redemption is a new node id");
    }

    #[test]
    fn the_agent_chooses_what_the_token_leaves_unset() {
        let clock = ManualClock::new(START);
        let policy = EnrollPolicy::default();
        let open = policy.issue(vec![1; 32], EnrollGrant::default(), None, clock.now());
        let node = policy
            .redeem(Some(&open), claim(Some("db-1"), &["arm64"]), clock.now())
            .unwrap();
        assert_eq!(node.name, name("db-1"));
        assert_eq!(node.tags, tags(&["arm64"]));

        assert_eq!(
            policy.redeem(Some(&open), claim(None, &["arm64"]), clock.now()),
            Err(EnrollError::NameRequired)
        );
    }

    #[test]
    fn a_claim_never_overrides_the_token() {
        let clock = ManualClock::new(START);
        let (policy, token) = issued(&clock);
        assert_eq!(
            policy.redeem(Some(&token), claim(Some("web-1"), &[]), clock.now()),
            Err(EnrollError::NameMismatch {
                expected: name("edge-1"),
                requested: name("web-1"),
            })
        );
        assert_eq!(
            policy.redeem(Some(&token), claim(None, &["prod", "gpu"]), clock.now()),
            Err(EnrollError::TagsMismatch)
        );
    }

    #[test]
    fn the_ttl_is_bounded() {
        assert!(EnrollPolicy::new(Duration::from_secs(59)).is_err());
        assert!(EnrollPolicy::new(Duration::from_secs(24 * 3_600 + 1)).is_err());
        assert_eq!(
            EnrollPolicy::new(Duration::from_secs(60)).unwrap().ttl(),
            EnrollPolicy::MIN_TTL
        );
        assert_eq!(
            EnrollPolicy::new(EnrollPolicy::MAX_TTL).unwrap().ttl(),
            EnrollPolicy::MAX_TTL
        );
    }

    #[test]
    fn debug_hides_the_token_hash() {
        let clock = ManualClock::new(START);
        let (_, token) = issued(&clock);
        let debug = format!("{token:?}");
        assert!(!debug.contains("token_hash"));
        assert!(debug.contains("edge-1"));
    }
}
