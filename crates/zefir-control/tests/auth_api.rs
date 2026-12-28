//! Dashboard authentication through the HTTP API: first-run setup, login and its
//! throttling, session cookies, CSRF, logout, expiry and session management,
//! plus users, API tokens and the audit log.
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
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteNodeRepository, SqliteProjectRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_control::app::{ControlOptions, ControlPlane, NewToken, Repositories};
use zefir_control::http::router;
use zefir_domain::ports::ManualClock;
use zefir_domain::{Scope, SecretValue, Timestamp};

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
        registries: Arc::new(
            zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(pool.clone()),
        ),
        releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
        deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: Arc::new(SqliteNodeRepository::new(pool.clone())),
    };
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let app = Arc::new(ControlPlane::new(
        repos,
        Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
        Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
        clock.clone(),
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
        self.user_with(username, Scope::Admin).await;
    }

    /// Creates a user with `role` and returns its id.
    async fn user_with(&self, username: &str, role: Scope) -> String {
        self.app
            .create_user(username, SecretValue::new(PASSWORD), role)
            .await
            .unwrap()
            .id
            .to_string()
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
    assert_eq!(reply.body["user"]["role"], "admin");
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

/// Signs `username` in and returns (cookie, csrf token).
async fn signed_in(h: &Harness, username: &str) -> (String, String) {
    let reply = h.login(username, PASSWORD).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    (reply.session(), reply.csrf())
}

#[tokio::test]
async fn users_are_managed_and_deleting_one_revokes_its_credentials() {
    let h = harness().await;
    h.user("admin").await;
    let (admin, csrf) = signed_in(&h, "admin").await;
    let as_admin = Auth::CookieCsrf(&admin, &csrf);

    let body = json!({ "username": "ops", "password": PASSWORD });
    let reply = h.call("POST", "/users", Some(body.clone()), as_admin).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    assert_eq!(reply.body["username"], "ops");
    assert_eq!(reply.body["role"], "admin", "the default");
    let ops_id = reply.body["id"].as_str().unwrap().to_owned();
    let reply = h.call("POST", "/users", Some(body), as_admin).await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "duplicate");
    let reply = h
        .call(
            "POST",
            "/users",
            Some(json!({ "username": "dev", "password": "short" })),
            as_admin,
        )
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);

    let reply = h.call("GET", "/users", None, Auth::Cookie(&admin)).await;
    assert_eq!(reply.body.as_array().unwrap().len(), 2);
    assert!(!reply.body.to_string().contains("argon2"), "no hashes");

    // ops signs in and creates a token of its own.
    let (ops, ops_csrf) = signed_in(&h, "ops").await;
    let reply = h
        .call(
            "POST",
            "/tokens",
            Some(json!({ "name": "ops-ci", "scopes": ["deploy"] })),
            Auth::CookieCsrf(&ops, &ops_csrf),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED);
    assert_eq!(reply.body["user_id"], ops_id.as_str());
    let ops_token = reply.body["token"].as_str().unwrap().to_owned();

    let reply = h
        .call("DELETE", &format!("/users/{ops_id}"), None, as_admin)
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let reply = h.call("GET", "/projects", None, Auth::Cookie(&ops)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "session revoked");
    let reply = h
        .call("GET", "/projects", None, Auth::Bearer(&ops_token))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "token revoked");
    let reply = h
        .call("DELETE", &format!("/users/{ops_id}"), None, as_admin)
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    // Nobody deletes themselves, and the last administrator stays.
    let me = h
        .call("GET", "/auth/session", None, Auth::Cookie(&admin))
        .await;
    let admin_id = me.body["user"]["id"].as_str().unwrap().to_owned();
    let reply = h
        .call("DELETE", &format!("/users/{admin_id}"), None, as_admin)
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    let (_, token) = h.app.create_token(NewToken::admin("root")).await.unwrap();
    let reply = h
        .call(
            "DELETE",
            &format!("/users/{admin_id}"),
            None,
            Auth::Bearer(&token),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "last administrator");
}

#[tokio::test]
async fn changing_the_password_revokes_other_sessions() {
    let h = harness().await;
    h.user("admin").await;
    let (current, csrf) = signed_in(&h, "admin").await;
    let (other, _) = signed_in(&h, "admin").await;
    let new_password = "a much better passphrase";

    let reply = h
        .call(
            "PUT",
            "/users/me/password",
            Some(json!({ "current_password": "wrong password!", "new_password": new_password })),
            Auth::CookieCsrf(&current, &csrf),
        )
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert!(!reply.body.to_string().contains("wrong password!"));
    let reply = h
        .call(
            "PUT",
            "/users/me/password",
            Some(json!({ "current_password": PASSWORD, "new_password": "short" })),
            Auth::CookieCsrf(&current, &csrf),
        )
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let reply = h
        .call(
            "PUT",
            "/users/me/password",
            Some(json!({ "current_password": PASSWORD, "new_password": new_password })),
            Auth::CookieCsrf(&current, &csrf),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);

    let reply = h
        .call("GET", "/projects", None, Auth::Cookie(&current))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "the current session stays");
    let reply = h.call("GET", "/projects", None, Auth::Cookie(&other)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "others are revoked");
    assert_eq!(
        h.login("admin", PASSWORD).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(h.login("admin", new_password).await.status, StatusCode::OK);

    let (_, token) = h.app.create_token(NewToken::admin("ci")).await.unwrap();
    let reply = h
        .call(
            "PUT",
            "/users/me/password",
            Some(json!({ "current_password": PASSWORD, "new_password": new_password })),
            Auth::Bearer(&token),
        )
        .await;
    assert_eq!(
        reply.status,
        StatusCode::FORBIDDEN,
        "tokens have no password"
    );
}

#[tokio::test]
async fn tokens_are_created_listed_and_revoked_through_the_api() {
    let h = harness().await;
    let (_, admin) = h.app.create_token(NewToken::admin("root")).await.unwrap();
    let admin = Auth::Bearer(&admin);

    let reply = h
        .call(
            "POST",
            "/tokens",
            Some(json!({ "name": "ci", "scopes": ["deploy"], "ttl_days": 1 })),
            admin,
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    assert_eq!(reply.body["scopes"], json!(["deploy"]));
    assert_eq!(reply.body["expires_at"], NOW + 86_400_000);
    assert_eq!(reply.body["user_id"], Value::Null);
    let ci = reply.body["token"].as_str().unwrap().to_owned();
    let id = reply.body["id"].as_str().unwrap().to_owned();
    assert!(ci.starts_with("zft_"));

    let reply = h.call("GET", "/tokens", None, admin).await;
    let list = reply.body.as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|t| t.get("token").is_none()));
    assert!(!reply.body.to_string().contains(&ci), "never listed again");

    // The new token holds only `deploy`.
    let reply = h.call("GET", "/projects", None, Auth::Bearer(&ci)).await;
    assert_eq!(reply.status, StatusCode::OK);
    for uri in ["/tokens", "/users", "/audit"] {
        let reply = h.call("GET", uri, None, Auth::Bearer(&ci)).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{uri}");
    }

    for body in [
        json!({ "name": "x", "scopes": [] }),
        json!({ "name": "x", "scopes": ["root"] }),
        json!({ "name": "", "scopes": ["read"] }),
        json!({ "name": "x", "scopes": ["read"], "ttl_days": 0 }),
    ] {
        let reply = h.call("POST", "/tokens", Some(body.clone()), admin).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}");
    }

    let reply = h
        .call("DELETE", &format!("/tokens/{id}"), None, admin)
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let reply = h.call("GET", "/projects", None, Auth::Bearer(&ci)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let reply = h
        .call("DELETE", &format!("/tokens/{id}"), None, admin)
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_audit_log_records_changes_and_auth_events_without_secrets() {
    let h = harness().await;
    h.user("admin").await;
    let (_, read) = h
        .app
        .create_token(NewToken {
            scopes: [zefir_domain::Scope::Read].into(),
            ..NewToken::admin("viewer")
        })
        .await
        .unwrap();

    assert_eq!(
        h.login("admin", "wrong password!").await.status,
        StatusCode::UNAUTHORIZED
    );
    let (session, csrf) = signed_in(&h, "admin").await;
    let as_admin = Auth::CookieCsrf(&session, &csrf);
    let reply = h
        .call(
            "POST",
            "/projects",
            Some(json!({ "name": "shop" })),
            as_admin,
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED);
    let reply = h
        .call(
            "PUT",
            "/projects/shop/secrets/DB_PASSWORD",
            Some(json!({ "value": "s3cr3t-value" })),
            as_admin,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    let reply = h
        .call(
            "POST",
            "/tokens",
            Some(json!({ "name": "ci", "scopes": ["read"] })),
            as_admin,
        )
        .await;
    let plaintext = reply.body["token"].as_str().unwrap().to_owned();
    let reply = h
        .call("DELETE", "/projects/shop", None, Auth::Bearer(&read))
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    // Reads are not recorded.
    h.call("GET", "/projects", None, Auth::Cookie(&session))
        .await;

    let reply = h.call("GET", "/audit", None, Auth::Cookie(&session)).await;
    assert_eq!(reply.status, StatusCode::OK);
    let entries = reply.body.as_array().unwrap().clone();
    let actions: Vec<&str> = entries
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "project.delete",
            "token.create",
            "secret.set",
            "project.create",
            "auth.login",
            "auth.login_failed",
        ],
        "newest first"
    );
    let failed = &entries[5];
    assert_eq!(failed["actor"]["kind"], "anonymous");
    assert_eq!(failed["actor"]["name"], "admin");
    assert_eq!(failed["status"], 401);
    assert_eq!(failed["ip"], "192.0.2.1");
    let created = &entries[3];
    assert_eq!(created["actor"]["kind"], "user");
    assert_eq!(created["actor"]["name"], "admin");
    assert_eq!(created["target"], "/api/v1/projects");
    assert_eq!(created["status"], 201);
    assert_eq!(created["at"], NOW);
    let refused = &entries[0];
    assert_eq!(refused["actor"]["kind"], "token");
    assert_eq!(refused["actor"]["name"], "viewer");
    assert_eq!(refused["status"], 403);

    let text = reply.body.to_string();
    for secret in [
        "s3cr3t-value",
        PASSWORD,
        "wrong password!",
        plaintext.as_str(),
        session.as_str(),
        csrf.as_str(),
    ] {
        assert!(!text.contains(secret), "{secret} leaked into the audit log");
    }

    // Pagination: `before` walks back by id.
    let page = h
        .call("GET", "/audit?limit=2", None, Auth::Cookie(&session))
        .await;
    let page = page.body.as_array().unwrap().clone();
    assert_eq!(page.len(), 2);
    assert_eq!(page[0]["action"], "project.delete");
    let before = page[1]["id"].as_i64().unwrap();
    let next = h
        .call(
            "GET",
            &format!("/audit?limit=2&before={before}"),
            None,
            Auth::Cookie(&session),
        )
        .await;
    let next: Vec<&str> = next
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(next, ["secret.set", "project.create"]);
}

/// A session of a new user with `role`, and the user's id.
async fn signed_in_as(h: &Harness, username: &str, role: Scope) -> (String, String, String) {
    let id = h.user_with(username, role).await;
    let (session, csrf) = signed_in(h, username).await;
    (session, csrf, id)
}

/// Every path registered in the router's source, with `x` for each parameter,
/// so that a new route cannot be forgotten by the test below.
fn registered_paths() -> std::collections::BTreeSet<String> {
    const SERVICE: &str = "/projects/{project}/services/{service}";
    include_str!("../src/http/mod.rs")
        .split(".route(")
        .skip(1)
        .map(|rest| {
            let rest = rest.trim_start();
            let path = if rest.starts_with("SVC") || rest.starts_with("svc") {
                SERVICE.to_owned()
            } else {
                rest.split('"')
                    .nth(1)
                    .unwrap()
                    .replace("{SVC}", SERVICE)
                    .replace("{svc}", SERVICE)
                    .replace("{{", "{")
                    .replace("}}", "}")
            };
            path.split('/')
                .map(|part| if part.starts_with('{') { "x" } else { part })
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect()
}

#[tokio::test]
async fn every_mutating_route_refuses_the_roles_below_its_scope() {
    // Without authentication, or about the caller's own account.
    const EVERYONE: [&str; 9] = [
        "/hooks/deploy/x/x",
        "/hooks/github",
        "/auth/setup",
        "/auth/login",
        "/auth/logout",
        "/auth/sessions/x",
        "/users/me/password",
        "/healthz",
        "/install.sh",
    ];
    const OPERATOR: [&str; 7] = [
        "/projects/x/services/x/deployments",
        "/projects/x/services/x/rollback",
        "/projects/x/services/x/start",
        "/projects/x/services/x/stop",
        "/projects/x/services/x/restart",
        "/projects/x/services/x/builds",
        "/backup-policies/x/run",
    ];
    let h = harness().await;
    h.user("admin").await;
    let (viewer, viewer_csrf, _) = signed_in_as(&h, "viewer", Scope::Read).await;
    let (operator, operator_csrf, _) = signed_in_as(&h, "operator", Scope::Deploy).await;
    let viewer = Auth::CookieCsrf(&viewer, &viewer_csrf);
    let operator = Auth::CookieCsrf(&operator, &operator_csrf);
    let (_, root) = h.app.create_token(NewToken::admin("root")).await.unwrap();
    let root = Auth::Bearer(&root);

    let mut admin_only = 0;
    let mut operator_too = 0;
    for path in registered_paths() {
        if EVERYONE.contains(&path.as_str()) {
            continue;
        }
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            let route = format!("{method} {path}");
            // Not a method of this path (only a principal with every scope sees
            // it: the scope is checked first).
            let reply = h.call(method, &path, Some(json!({})), root).await;
            if reply.status == StatusCode::METHOD_NOT_ALLOWED {
                continue;
            }
            let reply = h.call(method, &path, Some(json!({})), viewer).await;
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "viewer: {route}");
            let reply = h.call(method, &path, Some(json!({})), operator).await;
            if method == "POST" && OPERATOR.contains(&path.as_str()) {
                assert_ne!(reply.status, StatusCode::FORBIDDEN, "operator: {route}");
                operator_too += 1;
            } else {
                assert_eq!(
                    reply.body["error"], "insufficient scope: admin required",
                    "operator: {route}"
                );
                admin_only += 1;
            }
        }
    }
    assert_eq!(operator_too, OPERATOR.len());
    assert!(
        admin_only >= 43,
        "only {admin_only} admin routes were found"
    );
}

#[tokio::test]
async fn a_role_change_applies_to_open_sessions_and_owned_tokens() {
    let h = harness().await;
    h.user("admin").await;
    let (admin, csrf) = signed_in(&h, "admin").await;
    let as_admin = Auth::CookieCsrf(&admin, &csrf);
    let (ops, ops_csrf, ops_id) = signed_in_as(&h, "ops", Scope::Admin).await;
    let as_ops = Auth::CookieCsrf(&ops, &ops_csrf);
    let body = json!({ "name": "ops-token", "scopes": ["read", "admin"] });
    let reply = h.call("POST", "/tokens", Some(body), as_ops).await;
    let token = reply.body["token"].as_str().unwrap().to_owned();
    let as_token = Auth::Bearer(&token);
    let user = format!("/users/{ops_id}");

    let scopes = async |auth: Auth<'_>| {
        let reply = h.call("GET", "/auth/session", None, auth).await;
        assert_eq!(reply.status, StatusCode::OK);
        reply.body["scopes"].clone()
    };
    for (role, session, owned) in [
        ("deploy", json!(["deploy"]), json!(["read", "deploy"])),
        ("read", json!(["read"]), json!(["read"])),
        // The stored scopes were kept.
        ("admin", json!(["admin"]), json!(["read", "admin"])),
    ] {
        let reply = h
            .call("PATCH", &user, Some(json!({ "role": role })), as_admin)
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.body["role"], role);
        assert_eq!(scopes(as_ops).await, session);
        assert_eq!(scopes(as_token).await, owned);
        let expected = if role == "admin" {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        for auth in [as_ops, as_token] {
            let reply = h.call("GET", "/users", None, auth).await;
            assert_eq!(reply.status, expected, "{role}");
        }
    }

    let audit = h.call("GET", "/audit?limit=1", None, as_admin).await;
    assert_eq!(audit.body[0]["action"], "user.update");
    for (uri, body, expected) in [
        (&user, json!({ "role": "root" }), StatusCode::BAD_REQUEST),
        (
            &format!("/users/{}", zefir_domain::UserId::generate()),
            json!({ "role": "read" }),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let reply = h.call("PATCH", uri, Some(body), as_admin).await;
        assert_eq!(reply.status, expected);
    }
}

#[tokio::test]
async fn an_administrator_always_remains() {
    let h = harness().await;
    let first = h
        .app
        .create_user("viewer", SecretValue::new(PASSWORD), Scope::Read)
        .await;
    assert!(
        matches!(first, Err(zefir_control::app::AppError::Conflict(_))),
        "nobody could promote a first viewer"
    );
    let ana = h.user_with("ana", Scope::Admin).await;
    let bob = h.user_with("bob", Scope::Admin).await;
    h.user_with("viewer", Scope::Read).await;
    let (session, csrf) = signed_in(&h, "ana").await;
    let as_ana = Auth::CookieCsrf(&session, &csrf);
    let demote = || Some(json!({ "role": "read" }));

    // Nobody changes their own role, not even through a token they own.
    let body = json!({ "name": "mine", "scopes": ["admin"] });
    let reply = h.call("POST", "/tokens", Some(body), as_ana).await;
    let own = reply.body["token"].as_str().unwrap().to_owned();
    let me = format!("/users/{ana}");
    for auth in [as_ana, Auth::Bearer(&own)] {
        let reply = h.call("PATCH", &me, demote(), auth).await;
        assert_eq!(reply.status, StatusCode::CONFLICT);
        let reply = h.call("DELETE", &me, None, auth).await;
        assert_eq!(reply.status, StatusCode::CONFLICT);
    }

    // Two concurrent demotions cannot remove both administrators.
    let (_, root) = h.app.create_token(NewToken::admin("root")).await.unwrap();
    let as_root = Auth::Bearer(&root);
    let other = format!("/users/{bob}");
    let (a, b) = tokio::join!(
        h.call("PATCH", &me, demote(), as_root),
        h.call("PATCH", &other, demote(), as_root),
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);

    // The one left cannot be deleted, although other users exist.
    let users = h.call("GET", "/users", None, as_root).await;
    let admins: Vec<&Value> = users
        .body
        .as_array()
        .unwrap()
        .iter()
        .filter(|u| u["role"] == "admin")
        .collect();
    assert_eq!(admins.len(), 1);
    let last = format!("/users/{}", admins[0]["id"].as_str().unwrap());
    let reply = h.call("DELETE", &last, None, as_root).await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
}
