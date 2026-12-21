//! [`Prober`] implemented with plain TCP connects and HTTP `GET`s.
//!
//! The prober dials container addresses directly (the agent runs on the Docker host,
//! which can reach containers on bridge networks), so probes never go through the
//! edge proxy and a candidate can be checked before it receives traffic.

use std::net::SocketAddr;

use async_trait::async_trait;
use reqwest::Client;
use reqwest::redirect::Policy;
use zefir_domain::ports::{ProbeOutcome, ProbeTarget, Prober};
use zefir_domain::{ProbeKind, ProbeSpec};

/// A [`Prober`] for TCP and HTTP probes.
#[derive(Debug, Clone)]
pub struct NetworkProber {
    client: Client,
}

impl NetworkProber {
    /// Builds a prober. Redirects are not followed: a `3xx` counts as healthy, as
    /// documented on [`ProbeKind::Http`].
    ///
    /// # Errors
    ///
    /// Returns the underlying error if the HTTP client cannot be built.
    pub fn new() -> Result<Self, reqwest::Error> {
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .pool_max_idle_per_host(0)
            .build()?;
        Ok(Self { client })
    }
}

#[async_trait]
impl Prober for NetworkProber {
    async fn probe(&self, target: ProbeTarget, spec: &ProbeSpec) -> ProbeOutcome {
        let address = SocketAddr::new(target.address, target.port.get());
        match &spec.kind {
            ProbeKind::Tcp => {
                let connect = tokio::net::TcpStream::connect(address);
                match tokio::time::timeout(spec.timeout, connect).await {
                    Ok(Ok(_stream)) => ProbeOutcome::Healthy,
                    Ok(Err(e)) => ProbeOutcome::Unhealthy(format!("tcp {address}: {e}")),
                    Err(_) => ProbeOutcome::Unhealthy(format!("tcp {address}: timed out")),
                }
            }
            ProbeKind::Http { path } => {
                let url = format!("http://{address}{path}");
                match self.client.get(&url).timeout(spec.timeout).send().await {
                    Ok(response)
                        if response.status().is_success() || response.status().is_redirection() =>
                    {
                        ProbeOutcome::Healthy
                    }
                    Ok(response) => {
                        ProbeOutcome::Unhealthy(format!("GET {url}: status {}", response.status()))
                    }
                    Err(e) if e.is_timeout() => {
                        ProbeOutcome::Unhealthy(format!("GET {url}: timed out"))
                    }
                    Err(e) => ProbeOutcome::Unhealthy(format!("GET {url}: {e}")),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    async fn http_server(status_line: &'static str) -> NonZeroU16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 {status_line}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        NonZeroU16::new(port).unwrap()
    }

    fn target(port: NonZeroU16) -> ProbeTarget {
        ProbeTarget {
            address: [127, 0, 0, 1].into(),
            port,
        }
    }

    fn fast(spec: ProbeSpec) -> ProbeSpec {
        ProbeSpec {
            timeout: Duration::from_millis(500),
            ..spec
        }
    }

    #[tokio::test]
    async fn http_probes_accept_2xx_and_3xx_only() {
        let prober = NetworkProber::new().unwrap();
        let spec = fast(ProbeSpec::http("/health").unwrap());
        for (status, healthy) in [
            ("200 OK", true),
            ("302 Found", true),
            ("404 Not Found", false),
            ("503 Service Unavailable", false),
        ] {
            let port = http_server(status).await;
            assert_eq!(
                prober.probe(target(port), &spec).await.is_healthy(),
                healthy,
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn tcp_probes_need_a_listener() {
        let prober = NetworkProber::new().unwrap();
        let spec = fast(ProbeSpec::tcp());
        let port = http_server("200 OK").await;
        assert!(prober.probe(target(port), &spec).await.is_healthy());

        let closed = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().port()
        };
        let outcome = prober
            .probe(target(NonZeroU16::new(closed).unwrap()), &spec)
            .await;
        assert!(matches!(outcome, ProbeOutcome::Unhealthy(_)), "{outcome:?}");
    }
}
