//! The subset of an nginx configuration the migration reads: `server` blocks
//! (sites) and `upstream` blocks, parsed from `nginx -T` by an adapter.

use std::fmt;

/// An nginx configuration: every `server` and `upstream` block of the `http`
/// context, in configuration order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NginxConfig {
    /// `server` blocks.
    pub sites: Vec<NginxSite>,
    /// `upstream` blocks.
    pub upstreams: Vec<NginxUpstream>,
}

impl NginxConfig {
    /// The upstream called `name`.
    #[must_use]
    pub fn upstream(&self, name: &str) -> Option<&NginxUpstream> {
        self.upstreams.iter().find(|u| u.name == name)
    }
}

/// One directive, with its block when it has one (`if (…) { … }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NginxDirective {
    /// The directive name.
    pub name: String,
    /// Its arguments, unquoted.
    pub args: Vec<String>,
    /// Its block, if any.
    pub block: Option<Vec<NginxDirective>>,
    /// Where it was written (`file:line`), when known.
    pub origin: Option<String>,
}

impl NginxDirective {
    /// A directive without a block or origin.
    #[must_use]
    pub fn new(name: impl Into<String>, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            name: name.into(),
            args: args.into_iter().map(Into::into).collect(),
            block: None,
            origin: None,
        }
    }

    /// Calls `f` on this directive and on every directive nested in its block.
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Self)) {
        f(self);
        for child in self.block.iter().flatten() {
            child.walk(f);
        }
    }

    /// Returns `true` if an argument (here or nested) mentions `variable`
    /// (for example `$scheme`, also matching `${scheme}`).
    #[must_use]
    pub fn mentions(&self, variable: &str) -> bool {
        let name = variable.trim_start_matches('$');
        let mut found = false;
        self.walk(&mut |d| {
            found |= d.args.iter().any(|arg| mentions_variable(arg, name));
        });
        found
    }
}

/// Returns `true` if `text` contains `$name` or `${name}` as a whole variable.
fn mentions_variable(text: &str, name: &str) -> bool {
    let braced = format!("${{{name}}}");
    if text.contains(&braced) {
        return true;
    }
    let plain = format!("${name}");
    text.match_indices(&plain).any(|(at, _)| {
        !text[at + plain.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
    })
}

impl fmt::Display for NginxDirective {
    /// `name arg1 arg2;` (`{ … }` for a block), followed by ` (file:line)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        for arg in &self.args {
            if arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c == ';') {
                write!(f, " \"{}\"", arg.replace('"', "\\\""))?;
            } else {
                write!(f, " {arg}")?;
            }
        }
        f.write_str(if self.block.is_some() {
            " { … }"
        } else {
            ";"
        })?;
        if let Some(origin) = &self.origin {
            write!(f, " ({origin})")?;
        }
        Ok(())
    }
}

/// A `listen` directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NginxListen {
    /// The address part (`127.0.0.1`, `[::]`, `*`, `unix:/path`), if any.
    pub address: Option<String>,
    /// The port (`80` when only an address is given; `None` for a Unix socket).
    pub port: Option<u16>,
    /// `ssl`.
    pub ssl: bool,
    /// `default_server` (or the old `default`).
    pub default_server: bool,
    /// The other parameters (`http2`, `reuseport`, `ipv6only=on`, …).
    pub params: Vec<String>,
    /// Written by an earlier Zefir migration (the `# zefir-migrate: was …`
    /// comment follows it): nginx already handed ports 80/443 over to Caddy
    /// and serves this site on the hand-over address, behind Caddy's
    /// fallback route. Set by the parser, never by [`Self::parse`].
    pub handed_over: bool,
}

impl NginxListen {
    /// Where it listens, as written in a `listen` directive: `address:port`,
    /// `port`, or the Unix socket.
    #[must_use]
    pub fn endpoint(&self) -> String {
        match (&self.address, self.port) {
            (Some(address), Some(port)) => format!("{address}:{port}"),
            (Some(address), None) => address.clone(),
            (None, Some(port)) => port.to_string(),
            (None, None) => String::new(),
        }
    }

    /// Parses a `listen` directive's arguments.
    #[must_use]
    pub fn parse(args: &[String]) -> Option<Self> {
        let (first, rest) = args.split_first()?;
        let (address, port) = if let Some(path) = first.strip_prefix("unix:") {
            (Some(format!("unix:{path}")), None)
        } else if let Ok(port) = first.parse::<u16>() {
            (None, Some(port))
        } else if let Some((address, port)) = first.rsplit_once(':').filter(|(a, p)| {
            !a.is_empty() && (!a.starts_with('[') || a.ends_with(']')) && p.parse::<u16>().is_ok()
        }) {
            (Some(address.to_owned()), port.parse().ok())
        } else {
            (Some(first.clone()), Some(80))
        };
        let mut listen = Self {
            address,
            port,
            ssl: false,
            default_server: false,
            params: Vec::new(),
            handed_over: false,
        };
        for param in rest {
            match param.as_str() {
                "ssl" => listen.ssl = true,
                "default_server" | "default" => listen.default_server = true,
                _ => listen.params.push(param.clone()),
            }
        }
        Some(listen)
    }
}

/// A `location` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NginxLocation {
    /// The modifier (`=`, `~`, `~*`, `^~`), if any.
    pub modifier: Option<String>,
    /// The URI, pattern or `@name`.
    pub path: String,
    /// The `proxy_pass` target, if any.
    pub proxy_pass: Option<String>,
    /// The other directives (nested `location` blocks included).
    pub directives: Vec<NginxDirective>,
    /// Where it was written (`file:line`), when known.
    pub origin: Option<String>,
}

impl NginxLocation {
    /// A plain prefix location (`location /path`).
    #[must_use]
    pub fn prefix(path: impl Into<String>) -> Self {
        Self {
            modifier: None,
            path: path.into(),
            proxy_pass: None,
            directives: Vec::new(),
            origin: None,
        }
    }

    /// Returns `true` for `location /`.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.modifier.is_none() && self.path == "/"
    }
}

impl fmt::Display for NginxLocation {
    /// `location [modifier] path`, followed by ` (file:line)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("location ")?;
        if let Some(modifier) = &self.modifier {
            write!(f, "{modifier} ")?;
        }
        f.write_str(&self.path)?;
        if let Some(origin) = &self.origin {
            write!(f, " ({origin})")?;
        }
        Ok(())
    }
}

/// A `server` block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NginxSite {
    /// `server_name` values, as written (`_`, wildcards and regular
    /// expressions included).
    pub server_names: Vec<String>,
    /// `listen` directives.
    pub listens: Vec<NginxListen>,
    /// The `ssl_certificate` path (never the certificate itself).
    pub ssl_certificate: Option<String>,
    /// `location` blocks.
    pub locations: Vec<NginxLocation>,
    /// The other server-level directives (`proxy_pass` outside a location
    /// included; `ssl_certificate_key` and the parsed ones excluded).
    pub directives: Vec<NginxDirective>,
    /// Where the block starts (`file:line`), when known.
    pub origin: Option<String>,
}

impl NginxSite {
    /// A short label: the first server name, or the origin.
    #[must_use]
    pub fn label(&self) -> String {
        match (self.server_names.first(), &self.origin) {
            (Some(name), _) => name.clone(),
            (None, Some(origin)) => format!("server at {origin}"),
            (None, None) => "server".to_owned(),
        }
    }

    /// Every directive of the site: server level, then each location's
    /// (without its `proxy_pass`), nested blocks included.
    #[must_use]
    pub fn all_directives(&self) -> Vec<&NginxDirective> {
        let mut all = Vec::new();
        for d in &self.directives {
            d.walk(&mut |d| all.push(d));
        }
        for location in &self.locations {
            for d in &location.directives {
                d.walk(&mut |d| all.push(d));
            }
        }
        all
    }

    /// The `listen` an earlier Zefir migration moved this site to (see
    /// [`NginxListen::handed_over`]), if any.
    #[must_use]
    pub fn handed_over_listen(&self) -> Option<&NginxListen> {
        self.listens.iter().find(|l| l.handed_over)
    }

    /// Returns `true` if any directive or `proxy_pass` mentions `variable`.
    #[must_use]
    pub fn mentions(&self, variable: &str) -> bool {
        let name = variable.trim_start_matches('$');
        self.all_directives().iter().any(|d| d.mentions(name))
            || self
                .locations
                .iter()
                .filter_map(|l| l.proxy_pass.as_deref())
                .any(|p| mentions_variable(p, name))
    }
}

/// An `upstream` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NginxUpstream {
    /// Its name.
    pub name: String,
    /// The `server` addresses (`host:port`, `unix:/path`), parameters dropped.
    pub servers: Vec<String>,
    /// Where it was written (`file:line`), when known.
    pub origin: Option<String>,
}

/// Where a `proxy_pass` sends requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyPass {
    /// `true` for `https://`.
    pub https: bool,
    /// The target.
    pub target: ProxyTarget,
    /// The URI part after the address (`/api/`), if any.
    pub uri: Option<String>,
}

/// The host part of a `proxy_pass`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyTarget {
    /// A host (name or address) and port.
    Address {
        /// Lowercase host name or IP address (IPv6 without brackets).
        host: String,
        /// The port (`80` or `443` by default).
        port: u16,
    },
    /// A name without a port: an `upstream`, or a host on the default port.
    Name(String),
    /// A Unix socket.
    Unix(String),
    /// Built from variables at request time: not resolvable statically.
    Dynamic(String),
}

impl ProxyPass {
    /// Parses a `proxy_pass` value; `None` when it is not an `http(s)://` URL.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let (https, rest) = if let Some(rest) = raw.strip_prefix("http://") {
            (false, rest)
        } else {
            let rest = raw.strip_prefix("https://")?;
            (true, rest)
        };
        if let Some(path) = rest.strip_prefix("unix:") {
            let (path, uri) = match path.split_once(':') {
                Some((path, uri)) => (path, Some(uri.to_owned()).filter(|u| !u.is_empty())),
                None => (path, None),
            };
            return Some(Self {
                https,
                target: ProxyTarget::Unix(path.to_owned()),
                uri,
            });
        }
        let (authority, uri) = match rest.find('/') {
            Some(at) => (&rest[..at], Some(rest[at..].to_owned())),
            None => (rest, None),
        };
        if authority.is_empty() {
            return None;
        }
        if authority.contains('$') {
            return Some(Self {
                https,
                target: ProxyTarget::Dynamic(authority.to_owned()),
                uri,
            });
        }
        let default_port = if https { 443 } else { 80 };
        let target = match split_host_port(authority) {
            Some((host, Some(port))) => ProxyTarget::Address { host, port },
            Some((host, None)) if host.parse::<std::net::IpAddr>().is_ok() => {
                ProxyTarget::Address {
                    host,
                    port: default_port,
                }
            }
            Some((host, None)) => ProxyTarget::Name(host),
            None => return None,
        };
        Some(Self { https, target, uri })
    }

    /// The default port of the scheme.
    #[must_use]
    pub const fn default_port(&self) -> u16 {
        if self.https { 443 } else { 80 }
    }
}

/// Splits `host[:port]` (IPv6 in brackets) into a lowercase host and a port.
/// `None` when the port is not a number.
#[must_use]
pub fn split_host_port(authority: &str) -> Option<(String, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(port) => Some(port.parse().ok()?),
            None if after.is_empty() => None,
            None => return None,
        };
        return Some((host.to_ascii_lowercase(), port));
    }
    match authority.rsplit_once(':') {
        // A bare IPv6 address (several colons) has no port.
        Some((host, _)) if host.contains(':') => Some((authority.to_ascii_lowercase(), None)),
        Some((host, port)) => Some((host.to_ascii_lowercase(), Some(port.parse().ok()?))),
        None => Some((authority.to_ascii_lowercase(), None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_listen_directives() {
        let l = NginxListen::parse(&args(&["443", "ssl", "http2"])).unwrap();
        assert_eq!((l.address, l.port, l.ssl), (None, Some(443), true));
        assert_eq!(l.params, ["http2"]);

        let l = NginxListen::parse(&args(&["[::]:443", "ssl", "default_server"])).unwrap();
        assert_eq!(l.address.as_deref(), Some("[::]"));
        assert_eq!(l.port, Some(443));
        assert!(l.default_server);

        assert_eq!(l.endpoint(), "[::]:443");
        assert!(!l.handed_over);

        let l = NginxListen::parse(&args(&["127.0.0.1:8080"])).unwrap();
        assert_eq!(
            (l.address.as_deref(), l.port),
            (Some("127.0.0.1"), Some(8080))
        );

        let l = NginxListen::parse(&args(&["127.0.0.1"])).unwrap();
        assert_eq!(
            (l.address.as_deref(), l.port),
            (Some("127.0.0.1"), Some(80))
        );

        let l = NginxListen::parse(&args(&["*:80", "default"])).unwrap();
        assert_eq!((l.address.as_deref(), l.port), (Some("*"), Some(80)));
        assert!(l.default_server);

        let l = NginxListen::parse(&args(&["unix:/run/nginx.sock"])).unwrap();
        assert_eq!(l.address.as_deref(), Some("unix:/run/nginx.sock"));
        assert_eq!(l.port, None);
        assert_eq!(l.endpoint(), "unix:/run/nginx.sock");
        assert_eq!(
            NginxListen::parse(&args(&["8080"])).unwrap().endpoint(),
            "8080"
        );

        assert!(NginxListen::parse(&[]).is_none());
    }

    #[test]
    fn parses_proxy_pass_targets() {
        let p = ProxyPass::parse("http://127.0.0.1:3000").unwrap();
        assert_eq!(
            p.target,
            ProxyTarget::Address {
                host: "127.0.0.1".into(),
                port: 3000
            }
        );
        assert!(!p.https);
        assert_eq!(p.uri, None);

        let p = ProxyPass::parse("https://App:8443/api/").unwrap();
        assert!(p.https);
        assert_eq!(
            p.target,
            ProxyTarget::Address {
                host: "app".into(),
                port: 8443
            }
        );
        assert_eq!(p.uri.as_deref(), Some("/api/"));

        let p = ProxyPass::parse("http://backend/").unwrap();
        assert_eq!(p.target, ProxyTarget::Name("backend".into()));
        assert_eq!(p.uri.as_deref(), Some("/"));

        let p = ProxyPass::parse("http://10.0.0.5").unwrap();
        assert_eq!(
            p.target,
            ProxyTarget::Address {
                host: "10.0.0.5".into(),
                port: 80
            }
        );

        let p = ProxyPass::parse("http://[::1]:9000").unwrap();
        assert_eq!(
            p.target,
            ProxyTarget::Address {
                host: "::1".into(),
                port: 9000
            }
        );

        let p = ProxyPass::parse("http://unix:/run/app.sock:/api").unwrap();
        assert_eq!(p.target, ProxyTarget::Unix("/run/app.sock".into()));
        assert_eq!(p.uri.as_deref(), Some("/api"));

        let p = ProxyPass::parse("http://$upstream_host:8080").unwrap();
        assert!(matches!(p.target, ProxyTarget::Dynamic(_)));

        assert!(ProxyPass::parse("grpc://app:50051").is_none());
        assert!(ProxyPass::parse("http://").is_none());
        assert!(ProxyPass::parse("http://app:port").is_none());
    }

    #[test]
    fn detects_variables_as_whole_words() {
        let d = NginxDirective::new("return", ["301", "https://$host$request_uri"]);
        assert!(d.mentions("$host"));
        assert!(!d.mentions("$request"));
        assert!(d.mentions("request_uri"));
        let d = NginxDirective::new("proxy_set_header", ["X-Forwarded-Proto", "${scheme}"]);
        assert!(d.mentions("$scheme"));
        let d = NginxDirective::new("set", ["$schemes", "x"]);
        assert!(!d.mentions("$scheme"));

        let mut nested = NginxDirective::new("if", ["($https", "=", "\"\")"]);
        nested.block = Some(vec![NginxDirective::new("return", ["404"])]);
        assert!(nested.mentions("$https"));
    }

    #[test]
    fn displays_directives_with_their_origin() {
        let mut d = NginxDirective::new("auth_basic", ["Restricted area"]);
        d.origin = Some("/etc/nginx/conf.d/app.conf:12".into());
        assert_eq!(
            d.to_string(),
            "auth_basic \"Restricted area\"; (/etc/nginx/conf.d/app.conf:12)"
        );
        let mut location = NginxLocation::prefix("/api");
        location.modifier = Some("^~".into());
        assert_eq!(location.to_string(), "location ^~ /api");
        assert!(NginxLocation::prefix("/").is_root());
    }
}
