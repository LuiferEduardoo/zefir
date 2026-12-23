//! The GitHub REST API as a GitHub App ([`GithubApi`], plan 0009): the
//! manifest conversion, installations, repositories, branches, commits and
//! source archives.
//!
//! App calls authenticate with a short-lived RS256 JWT ([`AppKey`]); calls on
//! behalf of an installation with an installation access token, requested
//! with that JWT and cached in memory until five minutes before it expires.
//! Neither is ever written anywhere or logged, and both only travel in the
//! `Authorization` header (reqwest drops it when a redirect leaves the API's
//! host, as the archive download's redirect to `codeload.github.com` does).

mod jwt;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::io::AsyncWriteExt as _;
use zefir_domain::ports::{
    AppAuth, AppCredentials, Clock, GithubApi, GithubError, InstallationInfo, RepositoryInfo,
};
use zefir_domain::{CommitInfo, CommitSha, RepositoryName, SecretValue, Timestamp};
use zeroize::Zeroizing;

pub use jwt::AppKey;

/// GitHub.com's REST API.
pub const GITHUB_API: &str = "https://api.github.com";

/// The largest JSON answer read.
const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;

/// Items per page of a listing, and pages read at most (1000 items).
const PER_PAGE: usize = 100;
const MAX_PAGES: usize = 10;

/// How long an installation token is reused: GitHub issues them for one
/// hour; they are renewed five minutes before.
const TOKEN_REUSE: Duration = Duration::from_mins(55);

/// A cached installation token.
struct CachedToken {
    token: Zeroizing<String>,
    until: Timestamp,
}

/// [`GithubApi`] over reqwest.
pub struct GithubClient {
    http: reqwest::Client,
    api: String,
    clock: Arc<dyn Clock>,
    /// Installation tokens by (app id, installation id).
    tokens: Mutex<HashMap<(u64, u64), CachedToken>>,
}

impl std::fmt::Debug for GithubClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubClient")
            .field("api", &self.api)
            .finish_non_exhaustive()
    }
}

/// `true` for a plain-HTTP loopback URL (tests and local mocks).
fn is_loopback_http(url: &str) -> bool {
    url.strip_prefix("http://").is_some_and(|rest| {
        rest.starts_with("127.0.0.1") || rest.starts_with("localhost") || rest.starts_with("[::1]")
    })
}

fn unavailable(err: &reqwest::Error) -> GithubError {
    GithubError::Unavailable(err.to_string())
}

/// A path segment: everything but unreserved characters (and `/` when
/// `keep_slash`) is percent-encoded.
fn encode(segment: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~')
            || (keep_slash && byte == b'/')
        {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[derive(Deserialize)]
struct ConversionJson {
    id: u64,
    slug: String,
    name: String,
    #[serde(default)]
    html_url: String,
    client_id: String,
    client_secret: String,
    webhook_secret: Option<String>,
    pem: String,
    owner: Option<AccountJson>,
}

#[derive(Deserialize)]
struct AccountJson {
    login: String,
    #[serde(rename = "type", default)]
    kind: String,
}

#[derive(Deserialize)]
struct InstallationJson {
    id: u64,
    app_id: u64,
    account: Option<AccountJson>,
    #[serde(default)]
    repository_selection: String,
    #[serde(default)]
    suspended_at: Option<String>,
}

impl From<InstallationJson> for InstallationInfo {
    fn from(json: InstallationJson) -> Self {
        let (account, account_type) = json
            .account
            .map_or_else(Default::default, |a| (a.login, a.kind));
        Self {
            id: json.id,
            app_id: json.app_id,
            account,
            account_type,
            repository_selection: json.repository_selection,
            suspended: json.suspended_at.is_some(),
        }
    }
}

#[derive(Deserialize)]
struct TokenJson {
    token: String,
}

#[derive(Deserialize)]
struct RepositoriesJson {
    repositories: Vec<RepositoryJson>,
}

#[derive(Deserialize)]
struct RepositoryJson {
    id: u64,
    full_name: String,
    #[serde(default)]
    default_branch: String,
    #[serde(default)]
    private: bool,
}

#[derive(Deserialize)]
struct BranchJson {
    name: String,
}

#[derive(Deserialize)]
struct CommitJson {
    sha: String,
    commit: CommitDetailJson,
}

#[derive(Deserialize)]
struct CommitDetailJson {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    author: Option<AuthorJson>,
}

#[derive(Deserialize)]
struct AuthorJson {
    #[serde(default)]
    name: Option<String>,
}

impl GithubClient {
    /// A client of the API at `api` (normally [`GITHUB_API`]; tests point it
    /// at a local server). Every request times out after `timeout`, except
    /// archive downloads, which get `download_timeout`.
    ///
    /// # Errors
    ///
    /// The HTTP client cannot be built.
    pub fn new(api: &str, timeout: Duration, clock: Arc<dyn Clock>) -> Result<Self, GithubError> {
        let http = reqwest::Client::builder()
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .user_agent(concat!("zefir/", env!("CARGO_PKG_VERSION")))
            .https_only(!is_loopback_http(api))
            .build()
            .map_err(|e| unavailable(&e))?;
        Ok(Self {
            http,
            api: api.trim_end_matches('/').to_owned(),
            clock,
            tokens: Mutex::new(HashMap::new()),
        })
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.api))
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    }

    fn app_jwt(&self, app: &AppAuth) -> Result<Zeroizing<String>, GithubError> {
        let key = AppKey::from_pem(app.private_key.expose())?;
        Ok(Zeroizing::new(key.jwt(app.app_id, self.clock.now())?))
    }

    /// An installation access token, from the cache or freshly issued.
    async fn token(
        &self,
        app: &AppAuth,
        installation: u64,
    ) -> Result<Zeroizing<String>, GithubError> {
        let now = self.clock.now();
        {
            let tokens = self
                .tokens
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = tokens.get(&(app.app_id, installation))
                && now < cached.until
            {
                return Ok(cached.token.clone());
            }
        }
        let jwt = self.app_jwt(app)?;
        let response = self
            .request(
                Method::POST,
                &format!("/app/installations/{installation}/access_tokens"),
            )
            .bearer_auth(jwt.as_str())
            .send()
            .await
            .map_err(|e| unavailable(&e))?;
        let json: TokenJson = read_json(response).await?;
        let token = Zeroizing::new(json.token);
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                (app.app_id, installation),
                CachedToken {
                    token: token.clone(),
                    until: now.saturating_add(TOKEN_REUSE),
                },
            );
        Ok(token)
    }

    /// Forgets a cached token (GitHub refused it).
    fn forget_token(&self, app: &AppAuth, installation: u64) {
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(app.app_id, installation));
    }

    async fn get_as_app<T: DeserializeOwned>(
        &self,
        app: &AppAuth,
        path: &str,
    ) -> Result<T, GithubError> {
        let jwt = self.app_jwt(app)?;
        let response = self
            .request(Method::GET, path)
            .bearer_auth(jwt.as_str())
            .send()
            .await
            .map_err(|e| unavailable(&e))?;
        read_json(response).await
    }

    async fn get_as_installation<T: DeserializeOwned>(
        &self,
        app: &AppAuth,
        installation: u64,
        path: &str,
    ) -> Result<T, GithubError> {
        let token = self.token(app, installation).await?;
        let response = self
            .request(Method::GET, path)
            .bearer_auth(token.as_str())
            .send()
            .await
            .map_err(|e| unavailable(&e))?;
        let result = read_json(response).await;
        if matches!(result, Err(GithubError::Unauthorized(_))) {
            self.forget_token(app, installation);
        }
        result
    }
}

/// Maps a non-success status to a [`GithubError`] with GitHub's `message`
/// (never echoing headers or tokens).
async fn status_error(response: Response) -> GithubError {
    let status = response.status();
    let rate_limited = response
        .headers()
        .get("x-ratelimit-remaining")
        .is_some_and(|v| v == "0");
    let message = response
        .text()
        .await
        .ok()
        .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok())
        .and_then(|json| json.get("message")?.as_str().map(str::to_owned))
        .map_or_else(|| status.to_string(), |m| m.chars().take(300).collect());
    match status {
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS if rate_limited => {
            GithubError::Unavailable(format!("rate limited: {message}"))
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => GithubError::Unauthorized(message),
        StatusCode::NOT_FOUND => GithubError::NotFound(message),
        StatusCode::UNPROCESSABLE_ENTITY | StatusCode::BAD_REQUEST => {
            GithubError::Rejected(message)
        }
        _ => GithubError::Unavailable(format!("{status}: {message}")),
    }
}

async fn read_json<T: DeserializeOwned>(mut response: Response) -> Result<T, GithubError> {
    if !response.status().is_success() {
        return Err(status_error(response).await);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| unavailable(&e))? {
        if body.len() + chunk.len() > MAX_ANSWER_BYTES {
            return Err(GithubError::Unavailable(
                "the answer is too large".to_owned(),
            ));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body)
        .map_err(|e| GithubError::Unavailable(format!("unexpected answer: {e}")))
}

/// Path of a repository (`/repos/<owner>/<name>`).
fn repo_path(repository: &RepositoryName) -> String {
    format!(
        "/repos/{}/{}",
        encode(repository.owner(), false),
        encode(repository.name(), false)
    )
}

#[async_trait]
impl GithubApi for GithubClient {
    async fn convert_manifest(&self, code: &str) -> Result<AppCredentials, GithubError> {
        if code.is_empty()
            || code.len() > 256
            || !code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(GithubError::Rejected("malformed manifest code".to_owned()));
        }
        let response = self
            .request(Method::POST, &format!("/app-manifests/{code}/conversions"))
            .send()
            .await
            .map_err(|e| unavailable(&e))?;
        let json: ConversionJson = read_json(response).await?;
        let webhook_secret = json
            .webhook_secret
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                GithubError::Unavailable("GitHub returned no webhook secret".to_owned())
            })?;
        Ok(AppCredentials {
            app_id: json.id,
            slug: json.slug,
            name: json.name,
            owner: json.owner.map(|o| o.login).unwrap_or_default(),
            html_url: json.html_url,
            client_id: json.client_id,
            client_secret: SecretValue::new(json.client_secret),
            webhook_secret: SecretValue::new(webhook_secret),
            private_key: SecretValue::new(json.pem),
        })
    }

    async fn installation(
        &self,
        app: &AppAuth,
        installation: u64,
    ) -> Result<InstallationInfo, GithubError> {
        let json: InstallationJson = self
            .get_as_app(app, &format!("/app/installations/{installation}"))
            .await?;
        let info = InstallationInfo::from(json);
        if info.app_id != app.app_id {
            return Err(GithubError::NotFound(format!(
                "installation {installation} belongs to another app"
            )));
        }
        Ok(info)
    }

    async fn installations(&self, app: &AppAuth) -> Result<Vec<InstallationInfo>, GithubError> {
        let mut all = Vec::new();
        for page in 1..=MAX_PAGES {
            let batch: Vec<InstallationJson> = self
                .get_as_app(
                    app,
                    &format!("/app/installations?per_page={PER_PAGE}&page={page}"),
                )
                .await?;
            let done = batch.len() < PER_PAGE;
            all.extend(batch.into_iter().map(InstallationInfo::from));
            if done {
                break;
            }
        }
        Ok(all)
    }

    async fn repositories(
        &self,
        app: &AppAuth,
        installation: u64,
    ) -> Result<Vec<RepositoryInfo>, GithubError> {
        let mut all = Vec::new();
        for page in 1..=MAX_PAGES {
            let batch: RepositoriesJson = self
                .get_as_installation(
                    app,
                    installation,
                    &format!("/installation/repositories?per_page={PER_PAGE}&page={page}"),
                )
                .await?;
            let done = batch.repositories.len() < PER_PAGE;
            for repo in batch.repositories {
                // A name GitHub accepts but Zefir does not is skipped, not fatal.
                if let Ok(full_name) = RepositoryName::new(repo.full_name) {
                    all.push(RepositoryInfo {
                        id: repo.id,
                        full_name,
                        default_branch: repo.default_branch,
                        private: repo.private,
                    });
                }
            }
            if done {
                break;
            }
        }
        all.sort_by(|a, b| a.full_name.cmp(&b.full_name));
        Ok(all)
    }

    async fn branches(
        &self,
        app: &AppAuth,
        installation: u64,
        repository: &RepositoryName,
    ) -> Result<Vec<String>, GithubError> {
        let mut all = Vec::new();
        for page in 1..=MAX_PAGES {
            let batch: Vec<BranchJson> = self
                .get_as_installation(
                    app,
                    installation,
                    &format!(
                        "{}/branches?per_page={PER_PAGE}&page={page}",
                        repo_path(repository)
                    ),
                )
                .await?;
            let done = batch.len() < PER_PAGE;
            all.extend(batch.into_iter().map(|b| b.name));
            if done {
                break;
            }
        }
        Ok(all)
    }

    async fn commit(
        &self,
        app: &AppAuth,
        installation: u64,
        repository: &RepositoryName,
        reference: &str,
    ) -> Result<CommitInfo, GithubError> {
        let json: CommitJson = self
            .get_as_installation(
                app,
                installation,
                &format!(
                    "{}/commits/{}",
                    repo_path(repository),
                    encode(reference, true)
                ),
            )
            .await?;
        let sha = CommitSha::new(&json.sha)
            .map_err(|e| GithubError::Unavailable(format!("unexpected commit: {e}")))?;
        Ok(CommitInfo::new(
            sha,
            json.commit.message.as_deref(),
            json.commit.author.and_then(|a| a.name).as_deref(),
        ))
    }

    async fn download_tarball(
        &self,
        app: &AppAuth,
        installation: u64,
        repository: &RepositoryName,
        sha: &CommitSha,
        dest: PathBuf,
        max_bytes: u64,
    ) -> Result<u64, GithubError> {
        let token = self.token(app, installation).await?;
        let mut response = self
            .request(
                Method::GET,
                &format!("{}/tarball/{}", repo_path(repository), sha.as_str()),
            )
            .bearer_auth(token.as_str())
            .send()
            .await
            .map_err(|e| unavailable(&e))?;
        if !response.status().is_success() {
            let err = status_error(response).await;
            if matches!(err, GithubError::Unauthorized(_)) {
                self.forget_token(app, installation);
            }
            return Err(err);
        }
        if response.content_length().is_some_and(|len| len > max_bytes) {
            return Err(GithubError::TooLarge(max_bytes));
        }
        let io =
            |e: std::io::Error| GithubError::Unavailable(format!("cannot write the archive: {e}"));
        let mut file = tokio::fs::File::create(&dest).await.map_err(io)?;
        let mut size: u64 = 0;
        while let Some(chunk) = response.chunk().await.map_err(|e| unavailable(&e))? {
            size = size.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            if size > max_bytes {
                return Err(GithubError::TooLarge(max_bytes));
            }
            file.write_all(&chunk).await.map_err(io)?;
        }
        file.flush().await.map_err(io)?;
        Ok(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_segments_are_encoded() {
        assert_eq!(encode("feat/x y", true), "feat/x%20y");
        assert_eq!(encode("a/b", false), "a%2Fb");
        assert_eq!(encode("v1.2_x-~", false), "v1.2_x-~");
    }

    #[test]
    fn only_loopback_http_is_allowed_in_clear() {
        assert!(is_loopback_http("http://127.0.0.1:8080"));
        assert!(is_loopback_http("http://localhost:1"));
        assert!(!is_loopback_http("http://api.github.com"));
        assert!(!is_loopback_http("https://api.github.com"));
    }
}
