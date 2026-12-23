//! Private container registry credentials.
//!
//! The Control Plane stores one [`RegistryCredential`] per registry host, its
//! password sealed like a secret. A deployment carries the plaintext
//! [`RegistryAuth`] of the image's registry ([`ImageRef::registry_host`]) to the
//! agent, which hands it to the container runtime for the pull and never
//! stores it.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use crate::{
    ImageRef, RegistryCredentialId, SealedSecret, SecretValue, Timestamp, ValidationError,
};

/// The registry Docker uses for references without a registry host
/// (`nginx`, `traefik/whoami`).
pub const DOCKER_HUB: &str = "docker.io";

/// Other names of Docker Hub, normalized to [`DOCKER_HUB`].
const DOCKER_HUB_ALIASES: [&str; 3] = [
    "index.docker.io",
    "registry-1.docker.io",
    "registry.hub.docker.com",
];

/// Longest accepted username, in bytes.
pub const MAX_REGISTRY_USERNAME_LEN: usize = 256;
/// Longest accepted password or token, in bytes.
pub const MAX_REGISTRY_PASSWORD_LEN: usize = 4096;

/// A normalized registry host: `host[:port]`, lowercase (`ghcr.io`,
/// `registry.example.com:5000`, `127.0.0.1:5000`, `[::1]:5000`, `docker.io`).
///
/// [`RegistryHost::new`] accepts what people paste: an `http://` or `https://`
/// scheme and a trailing path are dropped, so the key `docker login` writes for
/// Docker Hub (`https://index.docker.io/v1/`) becomes `docker.io`. The other
/// names of Docker Hub (`index.docker.io`, `registry-1.docker.io`,
/// `registry.hub.docker.com`) normalize to `docker.io`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RegistryHost(String);

impl RegistryHost {
    /// Validates and normalizes a registry host.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `value` is not a hostname or IP
    /// address with an optional port.
    pub fn new(value: impl AsRef<str>) -> Result<Self, ValidationError> {
        let raw = value.as_ref();
        let err = |reason: &str| Err(ValidationError::new("registry host", raw, reason));
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        let without_scheme = lower
            .strip_prefix("https://")
            .or_else(|| lower.strip_prefix("http://"))
            .unwrap_or(&lower);
        let authority = without_scheme
            .split_once('/')
            .map_or(without_scheme, |(authority, _path)| authority);
        if authority.is_empty() {
            return err("must not be empty");
        }
        if authority.len() > 255 {
            return err("must be at most 255 characters");
        }
        if authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '@')
        {
            return err("must be a host name with an optional port");
        }
        let (host, port) = match split_port(authority) {
            Ok(parts) => parts,
            Err(reason) => return err(reason),
        };
        if let Some(port) = port {
            match port.parse::<u16>() {
                Ok(p) if p > 0 && !port.starts_with('0') => {}
                _ => return err("the port must be a number from 1 to 65535"),
            }
        }
        if let Some(literal) = host.strip_prefix('[') {
            let Some(address) = literal.strip_suffix(']') else {
                return err("an IPv6 address must be enclosed in brackets");
            };
            if address.parse::<Ipv6Addr>().is_err() {
                return err("is not a valid IPv6 address");
            }
        } else if host.parse::<Ipv4Addr>().is_err() && !is_dns_name(host) {
            return err("must be a host name (letters, digits, '-' and '.') or an IP address");
        }
        if port.is_none() && DOCKER_HUB_ALIASES.contains(&host) {
            return Ok(Self(DOCKER_HUB.to_owned()));
        }
        Ok(Self(authority.to_owned()))
    }

    /// Docker Hub (`docker.io`).
    #[must_use]
    pub fn docker_hub() -> Self {
        Self(DOCKER_HUB.to_owned())
    }

    /// The host as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The registry an image is pulled from, by Docker's rule: the first
    /// path component of the reference is a registry when it contains `.` or
    /// `:` or is `localhost`; otherwise the image is on Docker Hub. `None`
    /// when that component is not a valid registry host (no credential can
    /// match it).
    #[must_use]
    pub fn of_image(image: &ImageRef) -> Option<Self> {
        let name = image.repository();
        match name.split_once('/') {
            Some((first, _rest))
                if first.contains('.') || first.contains(':') || first == "localhost" =>
            {
                Self::new(first).ok()
            }
            _ => Some(Self::docker_hub()),
        }
    }
}

/// Splits `host[:port]` (or `[v6]:port`) into its parts.
fn split_port(authority: &str) -> Result<(&str, Option<&str>), &'static str> {
    if authority.starts_with('[') {
        return match authority.split_once(']') {
            Some((_, "")) => Ok((authority, None)),
            Some((_, rest)) => match rest.strip_prefix(':') {
                Some(port) => Ok((&authority[..authority.len() - rest.len()], Some(port))),
                None => Err("unexpected characters after the IPv6 address"),
            },
            None => Err("an IPv6 address must be enclosed in brackets"),
        };
    }
    match authority.split_once(':') {
        Some((_, port)) if port.contains(':') => {
            Err("an IPv6 address must be enclosed in brackets")
        }
        Some((host, port)) => Ok((host, Some(port))),
        None => Ok((authority, None)),
    }
}

/// `true` for DNS names, single-label names (`localhost`) included.
fn is_dns_name(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

impl fmt::Display for RegistryHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for RegistryHost {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// Checks a registry username: not empty, at most
/// [`MAX_REGISTRY_USERNAME_LEN`] bytes, no control characters and no `:`
/// (HTTP basic authentication cannot carry it).
///
/// # Errors
///
/// Returns a [`ValidationError`] naming the problem.
pub fn validate_registry_username(username: &str) -> Result<(), ValidationError> {
    let err = |reason: &str| Err(ValidationError::new("registry username", username, reason));
    if username.trim().is_empty() {
        return err("must not be empty");
    }
    if username.len() > MAX_REGISTRY_USERNAME_LEN {
        return err("must be at most 256 bytes");
    }
    if username.chars().any(|c| c.is_control() || c == ':') {
        return err("must not contain control characters or ':'");
    }
    Ok(())
}

/// Checks a registry password or token: not empty and at most
/// [`MAX_REGISTRY_PASSWORD_LEN`] bytes. The error never shows the value.
///
/// # Errors
///
/// Returns a [`ValidationError`] naming the problem.
pub fn validate_registry_password(password: &SecretValue) -> Result<(), ValidationError> {
    let err = |reason: &str| {
        Err(ValidationError::new(
            "registry password",
            "<redacted>",
            reason,
        ))
    };
    let bytes = password.expose();
    if bytes.is_empty() {
        return err("must not be empty");
    }
    if bytes.len() > MAX_REGISTRY_PASSWORD_LEN {
        return err("must be at most 4096 bytes");
    }
    if std::str::from_utf8(bytes).is_err() {
        return err("must be UTF-8 text");
    }
    Ok(())
}

/// A stored registry credential: the password is sealed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryCredential {
    /// Identifier.
    pub id: RegistryCredentialId,
    /// The registry it authenticates to (unique).
    pub host: RegistryHost,
    /// The registry account.
    pub username: String,
    /// The sealed password or token.
    pub sealed: SealedSecret,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last update time.
    pub updated_at: Timestamp,
}

impl RegistryCredential {
    /// The associated data that binds a sealed password to its host and
    /// username, so a ciphertext copied to another row fails to open.
    #[must_use]
    pub fn associated_data(host: &RegistryHost, username: &str) -> Vec<u8> {
        format!("zefir:registry:v1:{host}:{username}").into_bytes()
    }
}

/// The plaintext credential of one registry, handed to the container runtime
/// for a pull. `Debug` never shows the password; its memory is zeroed on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistryAuth {
    /// The registry.
    pub host: RegistryHost,
    /// The account.
    pub username: String,
    /// The password or token.
    pub password: SecretValue,
}

impl RegistryAuth {
    /// `true` when this credential is for the registry `image` is pulled from.
    #[must_use]
    pub fn matches(&self, image: &ImageRef) -> bool {
        RegistryHost::of_image(image).is_some_and(|host| host == self.host)
    }
}

impl fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryAuth")
            .field("host", &self.host)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(raw: &str) -> String {
        RegistryHost::new(raw).unwrap().to_string()
    }

    #[test]
    fn hosts_are_normalized() {
        for (raw, normalized) in [
            ("ghcr.io", "ghcr.io"),
            ("GHCR.IO", "ghcr.io"),
            ("  ghcr.io  ", "ghcr.io"),
            ("https://ghcr.io", "ghcr.io"),
            ("http://ghcr.io/", "ghcr.io"),
            ("HTTPS://ghcr.io/v2/", "ghcr.io"),
            ("registry.example.com:5000", "registry.example.com:5000"),
            ("localhost", "localhost"),
            ("localhost:5000", "localhost:5000"),
            ("127.0.0.1:5000", "127.0.0.1:5000"),
            ("[::1]:5000", "[::1]:5000"),
            ("[::1]", "[::1]"),
            ("registry", "registry"),
            ("docker.io", "docker.io"),
            ("index.docker.io", "docker.io"),
            ("registry-1.docker.io", "docker.io"),
            ("registry.hub.docker.com", "docker.io"),
            ("https://index.docker.io/v1/", "docker.io"),
            // With a port it is another endpoint: kept as typed.
            ("index.docker.io:443", "index.docker.io:443"),
        ] {
            assert_eq!(host(raw), normalized, "{raw}");
        }
    }

    #[test]
    fn malformed_hosts_are_rejected() {
        for bad in [
            "",
            "   ",
            "https://",
            "/ghcr.io",
            "ghcr io",
            "user@ghcr.io",
            "ghcr.io:",
            "ghcr.io:0",
            "ghcr.io:65536",
            "ghcr.io:05000",
            "ghcr.io:http",
            "-ghcr.io",
            "ghcr-.io",
            "ghcr..io",
            "ghcr_io.com",
            "::1",
            "[::1",
            "[::1]x",
            "[nope]:5000",
            "ghcr.io\nx",
        ] {
            assert!(RegistryHost::new(bad).is_err(), "{bad:?} should be invalid");
        }
        assert!(RegistryHost::new("a".repeat(256)).is_err());
    }

    #[test]
    fn images_are_pulled_from_their_registry() {
        for (image, registry) in [
            ("nginx", "docker.io"),
            ("nginx:1.27", "docker.io"),
            ("library/nginx", "docker.io"),
            ("traefik/whoami:v1.10", "docker.io"),
            ("docker.io/library/nginx", "docker.io"),
            ("index.docker.io/library/nginx:1", "docker.io"),
            ("registry-1.docker.io/acme/app", "docker.io"),
            ("ghcr.io/acme/api:1.2.3", "ghcr.io"),
            ("GHCR.io/acme/api", "ghcr.io"),
            ("ghcr.io/acme/api@sha256:abcd", "ghcr.io"),
            ("ghcr.io/acme/api:1@sha256:abcd", "ghcr.io"),
            (
                "registry.example.com:5000/team/app:2",
                "registry.example.com:5000",
            ),
            ("localhost/app", "localhost"),
            ("localhost:5000/app", "localhost:5000"),
            ("127.0.0.1:5000/zefir-test/app:1", "127.0.0.1:5000"),
            ("postgres@sha256:0123abcd", "docker.io"),
        ] {
            let image = ImageRef::new(image).unwrap();
            assert_eq!(
                RegistryHost::of_image(&image).unwrap().as_str(),
                registry,
                "{image}"
            );
            assert_eq!(image.registry_host().unwrap().as_str(), registry);
        }
        // A first component that looks like a registry but is not a valid host.
        let odd = ImageRef::new("bad_host.example/app").unwrap();
        assert_eq!(RegistryHost::of_image(&odd), None);
    }

    #[test]
    fn a_credential_matches_only_its_registry() {
        let auth = |host: &str| RegistryAuth {
            host: RegistryHost::new(host).unwrap(),
            username: "bot".into(),
            password: SecretValue::new("token"),
        };
        let image = |r: &str| ImageRef::new(r).unwrap();
        assert!(auth("ghcr.io").matches(&image("ghcr.io/acme/api:1")));
        assert!(!auth("ghcr.io").matches(&image("nginx")));
        assert!(!auth("ghcr.io").matches(&image("ghcr.io.evil.com/acme/api")));
        assert!(auth("docker.io").matches(&image("nginx")));
        assert!(auth("index.docker.io").matches(&image("docker.io/library/nginx")));
        assert!(!auth("localhost:5000").matches(&image("localhost:5001/app")));
    }

    #[test]
    fn usernames_are_checked() {
        for ok in ["acme-bot", "user@example.com", "AWS", "a b"] {
            assert!(validate_registry_username(ok).is_ok(), "{ok}");
        }
        for bad in ["", "  ", "a:b", "a\nb", "a\u{0}b"] {
            assert!(validate_registry_username(bad).is_err(), "{bad:?}");
        }
        assert!(validate_registry_username(&"u".repeat(257)).is_err());
        assert!(validate_registry_username(&"u".repeat(256)).is_ok());
    }

    #[test]
    fn passwords_are_checked_without_showing_them() {
        assert!(validate_registry_password(&SecretValue::new("ghp_x")).is_ok());
        assert!(validate_registry_password(&SecretValue::new("")).is_err());
        assert!(validate_registry_password(&SecretValue::new(vec![0xff, 0xfe])).is_err());
        assert!(validate_registry_password(&SecretValue::new("p".repeat(4097))).is_err());
        let err = validate_registry_password(&SecretValue::new("p".repeat(4097))).unwrap_err();
        assert!(!err.to_string().contains("pppp"));
    }

    #[test]
    fn associated_data_binds_host_and_username() {
        let ghcr = RegistryHost::new("ghcr.io").unwrap();
        let hub = RegistryHost::docker_hub();
        assert_ne!(
            RegistryCredential::associated_data(&ghcr, "bot"),
            RegistryCredential::associated_data(&hub, "bot")
        );
        assert_ne!(
            RegistryCredential::associated_data(&ghcr, "bot"),
            RegistryCredential::associated_data(&ghcr, "other")
        );
        assert_eq!(
            RegistryCredential::associated_data(&ghcr, "bot"),
            b"zefir:registry:v1:ghcr.io:bot".to_vec()
        );
    }

    #[test]
    fn the_password_is_never_printed() {
        let auth = RegistryAuth {
            host: RegistryHost::new("ghcr.io").unwrap(),
            username: "bot".into(),
            password: SecretValue::new("ghp_supersecret"),
        };
        let shown = format!("{auth:?}");
        assert!(!shown.contains("ghp_supersecret"));
        assert!(shown.contains("bot") && shown.contains("ghcr.io"));
    }
}
