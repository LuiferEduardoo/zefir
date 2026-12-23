//! Where a service's image comes from: a registry (`image`, built elsewhere,
//! for example by CI) or a GitHub repository built on the server (plan 0009).
//!
//! A [`GitSource`] is Control Plane metadata: agents never receive it, they
//! only ever deploy the image a build produced.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use crate::{EnvKey, GithubAppId, ImageRef, ProjectName, ServiceName, ValidationError};

/// The repository namespace of locally built images (`zefir-build/<project>/<service>`).
/// Docker Hub namespaces cannot contain `-`, so it never names a registry image.
pub const BUILD_IMAGE_NAMESPACE: &str = "zefir-build";

/// Characters of a commit SHA kept in image tags and short displays.
pub const SHORT_SHA_LEN: usize = 12;

/// Build arguments a source may declare at most.
pub const MAX_BUILD_ARGS: usize = 64;

/// Longest accepted build argument value, in bytes.
pub const MAX_BUILD_ARG_LEN: usize = 4096;

/// Longest kept commit message, in characters.
pub const MAX_COMMIT_MESSAGE_CHARS: usize = 1000;

/// A GitHub repository, `owner/name`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepositoryName(String);

impl RepositoryName {
    /// Validates an `owner/name` pair: an owner of 1–39 letters, digits or
    /// `-` (not at either end), a name of 1–100 letters, digits, `-`, `_` or
    /// `.` (not `.` or `..`).
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] for anything else.
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        let err = |reason: &str| Err(ValidationError::new("repository", &value, reason));
        let Some((owner, name)) = value.split_once('/') else {
            return err("must be `owner/name`");
        };
        let owner_ok = (1..=39).contains(&owner.len())
            && owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !owner.starts_with('-')
            && !owner.ends_with('-');
        if !owner_ok {
            return err("the owner must be 1-39 letters, digits or `-`");
        }
        let name_ok = (1..=100).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            && name != "."
            && name != "..";
        if !name_ok {
            return err("the name must be 1-100 letters, digits, `-`, `_` or `.`");
        }
        Ok(Self(value))
    }

    /// The `owner/name` string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The owner (user or organization).
    #[must_use]
    pub fn owner(&self) -> &str {
        self.0.split_once('/').map_or("", |(owner, _)| owner)
    }

    /// The repository's own name.
    #[must_use]
    pub fn name(&self) -> &str {
        self.0.split_once('/').map_or("", |(_, name)| name)
    }
}

impl fmt::Display for RepositoryName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for RepositoryName {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// A Git branch name (the part after `refs/heads/`), following
/// `git check-ref-format`'s rules.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BranchName(String);

impl BranchName {
    /// Validates a branch name: 1–255 bytes, no whitespace, control
    /// characters, `~ ^ : ? * [ \`, `..`, `@{` or `//`, not starting or ending
    /// with `/`, not starting with `-`, not ending with `.` or `.lock`, no
    /// component starting with `.`.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] for anything else.
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        let invalid = value.is_empty()
            || value.len() > 255
            || value
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c))
            || value.contains("..")
            || value.contains("@{")
            || value.contains("//")
            || value == "@"
            || value.starts_with(['/', '-'])
            || value.ends_with(['/', '.'])
            || value.to_ascii_lowercase().ends_with(".lock")
            || value.split('/').any(|part| part.starts_with('.'));
        if invalid {
            return Err(ValidationError::new(
                "branch",
                value,
                "is not a valid Git branch name",
            ));
        }
        Ok(Self(value))
    }

    /// The branch name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The full ref (`refs/heads/<branch>`) pushes carry.
    #[must_use]
    pub fn git_ref(&self) -> String {
        format!("refs/heads/{}", self.0)
    }

    /// The branch of a pushed ref, `None` for tags and other refs.
    #[must_use]
    pub fn of_ref(git_ref: &str) -> Option<Self> {
        git_ref
            .strip_prefix("refs/heads/")
            .and_then(|branch| Self::new(branch).ok())
    }
}

impl fmt::Display for BranchName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A path inside a repository, relative to its root and normalized
/// (`docker/Dockerfile`, `apps/web`); the root itself is `.`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoPath(String);

impl RepoPath {
    /// The repository root.
    #[must_use]
    pub fn root() -> Self {
        Self(".".to_owned())
    }

    /// Validates and normalizes a relative path: `./` prefixes, empty and `.`
    /// components and trailing `/` are dropped; absolute paths, `..`
    /// components, backslashes and control characters are refused.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] for an unsafe or overlong path.
    pub fn new(value: impl AsRef<str>) -> Result<Self, ValidationError> {
        let raw = value.as_ref();
        let err = |reason: &str| Err(ValidationError::new("repository path", raw, reason));
        if raw.len() > 1024 {
            return err("must be at most 1024 bytes");
        }
        if raw.starts_with('/') {
            return err("must be relative to the repository root");
        }
        if raw.chars().any(|c| c.is_control() || c == '\\') {
            return err("must not contain control characters or `\\`");
        }
        let parts: Vec<&str> = raw
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if parts.contains(&"..") {
            return err("must not contain `..`");
        }
        if parts.is_empty() {
            return Ok(Self::root());
        }
        Ok(Self(parts.join("/")))
    }

    /// The normalized path (`.` for the root).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `true` for the repository root.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.0 == "."
    }

    /// This path relative to `dir`, `None` when it is not inside `dir` (or is
    /// `dir` itself).
    #[must_use]
    pub fn relative_to(&self, dir: &Self) -> Option<String> {
        if self.is_root() {
            return None;
        }
        if dir.is_root() {
            return Some(self.0.clone());
        }
        self.0
            .strip_prefix(&dir.0)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|rest| !rest.is_empty())
            .map(str::to_owned)
    }
}

impl fmt::Display for RepoPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A full Git commit SHA (40 hex characters, or 64 for SHA-256
/// repositories), lowercase.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommitSha(String);

impl CommitSha {
    /// Validates a full commit SHA (case-insensitive, stored lowercase).
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] unless `value` is 40 or 64 hex characters.
    pub fn new(value: impl AsRef<str>) -> Result<Self, ValidationError> {
        let raw = value.as_ref().trim();
        if !matches!(raw.len(), 40 | 64) || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ValidationError::new(
                "commit",
                raw,
                "must be a full commit SHA (40 hex characters)",
            ));
        }
        Ok(Self(raw.to_ascii_lowercase()))
    }

    /// The full SHA.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The first [`SHORT_SHA_LEN`] characters.
    #[must_use]
    pub fn short(&self) -> &str {
        &self.0[..SHORT_SHA_LEN]
    }

    /// `true` for the all-zero SHA GitHub sends for a deleted branch.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.0.bytes().all(|b| b == b'0')
    }
}

impl fmt::Display for CommitSha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A commit a build was made from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    /// The commit.
    pub sha: CommitSha,
    /// Its message, truncated to [`MAX_COMMIT_MESSAGE_CHARS`] characters.
    pub message: Option<String>,
    /// Its author's name.
    pub author: Option<String>,
}

impl CommitInfo {
    /// A commit with its message truncated and empty fields dropped.
    #[must_use]
    pub fn new(sha: CommitSha, message: Option<&str>, author: Option<&str>) -> Self {
        let clean = |text: Option<&str>, max: usize| {
            text.map(str::trim)
                .filter(|text| !text.is_empty())
                .map(|text| text.chars().take(max).collect::<String>())
        };
        Self {
            sha,
            message: clean(message, MAX_COMMIT_MESSAGE_CHARS),
            author: clean(author, 200),
        }
    }

    /// The first line of the message.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.message.as_deref().and_then(|m| m.lines().next())
    }
}

/// A service built from a GitHub repository on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitSource {
    /// The GitHub App whose installation grants access.
    pub app_id: GithubAppId,
    /// GitHub's id of the installation that covers the repository.
    pub installation_id: u64,
    /// The repository, `owner/name` (informative: pushes are matched on
    /// [`Self::repository_id`], which survives renames).
    pub repository: RepositoryName,
    /// GitHub's numeric repository id.
    pub repository_id: u64,
    /// The branch whose pushes are built.
    pub branch: BranchName,
    /// The Dockerfile, relative to the repository root, inside
    /// [`Self::context`].
    pub dockerfile: RepoPath,
    /// The build context directory, relative to the repository root.
    pub context: RepoPath,
    /// Build arguments (`ARG`), plain configuration: never put a secret here.
    pub build_args: BTreeMap<EnvKey, String>,
    /// Keys of the service's (or its project's) secrets served to the build
    /// as BuildKit secrets (`RUN --mount=type=secret,id=<key>`).
    pub build_secrets: Vec<EnvKey>,
    /// Build and deploy every push to [`Self::branch`].
    pub auto_deploy: bool,
}

impl GitSource {
    /// The Dockerfile path inside the build context, as the builder expects
    /// it.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] when the Dockerfile is not inside the
    /// context.
    pub fn dockerfile_in_context(&self) -> Result<String, ValidationError> {
        self.dockerfile.relative_to(&self.context).ok_or_else(|| {
            ValidationError::new(
                "dockerfile",
                self.dockerfile.as_str(),
                format!(
                    "must be inside the build context `{}`",
                    self.context.as_str()
                ),
            )
        })
    }

    /// Checks cross-field rules: the Dockerfile is inside the context, at
    /// most [`MAX_BUILD_ARGS`] build arguments of at most
    /// [`MAX_BUILD_ARG_LEN`] bytes, no secret listed twice, ids are not zero.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] describing the first violated rule.
    pub fn validate(&self) -> Result<(), ValidationError> {
        let err = |reason: String| {
            Err(ValidationError::new(
                "git source",
                self.repository.as_str(),
                reason,
            ))
        };
        self.dockerfile_in_context()?;
        if self.installation_id == 0 || self.repository_id == 0 {
            return err("the installation and repository ids must be set".to_owned());
        }
        if self.build_args.len() > MAX_BUILD_ARGS {
            return err(format!("at most {MAX_BUILD_ARGS} build arguments"));
        }
        if let Some((key, _)) = self
            .build_args
            .iter()
            .find(|(_, value)| value.len() > MAX_BUILD_ARG_LEN || value.contains('\0'))
        {
            return err(format!(
                "build argument `{key}` must be at most {MAX_BUILD_ARG_LEN} bytes without NUL"
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for key in &self.build_secrets {
            if !seen.insert(key) {
                return err(format!("build secret `{key}` is listed twice"));
            }
        }
        Ok(())
    }
}

/// The repository of a service's locally built images:
/// `zefir-build/<project>/<service>`.
///
/// # Errors
///
/// Never in practice (project and service names are valid image path
/// components); a [`ValidationError`] otherwise.
pub fn build_repository(
    project: &ProjectName,
    service: &ServiceName,
) -> Result<ImageRef, ValidationError> {
    ImageRef::new(format!("{BUILD_IMAGE_NAMESPACE}/{project}/{service}"))
}

/// The tag of a service's image built from `sha`:
/// `zefir-build/<project>/<service>:<sha12>`.
///
/// # Errors
///
/// As [`build_repository`].
pub fn build_tag(
    project: &ProjectName,
    service: &ServiceName,
    sha: &CommitSha,
) -> Result<ImageRef, ValidationError> {
    ImageRef::new(format!(
        "{BUILD_IMAGE_NAMESPACE}/{project}/{service}:{}",
        sha.short()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha() -> CommitSha {
        CommitSha::new("0123456789ABCDEF0123456789abcdef01234567").unwrap()
    }

    fn source() -> GitSource {
        GitSource {
            app_id: GithubAppId::generate(),
            installation_id: 7,
            repository: RepositoryName::new("acme/web").unwrap(),
            repository_id: 42,
            branch: BranchName::new("main").unwrap(),
            dockerfile: RepoPath::new("Dockerfile").unwrap(),
            context: RepoPath::root(),
            build_args: BTreeMap::new(),
            build_secrets: Vec::new(),
            auto_deploy: true,
        }
    }

    #[test]
    fn repository_names_follow_github_rules() {
        let repo = RepositoryName::new("Acme-1/my.app_2").unwrap();
        assert_eq!((repo.owner(), repo.name()), ("Acme-1", "my.app_2"));
        for bad in [
            "",
            "acme",
            "/web",
            "acme/",
            "-acme/web",
            "acme-/web",
            "acme/..",
            "ac me/web",
            "acme/web/extra",
            "acme_/web",
        ] {
            assert!(RepositoryName::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn branch_names_follow_check_ref_format() {
        for ok in ["main", "release/1.2", "feat/x-y_z", "v1"] {
            assert!(BranchName::new(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "a b", "a..b", "a~1", "a^", "a:b", "a?", "a*", "a[", "a\\b", "/a", "a/", "-a",
            "a.", "a.lock", "a//b", "a/.b", "@", "a@{1}",
        ] {
            assert!(BranchName::new(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            BranchName::new("main").unwrap().git_ref(),
            "refs/heads/main"
        );
        assert_eq!(
            BranchName::of_ref("refs/heads/feat/x").map(|b| b.0),
            Some("feat/x".to_owned())
        );
        assert_eq!(BranchName::of_ref("refs/tags/v1"), None);
    }

    #[test]
    fn repo_paths_are_normalized_and_safe() {
        assert_eq!(RepoPath::new("").unwrap(), RepoPath::root());
        assert_eq!(RepoPath::new("./").unwrap(), RepoPath::root());
        assert_eq!(RepoPath::new("./apps//web/").unwrap().as_str(), "apps/web");
        for bad in ["/etc", "../x", "a/../../b", "a\\b", "a\nb"] {
            assert!(RepoPath::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_path_is_relative_to_a_directory_only_inside_it() {
        let file = RepoPath::new("apps/web/Dockerfile").unwrap();
        assert_eq!(
            file.relative_to(&RepoPath::root()).as_deref(),
            Some("apps/web/Dockerfile")
        );
        assert_eq!(
            file.relative_to(&RepoPath::new("apps/web").unwrap())
                .as_deref(),
            Some("Dockerfile")
        );
        assert_eq!(file.relative_to(&RepoPath::new("apps/we").unwrap()), None);
        assert_eq!(file.relative_to(&RepoPath::new("other").unwrap()), None);
        assert_eq!(RepoPath::root().relative_to(&RepoPath::root()), None);
    }

    #[test]
    fn commit_shas_are_full_and_lowercase() {
        assert_eq!(sha().as_str(), "0123456789abcdef0123456789abcdef01234567");
        assert_eq!(sha().short(), "0123456789ab");
        assert!(CommitSha::new("0".repeat(40)).unwrap().is_zero());
        for bad in ["", "abc", &"g".repeat(40), &"a".repeat(41)] {
            assert!(CommitSha::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn commit_messages_are_trimmed_and_bounded() {
        let info = CommitInfo::new(sha(), Some(&"x".repeat(5000)), Some("  "));
        assert_eq!(
            info.message.as_ref().map(|m| m.chars().count()),
            Some(MAX_COMMIT_MESSAGE_CHARS)
        );
        assert_eq!(info.author, None);
        let info = CommitInfo::new(sha(), Some("fix: a\n\nbody"), Some("Ada"));
        assert_eq!(info.title(), Some("fix: a"));
    }

    #[test]
    fn the_dockerfile_must_be_inside_the_context() {
        let mut s = source();
        assert_eq!(s.dockerfile_in_context().unwrap(), "Dockerfile");
        s.context = RepoPath::new("apps/web").unwrap();
        assert!(s.validate().is_err());
        s.dockerfile = RepoPath::new("apps/web/docker/Dockerfile").unwrap();
        assert_eq!(s.dockerfile_in_context().unwrap(), "docker/Dockerfile");
        assert!(s.validate().is_ok());
    }

    #[test]
    fn sources_bound_build_arguments_and_secrets() {
        let mut s = source();
        s.build_args.insert(
            EnvKey::new("BIG").unwrap(),
            "x".repeat(MAX_BUILD_ARG_LEN + 1),
        );
        assert!(s.validate().is_err());
        let mut s = source();
        s.build_secrets = vec![EnvKey::new("A").unwrap(), EnvKey::new("A").unwrap()];
        assert!(s.validate().is_err());
        let mut s = source();
        s.installation_id = 0;
        assert!(s.validate().is_err());
    }

    #[test]
    fn built_images_live_in_the_local_namespace() {
        let project = ProjectName::new("shop").unwrap();
        let service = ServiceName::new("web").unwrap();
        let tag = build_tag(&project, &service, &sha()).unwrap();
        assert_eq!(tag.as_str(), "zefir-build/shop/web:0123456789ab");
        assert!(tag.is_local_build());
        assert_eq!(
            build_repository(&project, &service).unwrap().as_str(),
            "zefir-build/shop/web"
        );
    }
}
