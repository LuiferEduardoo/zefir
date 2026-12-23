//! The GitHub API and the image builder (plan 0009), implemented in
//! `zefir_adapters::github` and `zefir_adapters::docker::DockerBuilder`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use async_trait::async_trait;
use thiserror::Error;

use crate::{CommitInfo, CommitSha, ImageRef, RepoPath, RepositoryName, SecretValue};

use super::Labels;

/// A failed GitHub API call. Never carries a token or a key.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GithubError {
    /// GitHub refused the credentials (`401`), or the installation is gone
    /// or suspended (`403`/`404` on the token).
    #[error("GitHub refused the request: {0}")]
    Unauthorized(String),
    /// The resource does not exist or the installation cannot see it (`404`).
    #[error("not found on GitHub: {0}")]
    NotFound(String),
    /// The request is invalid (`422`), for example an expired manifest code.
    #[error("GitHub rejected the request: {0}")]
    Rejected(String),
    /// The download is larger than allowed.
    #[error("the source archive is larger than {0} bytes")]
    TooLarge(u64),
    /// GitHub could not be reached, answered `5xx`, or answered something
    /// unexpected.
    #[error("GitHub is unavailable: {0}")]
    Unavailable(String),
    /// The App's private key cannot be used.
    #[error("invalid GitHub App key: {0}")]
    InvalidKey(String),
}

/// What GitHub returns when a manifest code is converted into an app
/// (`POST /app-manifests/{code}/conversions`).
#[derive(Clone, PartialEq, Eq)]
pub struct AppCredentials {
    /// GitHub's numeric app id.
    pub app_id: u64,
    /// URL slug.
    pub slug: String,
    /// Display name.
    pub name: String,
    /// The owning account's login.
    pub owner: String,
    /// The app's page.
    pub html_url: String,
    /// OAuth client id.
    pub client_id: String,
    /// OAuth client secret.
    pub client_secret: SecretValue,
    /// Webhook signing secret.
    pub webhook_secret: SecretValue,
    /// The RSA private key, PEM.
    pub private_key: SecretValue,
}

impl fmt::Debug for AppCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppCredentials")
            .field("app_id", &self.app_id)
            .field("slug", &self.slug)
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

/// What an app call needs: GitHub's app id and its opened private key.
#[derive(Clone)]
pub struct AppAuth {
    /// GitHub's numeric app id (the JWT issuer).
    pub app_id: u64,
    /// The private key, PEM.
    pub private_key: SecretValue,
}

impl fmt::Debug for AppAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppAuth")
            .field("app_id", &self.app_id)
            .finish_non_exhaustive()
    }
}

/// An installation as GitHub reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallationInfo {
    /// Installation id.
    pub id: u64,
    /// GitHub's id of the app it belongs to.
    pub app_id: u64,
    /// Account login.
    pub account: String,
    /// `User` or `Organization`.
    pub account_type: String,
    /// `all` or `selected`.
    pub repository_selection: String,
    /// Suspended by the account.
    pub suspended: bool,
}

/// A repository an installation can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryInfo {
    /// GitHub's repository id.
    pub id: u64,
    /// `owner/name`.
    pub full_name: RepositoryName,
    /// Default branch.
    pub default_branch: String,
    /// Private repository.
    pub private: bool,
}

/// The GitHub REST API, as an App.
#[async_trait]
pub trait GithubApi: Send + Sync {
    /// Converts a manifest flow `code` into the new app's credentials.
    async fn convert_manifest(&self, code: &str) -> Result<AppCredentials, GithubError>;
    /// One installation of the app (fails unless it belongs to the app).
    async fn installation(
        &self,
        app: &AppAuth,
        installation: u64,
    ) -> Result<InstallationInfo, GithubError>;
    /// Every installation of the app.
    async fn installations(&self, app: &AppAuth) -> Result<Vec<InstallationInfo>, GithubError>;
    /// The repositories an installation can read (at most 1000).
    async fn repositories(
        &self,
        app: &AppAuth,
        installation: u64,
    ) -> Result<Vec<RepositoryInfo>, GithubError>;
    /// The branches of a repository (at most 1000).
    async fn branches(
        &self,
        app: &AppAuth,
        installation: u64,
        repository: &RepositoryName,
    ) -> Result<Vec<String>, GithubError>;
    /// The commit a branch or SHA points to.
    async fn commit(
        &self,
        app: &AppAuth,
        installation: u64,
        repository: &RepositoryName,
        reference: &str,
    ) -> Result<CommitInfo, GithubError>;
    /// Downloads the source archive (`.tar.gz`) of a commit to `dest`,
    /// refusing more than `max_bytes`; returns its size.
    async fn download_tarball(
        &self,
        app: &AppAuth,
        installation: u64,
        repository: &RepositoryName,
        sha: &CommitSha,
        dest: PathBuf,
        max_bytes: u64,
    ) -> Result<u64, GithubError>;
}

/// A failed image build.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BuildError {
    /// The source archive or build context is unusable (bad paths, missing
    /// Dockerfile, too large).
    #[error("invalid source: {0}")]
    InvalidSource(String),
    /// The build ran and failed (a Dockerfile step failed).
    #[error("{0}")]
    Failed(String),
    /// The builder (Docker) could not be reached or misbehaved.
    #[error("builder unavailable: {0}")]
    Unavailable(String),
}

/// Everything an image build needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildSpec {
    /// The commit's source archive as GitHub serves it (`.tar.gz` with one
    /// top-level folder).
    pub source_archive: PathBuf,
    /// A private scratch directory for the build (context, secret files),
    /// removed by the caller afterwards.
    pub work_dir: PathBuf,
    /// The build context, relative to the repository root.
    pub context: RepoPath,
    /// The Dockerfile, relative to the build context.
    pub dockerfile: String,
    /// The image tag to produce.
    pub tag: ImageRef,
    /// Labels stamped on the image.
    pub labels: Labels,
    /// Build arguments.
    pub build_args: BTreeMap<String, String>,
    /// Largest build context accepted, in bytes.
    pub max_context_bytes: u64,
}

/// Secrets served to a build (`RUN --mount=type=secret,id=<key>`), by id.
pub type BuildSecrets = BTreeMap<String, SecretValue>;

/// Receives the build's output, one line at a time.
pub trait BuildLogSink: Send + Sync {
    /// One line of output (no trailing newline).
    fn line(&self, line: &str);
}

/// Builds images on the local Docker daemon.
#[async_trait]
pub trait ImageBuilder: Send + Sync {
    /// Builds `spec`, streaming output to `log`; returns the image id
    /// (`sha256:…`). Dropping the future cancels the build.
    async fn build(
        &self,
        spec: &BuildSpec,
        secrets: &BuildSecrets,
        log: &dyn BuildLogSink,
    ) -> Result<ImageRef, BuildError>;

    /// Prunes the build cache down to `max_bytes`; returns the bytes freed.
    async fn prune_cache(&self, max_bytes: u64) -> Result<u64, BuildError>;

    /// Removes a built image reference (never forced): `false` when it does
    /// not exist or a container still uses it.
    async fn remove_image(&self, image: &ImageRef) -> Result<bool, BuildError>;
}
