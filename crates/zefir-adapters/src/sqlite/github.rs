//! SQLite implementations of the GitHub App, Git source and build
//! repositories (plan 0009).

use std::collections::BTreeMap;

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::ports::{
    BuildRepository, GitSourceRepository, GithubRepository, RepositoryError,
};
use zefir_domain::{
    BranchName, Build, BuildId, CommitInfo, CommitSha, EnvKey, GitSource, GithubApp, GithubAppId,
    GithubInstallation, GithubState, ImageRef, RepoPath, RepositoryName, SealedSecret, ServiceId,
    Timestamp,
};

use super::rows::{corrupt, get, map_err, not_found, parse, timestamp};

/// GitHub ids are positive and fit in SQLite's `INTEGER`.
fn to_db(id: u64) -> Result<i64, RepositoryError> {
    i64::try_from(id).map_err(|e| corrupt("GitHub id", e))
}

fn github_id(row: &SqliteRow, column: &str) -> Result<u64, RepositoryError> {
    let raw: i64 = get(row, column)?;
    u64::try_from(raw).map_err(|e| corrupt(column, e))
}

fn sealed(row: &SqliteRow, prefix: &str) -> Result<SealedSecret, RepositoryError> {
    Ok(SealedSecret {
        key_id: get(row, &format!("{prefix}_key_id"))?,
        nonce: get(row, &format!("{prefix}_nonce"))?,
        ciphertext: get(row, &format!("{prefix}_ciphertext"))?,
    })
}

macro_rules! select_apps {
    ($tail:literal) => {
        concat!(
            "SELECT id, app_id, slug, name, owner, html_url, client_id, ",
            "key_key_id, key_nonce, key_ciphertext, webhook_key_id, webhook_nonce, ",
            "webhook_ciphertext, client_key_id, client_nonce, client_ciphertext, created_at ",
            "FROM github_apps ",
            $tail
        )
    };
}

macro_rules! select_installations {
    ($tail:literal) => {
        concat!(
            "SELECT id, app_id, account, account_type, ",
            "repository_selection, suspended, created_at, updated_at FROM github_installations ",
            $tail
        )
    };
}

macro_rules! select_sources {
    ($tail:literal) => {
        concat!(
            "SELECT service_id, app_id, installation_id, repository, ",
            "repository_id, branch, dockerfile, context, build_args, build_secrets, auto_deploy ",
            "FROM service_git_sources ",
            $tail
        )
    };
}

macro_rules! select_builds {
    ($tail:literal) => {
        concat!(
            "SELECT id, service_id, node_id, status, trigger, commit_sha, ",
            "commit_message, commit_author, branch, deploy, image, image_id, release_id, rollout_id, ",
            "error, created_at, started_at, finished_at FROM builds ",
            $tail
        )
    };
}

// ---------------------------------------------------------------------------
// Apps, installations, states, deliveries
// ---------------------------------------------------------------------------

/// [`GithubRepository`] backed by the Control Plane database. Only sealed
/// secrets are stored; state values only as their SHA-256.
#[derive(Debug, Clone)]
pub struct SqliteGithubRepository {
    pool: SqlitePool,
}

impl SqliteGithubRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn app_from_row(row: &SqliteRow) -> Result<GithubApp, RepositoryError> {
    Ok(GithubApp {
        id: parse(row, "id")?,
        app_id: github_id(row, "app_id")?,
        slug: get(row, "slug")?,
        name: get(row, "name")?,
        owner: get(row, "owner")?,
        html_url: get(row, "html_url")?,
        client_id: get(row, "client_id")?,
        private_key: sealed(row, "key")?,
        webhook_secret: sealed(row, "webhook")?,
        client_secret: sealed(row, "client")?,
        created_at: timestamp(row, "created_at")?,
    })
}

fn installation_from_row(row: &SqliteRow) -> Result<GithubInstallation, RepositoryError> {
    Ok(GithubInstallation {
        id: github_id(row, "id")?,
        app_id: parse(row, "app_id")?,
        account: get(row, "account")?,
        account_type: get(row, "account_type")?,
        repository_selection: get(row, "repository_selection")?,
        suspended: get::<i64>(row, "suspended")? != 0,
        created_at: timestamp(row, "created_at")?,
        updated_at: timestamp(row, "updated_at")?,
    })
}

#[async_trait]
impl GithubRepository for SqliteGithubRepository {
    async fn insert_app(&self, app: &GithubApp) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO github_apps (id, app_id, slug, name, owner, html_url, client_id, \
             key_key_id, key_nonce, key_ciphertext, webhook_key_id, webhook_nonce, \
             webhook_ciphertext, client_key_id, client_nonce, client_ciphertext, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(app.id.to_string())
        .bind(to_db(app.app_id)?)
        .bind(&app.slug)
        .bind(&app.name)
        .bind(&app.owner)
        .bind(&app.html_url)
        .bind(&app.client_id)
        .bind(&app.private_key.key_id)
        .bind(&app.private_key.nonce)
        .bind(&app.private_key.ciphertext)
        .bind(&app.webhook_secret.key_id)
        .bind(&app.webhook_secret.nonce)
        .bind(&app.webhook_secret.ciphertext)
        .bind(&app.client_secret.key_id)
        .bind(&app.client_secret.nonce)
        .bind(&app.client_secret.ciphertext)
        .bind(app.created_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn list_apps(&self) -> Result<Vec<GithubApp>, RepositoryError> {
        sqlx::query(select_apps!("ORDER BY created_at, id"))
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(app_from_row)
            .collect()
    }

    async fn get_app(&self, id: GithubAppId) -> Result<Option<GithubApp>, RepositoryError> {
        sqlx::query(select_apps!("WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(app_from_row)
            .transpose()
    }

    async fn find_app(&self, app_id: u64) -> Result<Option<GithubApp>, RepositoryError> {
        sqlx::query(select_apps!("WHERE app_id = ?"))
            .bind(to_db(app_id)?)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(app_from_row)
            .transpose()
    }

    async fn delete_app(&self, id: GithubAppId) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM github_apps WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn upsert_installation(
        &self,
        installation: &GithubInstallation,
    ) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO github_installations (id, app_id, account, account_type, \
             repository_selection, suspended, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO UPDATE SET \
             app_id = excluded.app_id, account = excluded.account, \
             account_type = excluded.account_type, \
             repository_selection = excluded.repository_selection, \
             suspended = excluded.suspended, updated_at = excluded.updated_at",
        )
        .bind(to_db(installation.id)?)
        .bind(installation.app_id.to_string())
        .bind(&installation.account)
        .bind(&installation.account_type)
        .bind(&installation.repository_selection)
        .bind(i64::from(installation.suspended))
        .bind(installation.created_at.as_millis())
        .bind(installation.updated_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn get_installation(
        &self,
        id: u64,
    ) -> Result<Option<GithubInstallation>, RepositoryError> {
        sqlx::query(select_installations!("WHERE id = ?"))
            .bind(to_db(id)?)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(installation_from_row)
            .transpose()
    }

    async fn list_installations(
        &self,
        app: GithubAppId,
    ) -> Result<Vec<GithubInstallation>, RepositoryError> {
        sqlx::query(select_installations!(
            "WHERE app_id = ? ORDER BY account, id"
        ))
        .bind(app.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(installation_from_row)
        .collect()
    }

    async fn delete_installation(&self, id: u64) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM github_installations WHERE id = ?")
            .bind(to_db(id)?)
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn insert_state(&self, state: &GithubState) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO github_states (hash, purpose, session_id, user_id, app_id, \
             organization, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&state.hash)
        .bind(state.purpose.as_str())
        .bind(state.session_id.to_string())
        .bind(state.user_id.to_string())
        .bind(state.app_id.map(|id| id.to_string()))
        .bind(state.organization.as_deref())
        .bind(state.expires_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn take_state(&self, hash: &[u8]) -> Result<Option<GithubState>, RepositoryError> {
        let row = sqlx::query(
            "DELETE FROM github_states WHERE hash = ? RETURNING hash, purpose, session_id, \
             user_id, app_id, organization, expires_at",
        )
        .bind(hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(GithubState {
            hash: get(&row, "hash")?,
            purpose: parse(&row, "purpose")?,
            session_id: parse(&row, "session_id")?,
            user_id: parse(&row, "user_id")?,
            app_id: get::<Option<String>>(&row, "app_id")?
                .map(|id| id.parse().map_err(|e| corrupt("app_id", e)))
                .transpose()?,
            organization: get(&row, "organization")?,
            expires_at: timestamp(&row, "expires_at")?,
        }))
    }

    async fn record_delivery(&self, id: &str, at: Timestamp) -> Result<bool, RepositoryError> {
        let result = sqlx::query(
            "INSERT INTO github_deliveries (id, received_at) VALUES (?, ?) \
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(id)
        .bind(at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn forget_delivery(&self, id: &str) -> Result<(), RepositoryError> {
        sqlx::query("DELETE FROM github_deliveries WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn purge(&self, before: Timestamp, now: Timestamp) -> Result<u64, RepositoryError> {
        let deliveries = sqlx::query("DELETE FROM github_deliveries WHERE received_at < ?")
            .bind(before.as_millis())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        let states = sqlx::query("DELETE FROM github_states WHERE expires_at <= ?")
            .bind(now.as_millis())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(deliveries.rows_affected() + states.rows_affected())
    }
}

// ---------------------------------------------------------------------------
// Git sources
// ---------------------------------------------------------------------------

/// [`GitSourceRepository`] backed by the Control Plane database
/// (`service_git_sources`).
#[derive(Debug, Clone)]
pub struct SqliteGitSourceRepository {
    pool: SqlitePool,
}

impl SqliteGitSourceRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn source_from_row(row: &SqliteRow) -> Result<(ServiceId, GitSource), RepositoryError> {
    let args: BTreeMap<String, String> = serde_json::from_str(&get::<String>(row, "build_args")?)
        .map_err(|e| corrupt("build_args", e))?;
    let build_args = args
        .into_iter()
        .map(|(key, value)| {
            Ok((
                EnvKey::new(key).map_err(|e| corrupt("build_args", e))?,
                value,
            ))
        })
        .collect::<Result<_, RepositoryError>>()?;
    let secrets: Vec<String> = serde_json::from_str(&get::<String>(row, "build_secrets")?)
        .map_err(|e| corrupt("build_secrets", e))?;
    let build_secrets = secrets
        .into_iter()
        .map(|key| EnvKey::new(key).map_err(|e| corrupt("build_secrets", e)))
        .collect::<Result<_, _>>()?;
    let source = GitSource {
        app_id: parse(row, "app_id")?,
        installation_id: github_id(row, "installation_id")?,
        repository: parse::<RepositoryName>(row, "repository")?,
        repository_id: github_id(row, "repository_id")?,
        branch: BranchName::new(get::<String>(row, "branch")?).map_err(|e| corrupt("branch", e))?,
        dockerfile: RepoPath::new(get::<String>(row, "dockerfile")?)
            .map_err(|e| corrupt("dockerfile", e))?,
        context: RepoPath::new(get::<String>(row, "context")?)
            .map_err(|e| corrupt("context", e))?,
        build_args,
        build_secrets,
        auto_deploy: get::<i64>(row, "auto_deploy")? != 0,
    };
    Ok((parse(row, "service_id")?, source))
}

#[async_trait]
impl GitSourceRepository for SqliteGitSourceRepository {
    async fn get(&self, service: ServiceId) -> Result<Option<GitSource>, RepositoryError> {
        sqlx::query(select_sources!("WHERE service_id = ?"))
            .bind(service.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(|row| source_from_row(row).map(|(_, source)| source))
            .transpose()
    }

    async fn set(&self, service: ServiceId, source: &GitSource) -> Result<(), RepositoryError> {
        let args: BTreeMap<&str, &str> = source
            .build_args
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let secrets: Vec<&str> = source.build_secrets.iter().map(EnvKey::as_str).collect();
        sqlx::query(
            "INSERT INTO service_git_sources (service_id, app_id, installation_id, repository, \
             repository_id, branch, dockerfile, context, build_args, build_secrets, \
             auto_deploy) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (service_id) DO UPDATE SET app_id = excluded.app_id, \
             installation_id = excluded.installation_id, repository = excluded.repository, \
             repository_id = excluded.repository_id, branch = excluded.branch, \
             dockerfile = excluded.dockerfile, context = excluded.context, \
             build_args = excluded.build_args, build_secrets = excluded.build_secrets, \
             auto_deploy = excluded.auto_deploy",
        )
        .bind(service.to_string())
        .bind(source.app_id.to_string())
        .bind(to_db(source.installation_id)?)
        .bind(source.repository.as_str())
        .bind(to_db(source.repository_id)?)
        .bind(source.branch.as_str())
        .bind(source.dockerfile.as_str())
        .bind(source.context.as_str())
        .bind(serde_json::to_string(&args).map_err(|e| corrupt("build_args", e))?)
        .bind(serde_json::to_string(&secrets).map_err(|e| corrupt("build_secrets", e))?)
        .bind(i64::from(source.auto_deploy))
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn delete(&self, service: ServiceId) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM service_git_sources WHERE service_id = ?")
            .bind(service.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn list_by_repository(
        &self,
        repository_id: u64,
    ) -> Result<Vec<(ServiceId, GitSource)>, RepositoryError> {
        sqlx::query(select_sources!(
            "WHERE repository_id = ? ORDER BY service_id"
        ))
        .bind(to_db(repository_id)?)
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(source_from_row)
        .collect()
    }

    async fn uses_app(&self, app: GithubAppId) -> Result<bool, RepositoryError> {
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM service_git_sources WHERE app_id = ?")
                .bind(app.to_string())
                .fetch_one(&self.pool)
                .await
                .map_err(map_err)?;
        Ok(count > 0)
    }
}

// ---------------------------------------------------------------------------
// Builds
// ---------------------------------------------------------------------------

/// [`BuildRepository`] backed by the Control Plane database (`builds`,
/// `build_logs`).
#[derive(Debug, Clone)]
pub struct SqliteBuildRepository {
    pool: SqlitePool,
}

impl SqliteBuildRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn optional<T>(row: &SqliteRow, column: &str) -> Result<Option<T>, RepositoryError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    get::<Option<String>>(row, column)?
        .map(|raw| raw.parse().map_err(|e| corrupt(column, e)))
        .transpose()
}

fn build_from_row(row: &SqliteRow) -> Result<Build, RepositoryError> {
    let sha =
        CommitSha::new(get::<String>(row, "commit_sha")?).map_err(|e| corrupt("commit_sha", e))?;
    let message: Option<String> = get(row, "commit_message")?;
    let author: Option<String> = get(row, "commit_author")?;
    Ok(Build {
        id: parse(row, "id")?,
        service_id: parse(row, "service_id")?,
        node_id: optional(row, "node_id")?,
        status: parse(row, "status")?,
        trigger: parse(row, "trigger")?,
        commit: CommitInfo::new(sha, message.as_deref(), author.as_deref()),
        branch: BranchName::new(get::<String>(row, "branch")?).map_err(|e| corrupt("branch", e))?,
        deploy: get::<i64>(row, "deploy")? != 0,
        image: optional::<ImageRef>(row, "image")?,
        image_id: optional::<ImageRef>(row, "image_id")?,
        release_id: optional(row, "release_id")?,
        rollout_id: optional(row, "rollout_id")?,
        error: get(row, "error")?,
        created_at: timestamp(row, "created_at")?,
        started_at: get::<Option<i64>>(row, "started_at")?.map(Timestamp::from_millis),
        finished_at: get::<Option<i64>>(row, "finished_at")?.map(Timestamp::from_millis),
    })
}

fn limit(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

#[async_trait]
impl BuildRepository for SqliteBuildRepository {
    async fn insert(&self, build: &Build) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO builds (id, service_id, node_id, status, trigger, commit_sha, \
             commit_message, commit_author, branch, deploy, image, image_id, release_id, \
             rollout_id, error, created_at, started_at, finished_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(build.id.to_string())
        .bind(build.service_id.to_string())
        .bind(build.node_id.map(|id| id.to_string()))
        .bind(build.status.as_str())
        .bind(build.trigger.as_str())
        .bind(build.commit.sha.as_str())
        .bind(build.commit.message.as_deref())
        .bind(build.commit.author.as_deref())
        .bind(build.branch.as_str())
        .bind(i64::from(build.deploy))
        .bind(build.image.as_ref().map(ImageRef::as_str))
        .bind(build.image_id.as_ref().map(ImageRef::as_str))
        .bind(build.release_id.map(|id| id.to_string()))
        .bind(build.rollout_id.map(|id| id.to_string()))
        .bind(build.error.as_deref())
        .bind(build.created_at.as_millis())
        .bind(build.started_at.map(Timestamp::as_millis))
        .bind(build.finished_at.map(Timestamp::as_millis))
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn update(&self, build: &Build) -> Result<(), RepositoryError> {
        let result = sqlx::query(
            "UPDATE builds SET status = ?, image = ?, image_id = ?, release_id = ?, \
             rollout_id = ?, error = ?, started_at = ?, finished_at = ? WHERE id = ?",
        )
        .bind(build.status.as_str())
        .bind(build.image.as_ref().map(ImageRef::as_str))
        .bind(build.image_id.as_ref().map(ImageRef::as_str))
        .bind(build.release_id.map(|id| id.to_string()))
        .bind(build.rollout_id.map(|id| id.to_string()))
        .bind(build.error.as_deref())
        .bind(build.started_at.map(Timestamp::as_millis))
        .bind(build.finished_at.map(Timestamp::as_millis))
        .bind(build.id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("build", &build.id));
        }
        Ok(())
    }

    async fn get(&self, id: BuildId) -> Result<Option<Build>, RepositoryError> {
        sqlx::query(select_builds!("WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(build_from_row)
            .transpose()
    }

    async fn list_by_service(
        &self,
        service: ServiceId,
        count: usize,
    ) -> Result<Vec<Build>, RepositoryError> {
        sqlx::query(select_builds!(
            "WHERE service_id = ? ORDER BY created_at DESC, id DESC LIMIT ?"
        ))
        .bind(service.to_string())
        .bind(limit(count))
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(build_from_row)
        .collect()
    }

    async fn list_recent(&self, count: usize) -> Result<Vec<Build>, RepositoryError> {
        sqlx::query(select_builds!("ORDER BY created_at DESC, id DESC LIMIT ?"))
            .bind(limit(count))
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(build_from_row)
            .collect()
    }

    async fn list_unfinished(&self) -> Result<Vec<Build>, RepositoryError> {
        sqlx::query(select_builds!(
            "WHERE status IN ('queued', 'fetching', 'building') ORDER BY created_at, id"
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(build_from_row)
        .collect()
    }

    async fn set_log(&self, id: BuildId, log: &str) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO build_logs (build_id, log) VALUES (?, ?) \
             ON CONFLICT (build_id) DO UPDATE SET log = excluded.log",
        )
        .bind(id.to_string())
        .bind(log)
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn log(&self, id: BuildId) -> Result<String, RepositoryError> {
        let log: Option<String> =
            sqlx::query_scalar("SELECT log FROM build_logs WHERE build_id = ?")
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await
                .map_err(map_err)?;
        Ok(log.unwrap_or_default())
    }
}
