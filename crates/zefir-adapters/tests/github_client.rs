//! The GitHub App client against a local mock of the GitHub API (no external
//! network): the manifest conversion, JWT and installation-token
//! authentication, token caching, pagination and archive downloads.
#![cfg(feature = "github")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use zefir_adapters::github::GithubClient;
use zefir_domain::ports::{AppAuth, GithubApi, GithubError, ManualClock};
use zefir_domain::{CommitSha, RepositoryName, SecretValue, Timestamp};

/// A throwaway RSA key (PKCS#8 PEM), generated once per test run: no private
/// key is ever committed (the repository ignores `*.pem`).
static KEY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    use aws_lc_rs::encoding::AsDer as _;
    use base64::engine::general_purpose::STANDARD;
    let key = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
    let der: aws_lc_rs::encoding::Pkcs8V1Der<'static> = key.as_der().unwrap();
    let body = STANDARD.encode(der.as_ref());
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        lines.join("\n")
    )
});
const TOKEN: &str = "ghs_installation-token-canary";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

/// One recorded request: method, path and query, `Authorization`.
type Seen = (String, String, Option<String>);

#[derive(Clone, Default)]
struct Mock {
    seen: Arc<Mutex<Vec<Seen>>>,
    /// Where the archive download redirects to.
    codeload: Arc<Mutex<Option<String>>>,
}

impl Mock {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn count(&self, path: &str) -> usize {
        self.seen()
            .iter()
            .filter(|(_, p, _)| p.starts_with(path))
            .count()
    }
}

fn json(value: serde_json::Value) -> Response {
    (StatusCode::OK, axum::Json(value)).into_response()
}

/// The `iss` claim of a bearer JWT, if the header holds one.
fn jwt_issuer(authorization: Option<&str>) -> Option<String> {
    let token = authorization?.strip_prefix("Bearer ")?;
    let claims = token.split('.').nth(1)?;
    let claims: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).ok()?).ok()?;
    claims["iss"].as_str().map(str::to_owned)
}

async fn github(State(mock): State<Mock>, request: Request) -> Response {
    let path = request
        .uri()
        .path_and_query()
        .map(ToString::to_string)
        .unwrap_or_default();
    let auth = request
        .headers()
        .get(header::AUTHORIZATION)
        .map(|v| v.to_str().unwrap().to_owned());
    let method = request.method().to_string();
    mock.seen
        .lock()
        .unwrap()
        .push((method.clone(), path.clone(), auth.clone()));
    let is_app = jwt_issuer(auth.as_deref()).as_deref() == Some("77");
    let is_installation = auth.as_deref() == Some(&format!("Bearer {TOKEN}"));
    match (method.as_str(), path.as_str()) {
        ("POST", "/app-manifests/good-code/conversions") => json(serde_json::json!({
            "id": 77, "slug": "zefir-example", "name": "Zefir example",
            "html_url": "https://github.com/apps/zefir-example",
            "client_id": "Iv1.x", "client_secret": "csec", "webhook_secret": "whsec",
            "pem": KEY.as_str(), "owner": {"login": "acme", "type": "Organization"}
        })),
        ("POST", "/app-manifests/expired/conversions") => (
            StatusCode::UNPROCESSABLE_ENTITY,
            axum::Json(serde_json::json!({"message": "code expired"})),
        )
            .into_response(),
        ("GET", "/app/installations/5") if is_app => json(serde_json::json!({
            "id": 5, "app_id": 77, "repository_selection": "selected",
            "account": {"login": "acme", "type": "Organization"}, "suspended_at": null
        })),
        ("GET", "/app/installations/6") if is_app => json(serde_json::json!({
            "id": 6, "app_id": 1, "repository_selection": "all",
            "account": {"login": "other", "type": "User"}
        })),
        ("GET", p) if p.starts_with("/app/installations?") && is_app => json(serde_json::json!([{
            "id": 5, "app_id": 77, "repository_selection": "all",
            "account": {"login": "acme", "type": "Organization"},
            "suspended_at": "2026-01-01T00:00:00Z"
        }])),
        ("POST", "/app/installations/5/access_tokens") if is_app => {
            json(serde_json::json!({"token": TOKEN, "expires_at": "2099-01-01T00:00:00Z"}))
        }
        ("GET", p) if p.starts_with("/installation/repositories?") && is_installation => {
            let page: usize = p.rsplit("page=").next().unwrap().parse().unwrap();
            let count = if page == 1 { 100 } else { 3 };
            let repos: Vec<_> = (0..count)
                .map(|i| {
                    serde_json::json!({
                        "id": page * 1000 + i, "full_name": format!("acme/repo-{page}-{i:03}"),
                        "default_branch": "main", "private": true
                    })
                })
                .collect();
            json(serde_json::json!({"total_count": 103, "repositories": repos}))
        }
        ("GET", p) if p.starts_with("/repos/acme/web/branches?") && is_installation => {
            json(serde_json::json!([{"name": "main"}, {"name": "release/1"}]))
        }
        ("GET", "/repos/acme/web/commits/release/1") if is_installation => {
            json(serde_json::json!({
                "sha": SHA,
                "commit": {"message": "feat: ship it\n\nbody", "author": {"name": "Ada"}}
            }))
        }
        ("GET", p) if p == format!("/repos/acme/web/tarball/{SHA}") && is_installation => {
            let target = mock.codeload.lock().unwrap().clone().unwrap();
            (StatusCode::FOUND, [(header::LOCATION, target)]).into_response()
        }
        ("GET", "/codeload/archive.tar.gz") => {
            if auth.is_some() {
                // The token must never follow the redirect to another host.
                (StatusCode::BAD_REQUEST, "leaked authorization").into_response()
            } else {
                (StatusCode::OK, vec![7_u8; 4096]).into_response()
            }
        }
        _ => (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({"message": "Not Found"})),
        )
            .into_response(),
    }
}

async fn serve() -> (Mock, SocketAddr) {
    let mock = Mock::default();
    let app = Router::new().fallback(any(github)).with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // The archive lives on another host name of the same server.
    *mock.codeload.lock().unwrap() = Some(format!(
        "http://localhost:{}/codeload/archive.tar.gz",
        addr.port()
    ));
    (mock, addr)
}

fn client(addr: SocketAddr) -> (GithubClient, Arc<ManualClock>) {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_800_000_000_000)));
    let client = GithubClient::new(
        &format!("http://127.0.0.1:{}", addr.port()),
        Duration::from_secs(5),
        clock.clone(),
    )
    .unwrap();
    (client, clock)
}

fn app() -> AppAuth {
    AppAuth {
        app_id: 77,
        private_key: SecretValue::new(KEY.as_str()),
    }
}

#[tokio::test]
async fn converts_a_manifest_code_into_app_credentials() {
    let (mock, addr) = serve().await;
    let (client, _) = client(addr);
    let app = client.convert_manifest("good-code").await.unwrap();
    assert_eq!((app.app_id, app.slug.as_str()), (77, "zefir-example"));
    assert_eq!(app.owner, "acme");
    assert_eq!(app.webhook_secret.expose(), b"whsec");
    assert_eq!(app.private_key.expose(), KEY.as_bytes());
    // The conversion needs no credentials.
    assert_eq!(mock.seen()[0].2, None);
    // Debug output never shows a secret.
    assert!(!format!("{app:?}").contains("whsec"));

    assert!(matches!(
        client.convert_manifest("expired").await,
        Err(GithubError::Rejected(message)) if message == "code expired"
    ));
    // A code that could change the path is refused before any request.
    let before = mock.seen().len();
    assert!(client.convert_manifest("../app").await.is_err());
    assert_eq!(mock.seen().len(), before);
}

#[tokio::test]
async fn installations_are_read_with_the_app_jwt_and_must_belong_to_the_app() {
    let (_mock, addr) = serve().await;
    let (client, _) = client(addr);
    let installation = client.installation(&app(), 5).await.unwrap();
    assert_eq!(installation.account, "acme");
    assert_eq!(installation.account_type, "Organization");
    assert!(!installation.suspended);
    assert!(matches!(
        client.installation(&app(), 6).await,
        Err(GithubError::NotFound(_))
    ));
    let all = client.installations(&app()).await.unwrap();
    assert_eq!(all.len(), 1);
    assert!(all[0].suspended);
}

#[tokio::test]
async fn installation_tokens_are_cached_and_renewed() {
    let (mock, addr) = serve().await;
    let (client, clock) = client(addr);
    let repo = RepositoryName::new("acme/web").unwrap();
    assert_eq!(
        client.branches(&app(), 5, &repo).await.unwrap(),
        ["main", "release/1"]
    );
    client.branches(&app(), 5, &repo).await.unwrap();
    assert_eq!(mock.count("/app/installations/5/access_tokens"), 1);
    clock.advance(Duration::from_mins(56));
    client.branches(&app(), 5, &repo).await.unwrap();
    assert_eq!(mock.count("/app/installations/5/access_tokens"), 2);
}

#[tokio::test]
async fn repositories_are_paginated_and_sorted() {
    let (mock, addr) = serve().await;
    let (client, _) = client(addr);
    let repos = client.repositories(&app(), 5).await.unwrap();
    assert_eq!(repos.len(), 103);
    assert!(repos.windows(2).all(|w| w[0].full_name < w[1].full_name));
    assert_eq!(mock.count("/installation/repositories"), 2);
}

#[tokio::test]
async fn commits_are_resolved_from_a_branch() {
    let (_mock, addr) = serve().await;
    let (client, _) = client(addr);
    let repo = RepositoryName::new("acme/web").unwrap();
    let commit = client.commit(&app(), 5, &repo, "release/1").await.unwrap();
    assert_eq!(commit.sha.as_str(), SHA);
    assert_eq!(commit.title(), Some("feat: ship it"));
    assert_eq!(commit.author.as_deref(), Some("Ada"));
    assert!(matches!(
        client.commit(&app(), 5, &repo, "nope").await,
        Err(GithubError::NotFound(_))
    ));
}

#[tokio::test]
async fn archives_download_without_leaking_the_token_and_within_the_size_cap() {
    let (mock, addr) = serve().await;
    let (client, _) = client(addr);
    let repo = RepositoryName::new("acme/web").unwrap();
    let sha = CommitSha::new(SHA).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("source.tar.gz");

    let size = client
        .download_tarball(&app(), 5, &repo, &sha, dest.clone(), 1 << 20)
        .await
        .unwrap();
    assert_eq!(size, 4096);
    assert_eq!(std::fs::read(&dest).unwrap(), vec![7_u8; 4096]);
    let codeload = mock
        .seen()
        .into_iter()
        .find(|(_, path, _)| path.starts_with("/codeload"))
        .unwrap();
    assert_eq!(codeload.2, None, "the token followed the redirect");

    assert_eq!(
        client
            .download_tarball(&app(), 5, &repo, &sha, dest, 100)
            .await,
        Err(GithubError::TooLarge(100))
    );
}

#[tokio::test]
async fn a_bad_key_fails_before_any_request() {
    let (mock, addr) = serve().await;
    let (client, _) = client(addr);
    let bad = AppAuth {
        app_id: 77,
        private_key: SecretValue::new("not a key"),
    };
    assert!(matches!(
        client.installation(&bad, 5).await,
        Err(GithubError::InvalidKey(_))
    ));
    assert_eq!(mock.seen(), Vec::<Seen>::new());
}
