//! Strongly typed identifiers.
//!
//! Every aggregate has its own identifier type so that a [`ServiceId`] can never be
//! passed where a [`ProjectId`] is expected. Identifiers are UUIDs; new ones are
//! time-ordered (`UUIDv7`) so they sort by creation time in SQLite indexes.

use std::fmt;
use std::str::FromStr;

use uuid::Uuid;

use crate::ValidationError;

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident, $kind:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(Uuid);

        impl $name {
            /// Generates a new, time-ordered (`UUIDv7`) identifier.
            #[must_use]
            pub fn generate() -> Self {
                Self(Uuid::now_v7())
            }

            /// Wraps an existing UUID.
            #[must_use]
            pub const fn from_uuid(uuid: Uuid) -> Self {
                Self(uuid)
            }

            /// Returns the underlying UUID.
            #[must_use]
            pub const fn as_uuid(&self) -> Uuid {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }

        impl FromStr for $name {
            type Err = ValidationError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(s)
                    .map(Self)
                    .map_err(|e| ValidationError::new($kind, s, e.to_string()))
            }
        }
    };
}

define_id!(
    /// Identifies a [`crate::Node`] (a server running an agent).
    NodeId,
    "node id"
);
define_id!(
    /// Identifies a [`crate::Project`].
    ProjectId,
    "project id"
);
define_id!(
    /// Identifies a [`crate::Service`].
    ServiceId,
    "service id"
);
define_id!(
    /// Identifies a [`crate::ServiceDomain`].
    DomainId,
    "domain id"
);
define_id!(
    /// Identifies a [`crate::Release`].
    ReleaseId,
    "release id"
);
define_id!(
    /// Identifies a [`crate::Deployment`].
    DeploymentId,
    "deployment id"
);
define_id!(
    /// Identifies a rollout: one deploy (or rollback) of a release to every
    /// node a service is placed on, one [`crate::Deployment`] per node
    /// ([`crate::Deployment::rollout_id`]).
    RolloutId,
    "rollout id"
);
define_id!(
    /// Identifies a [`crate::Secret`].
    SecretId,
    "secret id"
);
define_id!(
    /// Identifies a [`crate::RegistryCredential`].
    RegistryCredentialId,
    "registry credential id"
);
define_id!(
    /// Identifies an [`crate::ApiToken`].
    ApiTokenId,
    "api token id"
);
define_id!(
    /// Identifies an [`crate::AlertRecord`] (one entry of the alert history).
    AlertId,
    "alert id"
);
define_id!(
    /// Identifies an [`crate::AlertChannel`] (a notification destination).
    AlertChannelId,
    "alert channel id"
);

define_id!(
    /// Identifies a command sent by the Control Plane to an agent, so a replayed
    /// command is applied at most once (see [`crate::AppliedCommand`]).
    CommandId,
    "command id"
);

define_id!(
    /// Identifies an [`crate::EnrollToken`] (public; never the token itself).
    EnrollTokenId,
    "enroll token id"
);

define_id!(
    /// Identifies a [`crate::Build`] (an image built from a Git commit).
    BuildId,
    "build id"
);
define_id!(
    /// Identifies a [`crate::GithubApp`] in Zefir (GitHub's own numeric app
    /// id is [`crate::GithubApp::app_id`]).
    GithubAppId,
    "GitHub app id"
);

define_id!(
    /// Identifies a [`crate::backup::BackupPolicy`].
    BackupPolicyId,
    "backup policy id"
);
define_id!(
    /// Identifies a [`crate::backup::BackupDestination`].
    BackupDestinationId,
    "backup destination id"
);
define_id!(
    /// Identifies a [`crate::backup::BackupRecord`] and its job on the node.
    BackupId,
    "backup id"
);

define_id!(
    /// Identifies a [`crate::User`].
    UserId,
    "user id"
);
define_id!(
    /// Identifies a [`crate::Session`] (public; never the cookie value).
    SessionId,
    "session id"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_through_strings() {
        let id = ServiceId::generate();
        let parsed: ServiceId = id.to_string().parse().unwrap();
        assert_eq!(id, parsed);
    }

    #[test]
    fn invalid_id_is_rejected() {
        let err = "not-a-uuid".parse::<ProjectId>().unwrap_err();
        assert_eq!(err.kind, "project id");
    }

    #[test]
    fn generated_ids_are_time_ordered() {
        let a = ReleaseId::generate();
        let b = ReleaseId::generate();
        assert!(a < b);
    }
}
