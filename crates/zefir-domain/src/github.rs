//! GitHub Apps created with the manifest flow, their installations and the
//! one-time `state` values of the browser round trips (plan 0009).

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use crate::{GithubAppId, SealedSecret, SessionId, Timestamp, UserId, ValidationError};

/// How long a manifest or installation `state` stays valid.
pub const STATE_TTL: Duration = Duration::from_mins(10);

/// How long webhook delivery ids are remembered (replay protection).
pub const DELIVERY_TTL: Duration = Duration::from_hours(30 * 24);

/// Longest GitHub App name GitHub accepts.
pub const MAX_APP_NAME_LEN: usize = 34;

/// What a sealed GitHub App secret is, bound into its associated data so a
/// ciphertext cannot be swapped between columns or apps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppSecretKind {
    /// The App's RSA private key (PEM), which signs its JWTs.
    PrivateKey,
    /// The secret GitHub signs webhook deliveries with.
    WebhookSecret,
    /// The OAuth client secret (stored for completeness, unused).
    ClientSecret,
}

impl AppSecretKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::PrivateKey => "private-key",
            Self::WebhookSecret => "webhook-secret",
            Self::ClientSecret => "client-secret",
        }
    }
}

/// A GitHub App Zefir created through the manifest flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubApp {
    /// Zefir's identifier.
    pub id: GithubAppId,
    /// GitHub's numeric app id (the JWT issuer).
    pub app_id: u64,
    /// The app's URL slug (`github.com/apps/<slug>`).
    pub slug: String,
    /// The app's display name.
    pub name: String,
    /// The account or organization that owns the app.
    pub owner: String,
    /// The app's page on GitHub.
    pub html_url: String,
    /// The OAuth client id.
    pub client_id: String,
    /// The sealed private key ([`AppSecretKind::PrivateKey`]).
    pub private_key: SealedSecret,
    /// The sealed webhook secret ([`AppSecretKind::WebhookSecret`]).
    pub webhook_secret: SealedSecret,
    /// The sealed client secret ([`AppSecretKind::ClientSecret`]).
    pub client_secret: SealedSecret,
    /// When it was connected.
    pub created_at: Timestamp,
}

impl GithubApp {
    /// The associated data of one of the app's sealed secrets.
    #[must_use]
    pub fn associated_data(id: GithubAppId, kind: AppSecretKind) -> Vec<u8> {
        format!("zefir:github-app:v1:{id}:{}", kind.as_str()).into_bytes()
    }
}

/// An installation of a [`GithubApp`] on an account or organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubInstallation {
    /// GitHub's installation id.
    pub id: u64,
    /// The app installed.
    pub app_id: GithubAppId,
    /// The account's login.
    pub account: String,
    /// `User` or `Organization`.
    pub account_type: String,
    /// `all` or `selected` repositories.
    pub repository_selection: String,
    /// Suspended by the account (no token can be issued).
    pub suspended: bool,
    /// When Zefir recorded it.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
}

/// What a `state` value was issued for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatePurpose {
    /// Creating an app from a manifest (`redirect_url` callback).
    Manifest,
    /// Installing an app (`setup_url` callback).
    Install,
}

impl StatePurpose {
    /// Stable string form, used for persistence.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manifest => "manifest",
            Self::Install => "install",
        }
    }
}

impl FromStr for StatePurpose {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "manifest" => Ok(Self::Manifest),
            "install" => Ok(Self::Install),
            _ => Err(ValidationError::new(
                "state purpose",
                s,
                "expected manifest or install",
            )),
        }
    }
}

impl fmt::Display for StatePurpose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A pending browser round trip to GitHub: only the SHA-256 of the random
/// value is stored, and it is consumed on first use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubState {
    /// SHA-256 of the state value.
    pub hash: Vec<u8>,
    /// What it was issued for.
    pub purpose: StatePurpose,
    /// The dashboard session that started the flow (it must still be active
    /// when GitHub sends the browser back).
    pub session_id: SessionId,
    /// That session's user.
    pub user_id: UserId,
    /// The app being installed ([`StatePurpose::Install`]).
    pub app_id: Option<GithubAppId>,
    /// The organization the app is created for, if not the user's account.
    pub organization: Option<String>,
    /// Expiry.
    pub expires_at: Timestamp,
}

impl GithubState {
    /// `true` while it may be used.
    #[must_use]
    pub fn is_valid_at(&self, now: Timestamp) -> bool {
        now < self.expires_at
    }
}

/// Validates a GitHub organization login (1–39 letters, digits or `-`, not
/// at either end).
///
/// # Errors
///
/// Returns a [`ValidationError`] for anything else.
pub fn validate_github_login(login: &str) -> Result<(), ValidationError> {
    let ok = (1..=39).contains(&login.len())
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !login.starts_with('-')
        && !login.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(ValidationError::new(
            "GitHub account",
            login,
            "must be 1-39 letters, digits or `-`",
        ))
    }
}

/// The name of the GitHub App created for a dashboard on `host`:
/// `Zefir <host>`, cut to GitHub's [`MAX_APP_NAME_LEN`] characters. GitHub
/// app names are unique across GitHub, hence the host.
#[must_use]
pub fn github_app_name(host: &str) -> String {
    let name = format!("Zefir {host}");
    name.chars().take(MAX_APP_NAME_LEN).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn associated_data_differs_per_app_and_kind() {
        let a = GithubAppId::generate();
        let b = GithubAppId::generate();
        let kinds = [
            AppSecretKind::PrivateKey,
            AppSecretKind::WebhookSecret,
            AppSecretKind::ClientSecret,
        ];
        let mut seen = std::collections::BTreeSet::new();
        for id in [a, b] {
            for kind in kinds {
                assert!(seen.insert(GithubApp::associated_data(id, kind)));
            }
        }
    }

    #[test]
    fn states_expire() {
        let state = GithubState {
            hash: vec![1],
            purpose: StatePurpose::Manifest,
            session_id: SessionId::generate(),
            user_id: UserId::generate(),
            app_id: None,
            organization: None,
            expires_at: Timestamp::from_millis(10),
        };
        assert!(state.is_valid_at(Timestamp::from_millis(9)));
        assert!(!state.is_valid_at(Timestamp::from_millis(10)));
        for purpose in [StatePurpose::Manifest, StatePurpose::Install] {
            assert_eq!(purpose.as_str().parse::<StatePurpose>().unwrap(), purpose);
        }
        assert!("other".parse::<StatePurpose>().is_err());
    }

    #[test]
    fn app_names_fit_github_limits() {
        assert_eq!(
            github_app_name("zefir.example.com"),
            "Zefir zefir.example.com"
        );
        let long = github_app_name(&"a".repeat(100));
        assert_eq!(long.chars().count(), MAX_APP_NAME_LEN);
    }

    #[test]
    fn logins_are_validated() {
        assert!(validate_github_login("acme-inc").is_ok());
        for bad in ["", "-acme", "acme-", "ac me", &"a".repeat(40)] {
            assert!(validate_github_login(bad).is_err(), "{bad:?}");
        }
    }
}
