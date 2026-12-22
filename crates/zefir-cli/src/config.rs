//! The CLI configuration file: named profiles holding a server URL and an API
//! token.
//!
//! ```toml
//! default_profile = "default"
//!
//! [profiles.default]
//! url = "https://zefir.example.com"
//! token = "zft_…"
//! ```
//!
//! The file lives at `$XDG_CONFIG_HOME/zefir/config.toml` (or
//! `~/.config/zefir/config.toml`); `--config` / `ZEFIR_CLI_CONFIG` override the
//! path. It is written with mode `0600` in a `0700` directory on Unix because it
//! holds tokens.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The profile used when neither `--profile`, `ZEFIR_PROFILE` nor
/// `default_profile` names one.
pub const DEFAULT_PROFILE: &str = "default";

/// Errors reading, writing or resolving the configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// Neither `--config`, `ZEFIR_CLI_CONFIG`, `XDG_CONFIG_HOME` nor `HOME` is
    /// set.
    #[error("cannot locate the configuration file: set HOME, XDG_CONFIG_HOME or ZEFIR_CLI_CONFIG")]
    NoPath,
    /// The file exists but cannot be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The configuration file.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The file is not valid TOML for this format.
    #[error("{path}: invalid configuration: {message}")]
    Parse {
        /// The configuration file.
        path: PathBuf,
        /// The parser's message.
        message: String,
    },
    /// No server URL is configured for the profile.
    #[error("no server URL for profile {profile:?}: pass --url or set ZEFIR_URL")]
    NoUrl {
        /// The profile that was looked up.
        profile: String,
    },
}

/// One profile: where the Control Plane is and how to authenticate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Base URL of the Control Plane (without `/api/v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// API token (`zft_…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// The whole configuration file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// The profile used by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile: Option<String>,
    /// Profiles by name.
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

impl ConfigFile {
    /// Loads the file at `path`; a missing file is an empty configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Io`] or [`ConfigError::Parse`].
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(ConfigError::Io {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        toml::from_str(&text).map_err(|e| ConfigError::Parse {
            path: path.to_owned(),
            message: e.message().to_owned(),
        })
    }

    /// Writes the file atomically (temporary file + rename), creating the
    /// parent directories. On Unix the file gets mode `0600` and new
    /// directories `0700`.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Io`].
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let io = |source| ConfigError::Io {
            path: path.to_owned(),
            source,
        };
        let text = toml::to_string_pretty(self).map_err(|e| ConfigError::Parse {
            path: path.to_owned(),
            message: e.to_string(),
        })?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            create_private_dir(dir).map_err(io)?;
        }
        let file_name = path.file_name().map_or_else(
            || "config.toml".into(),
            |n| n.to_string_lossy().into_owned(),
        );
        let tmp = path.with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));
        let result = (|| {
            let mut file = open_private(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result.map_err(io)
    }

    /// The name of the profile to use: the explicit one, else
    /// `default_profile`, else [`DEFAULT_PROFILE`].
    #[must_use]
    pub fn profile_name(&self, explicit: Option<&str>) -> String {
        explicit
            .or(self.default_profile.as_deref())
            .unwrap_or(DEFAULT_PROFILE)
            .to_owned()
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(unix)]
fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    // The mode above only applies to new files: enforce it on a leftover one.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::create(path)
}

/// The configuration file path: `explicit` (from `--config` /
/// `ZEFIR_CLI_CONFIG`), else `$XDG_CONFIG_HOME/zefir/config.toml`, else
/// `$HOME/.config/zefir/config.toml`.
///
/// # Errors
///
/// Returns [`ConfigError::NoPath`] when none of them is available.
pub fn config_path(explicit: Option<&Path>) -> Result<PathBuf, ConfigError> {
    default_path(
        explicit,
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

fn default_path(
    explicit: Option<&Path>,
    xdg: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Result<PathBuf, ConfigError> {
    if let Some(path) = explicit {
        return Ok(path.to_owned());
    }
    if let Some(xdg) = xdg.filter(|p| p.is_absolute()) {
        return Ok(xdg.join("zefir").join("config.toml"));
    }
    home.filter(|p| !p.as_os_str().is_empty())
        .map(|home| home.join(".config").join("zefir").join("config.toml"))
        .ok_or(ConfigError::NoPath)
}

/// Where the effective token came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenSource {
    /// `--token` or `ZEFIR_TOKEN`.
    Override,
    /// The profile in the configuration file.
    Profile,
    /// No token: requests are sent unauthenticated.
    None,
}

/// The connection settings after applying overrides to the profile.
#[derive(Debug, Clone)]
pub struct Resolved {
    /// The profile name.
    pub profile: String,
    /// The configuration file path.
    pub path: PathBuf,
    /// The server URL.
    pub url: String,
    /// The API token.
    pub token: Option<String>,
    /// Where [`Resolved::token`] came from.
    pub token_source: TokenSource,
}

/// Command-line / environment overrides of the profile.
#[derive(Debug, Clone, Default)]
pub struct Overrides<'a> {
    /// `--config` / `ZEFIR_CLI_CONFIG`.
    pub config: Option<&'a Path>,
    /// `--profile` / `ZEFIR_PROFILE`.
    pub profile: Option<&'a str>,
    /// `--url` / `ZEFIR_URL`.
    pub url: Option<&'a str>,
    /// `--token` / `ZEFIR_TOKEN`.
    pub token: Option<&'a str>,
}

/// Loads the configuration and applies the overrides.
///
/// # Errors
///
/// Returns a [`ConfigError`] when the file is unreadable or no URL is known.
pub fn resolve(overrides: &Overrides<'_>) -> Result<Resolved, ConfigError> {
    let path = config_path(overrides.config)?;
    // A broken or missing file does not matter when everything is overridden.
    let file = if overrides.url.is_some() && overrides.token.is_some() {
        ConfigFile::load(&path).unwrap_or_default()
    } else {
        ConfigFile::load(&path)?
    };
    let profile = file.profile_name(overrides.profile);
    let stored = file.profiles.get(&profile).cloned().unwrap_or_default();
    let url = overrides
        .url
        .map(str::to_owned)
        .or(stored.url)
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| ConfigError::NoUrl {
            profile: profile.clone(),
        })?;
    let (token, token_source) = match (overrides.token, stored.token) {
        (Some(t), _) if !t.is_empty() => (Some(t.to_owned()), TokenSource::Override),
        (_, Some(t)) if !t.is_empty() => (Some(t), TokenSource::Profile),
        _ => (None, TokenSource::None),
    };
    Ok(Resolved {
        profile,
        path,
        url,
        token,
        token_source,
    })
}

/// Masks a token for display: `zft_…` followed by its last 4 characters.
#[must_use]
pub fn mask_token(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() <= 12 {
        return "********".to_owned();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    let prefix = if token.starts_with("zft_") {
        "zft_"
    } else {
        ""
    };
    format!("{prefix}********{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_the_file() {
        let explicit = Path::new("/etc/zefir.toml");
        assert_eq!(
            default_path(Some(explicit), None, None).unwrap(),
            PathBuf::from("/etc/zefir.toml")
        );
        assert_eq!(
            default_path(None, Some("/xdg".into()), Some("/home/u".into())).unwrap(),
            PathBuf::from("/xdg/zefir/config.toml")
        );
        assert_eq!(
            default_path(None, Some("relative".into()), Some("/home/u".into())).unwrap(),
            PathBuf::from("/home/u/.config/zefir/config.toml")
        );
        assert!(matches!(
            default_path(None, None, None),
            Err(ConfigError::NoPath)
        ));
    }

    #[test]
    fn saves_and_loads_privately() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("zefir").join("config.toml");
        assert_eq!(ConfigFile::load(&path).unwrap(), ConfigFile::default());

        let mut file = ConfigFile {
            default_profile: Some("prod".into()),
            ..ConfigFile::default()
        };
        file.profiles.insert(
            "prod".into(),
            Profile {
                url: Some("https://zefir.example.com".into()),
                token: Some("zft_secret".into()),
            },
        );
        file.save(&path).unwrap();
        assert_eq!(ConfigFile::load(&path).unwrap(), file);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("default_profile = \"prod\""), "{text}");
        assert!(text.contains("[profiles.prod]"), "{text}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
    }

    #[test]
    fn rejects_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "profiles = 3").unwrap();
        assert!(matches!(
            ConfigFile::load(&path),
            Err(ConfigError::Parse { .. })
        ));
    }

    #[test]
    fn resolves_overrides_over_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "default_profile = \"prod\"\n[profiles.prod]\nurl = \"https://prod\"\ntoken = \"zft_prod\"\n\
             [profiles.dev]\nurl = \"http://dev\"\n",
        )
        .unwrap();
        let base = Overrides {
            config: Some(&path),
            ..Overrides::default()
        };

        let r = resolve(&base).unwrap();
        assert_eq!(
            (r.profile.as_str(), r.url.as_str()),
            ("prod", "https://prod")
        );
        assert_eq!(r.token.as_deref(), Some("zft_prod"));
        assert_eq!(r.token_source, TokenSource::Profile);

        let r = resolve(&Overrides {
            profile: Some("dev"),
            ..base.clone()
        })
        .unwrap();
        assert_eq!(r.url, "http://dev");
        assert_eq!(r.token_source, TokenSource::None);

        let r = resolve(&Overrides {
            url: Some("http://other"),
            token: Some("zft_flag"),
            ..base.clone()
        })
        .unwrap();
        assert_eq!(r.url, "http://other");
        assert_eq!(r.token.as_deref(), Some("zft_flag"));
        assert_eq!(r.token_source, TokenSource::Override);

        let err = resolve(&Overrides {
            profile: Some("missing"),
            ..base
        })
        .unwrap_err();
        assert!(matches!(err, ConfigError::NoUrl { .. }));
    }

    #[test]
    fn masks_tokens() {
        assert_eq!(mask_token("zft_abcdefghijklmnop"), "zft_********mnop");
        assert_eq!(mask_token("short"), "********");
    }
}
