//! The outcome of planning an import.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use zeroize::Zeroizing;

use super::finding::{Finding, Level};
use crate::{DeployStrategy, ImageRef, RouteMatch, Volume};

/// What the user decided about a file. Nothing here is taken from the file.
#[derive(Debug, Clone, Default)]
pub struct Choices {
    /// The profiles to import.
    pub profiles: BTreeSet<String>,
    /// By service.
    pub services: BTreeMap<String, ServiceChoices>,
    /// Relative paths replaced by a volume that starts empty.
    pub empty_volumes: BTreeSet<String>,
    /// Paths of the server the import may mount.
    pub host_paths: BTreeSet<String>,
}

/// What the user decided about a service.
#[derive(Debug, Clone, Default)]
pub struct ServiceChoices {
    /// Its domains (`host` or `host/path`); with one it becomes public.
    pub domains: Vec<String>,
    /// The port it listens on.
    pub port: Option<u16>,
    /// The port that is probed; 0 for none.
    pub probe_port: Option<u16>,
    /// By variable, whether it is stored as a secret.
    pub secrets: BTreeMap<String, bool>,
}

/// The services a file becomes, and what there is to say about it.
#[derive(Debug, Clone, Default)]
pub struct ComposePlan {
    /// The file's own `name`, as a project name.
    pub suggested_name: Option<String>,
    /// The services to create, in the order of the file.
    pub services: Vec<PlannedService>,
    /// Services left out because of their profiles.
    pub skipped: Vec<String>,
    /// Every profile the file uses.
    pub profiles: BTreeSet<String>,
    /// The services by level: each needs only those of earlier levels. Empty
    /// if they depend on each other.
    pub levels: Vec<Vec<String>>,
    /// Whether the project's network has no way out.
    pub internal_network: bool,
    /// The env files the file names.
    pub env_files: Vec<EnvFileUse>,
    /// Relative paths that can be replaced by an empty volume, and whether
    /// they are.
    pub relative_paths: BTreeMap<String, bool>,
    /// Paths of the server the file mounts, and whether they are confirmed.
    pub host_paths: BTreeMap<String, bool>,
    /// What there is to say, blockers first.
    pub findings: Vec<Finding>,
    /// Findings beyond [`super::MAX_FINDINGS`].
    pub hidden_findings: usize,
}

impl ComposePlan {
    /// Whether the project cannot be created.
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        // Blockers come first, so none is among the hidden ones alone.
        self.findings.iter().any(|f| f.level == Level::Blocker)
    }
}

/// An env file named by the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFileUse {
    /// Its path, as in the file.
    pub path: String,
    /// Whether the import needs it.
    pub required: bool,
    /// Whether its contents were supplied.
    pub supplied: bool,
}

/// A service to create. If the plan is blocked, parts of it may be missing.
#[derive(Clone, Default)]
pub struct PlannedService {
    /// Its name.
    pub name: String,
    /// Its line in the file.
    pub line: usize,
    /// Its image.
    pub image: Option<ImageRef>,
    /// The arguments that replace the image's command.
    pub command: Option<Vec<String>>,
    /// Whether the command seems to hold a credential, and should not be shown.
    pub command_sensitive: bool,
    /// Its variables, by name.
    pub variables: BTreeMap<String, PlannedVariable>,
    /// Its volumes and bind mounts.
    pub volumes: Vec<Volume>,
    /// The TCP ports the file mentions.
    pub ports: Vec<u16>,
    /// The port it listens on, if it is known.
    pub port: Option<u16>,
    /// Its domains; without any it is internal.
    pub domains: BTreeSet<RouteMatch>,
    /// Domains found in its Traefik labels.
    pub suggested_domains: Vec<String>,
    /// The port that is probed. A public service without one gets the default
    /// probe of its port.
    pub probe_port: Option<u16>,
    /// Seconds between `SIGTERM` and `SIGKILL`, if the file says.
    pub stop_grace_secs: Option<u64>,
    /// How it is replaced: stop-first if it writes to storage.
    pub strategy: DeployStrategy,
    /// The services it is deployed after.
    pub depends_on: BTreeSet<String>,
    /// Those of [`Self::depends_on`] the file does not state.
    pub inferred: BTreeSet<String>,
}

impl fmt::Debug for PlannedService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlannedService")
            .field("name", &self.name)
            .field("image", &self.image)
            .field("variables", &self.variables)
            .finish_non_exhaustive()
    }
}

/// A variable of a [`PlannedService`]. `Debug` never prints its value.
#[derive(Clone)]
pub struct PlannedVariable {
    /// Its value.
    pub value: Zeroizing<String>,
    /// Whether it is stored as a sealed secret.
    pub secret: bool,
    /// Why it looks like a credential, if it does.
    pub detected: Option<SecretReason>,
}

impl fmt::Debug for PlannedVariable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlannedVariable")
            .field("secret", &self.secret)
            .field("detected", &self.detected)
            .finish_non_exhaustive()
    }
}

/// Why a variable looks like a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretReason {
    /// Its own name or value.
    Looks,
    /// A credential was interpolated into it.
    Built,
}

impl SecretReason {
    /// Stable string form, used by the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Looks => "looks",
            Self::Built => "built",
        }
    }
}
