//! Pure builders for the Caddy JSON configuration managed by Zefir.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zefir_domain::ports::{ProxyRoute, RouteId, RouteTarget, Upstream};
use zefir_domain::{Hostname, RouteMatch, RoutePath};

use super::order::PART_SEPARATOR;

/// Which certificate issuer Caddy uses for routed hostnames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsIssuer {
    /// Publicly trusted certificates from an ACME CA (Let's Encrypt by default).
    Acme {
        /// Account email for expiry notices (recommended).
        email: Option<String>,
        /// ACME directory URL; `None` uses Caddy's default (Let's Encrypt).
        ca: Option<String>,
    },
    /// Caddy's internal, locally-trusted CA. For tests and private networks.
    Internal,
}

/// Static settings of the Caddy server Zefir manages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSettings {
    /// Name of the server under `apps.http.servers`.
    pub server_name: String,
    /// Listen addresses of the HTTPS server. Caddy adds the HTTP→HTTPS redirect
    /// listener on the HTTP port automatically.
    pub listen: Vec<String>,
    /// Certificate issuer.
    pub tls: TlsIssuer,
    /// Admin API listen address to write into the config (for example
    /// `unix//run/zefir/caddy-admin.sock`). `None` keeps whatever is configured.
    pub admin_listen: Option<String>,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            server_name: "zefir".to_owned(),
            listen: vec![":443".to_owned()],
            tls: TlsIssuer::Acme {
                email: None,
                ca: None,
            },
            admin_listen: None,
        }
    }
}

fn issuer(tls: &TlsIssuer) -> Value {
    match tls {
        TlsIssuer::Internal => json!({ "module": "internal" }),
        TlsIssuer::Acme { email, ca } => {
            let mut issuer = json!({ "module": "acme" });
            if let Some(email) = email {
                issuer["email"] = json!(email);
            }
            if let Some(ca) = ca {
                issuer["ca"] = json!(ca);
            }
            issuer
        }
    }
}

/// The full configuration document for `POST /load`, preserving `routes` and the
/// `admin` section of the currently running configuration.
pub fn base_config(settings: &ServerSettings, current: &Value) -> Value {
    let routes = current
        .pointer(&format!(
            "/apps/http/servers/{}/routes",
            settings.server_name
        ))
        .filter(|r| r.is_array())
        .cloned()
        .unwrap_or_else(|| json!([]));
    let mut config = json!({
        "apps": {
            "http": {
                "servers": {
                    settings.server_name.as_str(): {
                        "listen": settings.listen,
                        "routes": routes,
                    }
                }
            },
            "tls": {
                "automation": {
                    "policies": [{ "issuers": [issuer(&settings.tls)] }]
                }
            }
        }
    });
    let admin = match &settings.admin_listen {
        Some(listen) => Some(json!({ "listen": listen })),
        None => current.get("admin").filter(|a| !a.is_null()).cloned(),
    };
    if let Some(admin) = admin {
        config["admin"] = admin;
    }
    config
}

/// The JSON array of upstreams for a `reverse_proxy` handler.
pub fn upstreams(upstreams: &[Upstream]) -> Value {
    Value::Array(
        upstreams
            .iter()
            .map(|u| json!({ "dial": u.dial() }))
            .collect(),
    )
}

/// The Caddy routes of a service: one for each path and kind of host (exact or
/// wildcard), because they stand in different places of the list (see
/// [`super::order`]). The first has the service's own `@id` (the one for whole
/// exact hosts, when there is one); the others add `:1`, `:2`...
///
/// The first handler of each is always the one that changes: `reverse_proxy`
/// (whose `upstreams` are switched atomically) or the maintenance
/// `static_response`.
pub fn routes(route: &ProxyRoute) -> Vec<Value> {
    let handler = match &route.target {
        RouteTarget::Upstreams(list) => json!({
            "handler": "reverse_proxy",
            "upstreams": upstreams(list),
        }),
        RouteTarget::Maintenance => json!({
            "handler": "static_response",
            "status_code": 503,
            "headers": {
                "Retry-After": ["30"],
                "Content-Type": ["text/plain; charset=utf-8"],
                "Cache-Control": ["no-store"],
            },
            "body": "Service temporarily unavailable.\n",
        }),
    };
    let mut groups: BTreeMap<(Option<&RoutePath>, bool), Vec<&str>> = BTreeMap::new();
    for RouteMatch { host, path } in &route.matches {
        groups
            .entry((path.as_ref(), host.is_wildcard()))
            .or_default()
            .push(host.as_str());
    }
    groups
        .into_iter()
        .enumerate()
        .map(|(part, ((path, _), hosts))| {
            let mut matcher = json!({ "host": hosts });
            if let Some(path) = path {
                matcher["path"] = path_patterns(path);
            }
            json!({
                "@id": part_id(&route.id, part),
                "match": [matcher],
                "handle": [handler],
                "terminal": true,
            })
        })
        .collect()
}

/// The patterns that match `path` and everything below it. Never `/api*`, which
/// would match `/apix` too. Caddy compares them with the decoded and cleaned
/// path of the request, ignoring case; the upstream gets the original one.
fn path_patterns(path: &RoutePath) -> Value {
    json!([path.as_str(), format!("{path}/*")])
}

/// The `@id` of the Caddy route number `part` of a service.
fn part_id(id: &RouteId, part: usize) -> String {
    if part == 0 {
        id.to_string()
    } else {
        format!("{id}{PART_SEPARATOR}{part}")
    }
}

/// Reads back the Caddy routes of the service `id`, in any order: `None` when
/// they are not exactly what [`routes`] writes (other handlers or fields, a
/// missing or an extra part, a hand edit).
pub fn parse_routes(id: &RouteId, parts: &[&Value]) -> Option<ProxyRoute> {
    let mut domains = Vec::new();
    for part in parts {
        let matcher = part.pointer("/match/0")?;
        let path = match matcher.get("path") {
            Some(patterns) => Some(RoutePath::new(patterns.get(0)?.as_str()?).ok()?),
            None => None,
        };
        for host in matcher.get("host")?.as_array()? {
            domains.push(RouteMatch {
                host: Hostname::new(host.as_str()?).ok()?,
                path: path.clone(),
            });
        }
    }
    let target = parse_target(parts.first()?.pointer("/handle/0")?)?;
    let parsed = ProxyRoute::new(id.clone(), domains, target);
    let written = routes(&parsed);
    let same = written.len() == parts.len() && written.iter().all(|w| parts.contains(&w));
    same.then_some(parsed)
}

/// The target of a service route's first handler.
fn parse_target(handler: &Value) -> Option<RouteTarget> {
    match handler.get("handler")?.as_str()? {
        "reverse_proxy" => handler
            .get("upstreams")?
            .as_array()?
            .iter()
            .map(|u| {
                let (host, port) = u.get("dial")?.as_str()?.rsplit_once(':')?;
                Some(Upstream::new(host, port.parse().ok()?))
            })
            .collect::<Option<Vec<_>>>()
            .map(RouteTarget::Upstreams),
        "static_response" => Some(RouteTarget::Maintenance),
        _ => None,
    }
}

/// A route of Zefir's own that forwards `hosts` to one upstream, outside the
/// service routes the agent reconciles: nginx during a migration from
/// Docker + nginx, or the Control Plane's dashboard.
///
/// Its `id` must not start with the route prefix, so the agent never removes
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRoute {
    /// The route's `@id`.
    pub id: String,
    /// The hostnames it matches (Caddy obtains their certificates).
    pub hosts: Vec<Hostname>,
    /// The upstream: `host:port`, or `unix//path/to.sock` (a path inside the
    /// Caddy container).
    pub dial: String,
    /// Response headers set on every response (for example
    /// `Strict-Transport-Security`).
    pub response_headers: Vec<(String, String)>,
}

/// The Caddy route object of a [`HostRoute`]: an optional `headers` handler,
/// then a plain `reverse_proxy`, which keeps the `Host` header and sets
/// `X-Forwarded-For`, `X-Forwarded-Proto` and `X-Forwarded-Host` (ignoring the
/// client's own values, since no proxy is trusted). Caddy obtains certificates
/// for the hosts like for any other route and flushes `text/event-stream`
/// responses immediately.
pub fn host_route(route: &HostRoute) -> Value {
    let mut handle = Vec::new();
    if !route.response_headers.is_empty() {
        let set: serde_json::Map<String, Value> = route
            .response_headers
            .iter()
            .map(|(name, value)| (name.clone(), json!([value])))
            .collect();
        handle.push(json!({ "handler": "headers", "response": { "set": set } }));
    }
    handle.push(json!({
        "handler": "reverse_proxy",
        "upstreams": [{ "dial": route.dial }],
    }));
    json!({
        "@id": route.id,
        "match": [{ "host": route.hosts.iter().map(Hostname::as_str).collect::<Vec<_>>() }],
        "handle": handle,
        "terminal": true,
    })
}

/// Returns `true` when one of `routes` (a server's `routes` array) whose `@id`
/// starts with `prefix` matches the whole of `host` and proxies it. A route for
/// a path of it does not count.
pub fn proxies_host(routes: &Value, prefix: &str, host: &Hostname) -> bool {
    routes.as_array().into_iter().flatten().any(|route| {
        let owned = route
            .get("@id")
            .and_then(Value::as_str)
            .is_some_and(|id| id.starts_with(prefix));
        let matches = route
            .get("match")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|m| m.get("path").is_none())
            .filter_map(|m| m.get("host").and_then(Value::as_array))
            .flatten()
            .any(|h| h.as_str() == Some(host.as_str()));
        let proxies =
            route.pointer("/handle/0/handler").and_then(Value::as_str) == Some("reverse_proxy");
        owned && matches && proxies
    })
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use super::*;

    /// The migration's nginx fallback: a host route without extra headers.
    fn fallback_route(id: &str, hosts: &[Hostname], dial: &str) -> Value {
        host_route(&HostRoute {
            id: id.to_owned(),
            hosts: hosts.to_vec(),
            dial: dial.to_owned(),
            response_headers: Vec::new(),
        })
    }

    /// The only Caddy route of a service.
    fn route(route: &ProxyRoute) -> Value {
        let mut parts = routes(route);
        assert_eq!(parts.len(), 1, "{parts:?}");
        parts.remove(0)
    }

    fn parse_route(value: &Value) -> Option<ProxyRoute> {
        parse_routes(&RouteId::new("zefir-svc-shop--api").unwrap(), &[value])
    }

    fn proxy_route(target: RouteTarget) -> ProxyRoute {
        ProxyRoute::new(
            RouteId::new("zefir-svc-shop--api").unwrap(),
            [
                Hostname::new("shop.example").unwrap(),
                Hostname::new("www.shop.example").unwrap(),
            ],
            target,
        )
    }

    #[test]
    fn proxy_route_json() {
        let up = Upstream::new("zefir-shop--api", NonZeroU16::new(8080).unwrap());
        let json = route(&proxy_route(RouteTarget::Upstreams(vec![up])));
        assert_eq!(
            json,
            json!({
                "@id": "zefir-svc-shop--api",
                "match": [{ "host": ["shop.example", "www.shop.example"] }],
                "handle": [{
                    "handler": "reverse_proxy",
                    "upstreams": [{ "dial": "zefir-shop--api:8080" }],
                }],
                "terminal": true,
            })
        );
    }

    #[test]
    fn fallback_route_json() {
        let hosts = [Hostname::new("blog.example.com").unwrap()];
        assert_eq!(
            fallback_route("zefir-nginx-fallback", &hosts, "172.18.0.1:8080"),
            json!({
                "@id": "zefir-nginx-fallback",
                "match": [{ "host": ["blog.example.com"] }],
                "handle": [{
                    "handler": "reverse_proxy",
                    "upstreams": [{ "dial": "172.18.0.1:8080" }],
                }],
                "terminal": true,
            })
        );
    }

    #[test]
    fn host_route_json_with_response_headers() {
        let route = HostRoute {
            id: "zefir-dashboard".into(),
            hosts: vec![Hostname::new("zefir.example.com").unwrap()],
            dial: "unix//run/zefir/control/http.sock".into(),
            response_headers: vec![(
                "Strict-Transport-Security".into(),
                "max-age=31536000".into(),
            )],
        };
        assert_eq!(
            host_route(&route),
            json!({
                "@id": "zefir-dashboard",
                "match": [{ "host": ["zefir.example.com"] }],
                "handle": [
                    {
                        "handler": "headers",
                        "response": { "set": {
                            "Strict-Transport-Security": ["max-age=31536000"],
                        }},
                    },
                    {
                        "handler": "reverse_proxy",
                        "upstreams": [{ "dial": "unix//run/zefir/control/http.sock" }],
                    },
                ],
                "terminal": true,
            })
        );
    }

    #[test]
    fn finds_the_route_proxying_a_host() {
        let up = Upstream::new("zefir-shop--api", NonZeroU16::new(8080).unwrap());
        let shop = Hostname::new("shop.example").unwrap();
        let blog = Hostname::new("blog.example.com").unwrap();
        let list = json!([
            route(&proxy_route(RouteTarget::Upstreams(vec![up]))),
            fallback_route("zefir-nginx-fallback", std::slice::from_ref(&blog), "x:1"),
        ]);
        assert!(proxies_host(&list, "zefir-svc-", &shop));
        assert!(
            !proxies_host(&list, "zefir-svc-", &blog),
            "not a Zefir route"
        );
        let maintenance = json!([route(&proxy_route(RouteTarget::Maintenance))]);
        assert!(!proxies_host(&maintenance, "zefir-svc-", &shop));
        assert!(!proxies_host(&Value::Null, "zefir-svc-", &shop));
        // Only a path of the host: the rest of it is not proxied.
        let api = ProxyRoute::new(
            RouteId::new("zefir-svc-shop--api").unwrap(),
            ["shop.example/api".parse::<RouteMatch>().unwrap()],
            RouteTarget::Upstreams(vec![Upstream::new("a", NonZeroU16::MIN)]),
        );
        assert!(!proxies_host(&json!(routes(&api)), "zefir-svc-", &shop));
    }

    #[test]
    fn maintenance_route_answers_503() {
        let json = route(&proxy_route(RouteTarget::Maintenance));
        assert_eq!(json["handle"][0]["handler"], "static_response");
        assert_eq!(json["handle"][0]["status_code"], 503);
    }

    #[test]
    fn base_config_preserves_routes_and_admin() {
        let current = json!({
            "admin": { "listen": "0.0.0.0:2019" },
            "apps": { "http": { "servers": { "zefir": {
                "listen": [":8443"],
                "routes": [{ "@id": "zefir-svc-a--b" }],
            }}}},
        });
        let settings = ServerSettings {
            tls: TlsIssuer::Acme {
                email: Some("ops@example.com".into()),
                ca: None,
            },
            ..ServerSettings::default()
        };
        let config = base_config(&settings, &current);
        assert_eq!(config["admin"]["listen"], "0.0.0.0:2019");
        assert_eq!(
            config["apps"]["http"]["servers"]["zefir"]["listen"],
            json!([":443"])
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["zefir"]["routes"][0]["@id"],
            "zefir-svc-a--b"
        );
        assert_eq!(
            config["apps"]["tls"]["automation"]["policies"][0]["issuers"][0],
            json!({ "module": "acme", "email": "ops@example.com" })
        );
    }

    #[test]
    fn base_config_from_empty_caddy() {
        let settings = ServerSettings {
            tls: TlsIssuer::Internal,
            admin_listen: Some("unix//run/zefir/caddy.sock".into()),
            ..ServerSettings::default()
        };
        let config = base_config(&settings, &Value::Null);
        assert_eq!(
            config["apps"]["http"]["servers"]["zefir"]["routes"],
            json!([])
        );
        assert_eq!(config["admin"]["listen"], "unix//run/zefir/caddy.sock");
        assert_eq!(
            config["apps"]["tls"]["automation"]["policies"][0]["issuers"][0]["module"],
            "internal"
        );
    }

    #[test]
    fn written_routes_read_back() {
        let up = Upstream::new("zefir-shop--api-blue", NonZeroU16::new(8080).unwrap());
        for target in [RouteTarget::Upstreams(vec![up]), RouteTarget::Maintenance] {
            let written = proxy_route(target);
            assert_eq!(parse_route(&route(&written)), Some(written));
        }
    }

    #[test]
    fn exact_and_wildcard_hosts_are_apart_and_read_back() {
        let hosts = ["*.shop.example", "shop.example", "*.api.example"];
        let written = ProxyRoute::new(
            RouteId::new("zefir-svc-shop--api").unwrap(),
            hosts.map(|h| Hostname::new(h).unwrap()),
            RouteTarget::Maintenance,
        );
        let parts = routes(&written);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["@id"], "zefir-svc-shop--api");
        assert_eq!(parts[0]["match"], json!([{ "host": ["shop.example"] }]));
        assert_eq!(parts[1]["@id"], "zefir-svc-shop--api:1");
        assert_eq!(
            parts[1]["match"],
            json!([{ "host": ["*.api.example", "*.shop.example"] }])
        );
        let both: Vec<&Value> = parts.iter().rev().collect();
        assert_eq!(parse_routes(&written.id, &both), Some(written.clone()));
        // Half of it, or a part twice, is not the service's route.
        assert_eq!(parse_routes(&written.id, &both[..1]), None);
        assert_eq!(
            parse_routes(&written.id, &[&parts[0], &parts[1], &parts[1]]),
            None
        );
    }

    #[test]
    fn paths_get_routes_of_their_own_and_read_back() {
        let matches = [
            "*.shop.example/api",
            "shop.example/api",
            "shop.example/api/v2",
            "www.shop.example/api",
            "shop.example",
        ];
        let written = ProxyRoute::new(
            RouteId::new("zefir-svc-shop--api").unwrap(),
            matches.map(|m| m.parse::<RouteMatch>().unwrap()),
            RouteTarget::Maintenance,
        );
        let parts = routes(&written);
        let seen: Vec<Value> = parts
            .iter()
            .map(|p| json!([p["@id"], p["match"]]))
            .collect();
        assert_eq!(
            json!(seen),
            json!([
                ["zefir-svc-shop--api", [{ "host": ["shop.example"] }]],
                ["zefir-svc-shop--api:1", [{
                    "host": ["shop.example", "www.shop.example"],
                    "path": ["/api", "/api/*"],
                }]],
                ["zefir-svc-shop--api:2", [{
                    "host": ["*.shop.example"],
                    "path": ["/api", "/api/*"],
                }]],
                ["zefir-svc-shop--api:3", [{
                    "host": ["shop.example"],
                    "path": ["/api/v2", "/api/v2/*"],
                }]],
            ])
        );
        let all: Vec<&Value> = parts.iter().collect();
        assert_eq!(parse_routes(&written.id, &all), Some(written.clone()));
        // The first part alone is another route: it must not pass for this one.
        assert_ne!(parse_routes(&written.id, &all[..1]), Some(written));
        for patterns in [json!(["/api*"]), json!(["/api"]), json!([]), json!("/api")] {
            let mut edited = parts[1].clone();
            edited["@id"] = json!("zefir-svc-shop--api");
            edited["match"][0]["path"] = patterns;
            assert_eq!(parse_route(&edited), None, "{edited}");
        }
    }

    #[test]
    fn foreign_or_edited_routes_do_not_read_back() {
        let written = route(&proxy_route(RouteTarget::Maintenance));
        let edits: [fn(&mut Value); 6] = [
            |v| v["@id"] = json!("Not A Valid Id"),
            |v| v["match"][0]["host"] = json!(["not a host"]),
            |v| v["handle"][0]["handler"] = json!("file_server"),
            |v| v["handle"][0]["body"] = json!("edited"),
            |v| v["terminal"] = json!(false),
            |v| {
                v["handle"] =
                    json!([{ "handler": "reverse_proxy", "upstreams": [{ "dial": "nohost" }] }]);
            },
        ];
        for edit in edits {
            let mut value = written.clone();
            edit(&mut value);
            assert_eq!(parse_route(&value), None, "{value}");
        }
        let host = host_route(&HostRoute {
            id: "zefir-svc-shop--api".into(),
            hosts: vec![Hostname::new("shop.example").unwrap()],
            dial: "127.0.0.1:1".into(),
            response_headers: vec![("X-Extra".into(), "1".into())],
        });
        assert_eq!(parse_route(&host), None, "a headers handler first");
        assert_eq!(parse_route(&Value::Null), None);
    }
}
