//! The `[grpc]` listener over real TCP and mutual TLS on `127.0.0.1`: the
//! fleet server behind `serve_grpc` with the certificate authenticator, and
//! agents dialing with `TlsDial`. The PKI (a fleet CA, the Control Plane's
//! certificate, node certificates and a foreign CA) is generated in-test with
//! rcgen; no private key is committed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tonic::{Code, Status, Streaming};
use zefir_adapters::tls::rustls::{self, RootCertStore};
use zefir_adapters::tls::{TlsFiles, certificate_identity, read_certificates};
use zefir_agent::AgentError;
use zefir_agent::remote::{Dial, SessionError, TlsDial};
use zefir_agent::wire::proto::agent_service_client::AgentServiceClient;
use zefir_agent::wire::{AgentMessage, ControlMessage, Hello, IntoProto as _, proto};
use zefir_control::agent::NodeAgent as _;
use zefir_control::fleet::FleetServer;
use zefir_control::grpc::{CertificateAuthenticator, GrpcTls, serve_grpc};
use zefir_domain::ports::{ManualClock, NodeRepository as _};
use zefir_domain::{Node, NodeCertificate, NodeId, NodeName, NodeStatus, OutboxSeq, Timestamp};

use support::{Cp, CpDb, RemoteNode, WAIT, eventually, fleet_config};

/// The authenticator's time: certificates registered here expire long after.
const NOW: i64 = 1_000_000;

/// A certificate authority.
struct Ca {
    issuer: Issuer<'static, KeyPair>,
    pem: String,
}

impl Ca {
    fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let pem = params.self_signed(&key).unwrap().pem();
        Self {
            issuer: Issuer::new(params, key),
            pem,
        }
    }

    /// Issues a certificate for `names` and writes `<stem>.pem`, `<stem>.key`
    /// (mode 0600) and this CA as `<stem>-ca.pem` into `dir`.
    fn issue(&self, dir: &Path, stem: &str, names: &[&str]) -> TlsFiles {
        let key = KeyPair::generate().unwrap();
        let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
        let cert = CertificateParams::new(names)
            .unwrap()
            .signed_by(&key, &self.issuer)
            .unwrap();
        TlsFiles {
            ca_file: write(dir, &format!("{stem}-ca.pem"), &self.pem),
            cert_file: write(dir, &format!("{stem}.pem"), &cert.pem()),
            key_file: write(dir, &format!("{stem}.key"), &key.serialize_pem()),
        }
    }
}

fn write(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

/// The fingerprint of a certificate file, valid until far after [`NOW`].
fn registered(files: &TlsFiles) -> NodeCertificate {
    let (fingerprint, _) = certificate_identity(&files.cert_file).unwrap();
    NodeCertificate {
        fingerprint,
        not_after: Timestamp::from_millis(NOW * 10),
    }
}

/// A Control Plane serving the fleet on a loopback mTLS listener.
struct TlsCp {
    db: CpDb,
    fleet: Arc<FleetServer>,
    url: String,
    ca: Ca,
    dir: TempDir,
    shutdown: CancellationToken,
    server: JoinHandle<()>,
}

impl TlsCp {
    async fn start() -> Self {
        let dir = TempDir::new().unwrap();
        let db = CpDb::open(&dir).await;
        let ca = Ca::new();
        let server_files = ca.issue(dir.path(), "server", &["127.0.0.1"]);
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
        let (fleet, _hub, _clock) = Cp::fleet_server(
            &db,
            fleet_config(),
            None,
            Arc::new(CertificateAuthenticator::new(db.nodes.clone(), clock)),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "https://127.0.0.1:{}",
            listener.local_addr().unwrap().port()
        );
        let shutdown = CancellationToken::new();
        let server = tokio::spawn({
            let fleet = Arc::clone(&fleet);
            let tls = GrpcTls::from_files(&server_files).unwrap();
            let shutdown = shutdown.clone();
            async move { serve_grpc(listener, fleet, tls, shutdown).await.unwrap() }
        });
        Self {
            db,
            fleet,
            url,
            ca,
            dir,
            shutdown,
            server,
        }
    }

    /// Node certificate files issued by the fleet CA.
    fn node_files(&self, stem: &str) -> TlsFiles {
        self.ca.issue(self.dir.path(), stem, &[stem])
    }

    /// Registers a remote node authenticated by `certificate`.
    async fn register(&self, name: &str, certificate: &NodeCertificate) -> Node {
        let node = Node {
            id: NodeId::generate(),
            name: NodeName::new(name).unwrap(),
            tags: std::collections::BTreeSet::new(),
            created_at: Timestamp::EPOCH,
        };
        self.db
            .nodes
            .insert_with_certificate(&node, certificate)
            .await
            .unwrap();
        node
    }

    async fn sql(&self, statement: &'static str, id: NodeId) {
        sqlx::query(statement)
            .bind(id.to_string())
            .execute(&self.db.pool)
            .await
            .unwrap();
    }

    /// A dial of an agent presenting `files`.
    fn dial(&self, files: &TlsFiles) -> TlsDial {
        TlsDial::new(&self.url, files.client_config().unwrap()).unwrap()
    }
}

impl Drop for TlsCp {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.server.abort();
    }
}

/// Opens `Connect` over `dial`, says `Hello` and returns the stream, or why
/// the dial or the call failed.
async fn connect(dial: &dyn Dial) -> Result<Streaming<proto::ControlMessage>, String> {
    let channel = dial.dial().await.map_err(|err| err.to_string())?;
    let (outbound, queue) = mpsc::unbounded_channel();
    outbound
        .send(
            AgentMessage::Hello(Hello {
                agent_version: "1.0.0".to_owned(),
                desired_revisions: Vec::new(),
                outbox_head: OutboxSeq::ZERO,
                capabilities: Vec::new(),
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
        .map_err(|status| status_text(&status))?
        .into_inner();
    // A refusal can also arrive as the first message's status.
    let first = tokio::time::timeout(WAIT, inbound.message())
        .await
        .expect("timed out waiting for the control plane")
        .map_err(|status| status_text(&status))?
        .ok_or_else(|| "closed".to_owned())?;
    match ControlMessage::try_from(first).unwrap() {
        ControlMessage::Welcome(_) => Ok(inbound),
        other => Err(format!("expected Welcome, got {other:?}")),
    }
}

fn status_text(status: &Status) -> String {
    format!("{:?}: {}", status.code(), status.message())
}

fn code(err: &str) -> &str {
    err.split(':').next().unwrap_or_default()
}

#[tokio::test]
async fn a_registered_node_is_served_end_to_end() {
    let cp = TlsCp::start().await;
    let files = cp.node_files("edge-1");
    let node = cp.register("edge-1", &registered(&files)).await;

    let remote = RemoteNode::start_with_dial(node.id, Arc::new(cp.dial(&files))).await;
    eventually("the node to connect over mTLS", || async {
        cp.fleet.is_connected(node.id)
    })
    .await;
    let record = cp.db.nodes.get(node.id).await.unwrap().unwrap();
    assert_eq!(record.status, NodeStatus::Online);
    assert_eq!(record.agent_version.as_deref(), Some("1.2.3"));

    // A command crosses the stream and the node answers it.
    let err = cp
        .fleet
        .agent(node.id, node.name.clone())
        .start(cp.db.service("api").await)
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::NotDeployed(_)), "{err:?}");
    remote.stop();
}

#[tokio::test]
async fn a_connection_without_a_client_certificate_is_refused() {
    let cp = TlsCp::start().await;
    let files = cp.node_files("edge-1");
    cp.register("edge-1", &registered(&files)).await;

    let mut roots = RootCertStore::empty();
    for ca in read_certificates(&files.ca_file).unwrap() {
        roots.add(ca).unwrap();
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let dial = TlsDial::new(&cp.url, Arc::new(config)).unwrap();

    let err = connect(&dial).await.unwrap_err();
    assert_eq!(code(&err), format!("{:?}", Code::Unauthenticated), "{err}");
    assert!(err.contains("client certificate is required"), "{err}");
}

#[tokio::test]
async fn an_unknown_fingerprint_is_refused() {
    let cp = TlsCp::start().await;
    // Issued by the fleet CA, so the handshake succeeds, but never registered.
    let files = cp.node_files("edge-1");
    let err = connect(&cp.dial(&files)).await.unwrap_err();
    assert_eq!(code(&err), format!("{:?}", Code::PermissionDenied), "{err}");
    assert!(err.contains("unknown certificate"), "{err}");
}

#[tokio::test]
async fn a_revoked_node_is_refused() {
    let cp = TlsCp::start().await;
    let files = cp.node_files("edge-1");
    let node = cp.register("edge-1", &registered(&files)).await;
    connect(&cp.dial(&files)).await.unwrap();

    cp.sql("UPDATE nodes SET status = 'revoked' WHERE id = ?", node.id)
        .await;
    let err = connect(&cp.dial(&files)).await.unwrap_err();
    assert_eq!(code(&err), format!("{:?}", Code::PermissionDenied), "{err}");
}

#[tokio::test]
async fn the_previous_certificate_is_accepted_until_it_expires() {
    let cp = TlsCp::start().await;
    let current = cp.node_files("edge-1");
    let previous = cp.node_files("edge-1-old");
    let node = cp.register("edge-1", &registered(&current)).await;
    let old = registered(&previous);
    sqlx::query("UPDATE nodes SET prev_cert_fingerprint = ?, prev_cert_not_after = ? WHERE id = ?")
        .bind(&old.fingerprint)
        .bind(NOW + 1)
        .bind(node.id.to_string())
        .execute(&cp.db.pool)
        .await
        .unwrap();
    connect(&cp.dial(&previous)).await.unwrap();
    connect(&cp.dial(&current)).await.unwrap();

    cp.sql(
        "UPDATE nodes SET prev_cert_not_after = 1000 WHERE id = ?",
        node.id,
    )
    .await;
    let err = connect(&cp.dial(&previous)).await.unwrap_err();
    assert_eq!(code(&err), format!("{:?}", Code::PermissionDenied), "{err}");
    connect(&cp.dial(&current)).await.unwrap();
}

#[tokio::test]
async fn a_certificate_from_another_ca_fails_the_handshake() {
    let cp = TlsCp::start().await;
    let foreign = Ca::new();
    let files = foreign.issue(cp.dir.path(), "intruder", &["intruder"]);
    // Even registered, its fingerprint is never looked up: the TLS layer
    // refuses a chain that does not lead to the fleet CA.
    let node = cp.register("intruder", &registered(&files)).await;
    let files = TlsFiles {
        ca_file: cp.node_files("edge-1").ca_file,
        ..files
    };
    let err = connect(&cp.dial(&files)).await.unwrap_err();
    assert!(
        !err.starts_with("PermissionDenied") && !err.starts_with("Unauthenticated"),
        "refused by TLS, not by the service: {err}"
    );
    assert!(!cp.fleet.is_connected(node.id));
}

#[tokio::test]
async fn the_agent_refuses_a_control_plane_of_another_ca() {
    let cp = TlsCp::start().await;
    let files = cp.node_files("edge-1");
    cp.register("edge-1", &registered(&files)).await;
    // The agent pins a CA the Control Plane's certificate does not chain to.
    let pinned = Ca::new().issue(cp.dir.path(), "other", &["other"]).ca_file;
    let files = TlsFiles {
        ca_file: pinned,
        ..files
    };
    let err = cp.dial(&files).dial().await.unwrap_err();
    assert!(matches!(err, SessionError::Dial(_)), "{err}");
    assert!(err.to_string().contains("certificate"), "{err}");
}

#[tokio::test]
async fn shutting_down_closes_the_sessions() {
    let cp = TlsCp::start().await;
    let files = cp.node_files("edge-1");
    let node = cp.register("edge-1", &registered(&files)).await;
    let mut inbound = connect(&cp.dial(&files)).await.unwrap();
    assert!(cp.fleet.is_connected(node.id));

    cp.shutdown.cancel();
    let end = tokio::time::timeout(WAIT, async {
        loop {
            match inbound.message().await {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return,
            }
        }
    })
    .await;
    assert!(end.is_ok(), "the stream ends with the listener");
    eventually("the listener to stop", || async { cp.server.is_finished() }).await;
}
