//! After an all-in-one install: wait until the Control Plane answers, its
//! setup token is written and the domain's certificate is issued, then print
//! where to go next ([`banner`]).
//!
//! Every wait is bounded ([`WAIT`] each) and goes through the [`ReadyProbe`]
//! port, whose clock tests drive by hand. The certificate is checked by
//! requesting `https://<domain>/healthz` resolved to `127.0.0.1` (Caddy on
//! this host), so it does not depend on hairpin NAT. The installer never
//! retries the issuance itself: Caddy does, within Let's Encrypt's limits.

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use zefir_domain::Hostname;

use super::options::{InstallOptions, Mode};
use super::paths;

/// How long each wait lasts at most.
pub const WAIT: Duration = Duration::from_secs(90);
/// How long between two attempts.
pub const INTERVAL: Duration = Duration::from_secs(2);

/// What the installer reads to know that the Control Plane is ready, and its
/// clock. Read-only.
#[async_trait]
pub trait ReadyProbe: Send + Sync {
    /// `GET /healthz` on the loopback listener answers `200`.
    async fn healthy(&self) -> bool;
    /// Whether the first administrator must still be created
    /// (`GET /api/v1/auth/status`), `None` when it cannot be told.
    async fn setup_required(&self) -> Option<bool>;
    /// The setup token in `file`, once written.
    async fn setup_token(&self, file: &Path) -> Option<String>;
    /// `https://<domain>/healthz` through this host's Caddy answers with a
    /// valid certificate.
    ///
    /// # Errors
    ///
    /// Returns why it does not (yet).
    async fn certificate(&self, domain: &Hostname) -> Result<(), String>;
    /// Time elapsed since an arbitrary origin.
    fn now(&self) -> Duration;
    /// Waits `duration`.
    async fn sleep(&self, duration: Duration);
}

/// Calls `attempt` every [`INTERVAL`] until it succeeds or [`WAIT`] has
/// passed; then returns its last error.
async fn wait_for<T, F, Fut>(probe: &dyn ReadyProbe, mut attempt: F) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let start = probe.now();
    loop {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(error) if probe.now().saturating_sub(start) >= WAIT => return Err(error),
            Err(_) => probe.sleep(INTERVAL).await,
        }
    }
}

/// The first administrator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setup {
    /// Not created yet: this token creates it.
    Token(String),
    /// Not created yet, but the token could not be read in time.
    Unread,
    /// An administrator exists (a re-run).
    Done,
}

/// What the final message reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    /// The dashboard's domain, if any.
    pub domain: Option<Hostname>,
    /// The first administrator.
    pub setup: Setup,
    /// The setup token file.
    pub token_file: PathBuf,
    /// The certificate: `Ok`, or the last error when it is not issued yet
    /// (`None` without a domain).
    pub certificate: Option<Result<(), String>>,
}

/// Waits for the Control Plane of `options` (all-in-one, not a dry run):
/// health, then the setup token, then the certificate. `report` gets a line
/// before each wait.
///
/// # Errors
///
/// Returns a message when the Control Plane never answers.
pub async fn wait(
    options: &InstallOptions,
    probe: &dyn ReadyProbe,
    report: &mut (dyn FnMut(String) + Send),
) -> Result<Ready, String> {
    let health = format!("http://{}/healthz", paths::CONTROL_LISTEN);
    report(format!("waiting for zefir-control on {health}"));
    let healthy = wait_for(probe, || async move {
        probe.healthy().await.then_some(()).ok_or_else(String::new)
    });
    if healthy.await.is_err() {
        return Err(format!(
            "zefir-control is installed but did not answer on {health} within {} s: \
             check `journalctl -u zefir-control`",
            WAIT.as_secs()
        ));
    }
    let token_file = options.data_dir.join(paths::SETUP_TOKEN_FILE);
    let required = wait_for(probe, || async move {
        probe.setup_required().await.ok_or_else(String::new)
    });
    let setup = if required.await == Ok(false) {
        Setup::Done
    } else {
        report(format!(
            "reading the setup token in {}",
            token_file.display()
        ));
        let file = token_file.as_path();
        wait_for(probe, || async move {
            probe.setup_token(file).await.ok_or_else(String::new)
        })
        .await
        .map_or(Setup::Unread, Setup::Token)
    };
    let certificate = match &options.domain {
        None => None,
        Some(domain) => {
            report(format!(
                "waiting for the certificate of {domain} (Let's Encrypt, up to {} s)",
                WAIT.as_secs()
            ));
            Some(wait_for(probe, || probe.certificate(domain)).await)
        }
    };
    Ok(Ready {
        domain: options.domain.clone(),
        setup,
        token_file,
        certificate,
    })
}

/// The final message: where the dashboard is, the setup token, and what to
/// do when the certificate is not issued yet.
#[must_use]
pub fn banner(ready: &Ready) -> String {
    let tunnel = format!(
        "ssh -N -L 8443:{listen} <user>@<this server>, then open http://{listen}/",
        listen = paths::CONTROL_LISTEN
    );
    let mut lines = vec!["Zefir is running.".to_owned(), String::new()];
    if let Some(domain) = &ready.domain {
        lines.push(format!("  Dashboard:    https://{domain}/"));
    } else {
        lines.push(format!(
            "  Dashboard:    http://{}/ on this server only (no domain)",
            paths::CONTROL_LISTEN
        ));
        lines.push(format!("                from your computer: {tunnel}"));
    }
    let read_again = format!("sudo cat {}", ready.token_file.display());
    match &ready.setup {
        Setup::Token(token) => {
            lines.push(format!("  Setup token:  {token}"));
            lines.push(String::new());
            lines.push(
                "Open the dashboard and paste the setup token to create the first administrator."
                    .to_owned(),
            );
            lines.push(
                "The token works once and changes if zefir-control restarts before you use it"
                    .to_owned(),
            );
            lines.push(format!("(read it again with: {read_again})."));
        }
        Setup::Unread => {
            lines.push(format!("  Setup token:  not written yet: {read_again}"));
            lines.push(String::new());
            lines.push(
                "Open the dashboard and paste the setup token to create the first administrator."
                    .to_owned(),
            );
        }
        Setup::Done => {
            lines.push(String::new());
            lines.push("An administrator exists: sign in on the dashboard.".to_owned());
        }
    }
    if let Some(Err(error)) = &ready.certificate {
        lines.extend([
            String::new(),
            format!(
                "The certificate is not issued yet ({error}). Caddy keeps retrying on its own."
            ),
            "Usual causes: the domain does not point to this server yet, or ports 80/443 are"
                .to_owned(),
            "closed by a cloud firewall. See what Caddy says with: docker logs zefir-caddy"
                .to_owned(),
            format!("Meanwhile the dashboard is reachable through an SSH tunnel: {tunnel}"),
        ]);
    }
    lines.join("\n")
}

/// Waits and returns the final message for `options`, or `None` when there
/// is nothing to wait for (an agent, or a dry run).
///
/// # Errors
///
/// Returns a message when the Control Plane never answers.
pub async fn finish(
    options: &InstallOptions,
    probe: &dyn ReadyProbe,
    report: &mut (dyn FnMut(String) + Send),
) -> Option<Result<String, String>> {
    if options.mode != Mode::AllInOne || options.dry_run {
        return None;
    }
    Some(wait(options, probe, report).await.map(|r| banner(&r)))
}

/// Reads this host: the Control Plane on its loopback listener, the token
/// file, and Caddy on `127.0.0.1:443`.
#[derive(Debug, Clone)]
pub struct SystemReady {
    origin: Instant,
}

impl Default for SystemReady {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

fn client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .ok()
}

#[async_trait]
impl ReadyProbe for SystemReady {
    async fn healthy(&self) -> bool {
        let Some(client) = client() else {
            return false;
        };
        client
            .get(format!("http://{}/healthz", paths::CONTROL_LISTEN))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }

    async fn setup_required(&self) -> Option<bool> {
        let response = client()?
            .get(format!(
                "http://{}/api/v1/auth/status",
                paths::CONTROL_LISTEN
            ))
            .send()
            .await
            .ok()?;
        let status: serde_json::Value = response.json().await.ok()?;
        status.get("setup_required")?.as_bool()
    }

    async fn setup_token(&self, file: &Path) -> Option<String> {
        let token = tokio::fs::read_to_string(file).await.ok()?;
        let token = token.trim();
        (!token.is_empty()).then(|| token.to_owned())
    }

    async fn certificate(&self, domain: &Hostname) -> Result<(), String> {
        let caddy = SocketAddr::from(([127, 0, 0, 1], 443));
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .resolve(domain.as_str(), caddy)
            .build()
            .map_err(|e| e.to_string())?;
        let response = client
            .get(format!("https://{domain}/healthz"))
            .send()
            .await
            .map_err(|e| {
                // The innermost cause says what failed (TLS, connection).
                let mut source: &dyn std::error::Error = &e;
                while let Some(inner) = source.source() {
                    source = inner;
                }
                source.to_string()
            })?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!(
                "https://{domain}/healthz answered {}",
                response.status()
            ))
        }
    }

    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Mutex;

    use super::*;
    use crate::install::options::RawOptions;

    /// Answers from scripted times on a manual clock.
    #[derive(Default)]
    struct Fake {
        /// The clock, advanced by `sleep` only.
        now: Mutex<Duration>,
        /// From when each probe succeeds (`None`: never).
        healthy_at: Option<Duration>,
        status: Option<bool>,
        token_at: Option<Duration>,
        certificate_at: Option<Duration>,
        /// Every attempt, as `(what, when)`.
        calls: Mutex<Vec<(&'static str, Duration)>>,
    }

    impl Fake {
        fn at(&self, what: &'static str, from: Option<Duration>) -> bool {
            let now = *self.now.lock().unwrap();
            self.calls.lock().unwrap().push((what, now));
            from.is_some_and(|from| now >= from)
        }

        fn count(&self, what: &str) -> usize {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(w, _)| *w == what)
                .count()
        }
    }

    #[async_trait]
    impl ReadyProbe for Fake {
        async fn healthy(&self) -> bool {
            self.at("health", self.healthy_at)
        }
        async fn setup_required(&self) -> Option<bool> {
            self.at("status", Some(Duration::ZERO));
            self.status
        }
        async fn setup_token(&self, file: &Path) -> Option<String> {
            assert_eq!(file, Path::new("/var/lib/zefir/setup-token"));
            self.at("token", self.token_at)
                .then(|| "Jq3-token".to_owned())
        }
        async fn certificate(&self, domain: &Hostname) -> Result<(), String> {
            assert_eq!(domain.as_str(), "cp.example.com");
            if self.at("certificate", self.certificate_at) {
                Ok(())
            } else {
                Err("invalid peer certificate: UnknownIssuer".into())
            }
        }
        fn now(&self) -> Duration {
            *self.now.lock().unwrap()
        }
        async fn sleep(&self, duration: Duration) {
            *self.now.lock().unwrap() += duration;
        }
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    fn options(domain: bool) -> InstallOptions {
        InstallOptions::from_raw(&RawOptions {
            mode: Some(Mode::AllInOne),
            domain: if domain {
                "cp.example.com".into()
            } else {
                String::new()
            },
            no_domain: !domain,
            ..RawOptions::default()
        })
        .unwrap()
    }

    async fn run(options: &InstallOptions, fake: &Fake) -> (Result<Ready, String>, Vec<String>) {
        let mut lines = Vec::new();
        let ready = wait(options, fake, &mut |l| lines.push(l)).await;
        (ready, lines)
    }

    #[tokio::test]
    async fn waits_for_health_token_and_certificate_in_turn() {
        let fake = Fake {
            healthy_at: Some(secs(6)),
            status: Some(true),
            token_at: Some(secs(10)),
            certificate_at: Some(secs(40)),
            ..Fake::default()
        };
        let (ready, lines) = run(&options(true), &fake).await;
        let ready = ready.unwrap();
        assert_eq!(ready.setup, Setup::Token("Jq3-token".into()));
        assert_eq!(ready.certificate, Some(Ok(())));
        // Every 2 s: health at 0..=6, token at 6..=10, certificate 10..=40.
        assert_eq!(fake.count("health"), 4);
        assert_eq!(fake.count("token"), 3);
        assert_eq!(fake.count("certificate"), 16);
        assert_eq!(fake.now(), Duration::from_secs(40));
        assert_eq!(
            lines,
            [
                "waiting for zefir-control on http://127.0.0.1:8443/healthz",
                "reading the setup token in /var/lib/zefir/setup-token",
                "waiting for the certificate of cp.example.com (Let's Encrypt, up to 90 s)",
            ]
        );
    }

    #[tokio::test]
    async fn a_control_plane_that_never_answers_fails_after_the_wait() {
        let fake = Fake::default();
        let error = run(&options(true), &fake).await.0.unwrap_err();
        assert!(error.contains("did not answer on http://127.0.0.1:8443/healthz within 90 s"));
        assert!(error.contains("journalctl -u zefir-control"), "{error}");
        assert_eq!(fake.now(), WAIT);
        assert_eq!(fake.count("token"), 0);
    }

    #[tokio::test]
    async fn a_missing_certificate_or_token_only_stops_waiting() {
        let fake = Fake {
            healthy_at: Some(secs(0)),
            status: Some(true),
            ..Fake::default()
        };
        let ready = run(&options(true), &fake).await.0.unwrap();
        assert_eq!(ready.setup, Setup::Unread);
        assert_eq!(
            ready.certificate,
            Some(Err("invalid peer certificate: UnknownIssuer".into()))
        );
        // Each wait is bounded on its own.
        assert_eq!(fake.now(), WAIT * 2);
    }

    #[tokio::test]
    async fn a_rerun_with_an_administrator_and_no_domain_waits_for_health_only() {
        let fake = Fake {
            healthy_at: Some(secs(0)),
            status: Some(false),
            ..Fake::default()
        };
        let ready = run(&options(false), &fake).await.0.unwrap();
        assert_eq!(ready.setup, Setup::Done);
        assert_eq!(ready.certificate, None);
        assert_eq!(fake.count("token") + fake.count("certificate"), 0);
        assert_eq!(fake.now(), Duration::ZERO);
    }

    #[tokio::test]
    async fn nothing_to_wait_for_in_a_dry_run_or_on_an_agent() {
        let fake = Fake::default();
        let mut dry = options(true);
        dry.dry_run = true;
        assert!(finish(&dry, &fake, &mut |_| {}).await.is_none());
        let mut agent = options(true);
        agent.mode = Mode::Agent;
        assert!(finish(&agent, &fake, &mut |_| {}).await.is_none());
        assert!(fake.calls.lock().unwrap().is_empty());
    }

    fn ready(setup: Setup, certificate: Option<Result<(), String>>) -> Ready {
        Ready {
            domain: certificate
                .is_some()
                .then(|| Hostname::new("cp.example.com").unwrap()),
            setup,
            token_file: PathBuf::from("/var/lib/zefir/setup-token"),
            certificate,
        }
    }

    #[test]
    fn the_banner_shows_the_dashboard_and_the_token() {
        assert_eq!(
            banner(&ready(Setup::Token("Jq3-token".into()), Some(Ok(())))),
            "Zefir is running.\n\
             \n  Dashboard:    https://cp.example.com/\
             \n  Setup token:  Jq3-token\
             \n\
             \nOpen the dashboard and paste the setup token to create the first administrator.\
             \nThe token works once and changes if zefir-control restarts before you use it\
             \n(read it again with: sudo cat /var/lib/zefir/setup-token)."
        );
    }

    #[test]
    fn the_banner_explains_a_missing_certificate() {
        let text = banner(&ready(
            Setup::Token("Jq3-token".into()),
            Some(Err("connection refused".into())),
        ));
        assert!(text.contains("https://cp.example.com/"), "{text}");
        assert!(
            text.contains("not issued yet (connection refused)"),
            "{text}"
        );
        assert!(text.contains("docker logs zefir-caddy"), "{text}");
        assert!(text.contains("ports 80/443"), "{text}");
        assert!(text.contains("ssh -N -L 8443:127.0.0.1:8443"), "{text}");
    }

    #[test]
    fn the_banner_without_a_domain_or_token() {
        let text = banner(&ready(Setup::Unread, None));
        assert!(
            text.contains("http://127.0.0.1:8443/ on this server only"),
            "{text}"
        );
        assert!(text.contains("ssh -N -L 8443:127.0.0.1:8443"), "{text}");
        assert!(
            text.contains("not written yet: sudo cat /var/lib/zefir/setup-token"),
            "{text}"
        );
        assert!(!text.contains("certificate"), "{text}");
        let text = banner(&ready(Setup::Done, Some(Ok(()))));
        assert!(text.contains("An administrator exists"), "{text}");
        assert!(!text.contains("Setup token"), "{text}");
    }
}
