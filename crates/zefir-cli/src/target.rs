//! Addresses of services (`<project>/<service>`) and secret scopes
//! (`<project>[/<service>]`).

use std::fmt;
use std::str::FromStr;

/// A service addressed as `<project>/<service>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRef {
    /// Project name.
    pub project: String,
    /// Service name.
    pub service: String,
}

impl ServiceRef {
    /// The API path segments of the service:
    /// `["projects", project, "services", service]`.
    #[must_use]
    pub fn segments(&self) -> Vec<&str> {
        vec!["projects", &self.project, "services", &self.service]
    }
}

impl fmt::Display for ServiceRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.project, self.service)
    }
}

fn valid_part(part: &str) -> bool {
    !part.is_empty() && !part.chars().any(|c| c == '/' || c.is_whitespace())
}

impl FromStr for ServiceRef {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once('/') {
            Some((project, service)) if valid_part(project) && valid_part(service) => Ok(Self {
                project: project.to_owned(),
                service: service.to_owned(),
            }),
            _ => Err(format!(
                "expected <project>/<service> (for example shop/api), got {s:?}"
            )),
        }
    }
}

/// Where a secret lives: a project, or one service of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretScope {
    /// `<project>`: shared by every service of the project.
    Project(String),
    /// `<project>/<service>`: overrides the project secret with the same key.
    Service(ServiceRef),
}

impl SecretScope {
    /// The API path segments of the scope's `secrets` collection.
    #[must_use]
    pub fn segments(&self) -> Vec<&str> {
        let mut segments = match self {
            Self::Project(project) => vec!["projects", project.as_str()],
            Self::Service(service) => service.segments(),
        };
        segments.push("secrets");
        segments
    }
}

impl fmt::Display for SecretScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Project(project) => f.write_str(project),
            Self::Service(service) => service.fmt(f),
        }
    }
}

impl FromStr for SecretScope {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.contains('/') {
            s.parse().map(Self::Service)
        } else if valid_part(s) {
            Ok(Self::Project(s.to_owned()))
        } else {
            Err(format!(
                "expected <project> or <project>/<service>, got {s:?}"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_project_and_service() {
        let r: ServiceRef = "shop/api".parse().unwrap();
        assert_eq!(r.project, "shop");
        assert_eq!(r.service, "api");
        assert_eq!(r.to_string(), "shop/api");
        assert_eq!(r.segments(), ["projects", "shop", "services", "api"]);
    }

    #[test]
    fn rejects_malformed_service_refs() {
        for bad in ["shop", "shop/", "/api", "a/b/c", "", "sh op/api"] {
            assert!(bad.parse::<ServiceRef>().is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn parses_secret_scopes() {
        assert_eq!(
            "shop".parse::<SecretScope>().unwrap(),
            SecretScope::Project("shop".into())
        );
        let scope: SecretScope = "shop/api".parse().unwrap();
        assert_eq!(
            scope.segments(),
            ["projects", "shop", "services", "api", "secrets"]
        );
        assert_eq!(
            SecretScope::Project("shop".into()).segments(),
            ["projects", "shop", "secrets"]
        );
        assert!("shop/".parse::<SecretScope>().is_err());
        assert!("".parse::<SecretScope>().is_err());
    }
}
