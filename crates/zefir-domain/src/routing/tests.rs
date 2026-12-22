//! Scenario tests of route convergence.
#![allow(clippy::unwrap_used)]

use std::num::NonZeroU16;

use super::*;
use crate::Hostname;
use crate::ports::{RouteTarget, Upstream};

const NONE: [RouteRepair; 0] = [];

pub(super) fn id(name: &str) -> RouteId {
    RouteId::new(format!("zefir-svc-shop--{name}")).unwrap()
}

pub(super) fn proxying(name: &str, container: &str) -> ProxyRoute {
    ProxyRoute {
        id: id(name),
        hosts: vec![Hostname::new(format!("{name}.example.com")).unwrap()],
        target: RouteTarget::Upstreams(vec![Upstream::new(
            container,
            NonZeroU16::new(8080).unwrap(),
        )]),
    }
}

pub(super) fn maintenance(name: &str) -> ProxyRoute {
    ProxyRoute {
        target: RouteTarget::Maintenance,
        ..proxying(name, "unused")
    }
}

fn seen(route: &ProxyRoute) -> ObservedRoute {
    ObservedRoute {
        id: route.id.clone(),
        route: Some(route.clone()),
    }
}

fn unrecognized(name: &str) -> ObservedRoute {
    ObservedRoute {
        id: id(name),
        route: None,
    }
}

#[test]
fn nothing_to_do_when_everything_matches() {
    let api = proxying("api", "zefir-shop--api-blue");
    let web = maintenance("web");
    let expected = [
        ExpectedRoute::Present(api.clone()),
        ExpectedRoute::Present(web.clone()),
        ExpectedRoute::Absent(id("worker")),
    ];
    assert_eq!(
        plan_route_repairs(&expected, &[seen(&api), seen(&web)]),
        NONE
    );
    assert_eq!(plan_route_repairs(&[], &[]), NONE);
}

#[test]
fn an_empty_proxy_gets_every_route_back() {
    let api = proxying("api", "zefir-shop--api-blue");
    let web = maintenance("web");
    let expected = [
        ExpectedRoute::Present(api.clone()),
        ExpectedRoute::Absent(id("worker")),
        ExpectedRoute::Present(web.clone()),
    ];
    assert_eq!(
        plan_route_repairs(&expected, &[]),
        [RouteRepair::Create(api), RouteRepair::Create(web)]
    );
}

#[test]
fn a_route_to_the_previous_colour_is_replaced() {
    let live = proxying("api", "zefir-shop--api-green");
    let stale = proxying("api", "zefir-shop--api-blue");
    assert_eq!(
        plan_route_repairs(&[ExpectedRoute::Present(live.clone())], &[seen(&stale)]),
        [RouteRepair::Replace(live)]
    );
}

#[test]
fn maintenance_and_proxying_replace_each_other() {
    let up = proxying("api", "zefir-shop--api-blue");
    let down = maintenance("api");
    assert_eq!(
        plan_route_repairs(&[ExpectedRoute::Present(down.clone())], &[seen(&up)]),
        [RouteRepair::Replace(down.clone())]
    );
    assert_eq!(
        plan_route_repairs(&[ExpectedRoute::Present(up.clone())], &[seen(&down)]),
        [RouteRepair::Replace(up)]
    );
}

#[test]
fn changed_hosts_are_replaced() {
    let wanted = proxying("api", "zefir-shop--api-blue");
    let mut current = wanted.clone();
    current
        .hosts
        .push(Hostname::new("old.example.com").unwrap());
    assert_eq!(
        plan_route_repairs(&[ExpectedRoute::Present(wanted.clone())], &[seen(&current)]),
        [RouteRepair::Replace(wanted)]
    );
}

#[test]
fn unrecognized_contents_are_replaced() {
    let wanted = proxying("api", "zefir-shop--api-blue");
    assert_eq!(
        plan_route_repairs(
            &[ExpectedRoute::Present(wanted.clone())],
            &[unrecognized("api")]
        ),
        [RouteRepair::Replace(wanted)]
    );
}

#[test]
fn a_route_that_should_be_absent_is_removed() {
    let stale = proxying("worker", "zefir-shop--worker-blue");
    assert_eq!(
        plan_route_repairs(&[ExpectedRoute::Absent(id("worker"))], &[seen(&stale)]),
        [RouteRepair::Remove(id("worker"))]
    );
    assert_eq!(
        plan_route_repairs(
            &[ExpectedRoute::Absent(id("worker"))],
            &[unrecognized("worker")]
        ),
        [RouteRepair::Remove(id("worker"))]
    );
}

#[test]
fn routes_without_an_expectation_are_left_alone() {
    let orphan = proxying("gone", "zefir-shop--gone-blue");
    let api = proxying("api", "zefir-shop--api-blue");
    let observed = [seen(&orphan), unrecognized("other"), seen(&api)];
    assert_eq!(
        plan_route_repairs(&[ExpectedRoute::Present(api)], &observed),
        NONE
    );
    assert_eq!(plan_route_repairs(&[], &observed), NONE);
}

#[test]
fn the_first_expectation_of_an_id_wins() {
    let first = proxying("api", "zefir-shop--api-blue");
    let second = maintenance("api");
    let expected = [
        ExpectedRoute::Present(first.clone()),
        ExpectedRoute::Present(second),
        ExpectedRoute::Absent(id("api")),
    ];
    assert_eq!(
        plan_route_repairs(&expected, &[]),
        [RouteRepair::Create(first.clone())]
    );
    assert_eq!(plan_route_repairs(&expected, &[seen(&first)]), NONE);
}

#[test]
fn repairs_name_their_route_and_kind() {
    let api = proxying("api", "zefir-shop--api-blue");
    let create = RouteRepair::Create(api.clone());
    let replace = RouteRepair::Replace(api);
    let remove = RouteRepair::Remove(id("api"));
    for repair in [&create, &replace, &remove] {
        assert_eq!(repair.id(), &id("api"));
    }
    assert_eq!(
        [create.as_str(), replace.as_str(), remove.as_str()],
        ["create", "replace", "remove"]
    );
    assert_eq!(ExpectedRoute::Absent(id("x")).id(), &id("x"));
    assert_eq!(ExpectedRoute::Present(maintenance("x")).id(), &id("x"));
}
