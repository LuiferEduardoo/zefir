//! Volumes: persistent storage mounted into service containers.
//!
//! A [`Volume`] mounts a [`VolumeSource`] at an absolute path inside the
//! container, optionally read-only. The source is either a Docker **named
//! volume** ([`VolumeName`]) or a **bind mount** of a host path ([`HostPath`]).
//! In text form (the API, the CLI) a source that starts with `/` is a bind
//! mount and anything else a volume name, as in Compose's short syntax.
//!
//! Volumes are referenced by their literal name and host paths in place: two
//! services naming the same volume share it, and a workload migrated from an
//! existing Docker host keeps using its volumes and directories (they are never
//! copied). Zefir never deletes a volume.
//!
//! # Bind-mount policy
//!
//! A bind mount gives the container the host's files, so [`BindPolicy`] refuses
//! the host paths that would hand it the node (see [`BindPolicy::DENIED`] and
//! [`BindPolicy::READ_ONLY`]):
//!
//! - `/` itself, and any directory that **contains** a protected path (`/var`
//!   contains `/var/run/docker.sock`);
//! - anything **inside** a denied tree: the Docker socket and state (`/run`,
//!   `/var/run`, `/var/lib/docker`, `/var/lib/containerd`, `/etc/docker`),
//!   Zefir's own state, configuration and Caddy Admin API socket
//!   (`/var/lib/zefir`, `/etc/zefir`, `/run/zefir`), and the kernel interfaces
//!   (`/proc`, `/sys`, `/dev`, `/boot`);
//! - anything inside a system tree (`/etc`, `/usr`, `/bin`, `/sbin`, `/lib*`)
//!   unless it is mounted read-only (`/etc/localtime` read-only is fine).
//!
//! The check is lexical (the domain does no I/O); the runtime adapter repeats it
//! on the resolved path when it can see it, so a symlink does not get around it.
//! Nodes may deny more paths with [`BindPolicy::deny`].

use std::fmt;
use std::str::FromStr;

use crate::ValidationError;

/// Maximum length of a volume name.
const MAX_VOLUME_NAME_LEN: usize = 128;
/// Maximum length of a path, in bytes (Linux `PATH_MAX`).
const MAX_PATH_LEN: usize = 4096;

/// A Docker named volume: `[A-Za-z0-9][A-Za-z0-9_.-]+`, 2 to 128 characters
/// (Docker's own rule, with a length bound).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VolumeName(String);

impl VolumeName {
    /// Validates a volume name.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if it does not follow Docker's rule or is
    /// longer than 128 characters.
    pub fn new(name: impl Into<String>) -> Result<Self, ValidationError> {
        let name = name.into();
        let err = |reason: &str| Err(ValidationError::new("volume name", name.clone(), reason));
        if name.len() < 2 || name.len() > MAX_VOLUME_NAME_LEN {
            return err("must be 2 to 128 characters");
        }
        if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            return err("must start with a letter or a digit");
        }
        if !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        {
            return err("may only contain letters, digits, `_`, `.` and `-`");
        }
        Ok(Self(name))
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VolumeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for VolumeName {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// Checks `path` is absolute and normalized: it starts with `/`, has no empty,
/// `.` or `..` component, no trailing `/` (except `/` itself), no control
/// character and at most 4096 bytes.
fn check_path(kind: &'static str, path: &str) -> Result<(), ValidationError> {
    let err = |reason: &str| Err(ValidationError::new(kind, path, reason));
    if !path.starts_with('/') {
        return err("must be an absolute path");
    }
    if path.len() > MAX_PATH_LEN {
        return err("must be at most 4096 bytes");
    }
    if path.chars().any(char::is_control) {
        return err("must not contain control characters");
    }
    if path != "/"
        && path[1..]
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return err("must be normalized (no `//`, `.`, `..` or trailing `/`)");
    }
    Ok(())
}

/// Returns `true` if `path` is `root` or inside it (component-wise; both
/// normalized).
fn within(path: &str, root: &str) -> bool {
    root == "/"
        || path == root
        || (path.starts_with(root) && path.as_bytes().get(root.len()) == Some(&b'/'))
}

/// An absolute, normalized path on the host (the source of a bind mount).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HostPath(String);

impl HostPath {
    /// Validates a host path.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] unless it is absolute and normalized (no
    /// `//`, `.`, `..` or trailing `/`), without control characters and at most
    /// 4096 bytes.
    pub fn new(path: impl Into<String>) -> Result<Self, ValidationError> {
        let path = path.into();
        check_path("host path", &path)?;
        Ok(Self(path))
    }

    /// The path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns `true` if this path is `root` or inside it.
    #[must_use]
    pub fn is_within(&self, root: &str) -> bool {
        within(&self.0, root)
    }
}

impl fmt::Display for HostPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for HostPath {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// An absolute, normalized path inside a container, other than `/` (the target
/// of a mount).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContainerPath(String);

impl ContainerPath {
    /// Validates a container path.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] unless it is absolute and normalized (as a
    /// [`HostPath`]) and not `/`.
    pub fn new(path: impl Into<String>) -> Result<Self, ValidationError> {
        let path = path.into();
        check_path("container path", &path)?;
        if path == "/" {
            return Err(ValidationError::new(
                "container path",
                path,
                "cannot mount over the container's root",
            ));
        }
        Ok(Self(path))
    }

    /// The path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ContainerPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ContainerPath {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// What a [`Volume`] mounts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum VolumeSource {
    /// A Docker named volume, created (labeled as managed) when missing and
    /// reused as-is when it exists.
    Named(VolumeName),
    /// A host directory or file, which must exist; subject to [`BindPolicy`].
    Bind(HostPath),
}

impl VolumeSource {
    /// Returns `true` for a bind mount.
    #[must_use]
    pub const fn is_bind(&self) -> bool {
        matches!(self, Self::Bind(_))
    }

    /// The source in text form: the volume name or the host path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Named(name) => name.as_str(),
            Self::Bind(path) => path.as_str(),
        }
    }
}

impl fmt::Display for VolumeSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for VolumeSource {
    type Err = ValidationError;

    /// A source starting with `/` is a host path, anything else a volume name.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.starts_with('/') {
            HostPath::new(s).map(Self::Bind)
        } else {
            VolumeName::new(s).map(Self::Named)
        }
    }
}

/// Storage mounted into a service container.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Volume {
    /// What is mounted.
    pub source: VolumeSource,
    /// Where it is mounted inside the container.
    pub target: ContainerPath,
    /// Mount read-only.
    pub read_only: bool,
}

impl Volume {
    /// Checks the volume against the standard [`BindPolicy`].
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if it is a bind mount the policy refuses.
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.validate_with(&BindPolicy::standard())
    }

    /// Checks the volume against `policy`.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if it is a bind mount `policy` refuses.
    pub fn validate_with(&self, policy: &BindPolicy) -> Result<(), ValidationError> {
        match &self.source {
            VolumeSource::Named(_) => Ok(()),
            VolumeSource::Bind(path) => policy.check(path, self.read_only),
        }
    }
}

impl fmt::Display for Volume {
    /// Compose's short syntax: `source:target`, with `:ro` when read-only.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.source, self.target)?;
        if self.read_only {
            f.write_str(":ro")?;
        }
        Ok(())
    }
}

/// Which host paths bind mounts may use (see the [module docs](self)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindPolicy {
    /// Extra denied trees, on top of [`Self::DENIED`].
    denied: Vec<HostPath>,
}

impl BindPolicy {
    /// Host trees never mounted, nor any directory containing them: the Docker
    /// socket and state, Zefir's own state, configuration and Caddy Admin API
    /// socket, and the kernel interfaces.
    pub const DENIED: &'static [&'static str] = &[
        "/run",
        "/var/run",
        "/var/lib/docker",
        "/var/lib/containerd",
        "/etc/docker",
        "/var/lib/zefir",
        "/etc/zefir",
        "/run/zefir",
        "/proc",
        "/sys",
        "/dev",
        "/boot",
    ];

    /// Host trees mounted read-only only (and never a directory containing them).
    pub const READ_ONLY: &'static [&'static str] = &[
        "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32",
    ];

    /// The standard policy: [`Self::DENIED`] and [`Self::READ_ONLY`].
    #[must_use]
    pub fn standard() -> Self {
        Self { denied: Vec::new() }
    }

    /// Also denies `path` (for example a node's own data directory).
    #[must_use]
    pub fn deny(mut self, path: HostPath) -> Self {
        self.denied.push(path);
        self
    }

    /// Checks a bind mount of `source`.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `source` is `/`, inside or containing a
    /// denied tree, containing a read-only tree, or inside one while `read_only`
    /// is `false`.
    pub fn check(&self, source: &HostPath, read_only: bool) -> Result<(), ValidationError> {
        let err = |reason: String| Err(ValidationError::new("bind mount", source.as_str(), reason));
        if source.as_str() == "/" {
            return err("the host's root directory is never mounted".into());
        }
        let denied = Self::DENIED
            .iter()
            .copied()
            .chain(self.denied.iter().map(HostPath::as_str));
        for root in denied {
            if source.is_within(root) {
                return err(format!(
                    "`{root}` holds the Docker socket, Zefir's state or kernel interfaces and is never mounted"
                ));
            }
            if within(root, source.as_str()) {
                return err(format!("contains `{root}`, which is never mounted"));
            }
        }
        for &root in Self::READ_ONLY {
            if within(root, source.as_str()) && source.as_str() != root {
                return err(format!("contains the system directory `{root}`"));
            }
            if source.is_within(root) && !read_only {
                return err(format!(
                    "`{root}` is a system directory: it may only be mounted read-only"
                ));
            }
        }
        Ok(())
    }
}

impl Default for BindPolicy {
    fn default() -> Self {
        Self::standard()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind(path: &str, read_only: bool) -> Volume {
        Volume {
            source: VolumeSource::Bind(HostPath::new(path).unwrap()),
            target: ContainerPath::new("/data").unwrap(),
            read_only,
        }
    }

    #[test]
    fn volume_names_follow_dockers_rule() {
        for ok in ["pgdata", "my_app-data.1", "0a", "acme_db_data"] {
            assert_eq!(VolumeName::new(ok).unwrap().as_str(), ok);
        }
        let long = "a".repeat(MAX_VOLUME_NAME_LEN + 1);
        for bad in [
            "",
            "a",
            "_data",
            "-data",
            ".data",
            "my data",
            "data/x",
            "data:x",
            "dätä",
            long.as_str(),
        ] {
            assert!(VolumeName::new(bad).is_err(), "{bad:?} should be refused");
        }
        assert!(VolumeName::new("a".repeat(MAX_VOLUME_NAME_LEN)).is_ok());
    }

    #[test]
    fn paths_must_be_absolute_and_normalized() {
        for ok in ["/", "/srv", "/srv/app/data", "/srv/my app", "/a.b/c-d"] {
            assert_eq!(HostPath::new(ok).unwrap().as_str(), ok);
        }
        let long = format!("/{}", "a".repeat(MAX_PATH_LEN));
        for bad in [
            "",
            "srv",
            "./srv",
            "/srv/",
            "//srv",
            "/srv//data",
            "/srv/./data",
            "/srv/../etc",
            "/srv/..",
            "/srv\n",
            "/srv\0x",
            long.as_str(),
        ] {
            assert!(HostPath::new(bad).is_err(), "{bad:?} should be refused");
            assert!(
                ContainerPath::new(bad).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn container_paths_cannot_be_the_root() {
        assert!(ContainerPath::new("/").is_err());
        assert_eq!(
            ContainerPath::new("/var/lib/postgresql/data")
                .unwrap()
                .as_str(),
            "/var/lib/postgresql/data"
        );
    }

    #[test]
    fn sources_parse_by_their_leading_slash() {
        assert_eq!(
            "pgdata".parse::<VolumeSource>().unwrap(),
            VolumeSource::Named(VolumeName::new("pgdata").unwrap())
        );
        let bind = "/srv/uploads".parse::<VolumeSource>().unwrap();
        assert!(bind.is_bind());
        assert_eq!(bind.to_string(), "/srv/uploads");
        assert!("./uploads".parse::<VolumeSource>().is_err());
        assert!("/srv/../etc".parse::<VolumeSource>().is_err());
    }

    #[test]
    fn named_volumes_are_never_refused_by_the_policy() {
        let volume = Volume {
            source: VolumeSource::Named(VolumeName::new("docker").unwrap()),
            target: ContainerPath::new("/var/run").unwrap(),
            read_only: false,
        };
        assert!(volume.validate().is_ok());
    }

    #[test]
    fn ordinary_host_directories_are_allowed() {
        for path in [
            "/srv/app",
            "/home/deploy/uploads",
            "/opt/acme/data",
            "/var/lib/acme",
            "/mnt/disk",
        ] {
            assert!(bind(path, false).validate().is_ok(), "{path}");
            assert!(bind(path, true).validate().is_ok(), "{path}");
        }
    }

    #[test]
    fn the_host_root_and_its_parents_of_protected_paths_are_refused() {
        // `/etc` contains `/etc/zefir`.
        for path in ["/", "/var", "/var/lib", "/etc"] {
            assert!(bind(path, true).validate().is_err(), "{path}");
        }
    }

    #[test]
    fn the_docker_socket_and_zefirs_state_are_never_mounted() {
        for path in [
            "/var/run/docker.sock",
            "/run/docker.sock",
            "/run/containerd/containerd.sock",
            "/var/lib/docker",
            "/var/lib/docker/volumes/x/_data",
            "/var/lib/containerd",
            "/etc/docker/daemon.json",
            "/var/lib/zefir",
            "/var/lib/zefir/cp.db",
            "/etc/zefir",
            "/etc/zefir/master.key",
            "/run/zefir/caddy/caddy-admin.sock",
            "/proc",
            "/proc/1/root",
            "/sys/fs/cgroup",
            "/dev/sda",
            "/boot",
        ] {
            assert!(bind(path, false).validate().is_err(), "{path}");
            assert!(bind(path, true).validate().is_err(), "{path} read-only");
        }
    }

    #[test]
    fn system_directories_are_read_only() {
        for path in [
            "/etc/localtime",
            "/etc/letsencrypt",
            "/usr/share/zoneinfo",
            "/usr",
        ] {
            assert!(bind(path, true).validate().is_ok(), "{path}");
            assert!(bind(path, false).validate().is_err(), "{path} read-write");
        }
        for path in [
            "/bin",
            "/sbin/x",
            "/lib",
            "/lib64/ld.so",
            "/lib32",
            "/libx32",
            "/usr",
        ] {
            assert!(bind(path, false).validate().is_err(), "{path} read-write");
        }
    }

    #[test]
    fn prefixes_are_compared_by_component() {
        // `/etcetera` is not inside `/etc`, `/runner` not inside `/run`.
        assert!(bind("/etcetera", false).validate().is_ok());
        assert!(bind("/runner/cache", false).validate().is_ok());
        assert!(bind("/devices", false).validate().is_ok());
        assert!(bind("/var/lib/zefir-backups", false).validate().is_ok());
    }

    #[test]
    fn nodes_can_deny_more_paths() {
        let policy = BindPolicy::standard().deny(HostPath::new("/srv/zefir").unwrap());
        assert!(
            bind("/srv/zefir/data", true)
                .validate_with(&policy)
                .is_err()
        );
        assert!(bind("/srv", true).validate_with(&policy).is_err());
        assert!(bind("/srv/app", true).validate_with(&policy).is_ok());
        assert_eq!(BindPolicy::default(), BindPolicy::standard());
    }

    #[test]
    fn volumes_display_in_compose_short_syntax() {
        assert_eq!(bind("/srv/app", false).to_string(), "/srv/app:/data");
        assert_eq!(bind("/srv/app", true).to_string(), "/srv/app:/data:ro");
    }
}
