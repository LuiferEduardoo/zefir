//! The one-click service catalog: declarative templates embedded in the
//! binary, each describing the services of one product (an image pinned to an
//! exact version, its port, volumes, environment, generated secrets, probe,
//! deploy strategy and dependencies).
//!
//! Templates live in `crates/zefir-control/catalog/<id>.toml`; the format is
//! documented in `docs/catalog.md`. [`Catalog::embedded`] parses and
//! validates every one of them ([`Template::validate`]); instantiation is
//! [`crate::app::ControlPlane::instantiate_template`].

mod embedded;
mod render;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroU16;

use serde::{Deserialize, Serialize};
use zefir_domain::{
    ContainerPath, DeployStrategy, EnvKey, ImageRef, ProjectName, ServiceConnection, ServiceName,
    Tier, ValidationError, VolumeName,
};

pub use render::{Context, Placeholder, placeholders, render};

/// Every language a template's texts must be written in (the dashboard's
/// languages).
pub const LANGUAGES: [&str; 2] = ["en", "es"];

/// The longest generated secret, in characters.
pub const MAX_SECRET_LEN: u16 = 128;
/// The shortest generated secret, in characters.
pub const MIN_SECRET_LEN: u16 = 16;

/// A text in every UI language.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Localized {
    /// English.
    pub en: String,
    /// Spanish.
    pub es: String,
}

impl Localized {
    fn validate(&self, what: &str) -> Result<(), String> {
        for (lang, text) in [("en", &self.en), ("es", &self.es)] {
            if text.trim().is_empty() {
                return Err(format!("{what} has no `{lang}` text"));
            }
        }
        Ok(())
    }
}

/// What a template is for (the dashboard's category filter).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    /// Databases, caches and other data stores.
    Database,
    /// Workflow automation.
    Automation,
    /// Websites, blogs and headless CMSs.
    Cms,
    /// Web analytics and business intelligence.
    Analytics,
    /// Uptime, metrics and dashboards.
    Monitoring,
    /// Files and object storage.
    Storage,
    /// Code hosting and developer tools.
    Devtools,
    /// Passwords and identity.
    Security,
    /// Chat and notifications.
    Communication,
    /// Notes, wikis, bookmarks and documents.
    Productivity,
    /// AI models and interfaces.
    Ai,
    /// Search engines.
    Search,
    /// Message brokers.
    Messaging,
    /// Database administration.
    Admin,
}

impl Category {
    /// Every category, in display order.
    pub const ALL: [Self; 14] = [
        Self::Database,
        Self::Automation,
        Self::Cms,
        Self::Analytics,
        Self::Monitoring,
        Self::Storage,
        Self::Devtools,
        Self::Security,
        Self::Communication,
        Self::Productivity,
        Self::Ai,
        Self::Search,
        Self::Messaging,
        Self::Admin,
    ];

    /// Stable string form (`database`, `cms`, ...).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Database => "database",
            Self::Automation => "automation",
            Self::Cms => "cms",
            Self::Analytics => "analytics",
            Self::Monitoring => "monitoring",
            Self::Storage => "storage",
            Self::Devtools => "devtools",
            Self::Security => "security",
            Self::Communication => "communication",
            Self::Productivity => "productivity",
            Self::Ai => "ai",
            Self::Search => "search",
            Self::Messaging => "messaging",
            Self::Admin => "admin",
        }
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The kind of a template input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InputKind {
    /// Any single-line text.
    #[default]
    Text,
    /// An email address.
    Email,
}

/// A value asked at instantiation, used as `${input.<key>}`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InputSpec {
    /// Lowercase letters, digits and `_`, starting with a letter.
    pub key: String,
    /// What the value is.
    #[serde(default)]
    pub kind: InputKind,
    /// The form label.
    pub label: Localized,
    /// The value used when none is given; without one the input is required.
    #[serde(default)]
    pub default: Option<String>,
}

/// The alphabet of a generated secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Charset {
    /// `A-Z`, `a-z`, `0-9`: safe in URLs, shells and config files.
    #[default]
    Alphanumeric,
    /// Lowercase hexadecimal (for keys documented as `openssl rand -hex N`).
    Hex,
    /// URL-safe base64 alphabet (`A-Z a-z 0-9 - _`).
    Base64url,
}

impl Charset {
    /// The characters a secret is drawn from.
    #[must_use]
    pub const fn alphabet(self) -> &'static [u8] {
        match self {
            Self::Alphanumeric => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
            Self::Hex => b"0123456789abcdef",
            Self::Base64url => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_",
        }
    }
}

/// A secret generated at instantiation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SecretSpec {
    /// Number of characters.
    pub length: u16,
    /// The alphabet.
    #[serde(default)]
    pub charset: Charset,
}

/// A probe of a template service.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeTemplate {
    /// `http` or `tcp`.
    pub kind: ProbeKindTemplate,
    /// Path of an `http` probe.
    #[serde(default)]
    pub path: Option<String>,
    /// Port probed; defaults to the service's `port`.
    #[serde(default)]
    pub port: Option<u16>,
}

/// The kind of a [`ProbeTemplate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeKindTemplate {
    /// `GET path` answering 2xx/3xx.
    Http,
    /// The port accepts connections.
    Tcp,
}

/// A named volume of a template service.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeTemplate {
    /// Short name; the Docker volume is `<project>-<service>-<source>`.
    pub source: String,
    /// Absolute path inside the container.
    pub target: String,
}

/// How clients connect to a template service.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionTemplate {
    /// URL scheme.
    pub scheme: String,
    /// User name.
    #[serde(default)]
    pub user: Option<String>,
    /// Name of the generated secret holding the password.
    #[serde(default)]
    pub password: Option<String>,
    /// Database (URL path).
    #[serde(default)]
    pub database: Option<String>,
    /// Port clients connect to; defaults to the service's `port`.
    #[serde(default)]
    pub port: Option<u16>,
    /// Query string without `?`.
    #[serde(default)]
    pub params: Option<String>,
}

/// One service of a template.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceTemplate {
    /// Service name: the DNS alias other services of the template use.
    pub name: String,
    /// Image with an exact version tag.
    pub image: String,
    /// The port the container listens on.
    pub port: u16,
    /// `true`: routed by Caddy on the domain asked at creation.
    #[serde(default)]
    pub public: bool,
    /// `stop-first` or `blue-green`.
    pub strategy: String,
    /// `critical`, `normal` or `expendable`.
    #[serde(default = "normal_tier")]
    pub tier: String,
    /// Services of this template that must be deployed (and healthy) first.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Argument vector replacing the image's `CMD`.
    #[serde(default)]
    pub command: Option<Vec<String>>,
    /// Named volumes.
    #[serde(default)]
    pub volumes: Vec<VolumeTemplate>,
    /// Readiness / health probe.
    pub probe: ProbeTemplate,
    /// Grace period between `SIGTERM` and `SIGKILL`, in seconds.
    #[serde(default)]
    pub stop_grace_secs: Option<u64>,
    /// Plain environment variables.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Environment variables stored as sealed service secrets.
    #[serde(default)]
    pub secret_env: BTreeMap<String, String>,
    /// How clients connect (databases).
    #[serde(default)]
    pub connection: Option<ConnectionTemplate>,
}

fn normal_tier() -> String {
    "normal".to_owned()
}

/// A catalog template.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    /// Slug, equal to the file name.
    pub id: String,
    /// Product name (not translated).
    pub name: String,
    /// What it is for.
    pub category: Category,
    /// The product's website.
    pub website: String,
    /// The official documentation the template was verified against.
    pub docs: String,
    /// File name of the template's logo in `catalog/logos/` (`<id>.svg`),
    /// served by `GET /templates/{id}/logo`.
    pub logo: String,
    /// Search keywords.
    #[serde(default)]
    pub tags: Vec<String>,
    /// One sentence per language.
    pub description: Localized,
    /// What to do after deploying (first sign-up, default credentials, limits).
    #[serde(default)]
    pub notes: Option<Localized>,
    /// Values asked at creation.
    #[serde(default)]
    pub inputs: Vec<InputSpec>,
    /// Secrets generated at creation, by name.
    #[serde(default)]
    pub secrets: BTreeMap<String, SecretSpec>,
    /// The services, created in this order and deployed in dependency order.
    pub services: Vec<ServiceTemplate>,
}

/// Plain environment keys that look like they hold a secret: their values
/// must go in `secret_env`.
const SECRET_LIKE_KEYS: [&str; 8] = [
    "PASSWORD",
    "PASSWD",
    "SECRET",
    "TOKEN",
    "PRIVATE_KEY",
    "API_KEY",
    "MASTER_KEY",
    "ENCRYPTION_KEY",
];

/// Image tags that move: never allowed in a template.
const FLOATING_TAGS: [&str; 8] = [
    "latest", "stable", "edge", "main", "master", "nightly", "beta", "next",
];

impl Template {
    /// Parses a template file.
    ///
    /// # Errors
    ///
    /// The TOML error (unknown fields are refused).
    pub fn parse(source: &str) -> Result<Self, String> {
        toml::from_str(source).map_err(|e| e.to_string())
    }

    /// The public service, if the template has one.
    #[must_use]
    pub fn public_service(&self) -> Option<&ServiceTemplate> {
        self.services.iter().find(|s| s.public)
    }

    /// The input named `key`.
    #[must_use]
    pub fn input(&self, key: &str) -> Option<&InputSpec> {
        self.inputs.iter().find(|i| i.key == key)
    }

    /// The services grouped by dependency level: every service comes after
    /// all its dependencies, and services of one level do not depend on each
    /// other. Template order is kept within a level.
    #[must_use]
    pub fn levels(&self) -> Vec<Vec<&ServiceTemplate>> {
        let mut placed: BTreeSet<&str> = BTreeSet::new();
        let mut levels = Vec::new();
        while placed.len() < self.services.len() {
            let level: Vec<&ServiceTemplate> = self
                .services
                .iter()
                .filter(|s| !placed.contains(s.name.as_str()))
                .filter(|s| s.depends_on.iter().all(|d| placed.contains(d.as_str())))
                .collect();
            if level.is_empty() {
                // A cycle: `validate` refuses it; never loop forever.
                break;
            }
            placed.extend(level.iter().map(|s| s.name.as_str()));
            levels.push(level);
        }
        levels
    }

    /// Checks every rule of the format (see `docs/catalog.md`).
    ///
    /// # Errors
    ///
    /// The first violation, as a sentence naming the template and the field.
    pub fn validate(&self) -> Result<(), String> {
        let at = |what: String| format!("template `{}`: {what}", self.id);
        ProjectName::new(self.id.as_str()).map_err(|e| at(e.to_string()))?;
        if self.name.trim().is_empty() {
            return Err(at("has no name".into()));
        }
        for url in [&self.website, &self.docs] {
            if !url.starts_with("https://") {
                return Err(at(format!("`{url}` must be an https:// URL")));
            }
        }
        if self.logo != format!("{}.svg", self.id) {
            return Err(at(format!("logo must be `{}.svg`", self.id)));
        }
        self.description.validate("description").map_err(at)?;
        if let Some(notes) = &self.notes {
            notes.validate("notes").map_err(at)?;
        }
        self.validate_inputs().map_err(at)?;
        for (name, secret) in &self.secrets {
            if !is_key(name) {
                return Err(at(format!("secret `{name}`: invalid name")));
            }
            if !(MIN_SECRET_LEN..=MAX_SECRET_LEN).contains(&secret.length) {
                return Err(at(format!(
                    "secret `{name}`: length must be {MIN_SECRET_LEN}-{MAX_SECRET_LEN}"
                )));
            }
        }
        if self.services.is_empty() {
            return Err(at("has no services".into()));
        }
        if self.services.iter().filter(|s| s.public).count() > 1 {
            return Err(at("has more than one public service".into()));
        }
        let names: BTreeSet<&str> = self.services.iter().map(|s| s.name.as_str()).collect();
        if names.len() != self.services.len() {
            return Err(at("has duplicate service names".into()));
        }
        for service in &self.services {
            self.validate_service(service, &names)
                .map_err(|e| at(format!("service `{}`: {e}", service.name)))?;
        }
        if self.levels().iter().map(Vec::len).sum::<usize>() != self.services.len() {
            return Err(at("has a dependency cycle".into()));
        }
        let used = self.references();
        for name in self.secrets.keys() {
            if !used.contains(&Placeholder::Secret(name.clone())) {
                return Err(at(format!("secret `{name}` is never used")));
            }
        }
        for input in &self.inputs {
            if !used.contains(&Placeholder::Input(input.key.clone())) {
                return Err(at(format!("input `{}` is never used", input.key)));
            }
        }
        Ok(())
    }

    fn validate_inputs(&self) -> Result<(), String> {
        let mut keys = BTreeSet::new();
        for input in &self.inputs {
            if !is_key(&input.key) || !keys.insert(input.key.as_str()) {
                return Err(format!("input `{}`: invalid or duplicate key", input.key));
            }
            input
                .label
                .validate(&format!("input `{}` label", input.key))?;
            if let Some(default) = &input.default {
                check_input(input, default)?;
            }
        }
        Ok(())
    }

    fn validate_service(
        &self,
        service: &ServiceTemplate,
        names: &BTreeSet<&str>,
    ) -> Result<(), String> {
        let name = ServiceName::new(service.name.as_str()).map_err(|e| e.to_string())?;
        check_image(&service.image)?;
        let port = NonZeroU16::new(service.port).ok_or("port must be 1-65535")?;
        let strategy: DeployStrategy = service
            .strategy
            .parse()
            .map_err(|e: ValidationError| e.to_string())?;
        service
            .tier
            .parse::<Tier>()
            .map_err(|e: ValidationError| e.to_string())?;
        if (self.category == Category::Database || service.connection.is_some())
            && strategy != DeployStrategy::StopFirst
        {
            return Err("databases must use the `stop-first` strategy".into());
        }
        for dependency in &service.depends_on {
            if dependency == &service.name || !names.contains(dependency.as_str()) {
                return Err(format!("depends on unknown service `{dependency}`"));
            }
        }
        if let Some(command) = &service.command {
            if command.first().is_none_or(String::is_empty) {
                return Err("the command must name a program".into());
            }
            for arg in command {
                self.check_placeholders(arg, false)
                    .map_err(|e| format!("command: {e}"))?;
            }
        }
        let mut targets = BTreeSet::new();
        for volume in &service.volumes {
            VolumeName::new(format!("p-{}-{}", name, volume.source)).map_err(|e| e.to_string())?;
            let target = ContainerPath::new(volume.target.as_str()).map_err(|e| e.to_string())?;
            if !targets.insert(target.to_string()) {
                return Err(format!(
                    "volume target `{}` is mounted twice",
                    volume.target
                ));
            }
        }
        match (&service.probe.kind, &service.probe.path) {
            (ProbeKindTemplate::Http, Some(path)) if path.starts_with('/') => {}
            (ProbeKindTemplate::Tcp, None) => {}
            _ => return Err("an http probe needs a `/path`; a tcp probe takes none".into()),
        }
        if service.probe.port == Some(0) {
            return Err("probe port must be 1-65535".into());
        }
        if service
            .stop_grace_secs
            .is_some_and(|s| s > zefir_domain::Service::MAX_STOP_GRACE.as_secs())
        {
            return Err("stop_grace_secs is too long".into());
        }
        for (key, value) in &service.env {
            EnvKey::new(key.as_str()).map_err(|e| e.to_string())?;
            let upper = key.to_ascii_uppercase();
            if SECRET_LIKE_KEYS.iter().any(|s| upper.contains(s)) && !value.is_empty() {
                return Err(format!(
                    "env `{key}` looks like a secret: put it in `secret_env`"
                ));
            }
            if has_credentials(value) {
                return Err(format!(
                    "env `{key}` holds a URL with credentials: put it in `secret_env`"
                ));
            }
            self.check_placeholders(value, false)
                .map_err(|e| format!("env `{key}`: {e}"))?;
        }
        for (key, value) in &service.secret_env {
            EnvKey::new(key.as_str()).map_err(|e| e.to_string())?;
            if service.env.contains_key(key) {
                return Err(format!("`{key}` is both a plain and a secret variable"));
            }
            let refs = self
                .check_placeholders(value, true)
                .map_err(|e| format!("secret_env `{key}`: {e}"))?;
            if !refs.iter().any(|p| matches!(p, Placeholder::Secret(_))) {
                return Err(format!(
                    "secret_env `{key}` uses no generated secret: hardcoded secrets are not allowed"
                ));
            }
        }
        if let Some(connection) = &service.connection {
            self.validate_connection(connection, &name, port)?;
        }
        Ok(())
    }

    fn validate_connection(
        &self,
        connection: &ConnectionTemplate,
        name: &ServiceName,
        port: NonZeroU16,
    ) -> Result<(), String> {
        if let Some(password) = &connection.password
            && !self.secrets.contains_key(password)
        {
            return Err(format!("connection password `{password}` is not a secret"));
        }
        let port = match connection.port {
            Some(p) => NonZeroU16::new(p).ok_or("connection port must be 1-65535")?,
            None => port,
        };
        ServiceConnection {
            scheme: connection.scheme.clone(),
            username: connection.user.clone(),
            port,
            database: connection.database.clone(),
            params: connection.params.clone(),
            password_secret: None,
            url_secret: Some(url_secret_key(name)),
        }
        .validate()
        .map_err(|e| e.to_string())
    }

    /// Checks the placeholders of `value` (secrets only when `secrets` is
    /// allowed) and returns them.
    fn check_placeholders(&self, value: &str, secrets: bool) -> Result<Vec<Placeholder>, String> {
        let found = placeholders(value)?;
        for placeholder in &found {
            match placeholder {
                Placeholder::Domain => {
                    if self.public_service().is_none() {
                        return Err("`${domain}` needs a public service".into());
                    }
                }
                Placeholder::Project => {}
                Placeholder::Input(key) => {
                    if self.input(key).is_none() {
                        return Err(format!("unknown input `{key}`"));
                    }
                }
                Placeholder::Secret(name) => {
                    if !secrets {
                        return Err(format!(
                            "`${{secret.{name}}}` is only allowed in `secret_env`"
                        ));
                    }
                    if !self.secrets.contains_key(name) {
                        return Err(format!("unknown secret `{name}`"));
                    }
                }
            }
        }
        Ok(found)
    }

    /// Every placeholder used anywhere in the template.
    fn references(&self) -> BTreeSet<Placeholder> {
        let mut used = BTreeSet::new();
        for service in &self.services {
            let values = service
                .env
                .values()
                .chain(service.secret_env.values())
                .chain(service.command.iter().flatten());
            for value in values {
                used.extend(placeholders(value).unwrap_or_default());
            }
            if let Some(password) = service.connection.as_ref().and_then(|c| c.password.clone()) {
                used.insert(Placeholder::Secret(password));
            }
        }
        used
    }
}

/// The project secret holding a service's full connection URL:
/// `<SERVICE>_URL` (hyphens become underscores).
#[must_use]
pub fn url_secret_key(service: &ServiceName) -> EnvKey {
    let key = format!(
        "{}_URL",
        service.as_str().to_ascii_uppercase().replace('-', "_")
    );
    // A service name is lowercase letters, digits and single hyphens starting
    // with a letter, so the key is always a valid variable name.
    EnvKey::new(key).unwrap_or_else(|_| unreachable!("service names map to valid keys"))
}

/// Checks a value given for `input`.
///
/// # Errors
///
/// An empty value, a value with control characters or longer than 256
/// characters, or an email without the `local@domain` shape.
pub fn check_input(input: &InputSpec, value: &str) -> Result<(), String> {
    let key = &input.key;
    if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err(format!("input `{key}` must be 1-256 printable characters"));
    }
    if input.kind == InputKind::Email {
        let valid = value.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && !value.contains(char::is_whitespace)
                && !domain.contains('@')
        });
        if !valid {
            return Err(format!("input `{key}` must be an email address"));
        }
    }
    Ok(())
}

fn is_key(key: &str) -> bool {
    key.len() <= 40
        && key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// An image reference with an exact version tag: not floating (`latest`,
/// `stable`, ...) and not a bare major version (`8`, `v1`).
fn check_image(image: &str) -> Result<(), String> {
    ImageRef::new(image).map_err(|e| e.to_string())?;
    if image.contains('@') {
        return Ok(());
    }
    let last = image.rsplit('/').next().unwrap_or(image);
    let Some((_, tag)) = last.split_once(':') else {
        return Err(format!("image `{image}` has no tag"));
    };
    let lower = tag.to_ascii_lowercase();
    if FLOATING_TAGS
        .iter()
        .any(|f| lower == *f || lower.starts_with(&format!("{f}-")))
    {
        return Err(format!("image `{image}` uses the floating tag `{tag}`"));
    }
    let version = tag.split('-').next().unwrap_or(tag);
    if !version.contains('.') || !version.chars().any(|c| c.is_ascii_digit()) {
        return Err(format!(
            "image `{image}` must pin an exact version (like 1.2 or 1.2.3), not `{tag}`"
        ));
    }
    Ok(())
}

/// `true` if `value` contains a URL with a password (`scheme://user:pass@`).
fn has_credentials(value: &str) -> bool {
    value.match_indices("://").any(|(i, _)| {
        let rest = &value[i + 3..];
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        authority
            .split_once('@')
            .is_some_and(|(userinfo, _)| userinfo.contains(':'))
    })
}

/// The embedded catalog, parsed and validated once.
///
/// # Errors
///
/// The error of [`Catalog::embedded`] (the server refuses to start on it).
pub fn embedded_catalog() -> Result<&'static Catalog, String> {
    static CATALOG: std::sync::OnceLock<Result<Catalog, String>> = std::sync::OnceLock::new();
    CATALOG
        .get_or_init(Catalog::embedded)
        .as_ref()
        .map_err(Clone::clone)
}

/// The SVG source of the embedded logo `file` (`<id>.svg`).
#[must_use]
pub fn logo_svg(file: &str) -> Option<&'static str> {
    embedded::LOGOS
        .iter()
        .find(|(name, _)| *name == file)
        .map(|(_, svg)| *svg)
}

/// Checks that a logo is a self-contained, inert SVG: an `<svg>` root and no
/// scripts, event handlers, links, foreign content or external references.
/// Logos are served from the dashboard's origin, so they must never carry
/// active content (they are also served with a CSP that forbids it).
///
/// # Errors
///
/// What is wrong, as a sentence.
pub fn check_logo(svg: &str) -> Result<(), String> {
    let trimmed = svg.trim_start();
    if !trimmed.starts_with("<svg") || !svg.trim_end().ends_with("</svg>") {
        return Err("must be a single <svg> element".into());
    }
    if svg.len() > 32 * 1024 {
        return Err("must be at most 32 KiB".into());
    }
    let lower = svg.to_ascii_lowercase();
    for forbidden in [
        "<script",
        "<foreignobject",
        "<image",
        "<use",
        "<a ",
        "<style",
        "href",
        "url(",
        "javascript:",
        "<!entity",
        "<!doctype",
    ] {
        if lower.contains(forbidden) {
            return Err(format!("must not contain `{forbidden}`"));
        }
    }
    if lower
        .split(|c: char| c.is_whitespace())
        .any(|word| word.starts_with("on") && word.contains('='))
    {
        return Err("must not contain event handler attributes".into());
    }
    Ok(())
}

/// The embedded templates, validated.
#[derive(Debug, Clone)]
pub struct Catalog {
    templates: Vec<Template>,
}

impl Catalog {
    /// Parses and validates every embedded template, sorted by name.
    ///
    /// # Errors
    ///
    /// The first template that does not parse or validate (a bug: the
    /// catalog's tests check every template).
    pub fn embedded() -> Result<Self, String> {
        let mut templates = embedded::FILES
            .iter()
            .map(|(id, source)| {
                let template =
                    Template::parse(source).map_err(|e| format!("template `{id}`: {e}"))?;
                if template.id != *id {
                    return Err(format!("template `{id}`: its id is `{}`", template.id));
                }
                template.validate()?;
                let svg = logo_svg(&template.logo).ok_or_else(|| {
                    format!("template `{id}`: logo `{}` is missing", template.logo)
                })?;
                check_logo(svg).map_err(|e| format!("template `{id}`: logo: {e}"))?;
                Ok(template)
            })
            .collect::<Result<Vec<_>, String>>()?;
        templates.sort_by_key(|t| t.name.to_ascii_lowercase());
        Ok(Self { templates })
    }

    /// Every template, sorted by name.
    #[must_use]
    pub fn templates(&self) -> &[Template] {
        &self.templates
    }

    /// The template `id`.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Template> {
        self.templates.iter().find(|t| t.id == id)
    }
}

#[cfg(test)]
mod tests;
