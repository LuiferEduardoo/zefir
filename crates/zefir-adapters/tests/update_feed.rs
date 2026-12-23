//! The GitHub release feed and the verified downloader against a local mock
//! HTTP server (no external network).
#![cfg(feature = "update")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::routing::any;
use sha2::{Digest, Sha256};
use zefir_adapters::update::{Checksums, DownloadError, GithubReleases, ReleaseDownloader};
use zefir_domain::ports::{FeedError, ReleaseFeed};
use zefir_domain::update::{MAX_NOTES_CHARS, Version};

/// A canned answer: status and body.
type Answer = (StatusCode, Vec<u8>);
/// A recorded request: path, `User-Agent`, `Accept`.
type Seen = (String, Option<String>, Option<String>);

/// Path → answer; requests are recorded with their headers.
#[derive(Clone, Default)]
struct Mock {
    routes: Arc<Mutex<HashMap<String, Answer>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    fn route(&self, path: &str, status: StatusCode, body: impl Into<Vec<u8>>) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_owned(), (status, body.into()));
    }
}

async fn answer(State(mock): State<Mock>, request: Request) -> (StatusCode, Vec<u8>) {
    let header = |name: &str| {
        request
            .headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
    };
    mock.seen.lock().unwrap().push((
        request.uri().path().to_owned(),
        header("user-agent"),
        header("accept"),
    ));
    mock.routes
        .lock()
        .unwrap()
        .get(request.uri().path())
        .cloned()
        .unwrap_or((StatusCode::NOT_FOUND, b"not found".to_vec()))
}

async fn serve() -> (Mock, SocketAddr) {
    let mock = Mock::default();
    let app = Router::new().fallback(any(answer)).with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (mock, addr)
}

fn release_json(tag: &str, draft: bool, prerelease: bool, assets: &[&str], body: &str) -> String {
    serde_json::json!({
        "tag_name": tag,
        "name": format!("Zefir {}", tag.trim_start_matches('v')),
        "body": body,
        "html_url": format!("https://github.com/LuiferEduardoo/zefir/releases/tag/{tag}"),
        "published_at": "2026-12-23T10:00:00Z",
        "draft": draft,
        "prerelease": prerelease,
        "assets": assets.iter().map(|name| serde_json::json!({"name": name, "size": 1})).collect::<Vec<_>>(),
        "author": {"login": "LuiferEduardoo"},
    })
    .to_string()
}

async fn feed() -> (Mock, GithubReleases) {
    let (mock, addr) = serve().await;
    let feed =
        GithubReleases::new(&format!("http://{addr}/repos/o/r"), Duration::from_secs(5)).unwrap();
    (mock, feed)
}

#[tokio::test]
async fn reads_the_latest_release() {
    let (mock, feed) = feed().await;
    mock.route(
        "/repos/o/r/releases/latest",
        StatusCode::OK,
        release_json(
            "v0.3.0",
            false,
            false,
            &["zefir-0.3.0-x86_64-unknown-linux-musl", "SHA256SUMS"],
            "## Notes",
        ),
    );
    let release = feed.latest().await.unwrap();
    assert_eq!(release.version, Version::new(0, 3, 0));
    assert_eq!(release.name, "Zefir 0.3.0");
    assert_eq!(release.notes, "## Notes");
    assert!(release.url.ends_with("/tag/v0.3.0"));
    assert_eq!(release.published_at, "2026-12-23T10:00:00Z");
    assert!(release.installable);
    let seen = mock.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].1.as_deref().unwrap().starts_with("zefir/"),
        "a User-Agent is sent"
    );
    assert_eq!(seen[0].2.as_deref(), Some("application/vnd.github+json"));
}

#[tokio::test]
async fn a_release_without_sha256sums_is_not_installable() {
    let (mock, feed) = feed().await;
    mock.route(
        "/repos/o/r/releases/latest",
        StatusCode::OK,
        release_json("v0.3.0", false, false, &["install.sh"], ""),
    );
    assert!(!feed.latest().await.unwrap().installable);
}

#[tokio::test]
async fn refuses_drafts_prereleases_and_bad_tags() {
    let (mock, feed) = feed().await;
    for json in [
        release_json("v0.3.0", true, false, &["SHA256SUMS"], ""),
        release_json("v0.3.0-rc.1", false, true, &["SHA256SUMS"], ""),
        release_json("latest", false, false, &["SHA256SUMS"], ""),
        "{\"message\": \"not a release\"}".to_owned(),
        "not json".to_owned(),
    ] {
        mock.route("/repos/o/r/releases/latest", StatusCode::OK, json.clone());
        assert!(
            matches!(feed.latest().await, Err(FeedError::Invalid(_))),
            "{json}"
        );
    }
}

#[tokio::test]
async fn truncates_long_release_notes() {
    let (mock, feed) = feed().await;
    let notes = "x".repeat(MAX_NOTES_CHARS * 2);
    mock.route(
        "/repos/o/r/releases/latest",
        StatusCode::OK,
        release_json("v0.3.0", false, false, &["SHA256SUMS"], &notes),
    );
    let release = feed.latest().await.unwrap();
    assert!(release.notes.chars().count() <= MAX_NOTES_CHARS + 2);
}

#[tokio::test]
async fn maps_http_errors() {
    let (mock, feed) = feed().await;
    assert_eq!(
        feed.latest().await,
        Err(FeedError::NoRelease),
        "404: no release yet"
    );
    mock.route(
        "/repos/o/r/releases/latest",
        StatusCode::FORBIDDEN,
        "rate limited",
    );
    assert!(matches!(feed.latest().await, Err(FeedError::Unavailable(m)) if m.contains("403")));
    let unreachable = GithubReleases::new("http://127.0.0.1:1", Duration::from_secs(2)).unwrap();
    assert!(matches!(
        unreachable.latest().await,
        Err(FeedError::Unavailable(_))
    ));
}

#[test]
fn refuses_plain_http_outside_the_loopback() {
    // `https_only`: the request itself is refused, nothing is sent.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let feed =
        GithubReleases::new("http://api.github.com/repos/o/r", Duration::from_secs(2)).unwrap();
    assert!(matches!(
        runtime.block_on(feed.latest()),
        Err(FeedError::Unavailable(_))
    ));
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
}

const BINARY: &[u8] = b"\x7fELF fake zefir-agent";
const ASSET: &str = "zefir-agent-0.3.0-x86_64-unknown-linux-musl";

async fn release() -> (Mock, ReleaseDownloader) {
    let (mock, addr) = serve().await;
    mock.route(&format!("/dl/v0.3.0/{ASSET}"), StatusCode::OK, BINARY);
    mock.route(
        "/dl/v0.3.0/SHA256SUMS",
        StatusCode::OK,
        format!("{}  {ASSET}\n", sha256_hex(BINARY)),
    );
    let downloader =
        ReleaseDownloader::new(&format!("http://{addr}/dl"), Duration::from_secs(5)).unwrap();
    (mock, downloader)
}

#[tokio::test]
async fn downloads_and_verifies_a_binary() {
    let (_mock, downloader) = release().await;
    let version = Version::new(0, 3, 0);
    let sums = downloader.checksums(&version).await.unwrap();
    let bytes = downloader
        .binary(&sums, "zefir-agent", &version, "x86_64-unknown-linux-musl")
        .await
        .unwrap();
    assert_eq!(bytes, BINARY);
}

#[tokio::test]
async fn refuses_a_tampered_binary() {
    let (mock, downloader) = release().await;
    mock.route(
        &format!("/dl/v0.3.0/{ASSET}"),
        StatusCode::OK,
        b"evil".to_vec(),
    );
    let version = Version::new(0, 3, 0);
    let sums = downloader.checksums(&version).await.unwrap();
    let err = downloader
        .binary(&sums, "zefir-agent", &version, "x86_64-unknown-linux-musl")
        .await
        .unwrap_err();
    assert!(matches!(err, DownloadError::Mismatch { .. }), "{err}");
}

#[tokio::test]
async fn refuses_an_unlisted_binary_without_downloading_it() {
    let (mock, downloader) = release().await;
    let version = Version::new(0, 3, 0);
    let sums = downloader.checksums(&version).await.unwrap();
    let err = downloader
        .binary(
            &sums,
            "zefir-control",
            &version,
            "x86_64-unknown-linux-musl",
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DownloadError::MissingChecksum(_)));
    assert!(
        !mock
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|(path, ..)| path.contains("zefir-control")),
        "nothing was downloaded"
    );
}

#[tokio::test]
async fn a_missing_release_fails_before_any_binary() {
    let (_mock, downloader) = release().await;
    assert!(matches!(
        downloader.checksums(&Version::new(9, 9, 9)).await,
        Err(DownloadError::Fetch { .. })
    ));
}

#[tokio::test]
async fn reads_file_urls() {
    let dir = tempfile::tempdir().unwrap();
    let release = dir.path().join("v0.3.0");
    std::fs::create_dir_all(&release).unwrap();
    std::fs::write(release.join(ASSET), BINARY).unwrap();
    std::fs::write(
        release.join("SHA256SUMS"),
        format!("{}  {ASSET}\n", sha256_hex(BINARY)),
    )
    .unwrap();
    let downloader = ReleaseDownloader::new(
        &format!("file://{}", dir.path().display()),
        Duration::from_secs(5),
    )
    .unwrap();
    let version = Version::new(0, 3, 0);
    let sums: Checksums = downloader.checksums(&version).await.unwrap();
    assert_eq!(
        downloader
            .binary(&sums, "zefir-agent", &version, "x86_64-unknown-linux-musl")
            .await
            .unwrap(),
        BINARY
    );
}
