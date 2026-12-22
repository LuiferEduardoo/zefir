//! Node enrollment over real TCP and mutual TLS on `127.0.0.1`: the `Enroll`
//! RPC (no client certificate), its refusals and rate limit, nodes that
//! connect right after enrolling, certificate renewal, revocation, and the
//! Control Plane's self-issued server certificate. The internal CA and every
//! key are generated in-test; no key material is committed.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_util::sync::CancellationToken;
use tonic::transport::Channel;
use tonic::{Code, Status, Streaming};
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::Argon2idHasher;
use zefir_adapters::pki::{CertificateAuthority, NodeCsr, node_csr};
use zefir_adapters::sqlite::{
    SqliteApiTokenRepository, SqliteAuditRepository, SqliteDomainRepository,
    SqliteEnrollTokenRepository, SqliteProjectRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_adapters::tls::rustls::{self, ClientConfig, RootCertStore};
use zefir_adapters::tls::{TlsFiles, fingerprint, parse_certificates};
use zefir_agent::AgentError;
use zefir_agent::remote::{Dial, TlsDial};
use zefir_agent::wire::proto::agent_service_client::AgentServiceClient;
use zefir_agent::wire::{AgentMessage, ControlMessage, Hello, IntoProto as _, proto};
use zefir_control::app::{
    ControlOptions, ControlPlane, EnrollmentPorts, NewEnrollToken, Repositories,
};
use zefir_control::fleet::FleetServer;
use zefir_control::grpc::{CertificateAuthenticator, GrpcTls, SelfIssuedCertificate, serve_grpc};
use zefir_domain::ports::{AuditRepository as _, Clock as _, ManualClock, NodeRepository as _};
use zefir_domain::{AuditEntry, EnrollPolicy, NodeId, NodeName, NodeStatus, OutboxSeq};

use support::{Cp, CpDb, RemoteNode, WAIT, eventually, fleet_config};

/// The host the Control Plane's certificate names and agents dial.
const SERVER: &str = "127.0.0.1";

fn repositories(db: &CpDb) -> Repositories {
    let pool = db.pool.clone();
    Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        releases: db.releases.clone(),
        deployments: db.deployments.clone(),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool)),
        nodes: db.nodes.clone(),
    }
}

/// A client configuration that trusts `ca_pem` and presents no certificate
/// (an agent before it enrolls).
fn anonymous_client(ca_pem: &str) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    for ca in parse_certificates(ca_pem).unwrap() {
        roots.add(ca).unwrap();
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    Arc::new(config)
}

fn write(path: PathBuf, contents: &str) -> PathBuf {
    std::fs::write(&path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

/// A Control Plane with enrollment, serving the fleet on a loopback mTLS
/// listener with a certificate issued by its internal CA.
struct EnrollCp {
    db: CpDb,
    app: Arc<ControlPlane>,
    fleet: Arc<FleetServer>,
    ca: Arc<CertificateAuthority>,
    clock: Arc<ManualClock>,
    url: String,
    dir: TempDir,
    shutdown: CancellationToken,
    server: JoinHandle<()>,
}

impl Drop for EnrollCp {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.server.abort();
    }
}

/// A node certificate and key returned by `Enroll`, written to files.
struct Enrolled {
    id: NodeId,
    files: TlsFiles,
    fingerprint: String,
}

impl EnrollCp {
    async fn start() -> Self {
        let dir = TempDir::new().unwrap();
        let db = CpDb::open(&dir).await;
        // Certificates are checked by rustls against the real time.
        let clock = Arc::new(ManualClock::new(SystemClock.now()));
        let ca = Arc::new(CertificateAuthority::generate(clock.now()).unwrap());
        let listener = tokio::net::TcpListener::bind((SERVER, 0)).await.unwrap();
        let url = format!("https://{SERVER}:{}", listener.local_addr().unwrap().port());
        let app = Arc::new(
            ControlPlane::new(
                repositories(&db),
                db.cipher.clone(),
                Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
                clock.clone(),
                ControlOptions::default(),
            )
            .with_enrollment(EnrollmentPorts {
                tokens: Arc::new(SqliteEnrollTokenRepository::new(db.pool.clone())),
                issuer: ca.clone(),
                grpc_url: Some(url.clone()),
                policy: EnrollPolicy::default(),
            }),
        );
        let (fleet, _hub) = Cp::fleet_server_with(
            &db,
            fleet_config(),
            None,
            Arc::new(CertificateAuthenticator::new(
                db.nodes.clone(),
                clock.clone(),
            )),
            Some(app.enrollment_service()),
            clock.clone(),
        );
        assert_eq!(app.attach_remote_nodes(&fleet).await.unwrap(), 0);
        let certificate = Arc::new(
            SelfIssuedCertificate::issue(ca.clone(), vec![SERVER.to_owned()], clock.clone())
                .unwrap(),
        );
        let tls = GrpcTls::new(
            certificate,
            parse_certificates(ca.certificate_pem()).unwrap(),
        )
        .unwrap();
        let shutdown = CancellationToken::new();
        let server = tokio::spawn({
            let fleet = Arc::clone(&fleet);
            let shutdown = shutdown.clone();
            async move { serve_grpc(listener, fleet, tls, shutdown).await.unwrap() }
        });
        Self {
            db,
            app,
            fleet,
            ca,
            clock,
            url,
            dir,
            shutdown,
            server,
        }
    }

    /// A new token, through the use case.
    async fn token(&self, name: Option<&str>, tags: &[&str], ttl: Option<Duration>) -> String {
        self.app
            .create_enroll_token(NewEnrollToken {
                node_name: name.map(str::to_owned),
                tags: tags.iter().map(|t| (*t).to_owned()).collect(),
                ttl,
                created_by: None,
            })
            .await
            .unwrap()
            .plaintext
            .to_string()
    }

    /// A channel presenting no client certificate.
    async fn anonymous(&self) -> Channel {
        TlsDial::new(&self.url, anonymous_client(self.ca.certificate_pem()))
            .unwrap()
            .dial()
            .await
            .unwrap()
    }

    /// Calls `Enroll` without a client certificate.
    async fn enroll_raw(
        &self,
        token: &str,
        name: &str,
        csr_pem: &str,
        version: &str,
    ) -> Result<proto::EnrollResponse, Status> {
        AgentServiceClient::new(self.anonymous().await)
            .enroll(proto::EnrollRequest {
                token: token.to_owned(),
                name: name.to_owned(),
                tags: Vec::new(),
                csr_pem: csr_pem.to_owned(),
                agent_version: version.to_owned(),
            })
            .await
            .map(tonic::Response::into_inner)
    }

    async fn enroll(&self, token: &str, name: &str) -> Result<Enrolled, Status> {
        let csr =
            node_csr(&NodeName::new(if name.is_empty() { "node" } else { name }).unwrap()).unwrap();
        let response = self.enroll_raw(token, name, &csr.csr_pem, "1.0.0").await?;
        Ok(self.save(&response.node_id, &response.certificate_pem, &csr))
    }

    /// Writes a node's certificate, key and the CA to files.
    fn save(&self, node_id: &str, certificate_pem: &str, csr: &NodeCsr) -> Enrolled {
        let stem = format!(
            "{node_id}-{}",
            fingerprint(&parse_certificates(certificate_pem).unwrap()[0])
        );
        let files = TlsFiles {
            ca_file: write(
                self.dir.path().join(format!("{stem}-ca.pem")),
                self.ca.certificate_pem(),
            ),
            cert_file: write(self.dir.path().join(format!("{stem}.pem")), certificate_pem),
            key_file: write(self.dir.path().join(format!("{stem}.key")), &csr.key_pem),
        };
        Enrolled {
            id: node_id.parse().unwrap(),
            fingerprint: fingerprint(&parse_certificates(certificate_pem).unwrap()[0]),
            files,
        }
    }

    fn dial(&self, files: &TlsFiles) -> TlsDial {
        TlsDial::new(&self.url, files.client_config().unwrap()).unwrap()
    }

    /// The audit entries of `action`, oldest first.
    async fn audit(&self, action: &str) -> Vec<AuditEntry> {
        let mut entries: Vec<_> = SqliteAuditRepository::new(self.db.pool.clone())
            .list(500, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|entry| entry.action == action)
            .collect();
        entries.reverse();
        entries
    }
}

/// Opens `Connect` over `dial`, says `Hello` and returns the stream once
/// welcomed, or why the dial or the call failed.
async fn connect(dial: &dyn Dial) -> Result<Streaming<proto::ControlMessage>, String> {
    let channel = dial.dial().await.map_err(|err| err.to_string())?;
    let (outbound, queue) = mpsc::unbounded_channel();
    outbound
        .send(
            AgentMessage::Hello(Hello {
                agent_version: "1.0.0".to_owned(),
                desired_revisions: Vec::new(),
                outbox_head: OutboxSeq::ZERO,
            })
            .into_proto(),
        )
        .unwrap();
    let stream = futures_util::stream::unfold((queue, outbound), |(mut queue, outbound)| async {
        queue
            .recv()
            .await
            .map(|message| (message, (queue, outbound)))
    });
    let mut inbound = AgentServiceClient::new(channel)
        .connect(stream)
        .await
        .map_err(|status| format!("{:?}", status.code()))?
        .into_inner();
    let first = tokio::time::timeout(WAIT, inbound.message())
        .await
        .expect("timed out waiting for the control plane")
        .map_err(|status| format!("{:?}", status.code()))?
        .ok_or_else(|| "closed".to_owned())?;
    match ControlMessage::try_from(first).unwrap() {
        ControlMessage::Welcome(_) => Ok(inbound),
        other => Err(format!("expected Welcome, got {other:?}")),
    }
}

fn details(entry: &AuditEntry) -> serde_json::Value {
    serde_json::from_str(&entry.details).unwrap()
}

#[tokio::test]
async fn an_enrolled_node_connects_at_once() {
    let cp = EnrollCp::start().await;
    let token = cp.token(Some("edge-1"), &["prod"], None).await;

    // The agent leaves the name and tags to the token.
    let csr = node_csr(&NodeName::new("edge-1").unwrap()).unwrap();
    let response = cp
        .enroll_raw(&token, "", &csr.csr_pem, "1.0.0")
        .await
        .unwrap();
    assert_eq!(response.node_name, "edge-1");
    assert_eq!(response.ca_certificate_pem, cp.ca.certificate_pem());
    let lifetime = response.not_after - cp.clock.now().as_millis();
    assert!(
        (29 * 86_400_000..=30 * 86_400_000).contains(&lifetime),
        "a 30-day certificate: {lifetime}"
    );
    let node = cp.save(&response.node_id, &response.certificate_pem, &csr);

    let record = cp.db.nodes.get(node.id).await.unwrap().unwrap();
    assert_eq!(record.status, NodeStatus::Pending);
    assert_eq!(
        record
            .node
            .tags
            .iter()
            .map(zefir_domain::NodeTag::as_str)
            .collect::<Vec<_>>(),
        ["prod"]
    );
    assert_eq!(
        record.certificate.as_ref().map(|c| c.fingerprint.as_str()),
        Some(node.fingerprint.as_str())
    );
    let tokens = cp.app.enroll_tokens().await.unwrap();
    assert_eq!(tokens[0].node_id, Some(node.id));
    assert!(tokens[0].used_at.is_some());

    // The node joined the fleet without a restart: its agent connects and
    // answers commands.
    assert!(cp.app.fleet().get(node.id).is_some());
    let remote = RemoteNode::start_with_dial(node.id, Arc::new(cp.dial(&node.files))).await;
    eventually("the enrolled node to connect", || async {
        cp.fleet.is_connected(node.id)
    })
    .await;
    let entry = cp.app.fleet().get(node.id).unwrap();
    let err = entry
        .agent
        .start(cp.db.service("api").await)
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::NotDeployed(_)), "{err:?}");
    remote.stop();

    // Audited, without the token.
    let enrolled = cp.audit("node.enroll").await;
    assert_eq!(enrolled.len(), 1);
    let entry = &enrolled[0];
    assert_eq!(entry.ip.as_deref(), Some(SERVER));
    assert_eq!(entry.actor.name.as_deref(), Some("edge-1"));
    assert_eq!(details(entry)["fingerprint"], node.fingerprint.as_str());
    assert_eq!(details(entry)["tags"], serde_json::json!(["prod"]));
    assert!(!entry.details.contains(&token));
}

#[tokio::test]
async fn wrong_expired_and_reused_tokens_get_one_generic_error() {
    let cp = EnrollCp::start().await;
    let wrong = format!("zfe_{}", "A".repeat(43));
    let expiring = cp
        .token(Some("edge-1"), &[], Some(Duration::from_secs(60)))
        .await;
    let reused = cp.token(Some("edge-2"), &[], None).await;
    cp.enroll(&reused, "").await.unwrap();
    cp.clock.advance(Duration::from_secs(61));

    let mut messages = Vec::new();
    for token in [&wrong, &expiring, &reused] {
        let status = cp.enroll(token, "").await.err().unwrap();
        assert_eq!(status.code(), Code::PermissionDenied, "{status:?}");
        messages.push(status.message().to_owned());
    }
    assert_eq!(messages, ["invalid enrollment token"; 3]);

    // The audit log keeps the exact reasons.
    let reasons: Vec<_> = cp
        .audit("node.enroll_refused")
        .await
        .iter()
        .map(|entry| details(entry)["reason"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(reasons, ["unknown_token", "expired_token", "used_token"]);
}

#[tokio::test]
async fn failed_redemptions_are_rate_limited() {
    let cp = EnrollCp::start().await;
    let valid = cp.token(Some("edge-1"), &[], None).await;
    for i in 0..5 {
        let wrong = format!("zfe_wrong-{i}");
        let status = cp.enroll(&wrong, "").await.err().unwrap();
        assert_eq!(status.code(), Code::PermissionDenied, "attempt {i}");
    }
    // Even a valid token waits now.
    let status = cp.enroll(&valid, "").await.err().unwrap();
    assert_eq!(status.code(), Code::ResourceExhausted, "{status:?}");
    // Throttled attempts are not audited: the log cannot be flooded.
    assert_eq!(cp.audit("node.enroll_refused").await.len(), 5);

    cp.clock.advance(Duration::from_secs(2));
    cp.enroll(&valid, "").await.unwrap();
}

#[tokio::test]
async fn bad_requests_do_not_consume_the_token() {
    let cp = EnrollCp::start().await;
    let token = cp.token(Some("edge-1"), &[], None).await;
    let csr = node_csr(&NodeName::new("edge-1").unwrap()).unwrap();

    let status = cp
        .enroll_raw(&token, "web-1", &csr.csr_pem, "1.0.0")
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument, "another name");
    assert!(status.message().contains("edge-1"), "{status:?}");
    let status = cp
        .enroll_raw(&token, "", "not a csr", "1.0.0")
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument, "a malformed CSR");
    let status = cp
        .enroll_raw(&token, "", &csr.csr_pem, "2.0.0")
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::FailedPrecondition, "another major");
    let status = cp
        .enroll_raw(&token, "Not A Name", &csr.csr_pem, "1.0.0")
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument, "an invalid name");

    cp.enroll_raw(&token, "edge-1", &csr.csr_pem, "1.0.0")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_taken_name_is_refused_and_keeps_the_token() {
    let cp = EnrollCp::start().await;
    cp.db.node("edge-1").await;
    let token = cp.token(None, &[], None).await;

    let status = cp.enroll(&token, "edge-1").await.err().unwrap();
    assert_eq!(status.code(), Code::AlreadyExists, "{status:?}");
    assert_eq!(
        details(&cp.audit("node.enroll_refused").await[0])["reason"],
        "name_taken"
    );
    assert!(cp.app.enroll_tokens().await.unwrap()[0].used_at.is_none());
    cp.enroll(&token, "edge-2").await.unwrap();
}

#[tokio::test]
async fn revocation_disconnects_and_refuses_reconnects() {
    let cp = EnrollCp::start().await;
    let token = cp.token(Some("edge-1"), &[], None).await;
    let node = cp.enroll(&token, "").await.unwrap();
    let remote = RemoteNode::start_with_dial(node.id, Arc::new(cp.dial(&node.files))).await;
    eventually("the node to connect", || async {
        cp.fleet.is_connected(node.id)
    })
    .await;

    let record = cp.app.revoke_node("edge-1").await.unwrap();
    assert_eq!(record.status, NodeStatus::Revoked);
    assert!(!cp.fleet.is_connected(node.id), "closed at once");
    assert!(cp.app.fleet().get(node.id).is_none(), "left the fleet");
    remote.stop();

    let err = connect(&cp.dial(&node.files)).await.unwrap_err();
    assert_eq!(err, "PermissionDenied");
    let renewal = AgentServiceClient::new(cp.dial(&node.files).dial().await.unwrap())
        .renew_certificate(proto::RenewRequest {
            csr_pem: node_csr(&NodeName::new("edge-1").unwrap()).unwrap().csr_pem,
        })
        .await
        .unwrap_err();
    assert_eq!(renewal.code(), Code::PermissionDenied);
    assert_eq!(
        cp.db.nodes.get(node.id).await.unwrap().unwrap().status,
        NodeStatus::Revoked
    );

    // Revoking twice is harmless; the local node and unknown nodes cannot be.
    cp.app.revoke_node("edge-1").await.unwrap();
    assert!(cp.app.revoke_node("edge-9").await.is_err());
}

#[tokio::test]
async fn a_revocation_by_another_process_ends_the_session_at_the_next_heartbeat() {
    let cp = EnrollCp::start().await;
    let token = cp.token(Some("edge-1"), &[], None).await;
    let node = cp.enroll(&token, "").await.unwrap();
    let remote = RemoteNode::start_with_dial(node.id, Arc::new(cp.dial(&node.files))).await;
    eventually("the node to connect", || async {
        cp.fleet.is_connected(node.id)
    })
    .await;

    // As `zefir-control node revoke` does: only the database changes.
    assert!(cp.db.nodes.revoke(node.id).await.unwrap());
    eventually("the session to close", || async {
        !cp.fleet.is_connected(node.id)
    })
    .await;
    remote.stop();
}

#[tokio::test]
async fn a_renewed_certificate_keeps_the_previous_one_valid() {
    let cp = EnrollCp::start().await;
    let token = cp.token(Some("edge-1"), &[], None).await;
    let old = cp.enroll(&token, "").await.unwrap();

    // Renewal needs the node's certificate.
    let csr = node_csr(&NodeName::new("edge-1").unwrap()).unwrap();
    let request = proto::RenewRequest {
        csr_pem: csr.csr_pem.clone(),
    };
    let status = AgentServiceClient::new(cp.anonymous().await)
        .renew_certificate(request.clone())
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::Unauthenticated);

    let response = AgentServiceClient::new(cp.dial(&old.files).dial().await.unwrap())
        .renew_certificate(request)
        .await
        .unwrap()
        .into_inner();
    let new = cp.save(&old.id.to_string(), &response.certificate_pem, &csr);
    assert_ne!(new.fingerprint, old.fingerprint);
    let record = cp.db.nodes.get(old.id).await.unwrap().unwrap();
    assert_eq!(
        record.certificate.map(|c| c.fingerprint),
        Some(new.fingerprint.clone())
    );
    assert_eq!(
        record.previous_certificate.map(|c| c.fingerprint),
        Some(old.fingerprint.clone())
    );

    // Both connect: the previous one until it expires.
    connect(&cp.dial(&new.files)).await.unwrap();
    connect(&cp.dial(&old.files)).await.unwrap();
    let renewed = cp.audit("node.renew_certificate").await;
    assert_eq!(
        details(&renewed[0])["previous_fingerprint"],
        old.fingerprint
    );
}

/// The certificate chain a TLS client receives from `port`.
async fn server_chain(ca_pem: &str, port: u16) -> Vec<String> {
    let tcp = tokio::net::TcpStream::connect((SERVER, port))
        .await
        .unwrap();
    let tls = TlsConnector::from(anonymous_client(ca_pem))
        .connect(ServerName::try_from(SERVER).unwrap(), tcp)
        .await
        .unwrap();
    tls.get_ref()
        .1
        .peer_certificates()
        .unwrap()
        .iter()
        .map(fingerprint)
        .collect()
}

#[tokio::test]
async fn the_server_certificate_is_self_issued_and_renewed_in_memory() {
    let dir = TempDir::new().unwrap();
    let db = CpDb::open(&dir).await;
    // Twenty-one days ago, so both certificates are valid in real time.
    let start = SystemClock
        .now()
        .saturating_sub(Duration::from_hours(21 * 24));
    let clock = Arc::new(ManualClock::new(start));
    let ca = Arc::new(CertificateAuthority::generate(start).unwrap());
    let certificate = Arc::new(
        SelfIssuedCertificate::issue(ca.clone(), vec![SERVER.to_owned()], clock.clone()).unwrap(),
    );
    let (fleet, _hub, _clock) = Cp::fleet_server(
        &db,
        fleet_config(),
        None,
        Arc::new(CertificateAuthenticator::new(
            db.nodes.clone(),
            clock.clone(),
        )),
    );
    let listener = tokio::net::TcpListener::bind((SERVER, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let shutdown = CancellationToken::new();
    let tls = GrpcTls::new(
        certificate.clone(),
        parse_certificates(ca.certificate_pem()).unwrap(),
    )
    .unwrap();
    let server = tokio::spawn({
        let fleet = Arc::clone(&fleet);
        let shutdown = shutdown.clone();
        async move { serve_grpc(listener, fleet, tls, shutdown).await.unwrap() }
    });

    // The chain carries the CA, so an agent can pin its fingerprint.
    let first = certificate.fingerprint();
    assert_eq!(
        server_chain(ca.certificate_pem(), port).await,
        [first.clone(), ca.fingerprint().to_owned()]
    );
    let validity = certificate.validity();
    assert_eq!(
        validity.not_after.as_millis() - validity.not_before.as_millis(),
        i64::try_from((Duration::from_hours(30 * 24) + Duration::from_mins(5)).as_millis())
            .unwrap(),
        "30 days, backdated 5 minutes"
    );

    // Not before two thirds of its lifetime.
    clock.advance(Duration::from_hours(19 * 24));
    assert!(!certificate.renew_if_due().unwrap());
    assert_eq!(certificate.fingerprint(), first);

    clock.advance(Duration::from_hours(2 * 24));
    assert!(certificate.renew_if_due().unwrap());
    let second = certificate.fingerprint();
    assert_ne!(second, first);
    assert!(certificate.validity().not_before > validity.not_before);
    assert!(!certificate.renew_if_due().unwrap(), "renewed once");
    // New handshakes get the new certificate, without a restart.
    assert_eq!(
        server_chain(ca.certificate_pem(), port).await,
        [second, ca.fingerprint().to_owned()]
    );

    // A server without enrollment does not offer it.
    let status = AgentServiceClient::new(
        TlsDial::new(
            &format!("https://{SERVER}:{port}"),
            anonymous_client(ca.certificate_pem()),
        )
        .unwrap()
        .dial()
        .await
        .unwrap(),
    )
    .enroll(proto::EnrollRequest::default())
    .await
    .unwrap_err();
    assert_eq!(status.code(), Code::Unimplemented);

    shutdown.cancel();
    server.abort();
}
