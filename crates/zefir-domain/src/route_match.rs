//! What a domain of a service matches: a host, or a path below a host.

use std::cmp::Reverse;
use std::fmt;
use std::str::FromStr;

use crate::{Hostname, ValidationError};

/// The capability an agent advertises in its `Hello` when it can route domains
/// with a path. An older agent ignores them: it would not serve them at all.
pub const PATH_ROUTING_CAPABILITY: &str = "path-routing";

/// The path prefix of a domain such as `shop.example/api`: `/api` stands for
/// `/api` itself and everything below `/api/`, never for `/apix`.
///
/// Paths are normalized to lowercase without a trailing slash, because the proxy
/// ignores case when it matches them: `/API` and `/api` are the same path and
/// cannot belong to two services. Only characters that need no encoding and mean
/// nothing to the proxy are allowed, so a path always matches what it says.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RoutePath(String);

impl RoutePath {
    /// The longest path accepted.
    pub const MAX_LEN: usize = 200;

    /// Validates, normalizes and wraps a path.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `value` is not `/` followed by segments of
    /// letters, digits, `.`, `_`, `~` and `-`, or if it is just `/` (the whole
    /// host, which is a domain without a path).
    pub fn new(value: impl AsRef<str>) -> Result<Self, ValidationError> {
        let raw = value.as_ref();
        let err = |reason: String| Err(ValidationError::new("path", raw, reason));
        let Some(rest) = raw.strip_prefix('/') else {
            return err("must start with `/`".to_owned());
        };
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        if raw.len() > Self::MAX_LEN {
            return err(format!("must be at most {} characters", Self::MAX_LEN));
        }
        if rest.is_empty() {
            return err("must name at least one segment".to_owned());
        }
        for segment in rest.split('/') {
            if segment.is_empty() {
                return err("must not contain `//`".to_owned());
            }
            if let Some(bad) = segment
                .chars()
                .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '-')))
            {
                return err(format!(
                    "may only contain letters, digits, `.`, `_`, `~`, `-` and `/`, not `{bad}`"
                ));
            }
            if segment.bytes().all(|b| b == b'.') {
                return err(format!("must not contain the segment `{segment}`"));
            }
        }
        Ok(Self(format!("/{}", rest.to_ascii_lowercase())))
    }

    /// Returns the path as a string slice: with its leading slash, without a
    /// trailing one.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RoutePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for RoutePath {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// What a domain matches, written `host` or `host/path`.
///
/// The order is the one of specificity: exact hosts before wildcards, then
/// longer paths first. The first match of a sorted list that covers a request is
/// therefore the most specific one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RouteMatch {
    /// The host.
    pub host: Hostname,
    /// The path below it; `None` is the whole host.
    pub path: Option<RoutePath>,
}

impl RouteMatch {
    fn rank(&self) -> impl Ord + '_ {
        (
            self.host.is_wildcard(),
            Reverse(self.path.as_ref().map_or(0, |p| p.as_str().len())),
            &self.host,
            &self.path,
        )
    }
}

impl Ord for RouteMatch {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank().cmp(&other.rank())
    }
}

impl PartialOrd for RouteMatch {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl From<Hostname> for RouteMatch {
    /// The whole host.
    fn from(host: Hostname) -> Self {
        Self { host, path: None }
    }
}

impl fmt::Display for RouteMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.host)?;
        self.path
            .as_ref()
            .map_or(Ok(()), |path| write!(f, "{path}"))
    }
}

impl FromStr for RouteMatch {
    type Err = ValidationError;

    /// Parses `host` or `host/path`; `host/` is the whole host.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.contains("://") {
            return Err(ValidationError::new(
                "domain",
                s,
                "must be `host` or `host/path`, without a scheme",
            ));
        }
        let (host, path) = s.find('/').map_or((s, ""), |at| s.split_at(at));
        Ok(Self {
            host: Hostname::new(host)?,
            path: match path {
                "" | "/" => None,
                path => Some(RoutePath::new(path)?),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: &str) -> RouteMatch {
        value.parse().unwrap()
    }

    #[test]
    fn paths_are_normalized() {
        for (raw, path) in [
            ("/api", "/api"),
            ("/api/", "/api"),
            ("/API/V2", "/api/v2"),
            ("/.well-known/x_y~z-1.json", "/.well-known/x_y~z-1.json"),
            ("/a..b/...c", "/a..b/...c"),
        ] {
            let parsed = RoutePath::new(raw).unwrap();
            assert_eq!(parsed.as_str(), path);
            assert_eq!(parsed.to_string().parse(), Ok(parsed));
        }
        assert!(RoutePath::new(format!("/{}", "a".repeat(199))).is_ok());
    }

    #[test]
    fn paths_that_would_match_something_else_are_refused() {
        let long = format!("/{}", "a".repeat(200));
        for bad in [
            "", "/", "api", "//", "//api", "/api//", "/a//b", "/.", "/..", "/a/../b", "/a/./b",
            "/...", "/api*", "/*", "/a%2fb", "/%61", "/{x}", "/a?b", "/a#b", "/a b", "/a;b",
            "/a:b", "/a\\b", "/a\n", "/café", &long,
        ] {
            assert!(RoutePath::new(bad).is_err(), "{bad:?} should be invalid");
        }
        let err = RoutePath::new("/a/%61").unwrap_err();
        assert!(err.reason.contains("not `%`"), "{err}");
    }

    #[test]
    fn matches_are_hosts_or_hosts_with_a_path() {
        for (raw, printed) in [
            ("Shop.Example", "shop.example"),
            ("shop.example/", "shop.example"),
            ("shop.example./API/", "shop.example/api"),
            ("*.shop.example/api/v2", "*.shop.example/api/v2"),
        ] {
            assert_eq!(parse(raw).to_string(), printed);
            assert_eq!(parse(printed), parse(raw));
        }
        assert_eq!(parse("shop.example/").path, None);
        assert_eq!(
            RouteMatch::from(Hostname::new("shop.example").unwrap()),
            parse("shop.example")
        );
    }

    #[test]
    fn invalid_matches_say_why() {
        for (bad, reason) in [
            ("https://shop.example/api", "scheme"),
            ("/api", "empty"),
            ("shop.example:8443/api", "letters"),
            ("shop.example//api", "`//`"),
            ("shop.example/api?x=1", "`?`"),
            ("localhost/api", "two labels"),
        ] {
            let err = bad.parse::<RouteMatch>().unwrap_err();
            assert!(err.reason.contains(reason), "{bad}: {err}");
        }
    }

    #[test]
    fn the_most_specific_match_sorts_first() {
        let sorted = [
            "shop.example/api/v2",
            "a.example/api",
            "shop.example/api",
            "a.example",
            "shop.example",
            "*.example/api",
            "*.example",
        ]
        .map(parse);
        let mut shuffled = sorted.clone();
        shuffled.reverse();
        shuffled.sort();
        assert_eq!(shuffled, sorted);
    }
}
