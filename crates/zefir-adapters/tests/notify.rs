//! Notifier and heartbeat tests against a local mock HTTP server (no external
//! network).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::routing::any;
use serde_json::Value;
use zefir_adapters::notify::{DEFAULT_TIMEOUT, HttpHeartbeatPinger, HttpNotifier, PingMethod};
use zefir_domain::ports::{HeartbeatPinger, Notifier};
use zefir_domain::{Alert, ChannelConfig, Timestamp};

#[derive(Debug, Clone)]
struct Captured {
    method: String,
    path: String,
    content_type: Option<String>,
    body: Bytes,
}

#[derive(Clone, Default)]
struct Mock {
    requests: Arc<Mutex<Vec<Captured>>>,
    status: Arc<Mutex<Option<(StatusCode, String)>>>,
}

async fn capture(State(mock): State<Mock>, request: Request) -> (StatusCode, String) {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    mock.requests.lock().unwrap().push(Captured {
        method: parts.method.to_string(),
        path: parts.uri.path().to_owned(),
        content_type: parts
            .headers
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned()),
        body,
    });
    mock.status
        .lock()
        .unwrap()
        .clone()
        .unwrap_or((StatusCode::OK, "{\"ok\":true}".to_owned()))
}

async fn serve() -> (Mock, SocketAddr) {
    let mock = Mock::default();
    let app = Router::new()
        .fallback(any(capture))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (mock, addr)
}

fn json(c: &Captured) -> Value {
    serde_json::from_slice(&c.body).unwrap()
}

#[tokio::test]
async fn telegram_posts_send_message_with_the_token_in_the_path() {
    let (mock, addr) = serve().await;
    let notifier = HttpNotifier::new(DEFAULT_TIMEOUT)
        .unwrap()
        .with_telegram_api(format!("http://{addr}/"));
    let channel = ChannelConfig::Telegram {
        bot_token: "123:ABC".into(),
        chat_id: "-1001".into(),
    };
    notifier
        .send(&channel, &Alert::test(Timestamp::EPOCH))
        .await
        .unwrap();
    let requests = mock.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    let r = &requests[0];
    assert_eq!(r.method, "POST");
    assert_eq!(r.path, "/bot123:ABC/sendMessage");
    assert_eq!(r.content_type.as_deref(), Some("application/json"));
    let body = json(r);
    assert_eq!(body["chat_id"], "-1001");
    assert!(
        body["text"]
            .as_str()
            .unwrap()
            .starts_with("[INFO] Zefir test notification")
    );
}

#[tokio::test]
async fn discord_and_slack_post_to_their_webhooks() {
    let (mock, addr) = serve().await;
    let notifier = HttpNotifier::new(DEFAULT_TIMEOUT).unwrap();
    let alert = Alert::test(Timestamp::EPOCH);
    notifier
        .send(
            &ChannelConfig::Discord {
                webhook_url: format!("http://{addr}/api/webhooks/1/tok"),
            },
            &alert,
        )
        .await
        .unwrap();
    notifier
        .send(
            &ChannelConfig::Slack {
                webhook_url: format!("http://{addr}/services/T/B/X"),
            },
            &alert,
        )
        .await
        .unwrap();
    let requests = mock.requests.lock().unwrap().clone();
    assert_eq!(requests[0].path, "/api/webhooks/1/tok");
    assert_eq!(
        json(&requests[0])["embeds"][0]["title"],
        "[INFO] Zefir test notification"
    );
    assert_eq!(requests[1].path, "/services/T/B/X");
    assert_eq!(
        json(&requests[1])["attachments"][0]["title"],
        "Zefir test notification"
    );
}

#[tokio::test]
async fn failures_report_the_status_without_credentials() {
    let (mock, addr) = serve().await;
    *mock.status.lock().unwrap() = Some((
        StatusCode::UNAUTHORIZED,
        "{\"ok\":false,\"description\":\"Unauthorized\"}".to_owned(),
    ));
    let notifier = HttpNotifier::new(DEFAULT_TIMEOUT)
        .unwrap()
        .with_telegram_api(format!("http://{addr}"));
    let err = notifier
        .send(
            &ChannelConfig::Telegram {
                bot_token: "999:SECRET".into(),
                chat_id: "1".into(),
            },
            &Alert::test(Timestamp::EPOCH),
        )
        .await
        .unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("401") && text.contains("Unauthorized"),
        "{text}"
    );
    assert!(!text.contains("SECRET"), "{text}");

    // Connection failures do not leak the URL either.
    let unreachable = HttpNotifier::new(DEFAULT_TIMEOUT).unwrap();
    let err = unreachable
        .send(
            &ChannelConfig::Slack {
                webhook_url: "http://127.0.0.1:1/services/SECRET".into(),
            },
            &Alert::test(Timestamp::EPOCH),
        )
        .await
        .unwrap_err();
    assert!(!err.to_string().contains("SECRET"), "{err}");
}

#[tokio::test]
async fn heartbeat_pings_with_get_or_post() {
    let (mock, addr) = serve().await;
    let get = HttpHeartbeatPinger::new(
        format!("http://{addr}/ping/uuid"),
        PingMethod::Get,
        "",
        DEFAULT_TIMEOUT,
    )
    .unwrap();
    get.ping().await.unwrap();
    let post = HttpHeartbeatPinger::new(
        format!("http://{addr}/beat"),
        PingMethod::Post,
        "zefir node local",
        DEFAULT_TIMEOUT,
    )
    .unwrap();
    post.ping().await.unwrap();
    {
        let requests = mock.requests.lock().unwrap();
        assert_eq!(
            (requests[0].method.as_str(), requests[0].path.as_str()),
            ("GET", "/ping/uuid")
        );
        assert_eq!(requests[1].method, "POST");
        assert_eq!(&requests[1].body[..], b"zefir node local");
    }
    *mock.status.lock().unwrap() = Some((StatusCode::SERVICE_UNAVAILABLE, String::new()));
    let err = get.ping().await.unwrap_err();
    assert!(err.to_string().contains("503"));
    assert!(!err.to_string().contains("uuid"));
}
