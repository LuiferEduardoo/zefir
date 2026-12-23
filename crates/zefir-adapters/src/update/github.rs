//! The latest release, from the GitHub Releases API.

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use zefir_domain::ports::{FeedError, ReleaseFeed};
use zefir_domain::update::{ReleaseInfo, Version};

/// Zefir's repository in the GitHub REST API.
pub const GITHUB_REPOSITORY_API: &str = "https://api.github.com/repos/LuiferEduardoo/zefir";

/// The largest API answer read (release notes are truncated anyway).
const MAX_ANSWER_BYTES: usize = 2 * 1024 * 1024;

/// The asset without which a release cannot be applied.
const CHECKSUMS_ASSET: &str = "SHA256SUMS";

#[derive(Debug, Deserialize)]
struct ReleaseJson {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<AssetJson>,
}

#[derive(Debug, Deserialize)]
struct AssetJson {
    name: String,
}

/// [`ReleaseFeed`] over `GET <repository API>/releases/latest`, which answers
/// the latest published release that is neither a draft nor a prerelease.
/// Unauthenticated (60 requests per hour per address; the Control Plane asks
/// every few hours).
#[derive(Debug, Clone)]
pub struct GithubReleases {
    client: reqwest::Client,
    api: String,
}

impl GithubReleases {
    /// A feed of the repository at `api` (normally [`GITHUB_REPOSITORY_API`];
    /// tests point it at a local server).
    ///
    /// # Errors
    ///
    /// The HTTP client cannot be built.
    pub fn new(api: &str, timeout: Duration) -> Result<Self, FeedError> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent(concat!("zefir/", env!("CARGO_PKG_VERSION")))
            .https_only(!super::download::is_loopback_http(api))
            .build()
            .map_err(|e| FeedError::Unavailable(e.to_string()))?;
        Ok(Self {
            client,
            api: api.trim_end_matches('/').to_owned(),
        })
    }

    async fn fetch(&self) -> Result<Vec<u8>, FeedError> {
        let unavailable = |e: reqwest::Error| FeedError::Unavailable(e.without_url().to_string());
        let mut response = self
            .client
            .get(format!("{}/releases/latest", self.api))
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(unavailable)?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(FeedError::NoRelease);
        }
        if !status.is_success() {
            return Err(FeedError::Unavailable(format!("GitHub answered {status}")));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(unavailable)? {
            if body.len() + chunk.len() > MAX_ANSWER_BYTES {
                return Err(FeedError::Invalid("the answer is too large".to_owned()));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

/// Maps the API's release object to a [`ReleaseInfo`].
fn release_info(json: ReleaseJson) -> Result<ReleaseInfo, FeedError> {
    if json.draft || json.prerelease {
        return Err(FeedError::Invalid(format!(
            "{} is a draft or a prerelease",
            json.tag_name
        )));
    }
    let version = Version::parse(&json.tag_name).map_err(|e| FeedError::Invalid(e.to_string()))?;
    Ok(ReleaseInfo {
        name: json
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| json.tag_name.clone()),
        notes: ReleaseInfo::truncate_notes(json.body.as_deref().unwrap_or("")),
        url: json.html_url,
        published_at: json.published_at.unwrap_or_default(),
        installable: json.assets.iter().any(|a| a.name == CHECKSUMS_ASSET),
        version,
    })
}

#[async_trait]
impl ReleaseFeed for GithubReleases {
    async fn latest(&self) -> Result<ReleaseInfo, FeedError> {
        let body = self.fetch().await?;
        let json: ReleaseJson =
            serde_json::from_slice(&body).map_err(|e| FeedError::Invalid(e.to_string()))?;
        release_info(json)
    }
}
