//! How a client connects to a service (a database, a cache, a broker): the
//! parts of its connection URL, without the password.
//!
//! Control Plane metadata, set by the service catalog: agents never receive
//! it. The password itself stays a sealed secret; [`ServiceConnection`] only
//! names the secrets that hold it and the full URL.

use std::fmt::Write as _;
use std::num::NonZeroU16;

use crate::{EnvKey, ServiceName, ValidationError};

/// The placeholder shown instead of the password in [`ServiceConnection::display_url`].
pub const PASSWORD_PLACEHOLDER: &str = "<password>";

/// The parts of a service's connection URL
/// (`scheme://username:password@host:port/database?params`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConnection {
    /// URL scheme (`postgresql`, `mysql`, `redis`, `mongodb`, `amqp`, ...).
    pub scheme: String,
    /// User name, if the service authenticates one.
    pub username: Option<String>,
    /// The port clients connect to (not necessarily the probed or public port).
    pub port: NonZeroU16,
    /// Database (URL path), if any.
    pub database: Option<String>,
    /// Query string without the `?` (for example `authSource=admin`).
    pub params: Option<String>,
    /// Key of the service secret holding the password.
    pub password_secret: Option<EnvKey>,
    /// Key of the project secret holding the full URL, which any service of the
    /// project can receive by listing the key in its secrets.
    pub url_secret: Option<EnvKey>,
}

impl ServiceConnection {
    /// Checks the scheme, user name, database and parameters.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] for a scheme that is not lowercase
    /// `[a-z][a-z0-9+.-]*`, or a user name, database or parameter string that is
    /// empty, longer than 128 characters or contains whitespace, `@`, `/` (user
    /// name only), `?` or `#`.
    pub fn validate(&self) -> Result<(), ValidationError> {
        let invalid = |what: &'static str, value: &str, reason: &str| {
            Err(ValidationError::new(what, value, reason))
        };
        let scheme_ok = self.scheme.len() <= 32
            && self.scheme.starts_with(|c: char| c.is_ascii_lowercase())
            && self
                .scheme
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+.-".contains(&b));
        if !scheme_ok {
            return invalid(
                "connection scheme",
                &self.scheme,
                "must be lowercase letters, digits, `+`, `.` or `-`",
            );
        }
        let parts = [
            ("connection user", self.username.as_deref(), "@/?#:"),
            ("connection database", self.database.as_deref(), "@?#"),
            ("connection params", self.params.as_deref(), "@#"),
        ];
        for (what, value, forbidden) in parts {
            let Some(value) = value else { continue };
            if value.is_empty()
                || value.len() > 128
                || value
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || forbidden.contains(c))
            {
                return invalid(what, value, "must be 1-128 URL-safe characters");
            }
        }
        Ok(())
    }

    /// The URL with `password` (percent-encoded) for `host`, the name the
    /// service is reached by (its service name inside the project network).
    #[must_use]
    pub fn url(&self, host: &ServiceName, password: Option<&str>) -> String {
        self.render(host.as_str(), password.map(encode_userinfo))
    }

    /// The URL with [`PASSWORD_PLACEHOLDER`] instead of the password: safe to
    /// show and copy.
    #[must_use]
    pub fn display_url(&self, host: &ServiceName) -> String {
        let placeholder = self
            .password_secret
            .as_ref()
            .map(|_| PASSWORD_PLACEHOLDER.to_owned());
        self.render(host.as_str(), placeholder)
    }

    fn render(&self, host: &str, password: Option<String>) -> String {
        let mut url = format!("{}://", self.scheme);
        match (&self.username, password) {
            (Some(user), Some(password)) => {
                let _ = write!(url, "{}:{password}@", encode_userinfo(user));
            }
            (Some(user), None) => {
                let _ = write!(url, "{}@", encode_userinfo(user));
            }
            (None, Some(password)) => {
                let _ = write!(url, ":{password}@");
            }
            (None, None) => {}
        }
        let _ = write!(url, "{host}:{}", self.port);
        if let Some(database) = &self.database {
            let _ = write!(url, "/{database}");
        }
        if let Some(params) = &self.params {
            let _ = write!(url, "?{params}");
        }
        url
    }
}

/// Percent-encodes everything but RFC 3986 unreserved characters, so any
/// user name or password is safe inside the userinfo of a URL.
fn encode_userinfo(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn postgres() -> ServiceConnection {
        ServiceConnection {
            scheme: "postgresql".into(),
            username: Some("app".into()),
            port: NonZeroU16::new(5432).unwrap(),
            database: Some("app".into()),
            params: None,
            password_secret: Some(EnvKey::new("POSTGRES_PASSWORD").unwrap()),
            url_secret: Some(EnvKey::new("DB_URL").unwrap()),
        }
    }

    fn host() -> ServiceName {
        ServiceName::new("db").unwrap()
    }

    #[test]
    fn renders_the_url_with_and_without_the_password() {
        let c = postgres();
        assert_eq!(
            c.url(&host(), Some("s3cret")),
            "postgresql://app:s3cret@db:5432/app"
        );
        assert_eq!(
            c.display_url(&host()),
            "postgresql://app:<password>@db:5432/app"
        );
    }

    #[test]
    fn encodes_reserved_characters_of_the_userinfo() {
        let c = postgres();
        assert_eq!(
            c.url(&host(), Some("p@ss:w/rd%")),
            "postgresql://app:p%40ss%3Aw%2Frd%25@db:5432/app"
        );
    }

    #[test]
    fn optional_parts_are_left_out() {
        let c = ServiceConnection {
            scheme: "redis".into(),
            username: None,
            port: NonZeroU16::new(6379).unwrap(),
            database: None,
            params: None,
            password_secret: None,
            url_secret: None,
        };
        assert_eq!(c.display_url(&host()), "redis://db:6379");
        assert_eq!(c.url(&host(), Some("x")), "redis://:x@db:6379");
        let c = ServiceConnection {
            username: Some("admin".into()),
            params: Some("authSource=admin".into()),
            ..c
        };
        assert_eq!(
            c.url(&host(), None),
            "redis://admin@db:6379?authSource=admin"
        );
    }

    #[test]
    fn validation_rejects_unsafe_parts() {
        assert!(postgres().validate().is_ok());
        for bad in [
            ServiceConnection {
                scheme: "Postgres".into(),
                ..postgres()
            },
            ServiceConnection {
                scheme: String::new(),
                ..postgres()
            },
            ServiceConnection {
                username: Some("a@b".into()),
                ..postgres()
            },
            ServiceConnection {
                username: Some(String::new()),
                ..postgres()
            },
            ServiceConnection {
                database: Some("a b".into()),
                ..postgres()
            },
            ServiceConnection {
                params: Some("x#y".into()),
                ..postgres()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }
}
