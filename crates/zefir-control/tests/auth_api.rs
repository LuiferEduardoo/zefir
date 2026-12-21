//! Dashboard authentication through the HTTP API: first-run setup, login and its
//! throttling, session cookies, CSRF, logout, expiry and session management.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteDeploymentRepository, SqliteDomainRepository,
    SqliteProjectRepository, SqliteReleaseRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_control::app::{ControlOptions, ControlPlane, NewToken, Repositories};
use zefir_control::http::router;
use zefir_domain::ports::ManualClock;
use zefir_domain::{SecretValue, Timestamp};

const NOW: i64 = 1_800_000_000_000;
const COOKIE: &str = "__Host-zefir_session";
const PASSWORD: &str = "correct horse battery staple";

struct Harness {
    app: Arc<ControlPlane>,
    router: Router,
    clock: Arc<ManualClock>,
}

/// A response: status, headers and JSON body (`Null` if not JSON).
struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Reply {
    fn set_cookie(&self) -> String {
        self.headers
            .get(header::SET_COOKIE)
            .expect("set-cookie")
            .to_str()
            .unwrap()
            .to_owned()
    }

    /// The session cookie value set by the response.
    fn session(&self) -> String {
        let set = self.set_cookie();
        let value = set
            .strip_prefix(&format!("{COOKIE}="))
            .expect("session cookie")
            .split(';')
            .next()
            .unwrap();
        value.to_owned()
    }

    fn csrf(&self) -> String {
        self.body["csrf_token"].as_str().unwrap().to_owned()
    }
}

/// How a request authenticates.
#[derive(Clone, Copy)]
enum Auth<'a> {
    None,
    Bearer(&'a str),
    Cookie(&'a str),
    CookieCsrf(&'a str, &'a str),
}

async fn harness() -> Harness {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
        deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool)),
    };
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let app = Arc::new(ControlPlane::new(
        repos,
        Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
        Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
        clock.clone(),
        None,
        ControlOptions::default(),
    ));
    Harness {
        router: router(app.clone()),
        app,
        clock,
    }
}

impl Harness {
    async fn send(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
        auth: Auth<'_>,
        extra: &[(&str, &str)],
        ip: [u8; 4],
    ) -> Reply {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{uri}"))
            .header(header::HOST, "zefir.test")
            .header(header::USER_AGENT, "tests/1.0");
        match auth {
            Auth::None => {}
            Auth::Bearer(token) => {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            Auth::Cookie(cookie) => {
                request = request.header(header::COOKIE, format!("theme=dark; {COOKIE}={cookie}"));
            }
            Auth::CookieCsrf(cookie, csrf) => {
                request = request
                    .header(header::COOKIE, format!("{COOKIE}={cookie}"))
                    .header("X-CSRF-Token", csrf);
            }
        }
        for (name, value) in extra {
            request = request.header(*name, *value);
        }
        let mut request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((ip, 40_000))));
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    async fn call(&self, method: &str, uri: &str, body: Option<Value>, auth: Auth<'_>) -> Reply {
        self.send(method, uri, body, auth, &[], [192, 0, 2, 1])
            .await
    }

    async fn login_from(&self, username: &str, password: &str, ip: [u8; 4]) -> Reply {
        self.send(
            "POST",
            "/auth/login",
            Some(json!({ "username": username, "password": password })),
            Auth::None,
            &[],
            ip,
        )
        .await
    }

    async fn login(&self, username: &str, password: &str) -> Reply {
        self.login_from(username, password, [192, 0, 2, 1]).await
    }

    async fn user(&self, username: &str) {
        self.app
            .create_user(username, SecretValue::new(PASSWORD))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn setup_creates_the_first_user_once() {
    let h = harness().await;
    let status = h.call("GET", "/auth/status", None, Auth::None).await;
    assert_eq!(status.body, json!({ "setup_required": true }));

    let body = json!({ "setup_token": "guess", "username": "admin", "password": PASSWORD });
    let reply = h.call("POST", "/auth/setup", Some(body), Auth::None).await;
    assert_eq!(
        reply.status,
        StatusCode::UNAUTHORIZED,
        "no token issued yet"
    );

    let token = h.app.issue_setup_token().await.unwrap().unwrap();
    let body = json!({ "setup_token": "wrong", "username": "admin", "password": PASSWORD });
    let reply = h.call("POST", "/auth/setup", Some(body), Auth::None).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

    let body = json!({ "setup_token": token.as_str(), "username": "admin", "password": "short" });
    let reply = h.call("POST", "/auth/setup", Some(body), Auth::None).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);

    let body = json!({ "setup_token": token.as_str(), "username": "admin", "password": PASSWORD });
    let reply = h
        .send(
            "POST",
            "/auth/setup",
            Some(body.clone()),
            Auth::None,
            &[("Origin", "https://evil.test")],
            [192, 0, 2, 1],
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "cross-origin setup");

    let reply = h.call("POST", "/auth/setup", Some(body), Auth::None).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    let cookie = reply.set_cookie();
    for attribute in [
        "HttpOnly",
        "SameSite=Strict",
        "Secure",
        "Path=/",
        "Max-Age=604800",
    ] {
        assert!(cookie.contains(attribute), "{cookie}");
    }
    assert_eq!(reply.body["kind"], "user");
    assert_eq!(reply.body["user"]["username"], "admin");
    assert_eq!(reply.body["scopes"], json!(["admin"]));
    assert_eq!(reply.body["expires_at"], NOW + 7 * 86_400_000);
    let text = reply.body.to_string();
    assert!(!text.contains(PASSWORD) && !text.contains(&reply.session()));

    let session = reply.session();
    let me = h
        .call("GET", "/auth/session", None, Auth::Cookie(&session))
        .await;
    assert_eq!(me.status, StatusCode::OK);
    assert_eq!(me.body["csrf_token"], reply.body["csrf_token"]);

    let status = h.call("GET", "/auth/status", None, Auth::None).await;
    assert_eq!(status.body, json!({ "setup_required": false }));
    let body = json!({ "setup_token": token.as_str(), "username": "root", "password": PASSWORD });
    let reply = h.call("POST", "/auth/setup", Some(body), Auth::None).await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "setup only once");
    assert_eq!(h.app.issue_setup_token().await.unwrap(), None);
}

#[tokio::test]
async fn login_succeeds_fails_and_is_throttled() {
    let h = harness().await;
    h.user("admin").await;

    let reply = h.login("admin", "wrong password!").await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.body, json!({ "error": "unauthorized" }));
    assert!(reply.headers.get(header::SET_COOKIE).is_none());
    let reply = h.login("nobody", PASSWORD).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "unknown user");

    let reply = h.login("admin", PASSWORD).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_ne!(reply.session(), "");

    // Five failures lock the username, even from another address and even with
    // the right password.
    for _ in 0..5 {
        let reply = h
            .login_from("admin", "wrong password!", [198, 51, 100, 1])
            .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }
    let reply = h.login_from("admin", PASSWORD, [203, 0, 113, 9]).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(reply.headers[header::RETRY_AFTER], "1");
    h.clock.advance(Duration::from_secs(1));
    let reply = h
        .login_from("admin", "wrong password!", [203, 0, 113, 9])
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let reply = h.login_from("admin", PASSWORD, [203, 0, 113, 9]).await;
    assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(reply.headers[header::RETRY_AFTER], "2", "doubles");
    h.clock.advance(Duration::from_secs(2));
    let reply = h.login_from("admin", PASSWORD, [203, 0, 113, 9]).await;
    assert_eq!(reply.status, StatusCode::OK, "a success after the delay");

    // ...and the client address, whatever the username.
    for i in 0..5 {
        let reply = h
            .login_from(&format!("user{i}"), "x", [198, 51, 100, 2])
            .await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    }
    let reply = h.login_from("admin", PASSWORD, [198, 51, 100, 2]).await;
    assert_eq!(
        reply.status,
        StatusCode::TOO_MANY_REQUESTS,
        "address locked"
    );
    let reply = h.login_from("admin", PASSWORD, [192, 0, 2, 1]).await;
    assert_eq!(reply.status, StatusCode::OK, "other addresses are not");

    // Logins need JSON (a cross-site form cannot send it).
    let reply = h
        .send(
            "POST",
            "/auth/login",
            None,
            Auth::None,
            &[("Content-Type", "application/x-www-form-urlencoded")],
            [192, 0, 2, 1],
        )
        .await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn cookie_requests_need_the_csrf_token_and_bearer_requests_do_not() {
    let h = harness().await;
    h.user("admin").await;
    let login = h.login("admin", PASSWORD).await;
    let (session, csrf) = (login.session(), login.csrf());

    let reply = h
        .call("GET", "/projects", None, Auth::Cookie(&session))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "safe methods need no csrf");
    // The live event stream accepts the cookie (monitoring is off here: 503,
    // not 401).
    let reply = h.call("GET", "/events", None, Auth::Cookie(&session)).await;
    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);

    let project = json!({ "name": "shop" });
    let reply = h
        .call(
            "POST",
            "/projects",
            Some(project.clone()),
            Auth::Cookie(&session),
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.body, json!({ "error": "csrf check failed" }));
    let reply = h
        .call(
            "POST",
            "/projects",
            Some(project.clone()),
            Auth::CookieCsrf(&session, "forged"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = h
        .send(
            "POST",
            "/projects",
            Some(project.clone()),
            Auth::CookieCsrf(&session, &csrf),
            &[("Origin", "https://evil.test")],
            [192, 0, 2, 1],
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "foreign origin");
    let reply = h
        .send(
            "POST",
            "/projects",
            Some(project),
            Auth::CookieCsrf(&session, &csrf),
            &[("Origin", "https://zefir.test")],
            [192, 0, 2, 1],
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);

    let (_, token) = h.app.create_token(NewToken::admin("ci")).await.unwrap();
    let reply = h
        .call(
            "POST",
            "/projects",
            Some(json!({ "name": "blog" })),
            Auth::Bearer(&token),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "bearer needs no csrf");

    // With an Authorization header, the cookie is ignored.
    let mut request = Request::builder()
        .uri("/api/v1/projects")
        .header(header::AUTHORIZATION, "Bearer zft_wrong")
        .header(header::COOKIE, format!("{COOKIE}={session}"))
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 1))));
    let response = h.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    for cookie in ["", "nope"] {
        let reply = h.call("GET", "/projects", None, Auth::Cookie(cookie)).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{cookie:?}");
    }
}

#[tokio::test]
async fn logout_invalidates_the_session() {
    let h = harness().await;
    h.user("admin").await;
    let login = h.login("admin", PASSWORD).await;
    let (session, csrf) = (login.session(), login.csrf());

    let reply = h
        .call("POST", "/auth/logout", None, Auth::Cookie(&session))
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "logout needs csrf");
    let reply = h
        .call(
            "POST",
            "/auth/logout",
            None,
            Auth::CookieCsrf(&session, &csrf),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let cleared = reply.set_cookie();
    assert!(cleared.starts_with(&format!("{COOKIE}=;")), "{cleared}");
    assert!(cleared.contains("Max-Age=0"));

    let reply = h
        .call("GET", "/auth/session", None, Auth::Cookie(&session))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);

    let (_, token) = h.app.create_token(NewToken::admin("ci")).await.unwrap();
    let reply = h
        .call("POST", "/auth/logout", None, Auth::Bearer(&token))
        .await;
    assert_eq!(
        reply.status,
        StatusCode::FORBIDDEN,
        "tokens have no session"
    );
}

#[tokio::test]
async fn sessions_expire_when_idle_and_absolutely() {
    let h = harness().await;
    h.user("admin").await;

    let idle = h.login("admin", PASSWORD).await.session();
    h.clock.advance(Duration::from_secs(8 * 3600 - 1));
    let reply = h
        .call("GET", "/auth/session", None, Auth::Cookie(&idle))
        .await;
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "activity extends the idle window"
    );
    h.clock.advance(Duration::from_hours(8));
    let reply = h
        .call("GET", "/auth/session", None, Auth::Cookie(&idle))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "idle");

    let busy = h.login("admin", PASSWORD).await.session();
    let stale = h.login("admin", PASSWORD).await.session();
    for _ in 0..23 {
        h.clock.advance(Duration::from_hours(7));
        let reply = h.call("GET", "/projects", None, Auth::Cookie(&busy)).await;
        assert_eq!(reply.status, StatusCode::OK);
    }
    h.clock.advance(Duration::from_hours(7));
    let reply = h.call("GET", "/projects", None, Auth::Cookie(&busy)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "absolute expiry");

    // The idle session that was never used again is purged.
    assert_eq!(h.app.purge_sessions().await.unwrap(), 1);
    let reply = h.call("GET", "/projects", None, Auth::Cookie(&stale)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn users_list_and_revoke_their_sessions() {
    let h = harness().await;
    h.user("admin").await;
    h.user("ops").await;
    let first = h.login("admin", PASSWORD).await;
    let second = h.login("admin", PASSWORD).await.session();
    let other = h.login("ops", PASSWORD).await;
    let (session, csrf) = (first.session(), first.csrf());

    let reply = h
        .call("GET", "/auth/sessions", None, Auth::Cookie(&session))
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    let list = reply.body.as_array().unwrap();
    assert_eq!(list.len(), 2, "only the user's own sessions");
    let current: Vec<&Value> = list.iter().filter(|s| s["current"] == true).collect();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["ip"], "192.0.2.1");
    assert_eq!(current[0]["user_agent"], "tests/1.0");
    let text = reply.body.to_string();
    assert!(!text.contains(&session) && !text.contains(&second) && !text.contains(&csrf));
    let second_id = list.iter().find(|s| s["current"] == false).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Another user's session cannot be revoked.
    let ops_sessions = h
        .call(
            "GET",
            "/auth/sessions",
            None,
            Auth::Cookie(&other.session()),
        )
        .await;
    let ops_id = ops_sessions.body[0]["id"].as_str().unwrap().to_owned();
    let reply = h
        .call(
            "DELETE",
            &format!("/auth/sessions/{ops_id}"),
            None,
            Auth::CookieCsrf(&session, &csrf),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    let reply = h
        .call(
            "DELETE",
            &format!("/auth/sessions/{second_id}"),
            None,
            Auth::CookieCsrf(&session, &csrf),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let reply = h
        .call("GET", "/auth/session", None, Auth::Cookie(&second))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "revoked");
    let reply = h
        .call("GET", "/auth/session", None, Auth::Cookie(&session))
        .await;
    assert_eq!(reply.status, StatusCode::OK);

    let (_, token) = h.app.create_token(NewToken::admin("ci")).await.unwrap();
    let reply = h
        .call("GET", "/auth/sessions", None, Auth::Bearer(&token))
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = h
        .call("GET", "/auth/session", None, Auth::Bearer(&token))
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body["kind"], "token");
    assert_eq!(reply.body["token"]["name"], "ci");
    assert_eq!(reply.body["csrf_token"], Value::Null);
}
