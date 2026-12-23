//! The `docker login` credentials of the migrated host.
//!
//! The containers being migrated were pulled with the registry credentials
//! `docker login` stored in root's `~/.docker/config.json`. The Docker Engine
//! API (which Zefir's agent uses) never reads that file, so the migration
//! imports the plain ones into Zefir: only `auths` entries holding a password
//! (`auth`, base64 `user:password`, or `username` + `password`). Entries kept
//! by a credential helper (`credsStore`, `credHelpers`) or holding an identity
//! token are skipped. No credential is ever printed.

use std::collections::BTreeMap;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use zefir_domain::{
    RegistryAuth, RegistryHost, SecretValue, validate_registry_password, validate_registry_username,
};
use zeroize::Zeroizing;

use super::ports::StepError;

/// Where `docker login` run as root stores its credentials.
pub const ROOT_DOCKER_CONFIG: &str = "/root/.docker/config.json";

#[derive(Deserialize)]
struct DockerConfig {
    #[serde(default)]
    auths: BTreeMap<String, AuthEntry>,
}

#[derive(Deserialize)]
struct AuthEntry {
    #[serde(default)]
    auth: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

/// The plain credentials of a Docker client configuration, one per registry
/// host (the first valid entry of a host wins). Malformed or unusable
/// entries are skipped.
///
/// # Errors
///
/// Returns why the file is not a Docker configuration (never its content).
pub fn parse_docker_config(text: &str) -> Result<Vec<RegistryAuth>, String> {
    let config: DockerConfig = serde_json::from_str(text)
        .map_err(|e| format!("not a Docker client configuration (line {})", e.line()))?;
    let mut logins: BTreeMap<RegistryHost, RegistryAuth> = BTreeMap::new();
    for (key, entry) in config.auths {
        let Ok(host) = RegistryHost::new(&key) else {
            continue;
        };
        let Some((username, password)) = entry.credentials() else {
            continue;
        };
        if validate_registry_username(&username).is_err()
            || validate_registry_password(&password).is_err()
        {
            continue;
        }
        logins.entry(host.clone()).or_insert(RegistryAuth {
            host,
            username,
            password,
        });
    }
    Ok(logins.into_values().collect())
}

impl AuthEntry {
    fn credentials(&self) -> Option<(String, SecretValue)> {
        if let Some(auth) = self.auth.as_deref().filter(|a| !a.is_empty()) {
            let decoded = Zeroizing::new(STANDARD.decode(auth.trim()).ok()?);
            let text = std::str::from_utf8(&decoded).ok()?;
            let (username, password) = text.split_once(':')?;
            return Some((username.to_owned(), SecretValue::new(password)));
        }
        match (&self.username, &self.password) {
            (Some(username), Some(password)) => Some((
                username.clone(),
                SecretValue::new(password.as_bytes().to_vec()),
            )),
            _ => None,
        }
    }
}

/// The host's `docker login` credentials.
pub trait DockerLogins: Send + Sync {
    /// Where they come from, for the progress log.
    fn source(&self) -> String;

    /// Loads them; none when there is no configuration file.
    ///
    /// # Errors
    ///
    /// Returns why the file cannot be read or parsed.
    fn load(&self) -> Result<Vec<RegistryAuth>, StepError>;
}

/// [`DockerLogins`] read from a Docker client configuration file.
#[derive(Debug, Clone)]
pub struct DockerConfigFile(pub PathBuf);

impl DockerConfigFile {
    /// Root's configuration ([`ROOT_DOCKER_CONFIG`]).
    #[must_use]
    pub fn root() -> Self {
        Self(PathBuf::from(ROOT_DOCKER_CONFIG))
    }
}

impl DockerLogins for DockerConfigFile {
    fn source(&self) -> String {
        self.0.display().to_string()
    }

    fn load(&self) -> Result<Vec<RegistryAuth>, StepError> {
        let text = match std::fs::read_to_string(&self.0) {
            Ok(text) => Zeroizing::new(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(StepError::new(format!(
                    "cannot read {}: {e}",
                    self.0.display()
                )));
            }
        };
        parse_docker_config(&text).map_err(|e| StepError::new(format!("{}: {e}", self.0.display())))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn b64(text: &str) -> String {
        STANDARD.encode(text)
    }

    #[test]
    fn plain_auths_are_read_and_helpers_skipped() {
        let config = serde_json::json!({
            "auths": {
                "ghcr.io": { "auth": b64("acme-bot:ghp_token:with:colons") },
                "https://index.docker.io/v1/": { "auth": b64("hubuser:dckr_pat") },
                "registry.example.com:5000": { "username": "ci", "password": "pw" },
                // Kept by a credential helper: no password here.
                "quay.io": {},
                "gcr.io": { "identitytoken": "x" },
                "bad.example": { "auth": "not base64!" },
                "nocolon.example": { "auth": b64("justuser") },
                "empty.example": { "auth": b64("user:") },
                "not a host": { "auth": b64("u:p") },
            },
            "credsStore": "desktop",
            "credHelpers": { "123.dkr.ecr.us-east-1.amazonaws.com": "ecr-login" },
        })
        .to_string();
        let logins = parse_docker_config(&config).unwrap();
        let summary: Vec<(String, String, Vec<u8>)> = logins
            .iter()
            .map(|l| {
                (
                    l.host.to_string(),
                    l.username.clone(),
                    l.password.expose().to_vec(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("docker.io".into(), "hubuser".into(), b"dckr_pat".to_vec()),
                (
                    "ghcr.io".into(),
                    "acme-bot".into(),
                    b"ghp_token:with:colons".to_vec()
                ),
                (
                    "registry.example.com:5000".into(),
                    "ci".into(),
                    b"pw".to_vec()
                ),
            ]
        );
    }

    #[test]
    fn configurations_without_auths_are_empty_and_garbage_is_refused() {
        assert_eq!(parse_docker_config("{}").unwrap(), Vec::new());
        assert_eq!(
            parse_docker_config(r#"{"credsStore":"pass"}"#).unwrap(),
            Vec::new()
        );
        let err =
            parse_docker_config("{\"auths\": {\"ghcr.io\": {\"auth\": \"c2VjcmV0\"").unwrap_err();
        assert!(!err.contains("c2VjcmV0"), "{err}");
    }

    #[test]
    fn a_missing_file_has_no_logins() {
        let dir = tempfile::tempdir().unwrap();
        let missing = DockerConfigFile(dir.path().join("config.json"));
        assert_eq!(missing.load().unwrap(), Vec::new());
        std::fs::write(&missing.0, "garbage").unwrap();
        let err = missing.load().unwrap_err().to_string();
        assert!(err.contains("config.json"), "{err}");
        assert_eq!(DockerConfigFile::root().source(), ROOT_DOCKER_CONFIG);
    }
}
