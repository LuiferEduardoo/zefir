//! Pure builders for the Caddy JSON configuration managed by Zefir.

use serde_json::{Value, json};
use zefir_domain::ports::{ProxyRoute, RouteTarget, Upstream};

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

/// The Caddy route object for a domain route.
///
/// The first handler is always the one that changes: `reverse_proxy` (whose
/// `upstreams` are switched atomically) or the maintenance `static_response`.
pub fn route(route: &ProxyRoute) -> Value {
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
    json!({
        "@id": route.id.as_str(),
        "match": [{ "host": route.hosts.iter().map(zefir_domain::Hostname::as_str).collect::<Vec<_>>() }],
        "handle": [handler],
        "terminal": true,
    })
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use zefir_domain::Hostname;
    use zefir_domain::ports::RouteId;

    use super::*;

    fn proxy_route(target: RouteTarget) -> ProxyRoute {
        ProxyRoute {
            id: RouteId::new("zefir-svc-shop--api").unwrap(),
            hosts: vec![
                Hostname::new("shop.example").unwrap(),
                Hostname::new("www.shop.example").unwrap(),
            ],
            target,
        }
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
}
