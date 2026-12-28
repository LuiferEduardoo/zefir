//! GitHub Apps (plan 0009): the manifest flow that creates one, its
//! installations, the repository and branch pickers, and the webhook that
//! turns pushes into builds.
//!
//! The browser round trips to GitHub carry a one-time `state` bound to the
//! dashboard session that started them: the callbacks are public `GET`s,
//! because the `SameSite=Strict` session cookie is not sent on GitHub's
//! redirect back.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{info, warn};
use zefir_domain::ports::{
    AppAuth, BuildRepository, GitSourceRepository, GithubApi, GithubError, GithubRepository,
    ImageBuilder, InstallationInfo, RepositoryInfo,
};
use zefir_domain::{
    AppSecretKind, BranchName, Build, BuildTrigger, CommitInfo, CommitSha, DELIVERY_TTL, GithubApp,
    GithubAppId, GithubInstallation, GithubState, RepositoryName, STATE_TTL, Scope, StatePurpose,
    github_app_name, validate_github_login,
};

use super::builds::Builds;
use super::{AppError, ControlPlane, Principal};
use crate::tokens::{generate_secret, hash_token};
use crate::webhook::verify_github;

/// GitHub's web site (the manifest and installation pages).
pub const GITHUB_WEB: &str = "https://github.com";

/// The largest webhook body accepted.
pub const MAX_HOOK_BYTES: usize = 5 * 1024 * 1024;

/// What GitHub sources and builds use.
#[derive(Clone)]
pub struct BuildPorts {
    /// Apps, installations, states and delivery ids.
    pub github: Arc<dyn GithubRepository>,
    /// The Git source of each service.
    pub sources: Arc<dyn GitSourceRepository>,
    /// Builds and their logs.
    pub builds: Arc<dyn BuildRepository>,
    /// The GitHub API.
    pub api: Arc<dyn GithubApi>,
    /// The image builder of the Control Plane's own node; `None` without the
    /// embedded agent (builds then answer `503`).
    pub builder: Option<Arc<dyn ImageBuilder>>,
    /// Settings.
    pub options: BuildOptions,
}

/// Settings of GitHub sources and builds (`[github]`, `[builds]`).
#[derive(Debug, Clone, PartialEq)]
pub struct BuildOptions {
    /// GitHub's web site (`https://github.com`).
    pub web_url: String,
    /// Where builds keep their private scratch directories.
    pub work_dir: PathBuf,
    /// The longest a build may run.
    pub timeout: Duration,
    /// The largest source archive and build context, in bytes.
    pub max_source_bytes: u64,
    /// The stored tail of each build log, in bytes.
    pub log_max_bytes: usize,
    /// The build cache is pruned down to this size after each build.
    pub cache_max_bytes: u64,
    /// Built images kept per service (older ones are removed unless a
    /// retained release or a container uses them).
    pub keep_images: usize,
    /// How often a running build's log is saved.
    pub flush_interval: Duration,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            web_url: GITHUB_WEB.to_owned(),
            work_dir: PathBuf::from("/var/lib/zefir/builds"),
            timeout: Duration::from_mins(30),
            max_source_bytes: 512 << 20,
            log_max_bytes: 1 << 20,
            cache_max_bytes: 5 << 30,
            keep_images: 5,
            flush_interval: Duration::from_secs(2),
        }
    }
}

/// The start of the manifest flow: the dashboard POSTs `manifest` (as the
/// `manifest` form field) to `post_url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestStart {
    /// GitHub's "new app" page, with the state.
    pub post_url: String,
    /// The app manifest.
    pub manifest: Value,
    /// The one-time state (also in `post_url`).
    pub state: String,
}

/// An app and its installations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppView {
    /// The app (its secrets stay sealed).
    pub app: GithubApp,
    /// Its installations.
    pub installations: Vec<GithubInstallation>,
}

/// The headers and body of a GitHub webhook delivery.
#[derive(Debug, Clone, Copy)]
pub struct GithubHook<'a> {
    /// `X-GitHub-Event`.
    pub event: Option<&'a str>,
    /// `X-GitHub-Delivery`.
    pub delivery: Option<&'a str>,
    /// `X-Hub-Signature-256`.
    pub signature: Option<&'a str>,
    /// `X-GitHub-Hook-Installation-Target-ID` (GitHub's app id).
    pub target: Option<&'a str>,
    /// The raw body.
    pub body: &'a [u8],
}

/// What a webhook delivery did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    /// `ping`.
    Pong,
    /// The delivery id was already handled.
    Duplicate,
    /// A push: the builds it queued (none when no service follows the
    /// branch).
    Builds(Vec<Build>),
    /// An installation event, recorded.
    Synced,
    /// Anything else.
    Ignored,
}

impl ControlPlane {
    /// Enables GitHub sources and builds.
    #[must_use]
    pub fn with_builds(mut self, ports: BuildPorts) -> Self {
        self.builds = Some(Builds::new(ports));
        self
    }

    /// `true` when this Control Plane can build images (GitHub sources on
    /// and an embedded agent).
    #[must_use]
    pub fn builds_enabled(&self) -> bool {
        self.builds
            .as_ref()
            .is_some_and(|b| b.ports.builder.is_some())
    }

    pub(super) fn builds(&self) -> Result<&Builds, AppError> {
        self.builds
            .as_ref()
            .ok_or_else(|| AppError::Unavailable("GitHub sources are not enabled".to_owned()))
    }

    /// The dashboard's public origin, which GitHub calls back.
    fn public_origin(&self) -> Result<&str, AppError> {
        self.options.auth.public_origin.as_deref().ok_or_else(|| {
            AppError::Conflict(
                "set auth.public_url to the dashboard's public https:// URL: GitHub must reach \
                 Zefir's callback and webhook URLs"
                    .to_owned(),
            )
        })
    }

    /// A new one-time state for `purpose`, bound to the caller's session.
    async fn new_state(
        &self,
        principal: &Principal,
        purpose: StatePurpose,
        app: Option<GithubAppId>,
        organization: Option<String>,
    ) -> Result<String, AppError> {
        let (user, session) = principal.session()?;
        let state = generate_secret().map_err(|e| AppError::Internal(e.to_string()))?;
        self.builds()?
            .ports
            .github
            .insert_state(&GithubState {
                hash: hash_token(&state),
                purpose,
                session_id: session.id,
                user_id: user.id,
                app_id: app,
                organization,
                expires_at: self.clock.now().saturating_add(STATE_TTL),
            })
            .await?;
        Ok(state.to_string())
    }

    /// Consumes a state: it must exist, be for `purpose`, be unexpired, and
    /// its session must still be active and its user an administrator.
    async fn take_state(
        &self,
        state: &str,
        purpose: StatePurpose,
    ) -> Result<GithubState, AppError> {
        let reject = |why: &str| AppError::Unauthorized(format!("GitHub callback: {why}"));
        let stored = self
            .builds()?
            .ports
            .github
            .take_state(&hash_token(state))
            .await?
            .ok_or_else(|| reject("unknown or used state"))?;
        let now = self.clock.now();
        if stored.purpose != purpose || !stored.is_valid_at(now) {
            return Err(reject("expired state or another flow's"));
        }
        let active = self
            .repos
            .sessions
            .list_by_user(stored.user_id)
            .await?
            .iter()
            .any(|s| {
                s.id == stored.session_id && s.is_active_at(now, self.options.auth.session_idle)
            });
        if !active {
            return Err(reject("the session that started it has ended"));
        }
        // The flows need an administrator, who may have been demoted since.
        let admin = self
            .repos
            .users
            .get(stored.user_id)
            .await?
            .is_some_and(|user| user.role == Scope::Admin);
        if !admin {
            return Err(reject("its user is no longer an administrator"));
        }
        Ok(stored)
    }

    /// Starts the manifest flow (admin, dashboard session): the manifest of a
    /// private app with read access to contents and metadata, subscribed to
    /// pushes, whose URLs all point at `auth.public_url`.
    ///
    /// # Errors
    ///
    /// `Conflict` without `auth.public_url`, `Forbidden` for API tokens,
    /// `Invalid` organization, `Unavailable` when GitHub sources are off.
    pub async fn github_manifest(
        &self,
        principal: &Principal,
        organization: Option<&str>,
    ) -> Result<ManifestStart, AppError> {
        let origin = self.public_origin()?.trim_end_matches('/').to_owned();
        let organization = organization.map(str::trim).filter(|o| !o.is_empty());
        if let Some(org) = organization {
            validate_github_login(org)?;
        }
        let state = self
            .new_state(
                principal,
                StatePurpose::Manifest,
                None,
                organization.map(str::to_owned),
            )
            .await?;
        let host = origin
            .split_once("://")
            .map_or(origin.as_str(), |(_, rest)| rest);
        let manifest = json!({
            "name": github_app_name(host),
            "url": origin,
            "hook_attributes": { "url": format!("{origin}/api/v1/hooks/github"), "active": true },
            "redirect_url": format!("{origin}/api/v1/github/callback"),
            "callback_urls": [format!("{origin}/api/v1/github/callback")],
            "setup_url": format!("{origin}/api/v1/github/setup"),
            "setup_on_update": true,
            "public": false,
            "default_permissions": { "contents": "read", "metadata": "read" },
            "default_events": ["push"],
        });
        let web = self.builds()?.ports.options.web_url.trim_end_matches('/');
        let post_url = match organization {
            Some(org) => format!("{web}/organizations/{org}/settings/apps/new?state={state}"),
            None => format!("{web}/settings/apps/new?state={state}"),
        };
        Ok(ManifestStart {
            post_url,
            manifest,
            state,
        })
    }

    /// Completes the manifest flow (GitHub's redirect): converts `code` into
    /// the app's credentials and stores them sealed.
    ///
    /// # Errors
    ///
    /// `Unauthorized` for a bad state, `Upstream` when GitHub refuses the
    /// code, `Conflict` when the app is already connected.
    pub async fn github_callback(&self, code: &str, state: &str) -> Result<GithubApp, AppError> {
        self.take_state(state, StatePurpose::Manifest).await?;
        let ports = &self.builds()?.ports;
        let credentials = ports.api.convert_manifest(code).await.map_err(upstream)?;
        let id = GithubAppId::generate();
        let seal = |value, kind| {
            self.cipher
                .seal(value, &GithubApp::associated_data(id, kind))
        };
        let app = GithubApp {
            id,
            app_id: credentials.app_id,
            slug: credentials.slug.clone(),
            name: credentials.name.clone(),
            owner: credentials.owner.clone(),
            html_url: credentials.html_url.clone(),
            client_id: credentials.client_id.clone(),
            private_key: seal(&credentials.private_key, AppSecretKind::PrivateKey)?,
            webhook_secret: seal(&credentials.webhook_secret, AppSecretKind::WebhookSecret)?,
            client_secret: seal(&credentials.client_secret, AppSecretKind::ClientSecret)?,
            created_at: self.clock.now(),
        };
        ports.github.insert_app(&app).await?;
        info!(app = %app.slug, github_app_id = app.app_id, "GitHub App connected");
        Ok(app)
    }

    async fn find_app(&self, id: &str) -> Result<GithubApp, AppError> {
        let id: GithubAppId = id.parse()?;
        self.builds()?
            .ports
            .github
            .get_app(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("GitHub app `{id}`")))
    }

    /// The opened credentials an app's API calls need.
    pub(super) fn app_auth(&self, app: &GithubApp) -> Result<AppAuth, AppError> {
        let private_key = self
            .cipher
            .open(
                &app.private_key,
                &GithubApp::associated_data(app.id, AppSecretKind::PrivateKey),
            )
            .map_err(|e| {
                AppError::Internal(format!(
                    "the key of GitHub app {} does not open: {e}",
                    app.slug
                ))
            })?;
        Ok(AppAuth {
            app_id: app.app_id,
            private_key,
        })
    }

    /// The URL that installs app `id` on an account (admin, dashboard
    /// session), with a one-time state.
    ///
    /// # Errors
    ///
    /// `NotFound` app, `Forbidden` for API tokens.
    pub async fn github_install_url(
        &self,
        principal: &Principal,
        id: &str,
    ) -> Result<String, AppError> {
        let app = self.find_app(id).await?;
        let state = self
            .new_state(principal, StatePurpose::Install, Some(app.id), None)
            .await?;
        let web = self.builds()?.ports.options.web_url.trim_end_matches('/');
        Ok(format!(
            "{web}/apps/{}/installations/new?state={state}",
            app.slug
        ))
    }

    /// Records an installation after GitHub's redirect (`setup_url`). Without
    /// a valid state nothing is recorded (the `installation` webhook and
    /// [`Self::github_sync`] keep the list right anyway).
    ///
    /// # Errors
    ///
    /// `Unauthorized` for a missing or bad state, `Upstream` when GitHub does
    /// not confirm the installation belongs to the app.
    pub async fn github_setup(
        &self,
        installation: u64,
        state: Option<&str>,
    ) -> Result<GithubInstallation, AppError> {
        let state = state.ok_or_else(|| {
            AppError::Unauthorized("GitHub setup callback without a state".to_owned())
        })?;
        let stored = self.take_state(state, StatePurpose::Install).await?;
        let app_id = stored
            .app_id
            .ok_or_else(|| AppError::Unauthorized("install state without an app".to_owned()))?;
        let ports = &self.builds()?.ports;
        let app = ports
            .github
            .get_app(app_id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("GitHub app `{app_id}`")))?;
        let info = ports
            .api
            .installation(&self.app_auth(&app)?, installation)
            .await
            .map_err(upstream)?;
        let recorded = self.record_installation(&app, &info).await?;
        info!(installation = info.id, account = %info.account, "GitHub App installed");
        Ok(recorded)
    }

    async fn record_installation(
        &self,
        app: &GithubApp,
        info: &InstallationInfo,
    ) -> Result<GithubInstallation, AppError> {
        let ports = &self.builds()?.ports;
        let now = self.clock.now();
        let created_at = ports
            .github
            .get_installation(info.id)
            .await?
            .map_or(now, |existing| existing.created_at);
        let installation = GithubInstallation {
            id: info.id,
            app_id: app.id,
            account: info.account.clone(),
            account_type: info.account_type.clone(),
            repository_selection: info.repository_selection.clone(),
            suspended: info.suspended,
            created_at,
            updated_at: now,
        };
        ports.github.upsert_installation(&installation).await?;
        Ok(installation)
    }

    /// Replaces the recorded installations of app `id` with GitHub's list.
    ///
    /// # Errors
    ///
    /// `NotFound` app, `Upstream` GitHub failures.
    pub async fn github_sync(&self, id: &str) -> Result<AppView, AppError> {
        let app = self.find_app(id).await?;
        let ports = &self.builds()?.ports;
        let listed = ports
            .api
            .installations(&self.app_auth(&app)?)
            .await
            .map_err(upstream)?;
        for info in &listed {
            self.record_installation(&app, info).await?;
        }
        for known in ports.github.list_installations(app.id).await? {
            if !listed.iter().any(|info| info.id == known.id) {
                ports.github.delete_installation(known.id).await?;
            }
        }
        let installations = ports.github.list_installations(app.id).await?;
        Ok(AppView { app, installations })
    }

    /// Every connected app with its installations.
    ///
    /// # Errors
    ///
    /// `Unavailable` when GitHub sources are off; storage failures.
    pub async fn github_apps(&self) -> Result<Vec<AppView>, AppError> {
        let ports = &self.builds()?.ports;
        let mut views = Vec::new();
        for app in ports.github.list_apps().await? {
            let installations = ports.github.list_installations(app.id).await?;
            views.push(AppView { app, installations });
        }
        Ok(views)
    }

    /// Forgets app `id` and its installations (the app itself must be deleted
    /// on GitHub).
    ///
    /// # Errors
    ///
    /// `NotFound` app, `Conflict` while a service builds through it.
    pub async fn delete_github_app(&self, id: &str) -> Result<GithubApp, AppError> {
        let app = self.find_app(id).await?;
        let ports = &self.builds()?.ports;
        if ports.sources.uses_app(app.id).await? {
            return Err(AppError::Conflict(format!(
                "a service builds from GitHub app `{}`: change its source first",
                app.slug
            )));
        }
        ports.github.delete_app(app.id).await?;
        info!(app = %app.slug, "GitHub App removed");
        Ok(app)
    }

    /// An installation and its app.
    pub(super) async fn installation(
        &self,
        id: u64,
    ) -> Result<(GithubInstallation, GithubApp), AppError> {
        let ports = &self.builds()?.ports;
        let installation = ports
            .github
            .get_installation(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("GitHub installation `{id}`")))?;
        let app = ports
            .github
            .get_app(installation.app_id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("GitHub app of installation `{id}`")))?;
        Ok((installation, app))
    }

    /// The repositories installation `id` can read.
    ///
    /// # Errors
    ///
    /// `NotFound` installation, `Upstream` GitHub failures.
    pub async fn github_repositories(&self, id: u64) -> Result<Vec<RepositoryInfo>, AppError> {
        let (_, app) = self.installation(id).await?;
        self.builds()?
            .ports
            .api
            .repositories(&self.app_auth(&app)?, id)
            .await
            .map_err(upstream)
    }

    /// The branches of a repository installation `id` can read.
    ///
    /// # Errors
    ///
    /// `Invalid` repository, `NotFound` installation, `Upstream` GitHub
    /// failures.
    pub async fn github_branches(
        &self,
        id: u64,
        repository: &str,
    ) -> Result<Vec<String>, AppError> {
        let repository = RepositoryName::new(repository)?;
        let (_, app) = self.installation(id).await?;
        self.builds()?
            .ports
            .api
            .branches(&self.app_auth(&app)?, id, &repository)
            .await
            .map_err(upstream)
    }

    /// Handles a GitHub webhook delivery: verifies its signature with the
    /// app's webhook secret, refuses a replayed delivery id, then acts on the
    /// event.
    ///
    /// # Errors
    ///
    /// `Unauthorized` for an unknown app, a missing or bad signature or
    /// delivery id; `BadRequest` for an unreadable payload; storage failures
    /// (the delivery is then forgotten so GitHub's retry can run).
    pub async fn github_webhook(&self, hook: GithubHook<'_>) -> Result<HookOutcome, AppError> {
        let reject = |why: &str| AppError::Unauthorized(format!("GitHub webhook rejected: {why}"));
        let ports = &self.builds()?.ports;
        let target: u64 = hook
            .target
            .and_then(|t| t.trim().parse().ok())
            .ok_or_else(|| reject("no app id"))?;
        let app = ports
            .github
            .find_app(target)
            .await?
            .ok_or_else(|| reject("unknown app"))?;
        let secret = self
            .cipher
            .open(
                &app.webhook_secret,
                &GithubApp::associated_data(app.id, AppSecretKind::WebhookSecret),
            )
            .map_err(|e| AppError::Internal(format!("webhook secret does not open: {e}")))?;
        verify_github(
            secret.expose(),
            hook.signature.ok_or_else(|| reject("no signature"))?,
            hook.body,
        )
        .map_err(|e| reject(&e.to_string()))?;
        let delivery = hook
            .delivery
            .map(str::trim)
            .filter(|d| !d.is_empty() && d.len() <= 128)
            .ok_or_else(|| reject("no delivery id"))?;
        if !ports
            .github
            .record_delivery(delivery, self.clock.now())
            .await?
        {
            return Ok(HookOutcome::Duplicate);
        }
        let outcome = self
            .handle_event(&app, hook.event.unwrap_or(""), hook.body)
            .await;
        if matches!(
            outcome,
            Err(AppError::Internal(_) | AppError::Unavailable(_) | AppError::Upstream(_))
        ) && let Err(err) = ports.github.forget_delivery(delivery).await
        {
            warn!(error = %err, "cannot forget a failed GitHub delivery");
        }
        outcome
    }

    async fn handle_event(
        &self,
        app: &GithubApp,
        event: &str,
        body: &[u8],
    ) -> Result<HookOutcome, AppError> {
        let payload = || {
            serde_json::from_slice::<EventJson>(body)
                .map_err(|e| AppError::BadRequest(format!("unreadable {event} payload: {e}")))
        };
        match event {
            "ping" => Ok(HookOutcome::Pong),
            "push" => self.on_push(app, payload()?).await,
            "installation" | "installation_repositories" => {
                let payload = payload()?;
                let Some(installation) = payload.installation else {
                    return Ok(HookOutcome::Ignored);
                };
                if event == "installation" && payload.action.as_deref() == Some("deleted") {
                    self.builds()?
                        .ports
                        .github
                        .delete_installation(installation.id)
                        .await?;
                    info!(installation = installation.id, "GitHub App uninstalled");
                    return Ok(HookOutcome::Synced);
                }
                let info = InstallationInfo {
                    id: installation.id,
                    app_id: app.app_id,
                    account: installation
                        .account
                        .as_ref()
                        .map(|a| a.login.clone())
                        .unwrap_or_default(),
                    account_type: installation.account.map(|a| a.kind).unwrap_or_default(),
                    repository_selection: installation.repository_selection.unwrap_or_default(),
                    suspended: installation.suspended_at.is_some(),
                };
                self.record_installation(app, &info).await?;
                Ok(HookOutcome::Synced)
            }
            _ => Ok(HookOutcome::Ignored),
        }
    }

    async fn on_push(&self, app: &GithubApp, push: EventJson) -> Result<HookOutcome, AppError> {
        let (Some(git_ref), Some(after), Some(repository)) =
            (push.git_ref, push.after, push.repository)
        else {
            return Ok(HookOutcome::Ignored);
        };
        let Some(branch) = BranchName::of_ref(&git_ref) else {
            return Ok(HookOutcome::Ignored);
        };
        let Ok(sha) = CommitSha::new(&after) else {
            return Ok(HookOutcome::Ignored);
        };
        if push.deleted || sha.is_zero() {
            return Ok(HookOutcome::Ignored);
        }
        let head = push.head_commit.filter(|c| c.id == sha.as_str());
        let commit = CommitInfo::new(
            sha,
            head.as_ref().and_then(|c| c.message.as_deref()),
            head.as_ref()
                .and_then(|c| c.author.as_ref())
                .and_then(|a| a.name.as_deref()),
        );
        let ports = &self.builds()?.ports;
        let mut builds = Vec::new();
        for (service_id, source) in ports.sources.list_by_repository(repository.id).await? {
            if source.app_id != app.id || source.branch != branch || !source.auto_deploy {
                continue;
            }
            let Some(service) = self.repos.services.get(service_id).await? else {
                continue;
            };
            match self
                .queue_build(&service, &source, commit.clone(), BuildTrigger::Push, true)
                .await
            {
                Ok(build) => builds.push(build),
                Err(err) => {
                    warn!(service = %service.name, error = %err, "push not built");
                }
            }
        }
        Ok(HookOutcome::Builds(builds))
    }

    /// Forgets delivery ids older than [`DELIVERY_TTL`] and expired states.
    ///
    /// # Errors
    ///
    /// Storage failures.
    pub async fn purge_github(&self) -> Result<u64, AppError> {
        let Some(builds) = &self.builds else {
            return Ok(0);
        };
        let now = self.clock.now();
        Ok(builds
            .ports
            .github
            .purge(now.saturating_sub(DELIVERY_TTL), now)
            .await?)
    }
}

/// A GitHub failure as a use case error. Only GitHub's own message is kept.
pub(super) fn upstream(err: GithubError) -> AppError {
    match err {
        GithubError::NotFound(m) => AppError::NotFound(format!("on GitHub: {m}")),
        other => AppError::Upstream(other.to_string()),
    }
}

/// The parts of webhook payloads Zefir reads.
#[derive(Debug, Deserialize)]
struct EventJson {
    #[serde(default)]
    action: Option<String>,
    #[serde(rename = "ref", default)]
    git_ref: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    repository: Option<RepositoryJson>,
    #[serde(default)]
    head_commit: Option<HeadCommitJson>,
    #[serde(default)]
    installation: Option<InstallationJson>,
}

#[derive(Debug, Deserialize)]
struct RepositoryJson {
    id: u64,
}

#[derive(Debug, Deserialize)]
struct HeadCommitJson {
    id: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    author: Option<AuthorJson>,
}

#[derive(Debug, Deserialize)]
struct AuthorJson {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InstallationJson {
    id: u64,
    #[serde(default)]
    account: Option<AccountJson>,
    #[serde(default)]
    repository_selection: Option<String>,
    #[serde(default)]
    suspended_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AccountJson {
    login: String,
    #[serde(rename = "type", default)]
    kind: String,
}
