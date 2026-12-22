//! Addresses of services (`<project>/<service>`), secret scopes
//! (`<project>[/<service>]`) and rollout targets (`node=<name>`, `tag=<tag>`).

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

/// One `--target` of a deploy or rollback: it narrows the rollout to some of
/// the nodes the service's placement selects (never widens it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RolloutTarget {
    /// `node=<name>`: keep the node with this name (several `node=` keep any
    /// of them).
    Node(String),
    /// `tag=<tag>`: keep the nodes carrying this tag (several `tag=` keep the
    /// nodes carrying all of them).
    Tag(String),
}

impl RolloutTarget {
    /// The API's `targets` object (`{"nodes": [...], "tags": [...]}`) of a
    /// list of targets, `None` for no target (every placed node).
    #[must_use]
    pub fn to_json(targets: &[Self]) -> Option<serde_json::Value> {
        if targets.is_empty() {
            return None;
        }
        let mut nodes = Vec::new();
        let mut tags = Vec::new();
        for target in targets {
            match target {
                Self::Node(name) => nodes.push(name.clone()),
                Self::Tag(tag) => tags.push(tag.clone()),
            }
        }
        Some(serde_json::json!({ "nodes": nodes, "tags": tags }))
    }
}

impl fmt::Display for RolloutTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Node(name) => write!(f, "node={name}"),
            Self::Tag(tag) => write!(f, "tag={tag}"),
        }
    }
}

impl FromStr for RolloutTarget {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once('=') {
            Some(("node", name)) if valid_part(name) => Ok(Self::Node(name.to_owned())),
            Some(("tag", tag)) if valid_part(tag) => Ok(Self::Tag(tag.to_owned())),
            _ => Err(format!(
                "expected node=<name> or tag=<tag> (for example node=edge-1), got {s:?}"
            )),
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

    #[test]
    fn parses_rollout_targets() {
        let targets: Vec<RolloutTarget> = ["node=edge-1", "tag=eu", "node=edge-2"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(targets[0], RolloutTarget::Node("edge-1".into()));
        assert_eq!(targets[1].to_string(), "tag=eu");
        assert_eq!(
            RolloutTarget::to_json(&targets),
            Some(serde_json::json!({ "nodes": ["edge-1", "edge-2"], "tags": ["eu"] }))
        );
        assert_eq!(RolloutTarget::to_json(&[]), None);
        for bad in ["edge-1", "node=", "zone=eu", "tag=a b", "=x"] {
            assert!(bad.parse::<RolloutTarget>().is_err(), "{bad:?} accepted");
        }
    }
}
