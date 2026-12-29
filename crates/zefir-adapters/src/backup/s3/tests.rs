//! The S3 store against a scripted server in this process.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::Response as Answer;
use futures_util::TryStreamExt as _;
use tempfile::TempDir;
use zefir_domain::backup::S3Location;
use zefir_domain::{BackupDestinationId, SecretValue};

use super::*;

const SECRET: &str = "wJalrXUtnFEMI-S3CR3T";

/// What the server saw and how it must fail.
#[derive(Default)]
struct Server {
    /// `METHOD path?query-without-signature`.
    requests: Vec<String>,
    /// Answers to give instead of the real one, per operation.
    failures: BTreeMap<&'static str, Vec<(u16, &'static str)>>,
    parts: BTreeMap<u16, Vec<u8>>,
    objects: BTreeMap<String, Vec<u8>>,
    /// Bytes the stored object loses when completed.
    lost_bytes: usize,
    /// Completes the upload but answers with an error.
    lost_answer: bool,
}

type Shared = Arc<Mutex<Server>>;

fn lock(server: &Shared) -> MutexGuard<'_, Server> {
    server.lock().unwrap_or_else(PoisonError::into_inner)
}

fn answer(status: u16, body: impl Into<Body>) -> Answer {
    Answer::builder().status(status).body(body.into()).unwrap()
}

fn error(code: &str) -> String {
    format!("<?xml version=\"1.0\"?><Error><Code>{code}</Code><Message>m</Message></Error>")
}

async fn handle(State(server): State<Shared>, request: Request) -> Answer {
    let (parts, body) = request.into_parts();
    let query: BTreeMap<String, String> = parts
        .uri
        .query()
        .unwrap_or_default()
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    assert!(query.contains_key("X-Amz-Signature"), "unsigned request");
    let path = parts.uri.path().to_owned();
    let operation = match parts.method.as_str() {
        "POST" if query.contains_key("uploads") => "create",
        "POST" => "complete",
        "PUT" => "part",
        "HEAD" => "head",
        "GET" => "get",
        "DELETE" if query.contains_key("uploadId") => "abort",
        "DELETE" => "delete",
        other => panic!("unexpected {other}"),
    };
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let mut server = lock(&server);
    server.requests.push(format!("{operation} {path}"));
    if let Some(failures) = server.failures.get_mut(operation)
        && !failures.is_empty()
    {
        let (status, code) = failures.remove(0);
        let mut answer = answer(status, error(code));
        if status == 307 {
            answer.headers_mut().insert(
                "location",
                "https://elsewhere.example.com/".parse().unwrap(),
            );
        }
        return answer;
    }
    match operation {
        "create" => answer(
            200,
            "<InitiateMultipartUploadResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><UploadId>up-1</UploadId></InitiateMultipartUploadResult>",
        ),
        "part" => {
            let number: u16 = query["partNumber"].parse().unwrap();
            server.parts.insert(number, body.to_vec());
            Answer::builder()
                .header("etag", format!("\"etag-{number}\""))
                .body(Body::empty())
                .unwrap()
        }
        "complete" => {
            if server.parts.is_empty() {
                return answer(404, error("NoSuchUpload"));
            }
            let sent = String::from_utf8(body.to_vec()).unwrap();
            for number in server.parts.keys() {
                assert!(sent.contains(&format!("etag-{number}")), "{sent}");
            }
            let mut object = std::mem::take(&mut server.parts)
                .into_values()
                .collect::<Vec<_>>()
                .concat();
            object.truncate(object.len() - server.lost_bytes);
            server.objects.insert(path, object);
            if server.lost_answer {
                return answer(500, error("InternalError"));
            }
            answer(
                200,
                "<CompleteMultipartUploadResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><ETag>\"x\"</ETag></CompleteMultipartUploadResult>",
            )
        }
        "head" | "get" => match server.objects.get(&path) {
            Some(object) => answer(200, object.clone()),
            None => answer(404, Body::empty()),
        },
        "delete" => {
            server.objects.remove(&path);
            answer(204, Body::empty())
        }
        _ => {
            server.parts.clear();
            answer(204, Body::empty())
        }
    }
}

struct Fixture {
    server: Shared,
    store: S3Store,
    dir: TempDir,
}

async fn fixture() -> Fixture {
    let server = Shared::default();
    let router = Router::new()
        .fallback(handle)
        .with_state(Arc::clone(&server));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let dir = TempDir::new().unwrap();
    let store =
        S3Store::insecure_for_tests(&access("https://s3.example.com"), &endpoint, dir.path())
            .unwrap();
    Fixture { server, store, dir }
}

fn access(endpoint: &str) -> S3Access {
    S3Access {
        id: BackupDestinationId::generate(),
        location: S3Location {
            endpoint: endpoint.into(),
            region: "us-east-1".into(),
            bucket: "backups".into(),
            prefix: None,
            access_key_id: "AKID".into(),
            addressing: S3Addressing::Path,
        },
        secret_key: SecretValue::new(SECRET),
    }
}

fn key() -> BackupKey {
    BackupKey::new("shop/db/app/a.gz").unwrap()
}

/// Bytes gzip cannot shrink.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

async fn put(store: &S3Store, data: &[u8]) -> Result<StoredObject, StoreError> {
    let mut upload = store.begin(&key(), None).await?;
    assert_eq!(upload.upload_id().as_deref(), Some("up-1"));
    for chunk in data.chunks(1 << 20) {
        upload.write(chunk.to_vec()).await?;
    }
    upload.commit().await
}

fn fail(fixture: &Fixture, operation: &'static str, answers: &[(u16, &'static str)]) {
    lock(&fixture.server)
        .failures
        .insert(operation, answers.to_vec());
}

fn count(fixture: &Fixture, operation: &str) -> usize {
    lock(&fixture.server)
        .requests
        .iter()
        .filter(|r| r.split(' ').next() == Some(operation))
        .count()
}

#[tokio::test]
async fn a_backup_round_trips_in_equal_parts() {
    let f = fixture().await;
    let data = noise(2 * PART_BYTES + 5_000_000);
    let mut upload = f.store.begin(&key(), None).await.unwrap();
    for chunk in data.chunks(700_000) {
        upload.write(chunk.to_vec()).await.unwrap();
    }
    let sizes: Vec<_> = lock(&f.server).parts.values().map(Vec::len).collect();
    assert_eq!(sizes, [PART_BYTES; 2], "parts leave as they fill");
    assert!(lock(&f.server).objects.is_empty(), "invisible until done");
    let object = upload.commit().await.unwrap();
    object.validate().unwrap();
    assert_eq!(count(&f, "part"), 3);

    let backup = f.store.fetch(&object).await.unwrap();
    assert_eq!(std::fs::read_dir(f.dir.path()).unwrap().count(), 1);
    let read: Vec<u8> = backup.read().try_concat().await.unwrap();
    assert!(read == data, "the bytes changed");
    drop(backup);
    assert_eq!(std::fs::read_dir(f.dir.path()).unwrap().count(), 0);

    f.store.delete(&key()).await.unwrap();
    assert!(lock(&f.server).objects.is_empty());
    assert_eq!(
        f.store.fetch(&object).await.err(),
        Some(StoreError::NotFound(key()))
    );
}

#[tokio::test]
async fn temporary_failures_are_retried() {
    let f = fixture().await;
    fail(&f, "create", &[(503, "SlowDown")]);
    fail(&f, "part", &[(500, "InternalError"), (429, "SlowDown")]);
    fail(&f, "head", &[(500, "InternalError")]);
    let object = put(&f.store, b"data").await.unwrap();
    assert_eq!(count(&f, "part"), 3);
    fail(&f, "get", &[(500, "InternalError")]);
    f.store.fetch(&object).await.unwrap();
}

#[tokio::test]
async fn a_failed_upload_is_aborted_and_says_why() {
    let f = fixture().await;
    fail(&f, "part", &[(500, "InternalError"); 3]);
    let err = put(&f.store, b"data").await.unwrap_err();
    assert_eq!(
        err,
        StoreError::Unavailable("InternalError (HTTP 500)".into())
    );
    assert_eq!(count(&f, "abort"), 1);
    assert_eq!(count(&f, "complete"), 0);

    // A refusal is final.
    let f = fixture().await;
    fail(&f, "create", &[(403, "InvalidAccessKeyId")]);
    let err = put(&f.store, b"data").await.unwrap_err();
    assert_eq!(
        err,
        StoreError::Refused("InvalidAccessKeyId (HTTP 403)".into())
    );
    assert_eq!(count(&f, "create"), 1);
}

#[tokio::test]
async fn completion_is_judged_by_the_stored_object() {
    // The provider completed it, but its answer was lost: the second attempt
    // finds no upload any more.
    let f = fixture().await;
    lock(&f.server).lost_answer = true;
    let object = put(&f.store, b"data").await.unwrap();
    assert_eq!(count(&f, "complete"), 2);
    f.store.fetch(&object).await.unwrap();

    let f = fixture().await;
    let mut upload = f.store.begin(&key(), None).await.unwrap();
    upload.write(b"data".to_vec()).await.unwrap();
    // `200 OK` holding an error, and no object.
    fail(&f, "complete", &[(200, "InternalError")]);
    let err = upload.commit().await.unwrap_err();
    assert!(err.to_string().contains("InternalError"), "{err}");
    assert_eq!(count(&f, "abort"), 1);

    // Stored, but not all of it: deleted, so it cannot pass for a backup.
    let f = fixture().await;
    lock(&f.server).lost_bytes = 1;
    let err = put(&f.store, b"data").await.unwrap_err();
    assert!(matches!(err, StoreError::Damaged(_)), "{err}");
    assert!(lock(&f.server).objects.is_empty());
}

#[tokio::test]
async fn redirects_are_refused_and_not_followed() {
    let f = fixture().await;
    fail(&f, "create", &[(307, "TemporaryRedirect")]);
    let err = put(&f.store, b"data").await.unwrap_err().to_string();
    assert!(err.contains("redirect"), "{err}");
    assert_eq!(lock(&f.server).requests.len(), 1);
}

#[tokio::test]
async fn errors_never_hold_a_url_or_a_credential() {
    let dir = TempDir::new().unwrap();
    // Nothing listens there.
    let store = S3Store::insecure_for_tests(
        &access("https://s3.example.com"),
        "http://127.0.0.1:1",
        dir.path(),
    )
    .unwrap();
    let err = put(&store, b"data").await.unwrap_err();
    let shown = format!("{err} {err:?} {store:?}");
    for hidden in ["X-Amz", "AKID", SECRET, "127.0.0.1:1/"] {
        assert!(!shown.contains(hidden), "{shown}");
    }
}

#[tokio::test]
async fn configured_stores_only_speak_https() {
    let dir = TempDir::new().unwrap();
    let store = S3Store::new(
        &access("http://127.0.0.1:1"),
        dir.path().to_owned(),
        FreeSpace::system(),
    )
    .unwrap();
    let mut store = store;
    Arc::get_mut(&mut store.remote).unwrap().retry_wait = Duration::ZERO;
    let err = put(&store, b"data").await.unwrap_err().to_string();
    assert!(err.contains("scheme"), "{err}");
}

#[tokio::test]
async fn deleting_what_is_gone_is_a_success_but_a_missing_bucket_is_not() {
    let f = fixture().await;
    f.store.delete(&key()).await.unwrap();
    fail(&f, "abort", &[(404, "NoSuchUpload")]);
    f.store.abort_upload(&key(), "up-0").await.unwrap();
    fail(&f, "delete", &[(404, "NoSuchKey"), (404, "NoSuchBucket")]);
    f.store.delete(&key()).await.unwrap();
    let err = f.store.delete(&key()).await.unwrap_err();
    assert!(err.to_string().contains("NoSuchBucket"), "{err}");
}

#[tokio::test]
async fn a_damaged_download_leaves_no_copy() {
    let f = fixture().await;
    let object = put(&f.store, b"data").await.unwrap();
    for stored in lock(&f.server).objects.values_mut() {
        stored[12] ^= 1;
    }
    let err = f.store.fetch(&object).await.err().unwrap();
    assert!(matches!(err, StoreError::Damaged(_)), "{err}");
    for stored in lock(&f.server).objects.values_mut() {
        stored.push(0);
    }
    let err = f.store.fetch(&object).await.err().unwrap();
    assert!(err.to_string().contains("more than"), "{err}");
    assert_eq!(std::fs::read_dir(f.dir.path()).unwrap().count(), 0);
}

#[test]
fn error_codes_are_read_only_when_they_look_like_one() {
    assert_eq!(error_code(&error("NoSuchKey")), Some("NoSuchKey"));
    assert_eq!(error_code("<Code>a b</Code>"), None);
    assert_eq!(error_code("<Code></Code>"), None);
    assert_eq!(error_code("<html>"), None);
}
