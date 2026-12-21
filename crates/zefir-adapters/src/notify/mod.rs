//! Outbound notifications over HTTPS (feature `notify`).
//!
//! - [`HttpNotifier`]: the [`Notifier`] port for Telegram (Bot API `sendMessage`),
//!   Discord (webhook with an embed) and Slack (incoming webhook with an
//!   attachment). The payload builders are public and pure so their shape is
//!   tested without a network.
//! - [`HttpHeartbeatPinger`]: the [`HeartbeatPinger`] port, a `GET` or `POST` to a
//!   dead man's switch URL (Healthchecks.io, a Cloudflare Worker...).
//!
//! Bot tokens and webhook URLs are credentials: errors are built without the
//! request URL and response bodies are truncated, so neither reaches logs or API
//! responses.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use zefir_domain::ports::{HeartbeatPinger, Notifier, NotifyError};
use zefir_domain::{Alert, AlertStatus, ChannelConfig, Severity};

/// The public Telegram Bot API.
pub const TELEGRAM_API: &str = "https://api.telegram.org";

/// Default timeout of one notification request.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

fn error(channel: &str, message: impl Into<String>) -> NotifyError {
    NotifyError {
        channel: channel.to_owned(),
        message: message.into(),
    }
}

fn client(timeout: Duration) -> Result<reqwest::Client, NotifyError> {
    reqwest::Client::builder()
        .timeout(timeout)
        .user_agent(concat!("zefir/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| error("http", e.without_url().to_string()))
}

/// The one-line headline of an alert: `[CRITICAL] Service shop/api is down`, or
/// `[RESOLVED] ...`.
#[must_use]
pub fn headline(alert: &Alert) -> String {
    let tag = match alert.status {
        AlertStatus::Resolved => "RESOLVED".to_owned(),
        AlertStatus::Firing => alert.severity.as_str().to_ascii_uppercase(),
    };
    format!("[{tag}] {}", alert.title)
}

fn footer(alert: &Alert) -> String {
    let mut parts = vec![format!("zefir · {}", alert.kind)];
    if let Some(node) = &alert.node {
        parts.push(format!("node {node}"));
    }
    parts.join(" · ")
}

/// Plain-text rendering (Telegram).
#[must_use]
pub fn render_text(alert: &Alert) -> String {
    format!("{}\n{}\n{}", headline(alert), alert.message, footer(alert))
}

const fn color(alert: &Alert) -> u32 {
    match (alert.status, alert.severity) {
        (AlertStatus::Resolved, _) => 0x002E_A043,
        (AlertStatus::Firing, Severity::Critical) => 0x00D7_3A49,
        (AlertStatus::Firing, Severity::Warning) => 0x00DB_AB09,
        (AlertStatus::Firing, Severity::Info) => 0x0003_66D6,
    }
}

/// Telegram `sendMessage` body (plain text: no parse mode, so nothing needs
/// escaping).
#[must_use]
pub fn telegram_payload(chat_id: &str, alert: &Alert) -> Value {
    json!({
        "chat_id": chat_id,
        "text": render_text(alert),
        "disable_web_page_preview": true,
    })
}

/// Discord webhook body: one embed colored by severity. Mentions are disabled.
#[must_use]
pub fn discord_payload(alert: &Alert) -> Value {
    json!({
        "username": "Zefir",
        "allowed_mentions": { "parse": [] },
        "embeds": [{
            "title": headline(alert),
            "description": alert.message,
            "color": color(alert),
            "footer": { "text": footer(alert) },
        }],
    })
}

/// Slack incoming-webhook body: fallback text plus a colored attachment.
#[must_use]
pub fn slack_payload(alert: &Alert) -> Value {
    json!({
        "text": headline(alert),
        "attachments": [{
            "color": format!("#{:06x}", color(alert)),
            "title": alert.title,
            "text": alert.message,
            "footer": footer(alert),
            "ts": alert.at.as_millis() / 1_000,
        }],
    })
}

/// Delivers alerts to Telegram, Discord and Slack.
#[derive(Debug, Clone)]
pub struct HttpNotifier {
    client: reqwest::Client,
    telegram_api: String,
}

impl HttpNotifier {
    /// A notifier with the given per-request timeout, using [`TELEGRAM_API`].
    ///
    /// # Errors
    ///
    /// If the HTTP client cannot be built (TLS backend failure).
    pub fn new(timeout: Duration) -> Result<Self, NotifyError> {
        Ok(Self {
            client: client(timeout)?,
            telegram_api: TELEGRAM_API.to_owned(),
        })
    }

    /// Uses another Telegram Bot API base URL (a self-hosted Bot API server, or a
    /// mock in tests).
    #[must_use]
    pub fn with_telegram_api(mut self, base: impl Into<String>) -> Self {
        base.into()
            .trim_end_matches('/')
            .clone_into(&mut self.telegram_api);
        self
    }

    async fn post(&self, channel: &str, url: &str, body: &Value) -> Result<(), NotifyError> {
        let response = self
            .client
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|e| error(channel, e.without_url().to_string()))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let text = response.text().await.unwrap_or_default();
        let detail = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or(text);
        let detail: String = detail.chars().take(200).collect();
        Err(error(channel, format!("HTTP {status}: {detail}")))
    }
}

#[async_trait]
impl Notifier for HttpNotifier {
    async fn send(&self, channel: &ChannelConfig, alert: &Alert) -> Result<(), NotifyError> {
        match channel {
            ChannelConfig::Telegram { bot_token, chat_id } => {
                let url = format!("{}/bot{bot_token}/sendMessage", self.telegram_api);
                self.post("telegram", &url, &telegram_payload(chat_id, alert))
                    .await
            }
            ChannelConfig::Discord { webhook_url } => {
                self.post("discord", webhook_url, &discord_payload(alert))
                    .await
            }
            ChannelConfig::Slack { webhook_url } => {
                self.post("slack", webhook_url, &slack_payload(alert)).await
            }
        }
    }
}

/// The HTTP method of external heartbeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PingMethod {
    /// `GET` (Healthchecks.io accepts both).
    #[default]
    Get,
    /// `POST` with a small text body.
    Post,
}

/// Pings a dead man's switch URL.
#[derive(Clone)]
pub struct HttpHeartbeatPinger {
    client: reqwest::Client,
    url: String,
    method: PingMethod,
    body: String,
}

impl std::fmt::Debug for HttpHeartbeatPinger {
    // The URL usually embeds a secret token: never print it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpHeartbeatPinger")
            .field("method", &self.method)
            .finish_non_exhaustive()
    }
}

impl HttpHeartbeatPinger {
    /// A pinger for `url`; `POST` requests carry `body` (for example the node
    /// name).
    ///
    /// # Errors
    ///
    /// If the HTTP client cannot be built.
    pub fn new(
        url: impl Into<String>,
        method: PingMethod,
        body: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, NotifyError> {
        Ok(Self {
            client: client(timeout)?,
            url: url.into(),
            method,
            body: body.into(),
        })
    }
}

#[async_trait]
impl HeartbeatPinger for HttpHeartbeatPinger {
    async fn ping(&self) -> Result<(), NotifyError> {
        let request = match self.method {
            PingMethod::Get => self.client.get(&self.url),
            PingMethod::Post => self.client.post(&self.url).body(self.body.clone()),
        };
        let response = request
            .send()
            .await
            .map_err(|e| error("heartbeat", e.without_url().to_string()))?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(error("heartbeat", format!("HTTP {status}")))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use zefir_domain::monitor::ServiceRef;
    use zefir_domain::{NodeName, ProjectName, ServiceId, ServiceName, Timestamp};

    use super::*;

    fn alert(up: bool) -> Alert {
        let service = ServiceRef {
            id: ServiceId::generate(),
            project: ProjectName::new("shop").unwrap(),
            name: ServiceName::new("api").unwrap(),
        };
        Alert::service_health(
            &NodeName::new("prod-1").unwrap(),
            &service,
            up,
            Some("HTTP 500"),
            Timestamp::from_millis(1_700_000_000_000),
        )
    }

    #[test]
    fn payloads_have_the_expected_shape() {
        let down = alert(false);
        assert_eq!(headline(&down), "[CRITICAL] Service shop/api is down");
        let telegram = telegram_payload("-100", &down);
        assert_eq!(telegram["chat_id"], "-100");
        assert!(telegram["text"].as_str().unwrap().contains("HTTP 500"));
        assert!(telegram.get("parse_mode").is_none());

        let discord = discord_payload(&down);
        assert_eq!(discord["embeds"][0]["color"], 0x00D7_3A49);
        assert_eq!(discord["allowed_mentions"]["parse"], json!([]));
        assert!(
            discord["embeds"][0]["footer"]["text"]
                .as_str()
                .unwrap()
                .contains("node prod-1")
        );

        let up = alert(true);
        let slack = slack_payload(&up);
        assert!(slack["text"].as_str().unwrap().starts_with("[RESOLVED]"));
        assert_eq!(slack["attachments"][0]["color"], "#2ea043");
        assert_eq!(slack["attachments"][0]["ts"], 1_700_000_000);
    }

    #[test]
    fn the_pinger_never_prints_its_url() {
        let pinger = HttpHeartbeatPinger::new(
            "https://hc-ping.com/secret-uuid",
            PingMethod::Get,
            "",
            DEFAULT_TIMEOUT,
        )
        .unwrap();
        assert!(!format!("{pinger:?}").contains("secret"));
    }
}
