//! Ports of the self-update: where releases are learned about and where the
//! Control Plane keeps its update settings and state.

use async_trait::async_trait;
use thiserror::Error;

use super::RepositoryError;
use crate::update::{ReleaseInfo, UpdateSettings, UpdateState};

/// The release feed could not answer.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FeedError {
    /// No published release exists yet.
    #[error("no release is published")]
    NoRelease,
    /// The feed could not be reached or answered with an error (network,
    /// rate limit, `5xx`).
    #[error("the release feed is unavailable: {0}")]
    Unavailable(String),
    /// The feed answered something that is not a valid release.
    #[error("the release feed answered an invalid release: {0}")]
    Invalid(String),
}

/// Reports the latest published release (GitHub Releases in production).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ReleaseFeed: Send + Sync {
    /// The latest published, non-draft, non-prerelease release.
    async fn latest(&self) -> Result<ReleaseInfo, FeedError>;
}

/// Stores the update settings and state (one of each).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait UpdateRepository: Send + Sync {
    /// The settings (the defaults until saved).
    async fn settings(&self) -> Result<UpdateSettings, RepositoryError>;
    /// Replaces the settings.
    async fn save_settings(&self, settings: &UpdateSettings) -> Result<(), RepositoryError>;
    /// The state (empty until saved).
    async fn state(&self) -> Result<UpdateState, RepositoryError>;
    /// Replaces the state.
    async fn save_state(&self, state: &UpdateState) -> Result<(), RepositoryError>;
}
