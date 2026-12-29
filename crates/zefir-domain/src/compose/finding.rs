//! What the import has to say about a file.

use std::collections::BTreeMap;

/// How much a [`Finding`] matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// The project cannot be created: dropping this could change data,
    /// security or whether the service works.
    Blocker,
    /// Left out, and the user should know what that means.
    Warning,
    /// How something was translated.
    Note,
}

impl Level {
    /// Stable string form, used by the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::Warning => "warning",
            Self::Note => "note",
        }
    }
}

/// Declares [`Code`] with the stable form and the English text of each one.
/// `{name}` in a text stands for a parameter of the finding. The dashboard
/// translates by code; its tests read this list.
macro_rules! codes {
    ($($variant:ident $code:literal $text:literal,)*) => {
        /// What a [`Finding`] is about.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[allow(missing_docs)] // The text of each one is its documentation.
        pub enum Code { $($variant,)* }

        impl Code {
            /// Every code.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            /// Stable string form, used by the API.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $code,)* }
            }

            const fn text(self) -> &'static str {
                match self { $(Self::$variant => $text,)* }
            }
        }
    };
}

codes! {
    YamlSyntax "yaml-syntax" "this is not valid YAML",
    YamlDuplicateKey "yaml-duplicate-key" "this key appears twice",
    YamlUnsupported "yaml-unsupported" "this YAML feature is not supported: several documents, custom tags, keys that are not text, or an alias without its anchor",
    YamlTooComplex "yaml-too-complex" "the file nests too deeply or expands to too many values",
    NoServices "no-services" "the file declares no service to import",
    TooManyServices "too-many-services" "at most {max} services can be imported at once",
    InvalidShape "invalid-shape" "`{key}` does not have the form Compose expects",
    UnknownKey "unknown-key" "`{key}` is not a Compose key Zefir knows",
    RefusedKey "refused-key" "`{key}` is not supported: {reason}",
    IgnoredKey "ignored-key" "`{key}` is left out: {reason}",
    ServiceName "service-name" "`{name}` is not a valid service name in Zefir; rename it (for example to `{suggestion}`) here and wherever another service uses it as a host (lines {lines})",
    ImageMissing "image-missing" "the service has no image",
    ImageBuild "image-build" "the service is built from source and names no image; build it from GitHub in Zefir, or publish its image",
    ImageInvalid "image-invalid" "this is not a valid image reference",
    BuildIgnored "build-ignored" "the image is pulled from its registry, not built; it must exist there",
    ExpressionMalformed "expression-malformed" "the `$` expression is malformed; write `$$` for a dollar sign",
    ExpressionTooDeep "expression-too-deep" "defaults inside defaults nest too deeply",
    TextTooLong "text-too-long" "the file grows too large once its variables are replaced",
    VariableUnset "variable-unset" "variable `{variable}` has no value and no default; add it to the variables (`{variable}=` if it should be empty)",
    VariableRequired "variable-required" "variable `{variable}` is required: {message}",
    VariableName "variable-name" "`{variable}` is not a valid variable name: only letters, digits and `_`",
    VariableAmbiguous "variable-ambiguous" "Compose would rewrite the value of `{variable}` as a number, a date or a boolean; put it in quotes",
    VariableDropped "variable-dropped" "`{variable}` has no value and is left out",
    VariableMarkedPlain "variable-marked-plain" "`{variable}` looks like a credential but will be stored as a plain variable",
    EnvFileMissing "env-file-missing" "add the contents of `{path}`",
    EnvFileSkipped "env-file-skipped" "`{path}` is optional and was not supplied",
    EnvFileInvalid "env-file-invalid" "`{path}` cannot be read at its line {at}",
    SecretOutsideVariable "secret-outside-variable" "a credential is used in `{key}`, which every user can read; pass it as a variable instead",
    SecretInCommand "secret-in-command" "a credential is used in the command, which every user can read; pass it as a variable and let a shell in the container expand it: `sh -c 'exec program --password \"$$NAME\"'`, with the image's entrypoint script, if it has one, before the program",
    CommandLiteralSecret "command-literal-secret" "the command seems to contain a credential, and every user can read it",
    CommandEmpty "command-empty" "an empty command cannot replace the one of the image",
    CommandSyntax "command-syntax" "the command is not a plain list of arguments; for `;`, `|`, `&&` or redirections use `sh -c '…'`",
    PortsNotPublished "ports-not-published" "no port is opened on the server ({ports}); give the service a domain to reach it over HTTP",
    PortInvalid "port-invalid" "this is not a valid port",
    PortNeeded "port-needed" "the service has a domain: choose the port it listens on",
    DomainInvalid "domain-invalid" "`{domain}` is not a valid domain",
    DomainRepeated "domain-repeated" "`{domain}` is given to two services",
    NoDomain "no-domain" "no service has a domain, so nothing will be reachable from outside",
    TraefikLabels "traefik-labels" "Traefik labels have no effect; give the service its domain here ({domains})",
    HostPathRefused "host-path-refused" "`{path}` of the server is never mounted: it is a system directory, or gives control of the server",
    HostPathReadOnly "host-path-read-only" "`{path}` is a system directory and can only be mounted read-only (`:ro`)",
    HostPathInvalid "host-path-invalid" "`{path}` must be an absolute path without `..`",
    HostPathUnconfirmed "host-path-unconfirmed" "the service would use `{path}` of the server; confirm it",
    HostPathUsed "host-path-used" "`{path}` of the server is mounted; it must exist there",
    RelativePath "relative-path" "`{path}` is next to the Compose file and does not exist on the server; start with an empty volume instead, or use an absolute path",
    RelativeFile "relative-file" "`{path}` is a file or configuration next to the Compose file, which Zefir cannot copy; put it on the server and use its absolute path",
    EmptyVolume "empty-volume" "`{path}` is replaced by a volume that starts empty",
    VolumeAnonymous "volume-anonymous" "the volume at `{path}` needs a name, or its data could not be found again",
    VolumeUndeclared "volume-undeclared" "volume `{volume}` is not declared under `volumes`",
    VolumeName "volume-name" "volume `{volume}` cannot be named in Docker",
    VolumeTarget "volume-target" "`{path}` is not a valid path in the container, or is used twice",
    DependsUnknown "depends-unknown" "it depends on `{service}`, which is not in the file",
    DependsSkipped "depends-skipped" "it depends on `{service}`, whose profile is not chosen",
    DependsJob "depends-job" "`{service}` must run to completion first, and Zefir only runs services; use a migration command instead",
    DependsCycle "depends-cycle" "these services depend on each other: {services}",
    DependsRestart "depends-restart" "it is not restarted when `{service}` is updated",
    NoProbe "no-probe" "Zefir cannot tell when `{service}` is ready, only that it keeps running; set its probe port",
    HealthcheckReplaced "healthcheck-replaced" "the health command is not run; Zefir checks its port instead, if it knows one",
    RestartChanged "restart-changed" "the service is always restarted, whatever `restart` says",
    GraceTooLong "grace-too-long" "the stop grace period is at most {max} seconds",
    NameLost "name-lost" "`{name}` (`{key}`) is not a host name in Zefir; other services reach this one as `{service}`",
    NameLostInUse "name-lost-in-use" "`{name}` (`{key}`) is not a host name in Zefir, but {user} uses it; write `{service}` there",
    NetworksMerged "networks-merged" "the project has one network: services the file keeps apart will reach each other",
    NetworkUndeclared "network-undeclared" "network `{network}` is not declared under `networks`",
    NetworkPartlyInternal "network-partly-internal" "network `{network}` has no internet access but others do; Zefir has one network per project, so it would be opened",
    ServiceSkipped "service-skipped" "not imported: its profiles are {profiles}",
    OrderInferred "order-inferred" "deployed after `{service}`, which its variables use as a host",
    VersionObsolete "version-obsolete" "`version` is obsolete and has no effect",
    ChoiceUnknown "choice-unknown" "the choice about `{name}` matches nothing in the file",
}

macro_rules! reasons {
    ($($variant:ident $code:literal $text:literal,)*) => {
        /// Why a key is refused or left out.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[allow(missing_docs)] // The text of each one is its documentation.
        pub enum Reason { $($variant,)* }

        impl Reason {
            /// Every reason.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            /// Stable string form, used by the API.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $code,)* }
            }

            /// The English text.
            #[must_use]
            pub const fn text(self) -> &'static str {
                match self { $(Self::$variant => $text,)* }
            }
        }
    };
}

reasons! {
    Process "process" "the program would run differently, perhaps as another user",
    HostAccess "host-access" "it gives access to the server or needs special hardware",
    Protection "protection" "a protection the file asks for would be lost",
    Network "network" "Zefir manages the network, and names would resolve differently",
    Files "files" "Zefir cannot mount these files; use variables instead",
    OtherFiles "other-files" "only one file is imported",
    Jobs "jobs" "Zefir runs services, not tasks that end",
    Models "models" "Zefir does not run AI models or external providers",
    Hooks "hooks" "Zefir runs no commands around the start and stop of a service",
    Replicas "replicas" "Zefir runs one container of a service on each node",
    Outside "outside" "it would attach something from outside the project",
    Driver "driver" "only the default driver without options is supported",
    MountKind "mount-kind" "this kind of mount is not supported",
    ImageLocal "image-local" "Zefir pulls the image from its registry",
    Limits "limits" "limits and tuning are not applied",
    NoEffect "no-effect" "it has no effect in Zefir",
}

/// Something to tell the user about the file. It names services, keys,
/// variables, paths and domains, never the value of a variable or a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// How much it matters.
    pub level: Level,
    /// What it is about.
    pub code: Code,
    /// The service it belongs to, as the file names it.
    pub service: Option<String>,
    /// The line of the Compose file, from 1.
    pub line: Option<usize>,
    /// The parameters of the text. `reason` holds a [`Reason`] code.
    pub params: BTreeMap<&'static str, String>,
}

impl Finding {
    /// A finding without service, line or parameters.
    #[must_use]
    pub const fn new(level: Level, code: Code) -> Self {
        Self {
            level,
            code,
            service: None,
            line: None,
            params: BTreeMap::new(),
        }
    }

    /// Sets the service.
    #[must_use]
    pub fn of(mut self, service: &str) -> Self {
        if !service.is_empty() {
            self.service = Some(service.to_owned());
        }
        self
    }

    /// Sets the line.
    #[must_use]
    pub const fn at(mut self, line: usize) -> Self {
        self.line = Some(line);
        self
    }

    /// Sets a parameter.
    #[must_use]
    pub fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.params.insert(name, value.into());
        self
    }

    /// The English text.
    #[must_use]
    pub fn message(&self) -> String {
        let mut out = String::new();
        let mut rest = self.code.text();
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let Some(close) = rest[open..].find('}') else {
                break;
            };
            let name = &rest[open + 1..open + close];
            let value = self.params.get(name).map_or("?", String::as_str);
            let reason = Reason::ALL
                .iter()
                .find(|r| name == "reason" && r.as_str() == value);
            out.push_str(reason.map_or(value, |r| r.text()));
            rest = &rest[open + close + 1..];
        }
        out.push_str(rest);
        out
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn codes_are_unique() {
        let codes: BTreeSet<_> = Code::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(codes.len(), Code::ALL.len());
        let reasons: BTreeSet<_> = Reason::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(reasons.len(), Reason::ALL.len());
    }

    #[test]
    fn messages_fill_their_parameters() {
        let finding = Finding::new(Level::Blocker, Code::RefusedKey)
            .with("key", "user")
            .with("reason", Reason::Process.as_str());
        assert_eq!(
            finding.message(),
            "`user` is not supported: the program would run differently, perhaps as another user"
        );
        // A parameter that contains braces is not expanded again.
        let finding = Finding::new(Level::Blocker, Code::EnvFileMissing).with("path", "{path}");
        assert_eq!(finding.message(), "add the contents of `{path}`");
    }
}
