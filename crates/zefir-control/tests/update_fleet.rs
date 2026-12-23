//! Agent updates over the fleet: the Control Plane sends `UpdateAgent` with
//! its own version to the agents that advertise `self-update`, one node at a
//! time by name, skips offline and unsupported nodes, and stops at the first
//! node that does not come back updated. Agents are scripted `Connect`
//! streams over the in-memory network of the fleet harness.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use tokio::task::JoinHandle;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteNodeRepository, SqliteProjectRepository,
    SqliteRegistryCredentialRepository, SqliteReleaseRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteUpdateRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_adapters::update::encode_run;
use zefir_agent::wire::{AgentMessage, CommandKind, ControlMessage, Reply, ReplyResult, RequestId};
use zefir_control::app::{
    AgentUpdateState, ApplyOutcome, ControlOptions, ControlPlane, Repositories, UpdateFiles,
    UpdatePorts,
};
use zefir_control::fleet::FleetConfig;
use zefir_domain::NodeId;
use zefir_domain::Timestamp;
use zefir_domain::update::{SELF_UPDATE_CAPABILITY, UpdatePhase, UpdateRun, Version};

use support::{Cp, CpDb, Network, ScriptedAgent, eventually, fleet_config};

const TARGET: &str = "1.1.0";

/// What the scripted agents saw: `(node, version asked)` in order.
type Asked = Arc<Mutex<Vec<(String, String)>>>;

struct Harness {
    app: Arc<ControlPlane>,
    network: Arc<Network>,
    asked: Asked,
    agents: Vec<JoinHandle<()>>,
    _cp: Cp,
    dir: TempDir,
}

fn repositories(db: &CpDb) -> Repositories {
    let pool = &db.pool;
    Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        registries: Arc::new(SqliteRegistryCredentialRepository::new(pool.clone())),
        releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
        deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: Arc::new(SqliteNodeRepository::new(pool.clone())),
    }
}

/// How a scripted agent behaves when asked to update.
#[derive(Clone, Copy)]
enum Behaviour {
    /// Replies `ok`, then reconnects reporting the version it was asked for.
    Updates,
    /// Replies `ok` and never comes back with the new version.
    Hangs,
}

impl Harness {
    /// A Control Plane at [`TARGET`] with the nodes `names` registered.
    async fn new(names: &[&str], agent_timeout: Duration) -> (Self, BTreeMap<String, NodeId>) {
        let dir = TempDir::new().unwrap();
        let network = Arc::new(Network::default());
        let db = CpDb::open(&dir).await;
        let mut nodes = BTreeMap::new();
        for name in names {
            nodes.insert((*name).to_owned(), db.node(name).await.id);
        }
        let cp = Cp::start(
            &db,
            &network,
            FleetConfig {
                version: TARGET.to_owned(),
                ..fleet_config()
            },
            None,
        );
        let app = Arc::new(
            ControlPlane::new(
                repositories(&db),
                Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
                Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
                cp.clock.clone(),
                ControlOptions::default(),
            )
            .with_updates(UpdatePorts {
                repository: Arc::new(SqliteUpdateRepository::new(db.pool.clone())),
                feed: None,
                files: UpdateFiles {
                    request: dir.path().join("request"),
                    status: dir.path().join("status.json"),
                    trigger: dir.path().join("zefir-updater.path"),
                },
                current: Version::parse(TARGET).unwrap(),
                check_interval: Duration::from_hours(6),
                agent_timeout,
                agent_poll: Duration::from_millis(10),
            }),
        );
        app.attach_remote_nodes(&cp.fleet).await.unwrap();
        let harness = Self {
            app,
            network,
            asked: Arc::default(),
            agents: Vec::new(),
            _cp: cp,
            dir,
        };
        (harness, nodes)
    }

    /// Connects `node` as an agent of `version`, with or without the
    /// `self-update` capability, behaving as `behaviour` when asked to
    /// update.
    async fn agent(
        &mut self,
        name: &str,
        node: NodeId,
        version: &str,
        capable: bool,
        behaviour: Behaviour,
    ) {
        let capabilities: &[&str] = if capable {
            &[SELF_UPDATE_CAPABILITY]
        } else {
            &[]
        };
        let mut agent = ScriptedAgent::connect_with(&self.network, node, version, capabilities)
            .await
            .unwrap();
        let ControlMessage::Welcome(welcome) = agent.recv().await else {
            panic!("`Welcome` first");
        };
        assert_eq!(
            welcome.control_version,
            Some(Version::parse(TARGET).unwrap()),
            "the Control Plane says its version"
        );
        let name = name.to_owned();
        let asked = Arc::clone(&self.asked);
        let network = Arc::clone(&self.network);
        self.agents.push(tokio::spawn(async move {
            let command = loop {
                if let ControlMessage::Command(command) = agent.recv().await {
                    break command;
                }
            };
            let CommandKind::UpdateAgent(to) = &command.kind else {
                panic!("unexpected command {:?}", command.kind.name());
            };
            asked.lock().unwrap().push((name.clone(), to.to_string()));
            agent.send(AgentMessage::Reply(Reply {
                request_id: RequestId::from(command.id),
                result: ReplyResult::Ok,
            }));
            if let Behaviour::Hangs = behaviour {
                // Stays connected on the old version.
                std::future::pending::<()>().await;
            }
            // The updater restarts the agent: a new session, new version.
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(agent);
            let mut updated = ScriptedAgent::connect_with(
                &network,
                node,
                &to.to_string(),
                &[SELF_UPDATE_CAPABILITY],
            )
            .await
            .unwrap();
            let _welcome = updated.recv().await;
            std::future::pending::<()>().await;
        }));
    }

    async fn states(&self) -> BTreeMap<String, (AgentUpdateState, Option<String>)> {
        self.app
            .update_status()
            .await
            .unwrap()
            .agents
            .into_iter()
            .map(|a| (a.node, (a.state, a.version)))
            .collect()
    }

    async fn rollout_done(&self) {
        eventually("the rollout to finish", || async {
            !self.app.update_status().await.unwrap().agents_updating
        })
        .await;
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for agent in &self.agents {
            agent.abort();
        }
    }
}

fn state(state: AgentUpdateState, version: Option<&str>) -> (AgentUpdateState, Option<String>) {
    (state, version.map(str::to_owned))
}

#[tokio::test]
async fn agents_are_updated_one_at_a_time_and_others_are_reported() {
    let names = ["edge-1", "edge-2", "edge-3", "edge-4", "edge-5"];
    let (mut h, nodes) = Harness::new(&names, Duration::from_secs(5)).await;
    h.agent("edge-1", nodes["edge-1"], "1.0.0", true, Behaviour::Updates)
        .await;
    h.agent(
        "edge-2",
        nodes["edge-2"],
        "1.0.0",
        false,
        Behaviour::Updates,
    )
    .await;
    // edge-3 is offline.
    h.agent("edge-4", nodes["edge-4"], TARGET, true, Behaviour::Updates)
        .await;
    h.agent("edge-5", nodes["edge-5"], "1.0.3", true, Behaviour::Updates)
        .await;
    eventually("every agent to connect", || async {
        h.states().await["edge-5"].0 == AgentUpdateState::Behind
    })
    .await;
    assert_eq!(
        h.states().await,
        BTreeMap::from([
            (
                "edge-1".to_owned(),
                state(AgentUpdateState::Behind, Some("1.0.0"))
            ),
            (
                "edge-2".to_owned(),
                state(AgentUpdateState::Unsupported, Some("1.0.0"))
            ),
            ("edge-3".to_owned(), state(AgentUpdateState::Offline, None)),
            (
                "edge-4".to_owned(),
                state(AgentUpdateState::UpToDate, Some(TARGET))
            ),
            (
                "edge-5".to_owned(),
                state(AgentUpdateState::Behind, Some("1.0.3"))
            ),
        ])
    );

    // The Control Plane is up to date: applying updates the agents.
    assert_eq!(h.app.apply_update().await.unwrap(), ApplyOutcome::Agents);
    h.rollout_done().await;

    assert_eq!(
        *h.asked.lock().unwrap(),
        [
            ("edge-1".to_owned(), TARGET.to_owned()),
            ("edge-5".to_owned(), TARGET.to_owned()),
        ],
        "only capable agents that lag, in name order, with the Control Plane's version"
    );
    let states = h.states().await;
    assert_eq!(
        states["edge-1"],
        state(AgentUpdateState::Updated, Some(TARGET))
    );
    assert_eq!(states["edge-2"].0, AgentUpdateState::Unsupported);
    assert_eq!(states["edge-3"].0, AgentUpdateState::Offline);
    assert_eq!(states["edge-4"].0, AgentUpdateState::UpToDate);
    assert_eq!(
        states["edge-5"],
        state(AgentUpdateState::Updated, Some(TARGET))
    );
    let audit = h.app.audit_log(10, None).await.unwrap();
    assert!(audit.iter().any(|e| e.action == "update.agents"));

    // Nothing lags any more.
    assert!(h.app.apply_update().await.is_err());
}

#[tokio::test]
async fn the_rollout_stops_at_a_node_that_does_not_come_back() {
    let names = ["edge-1", "edge-2"];
    let (mut h, nodes) = Harness::new(&names, Duration::from_millis(300)).await;
    h.agent("edge-1", nodes["edge-1"], "1.0.0", true, Behaviour::Hangs)
        .await;
    h.agent("edge-2", nodes["edge-2"], "1.0.0", true, Behaviour::Updates)
        .await;
    eventually("every agent to connect", || async {
        h.states().await["edge-2"].0 == AgentUpdateState::Behind
    })
    .await;

    assert_eq!(h.app.apply_update().await.unwrap(), ApplyOutcome::Agents);
    h.rollout_done().await;

    let status = h.app.update_status().await.unwrap();
    let edge1 = status.agents.iter().find(|a| a.node == "edge-1").unwrap();
    assert_eq!(edge1.state, AgentUpdateState::Failed);
    assert!(
        edge1
            .error
            .as_deref()
            .unwrap()
            .contains("did not come back")
    );
    let edge2 = status.agents.iter().find(|a| a.node == "edge-2").unwrap();
    assert_eq!(edge2.state, AgentUpdateState::Behind, "never asked");
    assert_eq!(h.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn after_its_own_update_the_control_plane_updates_agents_that_reconnect() {
    let (mut h, nodes) = Harness::new(&["edge-1"], Duration::from_secs(5)).await;
    // The updater restarted this Control Plane on the new version.
    let mut run = UpdateRun::start(
        "1-1".to_owned(),
        Version::parse("1.0.0").unwrap(),
        Some(Version::parse(TARGET).unwrap()),
        Timestamp::from_millis(1_000),
    );
    run.phase = UpdatePhase::Succeeded;
    std::fs::write(h.dir.path().join("status.json"), encode_run(&run)).unwrap();
    // First tick: the agent has not reconnected yet.
    let reported = h.app.update_tick().await.unwrap();
    assert_eq!(reported.map(|r| r.phase), Some(UpdatePhase::Succeeded));
    assert!(h.asked.lock().unwrap().is_empty());

    h.agent("edge-1", nodes["edge-1"], "1.0.0", true, Behaviour::Updates)
        .await;
    h.app.update_tick().await.unwrap();
    h.rollout_done().await;
    assert_eq!(
        *h.asked.lock().unwrap(),
        [("edge-1".to_owned(), TARGET.to_owned())]
    );
}

#[tokio::test]
async fn without_lagging_agents_there_is_nothing_to_apply() {
    let (h, _) = Harness::new(&["edge-1"], Duration::from_secs(1)).await;
    assert!(
        h.app.apply_update().await.is_err(),
        "offline only: up to date"
    );
}
