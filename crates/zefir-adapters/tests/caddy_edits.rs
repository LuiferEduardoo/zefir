//! `CaddyGateway` against an in-process stand-in of the Caddy Admin API: how it
//! edits the route list, and what happens when someone else edits it too.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use zefir_adapters::caddy::{AdminEndpoint, CaddyConfig, CaddyGateway, HostRoute, RouteChange};
use zefir_domain::ports::{ProxyError, ProxyGateway, ProxyRoute, RouteId, RouteTarget, Upstream};
use zefir_domain::{Hostname, RouteMatch};

const ROUTES: &str = "/config/apps/http/servers/zefir/routes";

/// The route list, or `None` without the managed server.
struct Fake {
    routes: Option<Vec<Value>>,
    /// Bumped by every change: the `Etag`.
    version: u32,
    /// Changes another writer makes right before our next writes.
    races: Vec<Value>,
    writes: usize,
}

#[derive(Clone)]
struct Caddy(Arc<Mutex<Fake>>);

async fn admin(State(caddy): State<Caddy>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let mut fake = caddy.0.lock().unwrap();
    let missing = || {
        (
            StatusCode::BAD_REQUEST,
            r#"{"error":"invalid traversal path at: x"}"#,
        )
            .into_response()
    };
    if let Some(id) = parts.uri.path().strip_prefix("/id/") {
        let found = fake.routes.iter().flatten().find(|r| r["@id"] == id);
        return found.map_or_else(missing, |r| r.to_string().into_response());
    }
    assert_eq!(parts.uri.path(), ROUTES);
    if fake.routes.is_none() {
        return missing();
    }
    if parts.method == "GET" {
        let etag = format!("\"{ROUTES} {}\"", fake.version);
        let body = Value::Array(fake.routes.clone().unwrap()).to_string();
        return ([("etag", etag)], body).into_response();
    }
    assert_eq!(parts.method, "PATCH", "routes are only replaced as a whole");
    if let Some(route) = fake.races.pop() {
        fake.routes.as_mut().unwrap().push(route);
        fake.version += 1;
    }
    let current = format!("\"{ROUTES} {}\"", fake.version);
    if parts.headers["if-match"] != current.as_str() {
        return (StatusCode::PRECONDITION_FAILED, r#"{"error":"changed"}"#).into_response();
    }
    fake.routes = Some(serde_json::from_slice(&body).unwrap());
    fake.version += 1;
    fake.writes += 1;
    StatusCode::OK.into_response()
}

impl Caddy {
    async fn start(routes: Option<Vec<Value>>) -> (Self, CaddyGateway) {
        let caddy = Self(Arc::new(Mutex::new(Fake {
            routes,
            version: 0,
            races: Vec::new(),
            writes: 0,
        })));
        let app = Router::new().fallback(admin).with_state(caddy.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let gateway =
            CaddyGateway::new(CaddyConfig::new(AdminEndpoint::Http(url), "zefir-svc-")).unwrap();
        (caddy, gateway)
    }

    fn ids(&self) -> Vec<String> {
        let fake = self.0.lock().unwrap();
        let ids = fake.routes.iter().flatten().map(|r| r["@id"].as_str());
        ids.map(|id| id.unwrap().to_owned()).collect()
    }

    fn race(&self, times: usize) {
        self.0.lock().unwrap().races = (0..times)
            .map(|n| json!({ "@id": format!("raced-{n}"), "match": [{ "host": ["r.test"] }] }))
            .collect();
    }

    fn writes(&self) -> usize {
        self.0.lock().unwrap().writes
    }
}

fn id(name: &str) -> RouteId {
    RouteId::new(format!("zefir-svc-shop--{name}")).unwrap()
}

fn up(container: &str) -> Vec<Upstream> {
    vec![Upstream::new(container, NonZeroU16::new(80).unwrap())]
}

fn route(name: &str, hosts: &[&str]) -> ProxyRoute {
    ProxyRoute::new(
        id(name),
        hosts.iter().map(|h| h.parse::<RouteMatch>().unwrap()),
        RouteTarget::Upstreams(up(name)),
    )
}

#[tokio::test]
async fn a_change_made_meanwhile_is_kept() {
    let (caddy, gateway) = Caddy::start(Some(vec![])).await;
    caddy.race(4);
    gateway
        .upsert_route(&route("api", &["a.test"]))
        .await
        .unwrap();
    assert_eq!(
        caddy.ids(),
        [
            "zefir-svc-shop--api",
            "raced-3",
            "raced-2",
            "raced-1",
            "raced-0"
        ]
    );
    assert_eq!(caddy.writes(), 1);
}

#[tokio::test]
async fn it_gives_up_when_others_win_every_time() {
    let (caddy, gateway) = Caddy::start(Some(vec![])).await;
    caddy.race(5);
    let err = gateway
        .upsert_route(&route("api", &["a.test"]))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProxyError::Rejected { status: 412, .. }),
        "{err:?}"
    );
    assert_eq!(caddy.writes(), 0);
}

#[tokio::test]
async fn nothing_is_sent_when_nothing_changes() {
    let (caddy, gateway) = Caddy::start(Some(vec![])).await;
    let api = route("api", &["a.test", "a.test/api"]);
    gateway.upsert_route(&api).await.unwrap();
    gateway.upsert_route(&api).await.unwrap();
    gateway
        .switch_upstreams(&id("api"), &up("api"))
        .await
        .unwrap();
    gateway.remove_route(&id("missing")).await.unwrap();
    assert_eq!(caddy.writes(), 1);
}

#[tokio::test]
async fn every_part_of_a_service_switches_in_one_write() {
    let (caddy, gateway) = Caddy::start(Some(vec![])).await;
    let mut api = route("api", &["a.test", "a.test/api"]);
    gateway.upsert_route(&api).await.unwrap();
    assert_eq!(
        caddy.ids(),
        ["zefir-svc-shop--api:1", "zefir-svc-shop--api"],
        "the path before the whole host"
    );
    gateway
        .switch_upstreams(&id("api"), &up("green"))
        .await
        .unwrap();
    assert_eq!(caddy.writes(), 2);
    api.target = RouteTarget::Upstreams(up("green"));
    let seen = gateway.list_routes().await.unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].route.as_ref(), Some(&api));
    assert_eq!(gateway.list_route_ids().await.unwrap(), [id("api")]);

    gateway.remove_route(&id("api")).await.unwrap();
    assert_eq!(caddy.ids(), Vec::<String>::new());
}

#[tokio::test]
async fn a_misplaced_route_does_not_read_back_until_written_again() {
    let (caddy, gateway) = Caddy::start(Some(vec![])).await;
    let wild = route("wild", &["*.test.example"]);
    gateway.upsert_route(&wild).await.unwrap();
    let panel = json!({ "@id": "panel", "match": [{ "host": ["panel.test.example"] }] });
    caddy.0.lock().unwrap().routes.as_mut().unwrap().push(panel);
    assert_eq!(gateway.list_routes().await.unwrap()[0].route, None);

    gateway.upsert_route(&wild).await.unwrap();
    assert_eq!(caddy.ids(), ["panel", "zefir-svc-shop--wild"]);
    assert_eq!(gateway.list_routes().await.unwrap()[0].route, Some(wild));
}

#[tokio::test]
async fn a_host_route_behind_a_wildcard_is_moved_even_if_unchanged() {
    let (caddy, gateway) = Caddy::start(Some(vec![])).await;
    let panel = HostRoute {
        id: "zefir-dashboard".into(),
        hosts: vec![Hostname::new("panel.test.example").unwrap()],
        dial: "x:1".into(),
        response_headers: vec![],
    };
    let ensure = || gateway.ensure_host_route(&panel);
    assert_eq!(
        gateway.upsert_host_route(&panel).await.unwrap(),
        RouteChange::Created
    );
    assert_eq!(ensure().await.unwrap(), RouteChange::Unchanged);
    let wild = route("wild", &["*.test.example"]);
    gateway.upsert_route(&wild).await.unwrap();
    caddy.0.lock().unwrap().routes.as_mut().unwrap().reverse();
    assert_eq!(ensure().await.unwrap(), RouteChange::Updated);
    assert_eq!(caddy.ids(), ["zefir-dashboard", "zefir-svc-shop--wild"]);
}

#[tokio::test]
async fn without_the_managed_server_there_are_no_routes() {
    let (_caddy, gateway) = Caddy::start(None).await;
    assert_eq!(gateway.list_routes().await.unwrap(), vec![]);
    gateway.remove_route(&id("api")).await.unwrap();
    let switched = gateway.switch_upstreams(&id("api"), &up("api")).await;
    assert!(matches!(switched, Err(ProxyError::RouteNotFound(_))));
    assert!(
        gateway
            .upsert_route(&route("api", &["a.test"]))
            .await
            .is_err()
    );
}
