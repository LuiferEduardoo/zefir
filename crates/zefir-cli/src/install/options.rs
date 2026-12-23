//! What the installer is asked to do: the raw values of the flags or of the
//! configuration form ([`RawOptions`]), their validation into
//! [`InstallOptions`], and the equivalent non-interactive command line.

use std::fmt;
use std::num::NonZeroU16;
use std::path::{Component, Path, PathBuf};

use zefir_domain::migration::DEFAULT_NGINX_PORT;
use zefir_domain::{Hostname, NodeName, NodeTag};

/// The default data directory.
pub const DEFAULT_DATA_DIR: &str = "/var/lib/zefir";

/// How this server joins Zefir.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, clap::ValueEnum)]
pub enum Mode {
    /// The Control Plane with the embedded agent (`zefir-control serve
    /// --with-agent`): one server, or the first server of a fleet.
    AllInOne,
    /// A remote agent (`zefir-agent run`) enrolled with an existing Control
    /// Plane.
    Agent,
}

impl Mode {
    /// The value of `--mode`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AllInOne => "all-in-one",
            Self::Agent => "agent",
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which discovered containers to migrate (`--migrate`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MigrateChoice {
    /// Every importable candidate.
    All,
    /// None.
    #[default]
    None,
    /// These containers, by container name or `<project>/<service>`.
    Only(Vec<String>),
}

impl MigrateChoice {
    /// Parses `all`, `none` or a comma-separated list of names.
    ///
    /// # Errors
    ///
    /// Returns a message for an empty list or a name with unexpected
    /// characters.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "all" => Ok(Self::All),
            "none" | "" => Ok(Self::None),
            list => {
                let names: Vec<String> = list
                    .split(',')
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned)
                    .collect();
                if names.is_empty() {
                    return Err("--migrate needs all, none or container names".to_owned());
                }
                if let Some(bad) = names.iter().find(|n| {
                    !n.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-/".contains(&b))
                }) {
                    return Err(format!("--migrate: invalid container name `{bad}`"));
                }
                Ok(Self::Only(names))
            }
        }
    }
}

impl fmt::Display for MigrateChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("all"),
            Self::None => f.write_str("none"),
            Self::Only(names) => f.write_str(&names.join(",")),
        }
    }
}

/// An enrollment token. `Debug` and `Display` never print it.
#[derive(Clone, PartialEq, Eq)]
pub struct EnrollToken(String);

impl EnrollToken {
    /// The token itself, only to hand it to `zefir-agent enroll` through its
    /// environment.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for EnrollToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EnrollToken(<redacted>)")
    }
}

impl fmt::Display for EnrollToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// The enrollment of an agent with its Control Plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enrollment {
    /// The Control Plane's gRPC URL, `https://host[:port]`.
    pub cp: String,
    /// The one-time token (required unless the node is already enrolled).
    pub token: Option<EnrollToken>,
    /// The fleet CA's SHA-256 fingerprint (required to enroll).
    pub ca_sha256: Option<String>,
    /// The node name, if the token does not set it.
    pub name: Option<NodeName>,
    /// Placement tags, if the token does not set them.
    pub tags: Vec<NodeTag>,
    /// Enroll again although the node is already enrolled.
    pub force: bool,
}

/// The values exactly as typed (flags or form fields); empty means unset.
#[allow(clippy::struct_excessive_bools)] // Independent command-line flags.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RawOptions {
    /// `--mode`.
    pub mode: Option<Mode>,
    /// `--domain`.
    pub domain: String,
    /// `--acme-email`.
    pub acme_email: String,
    /// `--data-dir`.
    pub data_dir: String,
    /// `--cp`.
    pub cp: String,
    /// `ZEFIR_ENROLL_TOKEN` or `--token`.
    pub token: String,
    /// `--ca-sha256`.
    pub ca_sha256: String,
    /// `--name`.
    pub name: String,
    /// `--tags`.
    pub tags: String,
    /// `--force`.
    pub force: bool,
    /// `--migrate`.
    pub migrate: String,
    /// `--nginx-port`.
    pub nginx_port: String,
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--no-domain`: an all-in-one install without a domain (the dashboard
    /// stays on `127.0.0.1:8443`).
    pub no_domain: bool,
    /// `--skip-dns-check`.
    pub skip_dns_check: bool,
}

/// A form field (or flag) a validation error is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    /// `--mode`.
    Mode,
    /// `--domain`.
    Domain,
    /// `--acme-email`.
    AcmeEmail,
    /// `--data-dir`.
    DataDir,
    /// `--cp`.
    Cp,
    /// The enrollment token.
    Token,
    /// `--ca-sha256`.
    CaSha256,
    /// `--name`.
    Name,
    /// `--tags`.
    Tags,
    /// `--migrate`.
    Migrate,
    /// `--nginx-port`.
    NginxPort,
}

impl Field {
    /// The flag of this field.
    #[must_use]
    pub const fn flag(self) -> &'static str {
        match self {
            Self::Mode => "--mode",
            Self::Domain => "--domain",
            Self::AcmeEmail => "--acme-email",
            Self::DataDir => "--data-dir",
            Self::Cp => "--cp",
            Self::Token => "ZEFIR_ENROLL_TOKEN",
            Self::CaSha256 => "--ca-sha256",
            Self::Name => "--name",
            Self::Tags => "--tags",
            Self::Migrate => "--migrate",
            Self::NginxPort => "--nginx-port",
        }
    }
}

/// An invalid value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}: {message}", field.flag())]
pub struct FieldError {
    /// The field.
    pub field: Field,
    /// What is wrong.
    pub message: String,
}

impl FieldError {
    /// An error about `field`.
    pub fn new(field: Field, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }
}

/// Validated installer options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOptions {
    /// The mode.
    pub mode: Mode,
    /// The Control Plane's public name (all-in-one): the dashboard is
    /// published on it (`https://<domain>/`) and agents dial it. Required in
    /// all-in-one unless `--no-domain` is given.
    pub domain: Option<Hostname>,
    /// The ACME account email for Caddy.
    pub acme_email: Option<String>,
    /// The data directory.
    pub data_dir: PathBuf,
    /// The enrollment (agent mode).
    pub enrollment: Option<Enrollment>,
    /// What to migrate.
    pub migrate: MigrateChoice,
    /// The port nginx keeps the sites that are not migrated on, behind Caddy:
    /// on the `zefir-edge` gateway address (host nginx) or inside the nginx
    /// container.
    pub nginx_port: NonZeroU16,
    /// Print what would change instead of changing it.
    pub dry_run: bool,
    /// Skip the DNS preflight of the domain (`--skip-dns-check`).
    pub skip_dns_check: bool,
}

/// Why an all-in-one install needs a domain, and how to do without one.
pub const DOMAIN_REQUIRED: &str = "the dashboard is published on this domain with a Let's \
Encrypt certificate: enter a name whose A record points to this server (or pass --no-domain to \
keep the dashboard on 127.0.0.1:8443)";

fn text(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}

/// Characters a value written into a configuration file or shown on a command
/// line may contain besides ASCII alphanumerics.
fn plain(value: &str, extra: &[u8]) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

fn validate_email(value: &str) -> Result<String, FieldError> {
    let invalid = || FieldError::new(Field::AcmeEmail, format!("not an email address: {value}"));
    let (user, domain) = value.split_once('@').ok_or_else(invalid)?;
    if user.is_empty()
        || value.len() > 254
        || !plain(user, b"._%+-")
        || Hostname::new(domain).is_err()
    {
        return Err(invalid());
    }
    Ok(value.to_owned())
}

fn validate_data_dir(value: Option<&str>) -> Result<PathBuf, FieldError> {
    let value = value.unwrap_or(DEFAULT_DATA_DIR);
    let path = Path::new(value);
    let normal = path
        .components()
        .skip(1)
        .all(|c| matches!(c, Component::Normal(_)));
    if !path.is_absolute()
        || !normal
        || path.parent().is_none()
        || value.ends_with('/')
        || !plain(value, b"/._-")
    {
        return Err(FieldError::new(
            Field::DataDir,
            format!("must be an absolute, normalized path such as {DEFAULT_DATA_DIR}: {value}"),
        ));
    }
    Ok(path.to_path_buf())
}

fn validate_cp(value: &str) -> Result<String, FieldError> {
    let rest = value.strip_prefix("https://").ok_or_else(|| {
        FieldError::new(
            Field::Cp,
            "must be https://host[:port] (the Control Plane's gRPC listener)",
        )
    })?;
    if rest.is_empty() || !plain(rest, b":/.[]_-") {
        return Err(FieldError::new(
            Field::Cp,
            format!("contains unexpected characters: {value}"),
        ));
    }
    Ok(value.trim_end_matches('/').to_owned())
}

fn validate_fingerprint(value: &str) -> Result<String, FieldError> {
    let hex: String = value.chars().filter(|c| *c != ':').collect();
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(FieldError::new(
            Field::CaSha256,
            "must be the 64-digit hexadecimal SHA-256 fingerprint of the fleet CA",
        ));
    }
    Ok(value.to_owned())
}

impl InstallOptions {
    /// Validates raw values. Presence rules that depend on the host (a token
    /// only to enroll a node that is not enrolled yet) are checked when the
    /// steps are planned.
    ///
    /// # Errors
    ///
    /// Returns the first invalid field.
    pub fn from_raw(raw: &RawOptions) -> Result<Self, FieldError> {
        let mode = raw
            .mode
            .ok_or_else(|| FieldError::new(Field::Mode, "choose all-in-one or agent (--mode)"))?;
        let domain = text(&raw.domain)
            .map(|d| Hostname::new(d).map_err(|e| FieldError::new(Field::Domain, e.to_string())))
            .transpose()?;
        if mode == Mode::AllInOne {
            match (&domain, raw.no_domain) {
                (None, false) => return Err(FieldError::new(Field::Domain, DOMAIN_REQUIRED)),
                (Some(_), true) => {
                    return Err(FieldError::new(
                        Field::Domain,
                        "give a domain or --no-domain, not both",
                    ));
                }
                _ => {}
            }
        }
        let acme_email = text(&raw.acme_email).map(validate_email).transpose()?;
        let data_dir = validate_data_dir(text(&raw.data_dir))?;
        let enrollment = match mode {
            Mode::AllInOne => None,
            Mode::Agent => {
                let cp = text(&raw.cp)
                    .ok_or_else(|| {
                        FieldError::new(Field::Cp, "the Control Plane's gRPC URL is required")
                    })
                    .and_then(validate_cp)?;
                let token = text(&raw.token)
                    .map(|t| {
                        if t.bytes().all(|b| b.is_ascii_graphic()) {
                            Ok(EnrollToken(t.to_owned()))
                        } else {
                            Err(FieldError::new(
                                Field::Token,
                                "contains unexpected characters",
                            ))
                        }
                    })
                    .transpose()?;
                let ca_sha256 = text(&raw.ca_sha256).map(validate_fingerprint).transpose()?;
                let name = text(&raw.name)
                    .map(|n| {
                        NodeName::new(n).map_err(|e| FieldError::new(Field::Name, e.to_string()))
                    })
                    .transpose()?;
                let tags = text(&raw.tags)
                    .map(|tags| {
                        tags.split(',')
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                            .map(|t| {
                                NodeTag::new(t)
                                    .map_err(|e| FieldError::new(Field::Tags, e.to_string()))
                            })
                            .collect::<Result<Vec<_>, _>>()
                    })
                    .transpose()?
                    .unwrap_or_default();
                Some(Enrollment {
                    cp,
                    token,
                    ca_sha256,
                    name,
                    tags,
                    force: raw.force,
                })
            }
        };
        let migrate =
            MigrateChoice::parse(&raw.migrate).map_err(|e| FieldError::new(Field::Migrate, e))?;
        let nginx_port = match text(&raw.nginx_port) {
            None => NonZeroU16::new(DEFAULT_NGINX_PORT).unwrap_or(NonZeroU16::MIN),
            Some(port) => port
                .parse::<NonZeroU16>()
                .ok()
                .filter(|p| !matches!(p.get(), 80 | 443))
                .ok_or_else(|| {
                    FieldError::new(
                        Field::NginxPort,
                        format!("must be a port other than 80 and 443: {port}"),
                    )
                })?,
        };
        Ok(Self {
            mode,
            domain,
            acme_email,
            data_dir,
            enrollment,
            migrate,
            nginx_port,
            dry_run: raw.dry_run,
            skip_dns_check: raw.skip_dns_check,
        })
    }

    /// The equivalent non-interactive command line (with `--yes`). The token
    /// is never printed: the command takes it from `ZEFIR_ENROLL_TOKEN`.
    #[must_use]
    pub fn equivalent_command(&self) -> String {
        let mut words: Vec<String> = Vec::new();
        if self.enrollment.as_ref().is_some_and(|e| e.token.is_some()) {
            words.push("ZEFIR_ENROLL_TOKEN=<token>".to_owned());
        }
        words.extend(["zefir", "install", "--mode", self.mode.as_str()].map(str::to_owned));
        if self.mode == Mode::AllInOne && self.domain.is_none() {
            words.push("--no-domain".to_owned());
        }
        let mut flag = |name: &str, value: &str| {
            words.push(name.to_owned());
            words.push(shell_quote(value));
        };
        if let Some(domain) = &self.domain {
            flag("--domain", domain.as_str());
        }
        if let Some(email) = &self.acme_email {
            flag("--acme-email", email);
        }
        if self.data_dir != Path::new(DEFAULT_DATA_DIR) {
            flag("--data-dir", &self.data_dir.to_string_lossy());
        }
        if let Some(enrollment) = &self.enrollment {
            flag("--cp", &enrollment.cp);
            if let Some(ca) = &enrollment.ca_sha256 {
                flag("--ca-sha256", ca);
            }
            if let Some(name) = &enrollment.name {
                flag("--name", name.as_str());
            }
            if !enrollment.tags.is_empty() {
                let tags: Vec<&str> = enrollment.tags.iter().map(NodeTag::as_str).collect();
                flag("--tags", &tags.join(","));
            }
        }
        flag("--migrate", &self.migrate.to_string());
        if self.nginx_port.get() != DEFAULT_NGINX_PORT {
            flag("--nginx-port", &self.nginx_port.to_string());
        }
        if self.enrollment.as_ref().is_some_and(|e| e.force) {
            words.push("--force".to_owned());
        }
        if self.skip_dns_check {
            words.push("--skip-dns-check".to_owned());
        }
        words.push("--yes".to_owned());
        words.join(" ")
    }
}

/// Quotes `value` for a POSIX shell when it needs it.
#[must_use]
pub fn shell_quote(value: &str) -> String {
    if !value.is_empty() && plain(value, b"@%+=:,./_-") {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const CA: &str = "3b1f8c0a9d2e4f6071829a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f";

    fn agent() -> RawOptions {
        RawOptions {
            mode: Some(Mode::Agent),
            cp: "https://cp.example.com:8444/".into(),
            token: "zfe_secret".into(),
            ca_sha256: CA.into(),
            ..RawOptions::default()
        }
    }

    #[test]
    fn validates_an_all_in_one_install_with_defaults() {
        let options = InstallOptions::from_raw(&RawOptions {
            mode: Some(Mode::AllInOne),
            domain: " cp.example.com ".into(),
            acme_email: "ops@example.com".into(),
            ..RawOptions::default()
        })
        .unwrap();
        assert_eq!(options.domain.unwrap().as_str(), "cp.example.com");
        assert_eq!(options.acme_email.as_deref(), Some("ops@example.com"));
        assert_eq!(options.data_dir, Path::new(DEFAULT_DATA_DIR));
        assert_eq!(options.enrollment, None);
        assert_eq!(options.migrate, MigrateChoice::None);
        assert_eq!(options.nginx_port.get(), 8080);
    }

    #[test]
    fn validates_an_agent_enrollment() {
        let mut raw = agent();
        raw.name = "edge-1".into();
        raw.tags = "prod, eu".into();
        raw.force = true;
        let enrollment = InstallOptions::from_raw(&raw).unwrap().enrollment.unwrap();
        assert_eq!(enrollment.cp, "https://cp.example.com:8444");
        assert_eq!(enrollment.token.unwrap().expose(), "zfe_secret");
        assert_eq!(enrollment.name.unwrap().as_str(), "edge-1");
        assert_eq!(enrollment.tags.len(), 2);
        assert!(enrollment.force);
    }

    #[test]
    fn reports_the_invalid_field() {
        let field = |raw: RawOptions| InstallOptions::from_raw(&raw).unwrap_err().field;
        assert_eq!(field(RawOptions::default()), Field::Mode);
        // All-in-one needs a domain, or --no-domain (not both).
        let all_in_one = RawOptions {
            mode: Some(Mode::AllInOne),
            ..RawOptions::default()
        };
        let error = InstallOptions::from_raw(&all_in_one).unwrap_err();
        assert_eq!(error.field, Field::Domain);
        assert!(error.to_string().contains("--no-domain"), "{error}");
        let both = RawOptions {
            domain: "cp.example.com".into(),
            no_domain: true,
            ..all_in_one.clone()
        };
        assert_eq!(field(both), Field::Domain);
        let none = InstallOptions::from_raw(&RawOptions {
            no_domain: true,
            ..all_in_one
        })
        .unwrap();
        assert_eq!(none.domain, None);
        let with = |f: &dyn Fn(&mut RawOptions)| {
            let mut raw = agent();
            f(&mut raw);
            raw
        };
        assert_eq!(field(with(&|r| r.cp = String::new())), Field::Cp);
        assert_eq!(field(with(&|r| r.cp = "http://cp:8444".into())), Field::Cp);
        assert_eq!(field(with(&|r| r.cp = "https://cp;rm".into())), Field::Cp);
        assert_eq!(
            field(with(&|r| r.ca_sha256 = "abc".into())),
            Field::CaSha256
        );
        assert_eq!(field(with(&|r| r.token = "a b".into())), Field::Token);
        assert_eq!(field(with(&|r| r.name = "Edge_1".into())), Field::Name);
        assert_eq!(field(with(&|r| r.tags = "ok,Not Ok".into())), Field::Tags);
        assert_eq!(
            field(with(&|r| r.domain = "local host".into())),
            Field::Domain
        );
        assert_eq!(
            field(with(&|r| r.acme_email = "ops".into())),
            Field::AcmeEmail
        );
        assert_eq!(
            field(with(&|r| r.acme_email = "o\"ps@x.com".into())),
            Field::AcmeEmail
        );
        for dir in [
            "relative",
            "/",
            "/var/../etc",
            "/var/lib/zefir/",
            "/var/lib/ze fir",
        ] {
            assert_eq!(
                field(with(&|r| r.data_dir = dir.into())),
                Field::DataDir,
                "{dir}"
            );
        }
        assert_eq!(field(with(&|r| r.migrate = ",".into())), Field::Migrate);
        assert_eq!(field(with(&|r| r.migrate = "a;b".into())), Field::Migrate);
        for port in ["80", "443", "0", "x", "70000"] {
            assert_eq!(
                field(with(&|r| r.nginx_port = port.into())),
                Field::NginxPort
            );
        }
        let error = InstallOptions::from_raw(&with(&|r| r.nginx_port = "80".into())).unwrap_err();
        assert_eq!(
            error.to_string(),
            "--nginx-port: must be a port other than 80 and 443: 80"
        );
    }

    #[test]
    fn parses_the_migrate_choice() {
        assert_eq!(MigrateChoice::parse("all"), Ok(MigrateChoice::All));
        assert_eq!(MigrateChoice::parse("none"), Ok(MigrateChoice::None));
        assert_eq!(MigrateChoice::parse(""), Ok(MigrateChoice::None));
        assert_eq!(
            MigrateChoice::parse("api, shop/web,"),
            Ok(MigrateChoice::Only(vec!["api".into(), "shop/web".into()]))
        );
        assert_eq!(
            MigrateChoice::Only(vec!["a".into(), "b".into()]).to_string(),
            "a,b"
        );
    }

    #[test]
    fn the_token_is_never_printed() {
        let options = InstallOptions::from_raw(&agent()).unwrap();
        let debug = format!("{options:?}");
        assert!(!debug.contains("zfe_secret"), "{debug}");
        assert!(!options.equivalent_command().contains("zfe_secret"));
    }

    #[test]
    fn prints_the_equivalent_command() {
        let mut raw = agent();
        raw.name = "edge-1".into();
        raw.tags = "prod,eu".into();
        raw.migrate = "api,shop/web".into();
        raw.nginx_port = "8081".into();
        raw.data_dir = "/srv/zefir".into();
        raw.force = true;
        assert_eq!(
            InstallOptions::from_raw(&raw).unwrap().equivalent_command(),
            format!(
                "ZEFIR_ENROLL_TOKEN=<token> zefir install --mode agent --data-dir /srv/zefir \
                 --cp https://cp.example.com:8444 --ca-sha256 {CA} --name edge-1 --tags prod,eu \
                 --migrate api,shop/web --nginx-port 8081 --force --yes"
            )
        );
        let all_in_one = InstallOptions::from_raw(&RawOptions {
            mode: Some(Mode::AllInOne),
            domain: "cp.example.com".into(),
            acme_email: "ops+zefir@example.com".into(),
            migrate: "all".into(),
            ..RawOptions::default()
        })
        .unwrap();
        assert_eq!(
            all_in_one.equivalent_command(),
            "zefir install --mode all-in-one --domain cp.example.com \
             --acme-email ops+zefir@example.com --migrate all --yes"
        );
        let bare = InstallOptions::from_raw(&RawOptions {
            mode: Some(Mode::AllInOne),
            no_domain: true,
            skip_dns_check: true,
            ..RawOptions::default()
        })
        .unwrap();
        assert_eq!(
            bare.equivalent_command(),
            "zefir install --mode all-in-one --no-domain --migrate none --skip-dns-check --yes"
        );
    }

    #[test]
    fn quotes_shell_words() {
        assert_eq!(shell_quote("plain-1.2"), "plain-1.2");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }
}
