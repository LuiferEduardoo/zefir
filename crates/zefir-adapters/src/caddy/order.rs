//! The list of routes of Caddy's managed server, as pure functions over its
//! JSON: which routes belong to which service, and in which order they stand.
//!
//! Caddy uses the first route that matches a request, so the order decides who
//! answers. [`arrange`] puts the most specific routes first and depends only on
//! the routes themselves, never on which service was written last:
//!
//! 1. service routes for exact hosts, longer paths first and whole hosts last;
//! 2. every other route (the dashboard, the migration's nginx fallback, foreign
//!    ones), in their current order;
//! 3. service routes for wildcard hosts, in the same way. They never take a
//!    request that a route for its exact host matches.
//!
//! The gateway changes the list by computing a new one here and replacing the
//! whole array at once (see [`super::CaddyGateway`]).

use std::cmp::Reverse;
use std::collections::BTreeMap;

use serde_json::Value;
use zefir_domain::ports::{ObservedRoute, RouteId};

use super::config;

/// Separates the id of a service's route from the number of its further Caddy
/// routes (`zefir-svc-shop--api:1`). [`RouteId`] does not allow it, so the id of
/// a service is never ambiguous.
pub const PART_SEPARATOR: char = ':';

/// The service route `value` is a part of; `None` for every route outside
/// `prefix`.
pub fn owner(value: &Value, prefix: &str) -> Option<RouteId> {
    let id = value.get("@id")?.as_str()?;
    let base = id.split_once(PART_SEPARATOR).map_or(id, |(base, _)| base);
    base.starts_with(prefix)
        .then(|| RouteId::new(base).ok())
        .flatten()
}

/// `true` when a route matches wildcard hosts, or any host.
fn is_wide(value: &Value) -> bool {
    let Some(matchers) = value.get("match").and_then(Value::as_array) else {
        return true;
    };
    matchers.is_empty()
        || matchers
            .iter()
            .any(|m| match m.get("host").and_then(Value::as_array) {
                None => true,
                Some(hosts) => hosts
                    .iter()
                    .any(|h| h.as_str().is_none_or(|h| h.starts_with('*'))),
            })
}

/// The length of the path a service route matches; 0 for whole hosts.
fn path_len(value: &Value) -> usize {
    value
        .pointer("/match/0/path/0")
        .and_then(Value::as_str)
        .map_or(0, str::len)
}

/// `routes` in the order Zefir wants (see the module docs). Routes that tie
/// keep their relative order, so arranging twice changes nothing.
pub fn arrange(routes: Vec<Value>, prefix: &str) -> Vec<Value> {
    let mut exact = Vec::with_capacity(routes.len());
    let mut others = Vec::new();
    let mut wide = Vec::new();
    for route in routes {
        if owner(&route, prefix).is_none() {
            others.push(route);
        } else if is_wide(&route) {
            wide.push(route);
        } else {
            exact.push(route);
        }
    }
    // Stable: paths of the same length never match the same request.
    exact.sort_by_key(|route| Reverse(path_len(route)));
    wide.sort_by_key(|route| Reverse(path_len(route)));
    exact.append(&mut others);
    exact.append(&mut wide);
    exact
}

/// The list with the routes of the service `id` replaced by `parts` (none
/// removes them), arranged. A new service goes before its peers.
pub fn with_service(routes: &[Value], prefix: &str, id: &RouteId, parts: Vec<Value>) -> Vec<Value> {
    let owned = |route: &Value| owner(route, prefix).as_ref() == Some(id);
    let at = routes.iter().position(owned).unwrap_or(0);
    let mut list: Vec<Value> = routes[..at].to_vec();
    list.extend(parts);
    list.extend(routes[at..].iter().filter(|r| !owned(r)).cloned());
    arrange(list, prefix)
}

/// The list with the route `body`, which belongs to no service, replacing the
/// one with the same `@id` or added after its peers, arranged.
pub fn with_host_route(routes: &[Value], prefix: &str, body: &Value) -> Vec<Value> {
    let id = body.get("@id");
    let mut list = routes.to_vec();
    match list.iter_mut().find(|r| r.get("@id") == id) {
        Some(current) => *current = body.clone(),
        None => list.push(body.clone()),
    }
    arrange(list, prefix)
}

/// The service routes in `routes`, sorted by id. The contents of a service are
/// `None` when its routes are not exactly what [`config::routes`] writes, or do
/// not stand where [`arrange`] puts them: writing them again repairs both.
pub fn observe(routes: &[Value], prefix: &str) -> Vec<ObservedRoute> {
    let arranged = arrange(routes.to_vec(), prefix);
    let mut services: BTreeMap<RouteId, (Vec<&Value>, bool)> = BTreeMap::new();
    for (route, wanted) in routes.iter().zip(&arranged) {
        if let Some(id) = owner(route, prefix) {
            let (parts, in_place) = services.entry(id).or_insert_with(|| (Vec::new(), true));
            parts.push(route);
            *in_place &= route == wanted;
        }
    }
    services
        .into_iter()
        .map(|(id, (parts, in_place))| ObservedRoute {
            route: in_place
                .then(|| config::parse_routes(&id, &parts))
                .flatten(),
            id,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;
    use zefir_domain::RouteMatch;
    use zefir_domain::ports::{ProxyRoute, RouteTarget};

    use super::*;

    const PREFIX: &str = "zefir-svc-";

    fn route(id: &str, hosts: &[&str]) -> Value {
        json!({ "@id": id, "match": [{ "host": hosts }] })
    }

    fn ids(routes: &[Value]) -> Vec<&str> {
        routes.iter().map(|r| r["@id"].as_str().unwrap()).collect()
    }

    fn id(value: &str) -> RouteId {
        RouteId::new(value).unwrap()
    }

    #[test]
    fn parts_belong_to_their_service() {
        let owner = |value: &str| owner(&json!({ "@id": value }), PREFIX);
        assert_eq!(owner("zefir-svc-a--b"), Some(id("zefir-svc-a--b")));
        assert_eq!(owner("zefir-svc-a--b:1"), Some(id("zefir-svc-a--b")));
        for foreign in [
            "zefir-dashboard",
            "zefir-svc-UPPER",
            "other:zefir-svc-a--b",
            "",
        ] {
            assert_eq!(owner(foreign), None, "{foreign:?}");
        }
        assert_eq!(super::owner(&json!({}), PREFIX), None);
    }

    #[test]
    fn wildcards_go_after_every_other_route() {
        let list = vec![
            route("zefir-svc-a--wild", &["*.example.com"]),
            route("foreign", &["x.example.com"]),
            route("zefir-svc-a--api", &["api.example.com"]),
            route("zefir-dashboard", &["zefir.example.com"]),
            json!({ "@id": "zefir-svc-a--any" }),
        ];
        let arranged = arrange(list, PREFIX);
        assert_eq!(
            ids(&arranged),
            [
                "zefir-svc-a--api",
                "foreign",
                "zefir-dashboard",
                "zefir-svc-a--wild",
                "zefir-svc-a--any"
            ]
        );
        assert_eq!(arrange(arranged.clone(), PREFIX), arranged, "idempotent");
    }

    #[test]
    fn the_dashboard_is_never_behind_a_wildcard_service() {
        let list = [route("zefir-svc-a--wild", &["*.example.com"])];
        let dashboard = route("zefir-dashboard", &["zefir.example.com"]);
        let added = with_host_route(&list, PREFIX, &dashboard);
        assert_eq!(ids(&added), ["zefir-dashboard", "zefir-svc-a--wild"]);
        assert_eq!(with_host_route(&added, PREFIX, &dashboard), added);
        // Appended by an older version: put back in place, though unchanged.
        let old = [list[0].clone(), dashboard.clone()];
        assert_eq!(with_host_route(&old, PREFIX, &dashboard), added);
    }

    #[test]
    fn a_service_is_replaced_in_place_and_removed_with_all_its_parts() {
        let list = [
            route("zefir-svc-a--x", &["x.example.com"]),
            route("zefir-svc-a--y", &["y.example.com"]),
            route("zefir-svc-a--z", &["z.example.com"]),
            route("foreign", &["f.example.com"]),
            route("zefir-svc-a--y:1", &["*.y.example.com"]),
        ];
        let y = id("zefir-svc-a--y");
        let new = route("zefir-svc-a--y", &["new.example.com"]);
        let replaced = with_service(&list, PREFIX, &y, vec![new.clone()]);
        assert_eq!(
            ids(&replaced),
            [
                "zefir-svc-a--x",
                "zefir-svc-a--y",
                "zefir-svc-a--z",
                "foreign"
            ]
        );
        assert_eq!(replaced[1], new);
        assert_eq!(
            ids(&with_service(&list, PREFIX, &y, vec![])),
            ["zefir-svc-a--x", "zefir-svc-a--z", "foreign"]
        );
        let first = route("zefir-svc-a--new", &["n.example.com"]);
        let added = with_service(&list, PREFIX, &id("zefir-svc-a--new"), vec![first]);
        assert_eq!(ids(&added)[0], "zefir-svc-a--new");
    }

    /// Whether a service route matches a request, as Caddy does for the
    /// patterns Zefir writes.
    fn matches(route: &Value, host: &str, path: &str) -> bool {
        let matcher = &route["match"][0];
        let host_matches = matcher["host"].as_array().unwrap().iter().any(|h| {
            let h = h.as_str().unwrap();
            h == host
                || h.strip_prefix('*')
                    .is_some_and(|rest| host.split_once('.').is_some_and(|(_, d)| rest[1..] == *d))
        });
        let path_matches = matcher["path"].as_array().is_none_or(|patterns| {
            patterns.iter().any(|p| {
                let p = p.as_str().unwrap();
                p.strip_suffix('*')
                    .map_or(p == path, |prefix| path.starts_with(prefix))
            })
        });
        host_matches && path_matches
    }

    proptest! {
        /// Whatever the order the services are written in, the first route that
        /// matches a request belongs to the service with the most specific
        /// domain, computed here straight from the domains.
        #[test]
        fn the_first_match_is_the_most_specific(
            owners in proptest::collection::btree_map(
                (0..4_usize, 0..5_usize),
                0..4_usize,
                1..14,
            ),
            order in Just(vec![0, 1, 2, 3]).prop_shuffle(),
        ) {
            const HOSTS: [&str; 4] = ["a.test.example", "b.test.example", "*.test.example", "c.example"];
            const PATHS: [&str; 5] = ["", "/api", "/api/v2", "/apix", "/b"];
            let mut list = vec![route("foreign", &["f.example"])];
            for service in order {
                let id = id(&format!("zefir-svc-a--s{service}"));
                let domains = owners
                    .iter()
                    .filter(|(_, owner)| **owner == service)
                    .map(|((h, p), _)| format!("{}{}", HOSTS[*h], PATHS[*p]))
                    .map(|m| m.parse::<RouteMatch>().unwrap());
                let wanted = ProxyRoute::new(id.clone(), domains, RouteTarget::Maintenance);
                list = with_service(&list, PREFIX, &id, config::routes(&wanted));
            }
            prop_assert_eq!(&arrange(list.clone(), PREFIX), &list);
            for seen in observe(&list, PREFIX) {
                prop_assert!(seen.route.is_some());
            }

            for host in ["a.test.example", "b.test.example", "z.test.example", "c.example"] {
                for path in ["/", "/api", "/api/", "/api/v2/x", "/api/v3", "/apix", "/b/c", "/bb"] {
                    let best = owners
                        .iter()
                        .filter(|((h, p), _)| {
                            let (h, p) = (HOSTS[*h], PATHS[*p]);
                            let wild = h.starts_with('*') && host.ends_with(".test.example");
                            let below = path == p || path.starts_with(&format!("{p}/"));
                            (h == host || wild) && below
                        })
                        .max_by_key(|((h, p), _)| (!HOSTS[*h].starts_with('*'), PATHS[*p].len()))
                        .map(|(_, service)| format!("zefir-svc-a--s{service}"));
                    let first = list
                        .iter()
                        .find(|r| matches(r, host, path))
                        .and_then(|r| owner(r, PREFIX))
                        .map(|id| id.to_string());
                    prop_assert_eq!(first, best, "{}{} in {:?}", host, path, ids(&list));
                }
            }
        }
    }
}
