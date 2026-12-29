# Architecture

Zefir is a **hexagonal** (ports and adapters) Cargo workspace. The domain sits in the
middle and knows nothing about Docker, HTTP or SQL; everything that touches the
outside world is an adapter plugged into a port.

## Crates and their roles

```mermaid
flowchart TD
    cli[zefir-cli<br/>clap client] --> control
    control[zefir-control<br/>API · webhooks · dashboard] --> agent
    control --> adapters
    control --> domain
    agent[zefir-agent<br/>use cases · reconcilers] --> domain
    agent --> adapters
    adapters[zefir-adapters<br/>docker · caddy · sqlite · …] --> domain
    proto[zefir-proto<br/>Agent ↔ CP protocol] --> domain
    domain[zefir-domain<br/>entities · policies · ports]
```

| Crate | Layer | Role |
|---|---|---|
| `zefir-domain` | Domain | Entities (`Project`, `Service`, `ServiceDomain`, `Release`, `Deployment`, `Secret`, `Node`), validated value objects (`ServiceName`, `Hostname`, `ImageRef`, …), policies (deploy state machine, monitoring, alerting, `shedding::HysteresisController`, `EnrollPolicy` for one-time enrollment tokens, `CertificatePolicy` for node certificate lifetimes and renewal at two thirds, the `Placement` resolver that picks the nodes a service runs on, `RolloutStatus::aggregate` for multi-node deploys, the `migration::Planner` that matches nginx sites to unmanaged containers and classifies them for import, `compose::plan` that turns a Docker Compose file into the services of a new project), resource naming, and the **ports**. Pure: no I/O, no async runtime. |
| `zefir-adapters` | Adapters | Implementations of the ports, each behind a cargo feature: `docker` (bollard), `caddy` (Caddy Admin API via reqwest), `sqlite` (sqlx + migrations), `crypto` (XChaCha20-Poly1305 secret cipher), `probe` (TCP/HTTP readiness probes), `host` (procfs metrics), `notify` (notifiers), `backup` (stores of database backups: the node's disk and S3-compatible buckets), `tls` (the PEM files, fingerprints and rustls configurations of the agent ↔ Control Plane mutual TLS), `pki` (the fleet's internal CA with rcgen: CA generation, CSR signing, the Control Plane's server certificate, node CSRs), `discovery` (read-only discovery for the migration: unmanaged containers through bollard, `nginx -T` on the host or in a container, the `nginx -T` parser, and the pure rewrite of nginx's files for the port hand-over), `migration` (the migration's host operations: stop, start and remove the migrated containers without their volumes, `docker exec`, nginx's files, `nginx -t`, reloads and `systemctl`). |
| `zefir-agent` | Application | Per-node use cases: `Deployer` (blue-green deployments, rollback, crash recovery, image pruning; see [`deployments.md`](deployments.md)), `ServiceManager` (start/stop/restart/remove, route sync, the route write lock), `routes::RouteKeeper` (puts back service routes Caddy lost; see [`networking.md`](networking.md#route-keeper)), `monitor::Monitor` (metrics, health, crash loops, heartbeats; see [`monitoring.md`](monitoring.md)), `Shedder` (Priority Shedding; see [`shedding.md`](shedding.md)) and `backup::BackupRunner` (database backups and restores; see [`backups.md`](backups.md)). `node` holds a node's configuration (`NodeConfig`), its wiring to the real adapters (`NodeRuntime`) and the shed-aware operations every transport delegates to (`NodeOps`). `remote` holds a remote node's autonomy: `LocalWorkloads` (services from the cached desired state), the idempotent `CommandExecutor`, the `OutboxDeploymentRepository` decorator, the `OutboxBackupReporter`, startup recovery of interrupted deployments and the `Session` with the Control Plane (`Hello`, outbox flush and `Ack`, command/query dispatch, prioritized log streams, reconnect with backoff; the monitor reports through its `StreamLink`). `remote::TlsDial` dials the Control Plane over TCP and mutual TLS (reloadable after a renewal), `remote::enroll` enrolls a node with its first contact pinned to the CA fingerprint (`adapters::tls::PinnedCaVerifier`), `remote::CertificateRenewer` renews an enrolled node's certificate at two thirds of its lifetime, and `remote::AgentConfig` is the binary's configuration. The `test-support` feature exports in-memory port doubles (`testing`). Library + binary (`zefir-agent enroll` and `zefir-agent run`, a remote node's agent). |
| `zefir-control` | Application | Control Plane: HTTP API (axum), signed deploy webhooks, API tokens, deploy queue, crash recovery at startup, alert routing, the embedded [dashboard](dashboard.md) (built from `web/`, served as the router fallback) and the node installer `deploy/install.sh` (compiled in, served at `GET /install.sh`). Talks to agents through the `NodeAgent` seam (`InProcessAgent` in all-in-one mode, a thin wrapper over `zefir_agent::node::NodeOps`; `fleet::RemoteAgent` for a remote node). `fleet` serves the gRPC `AgentService` to remote agents (`FleetServer`), writes node liveness, upserts their deployment snapshots (`ProgressSink`) and holds the `AgentDirectory` the use cases route through (see [The fleet](#the-fleet)). `grpc` serves it on the `[grpc]` listener over mutual TLS, with a server certificate the internal CA issues and renews in memory (`SelfIssuedCertificate`) or operator files, and identifies nodes by their client certificate (`CertificateAuthenticator`). `app::enroll` holds node enrollment (one-time tokens, the `Enroll` and `RenewCertificate` use cases behind the `fleet::Enrollment` seam) and `app::fleet` node revocation. `app::stack` creates a project with its services, or nothing, for catalog templates and for the [Compose import](compose.md) (`compose` reads the YAML with limits, the only module that knows `saphyr-parser`; `app::compose` previews and imports). Library + binary. |
| `zefir-proto` | Protocol | The `zefir.agent.v1` gRPC `AgentService` for remote agents: the `.proto` file and the generated tonic/prost code. |
| `zefir-cli` | Application | The `zefir` command-line client: a token client of the HTTP API (see [CLI](cli.md)), and `zefir install`, the interactive installer (ratatui + crossterm, only in this crate): a pure state machine (`install::wizard`) drawn by `install::view`, host facts read through the `HostProbe` seam (Docker and nginx discovery, `/proc` through `HostInspector`), planned `Step`s applied through `HostActions`, and the migration handed to the `MigrationExecutor` port (see [installation](installation.md)); `migrate`, its executor (backup, port hand-over, per-service import with restore) and `zefir migrate rollback`/`finalize`, working through its own ports (`Containers`, `NginxControl`, `Edge`, `ControlPlane` over the HTTP API, `Backups`) so it is tested with fakes (see [migration](migration.md)). |

Outside the crates, `web/` holds the dashboard and `deploy/` the node installer
(`install.sh`, POSIX `sh`) and the hardened systemd units of the agent and
the Control Plane (`systemd/zefir-agent.service`, `systemd/zefir-control.service`,
installed by `zefir install`); see [multi-server](multi-server.md#install-script)
and [installation](installation.md).

## The dependency rule

Dependencies point **inward**:

- `zefir-domain` depends on nothing in the workspace (only small, I/O-free crates:
  `thiserror`, `uuid`, `async-trait`, `futures-core`, and optionally `mockall`).
- Adapters depend on the domain and translate between domain types and external
  types. They hold no business rules.
- Applications depend on the domain and wire adapters into use cases. Use cases hold
  ports as `Arc<dyn Port>`, never concrete adapters, so they can be unit-tested with
  mocks.
- The domain never depends on an adapter or an application. Docker, HTTP and SQL
  types never appear in a domain signature.

## Ports

All ports live in `zefir_domain::ports`.

| Port | Purpose | Adapter (milestone) |
|---|---|---|
| `ContainerRuntime` | Networks, containers (with service volumes, checked against the bind policy), images (pull, digest, remove, prune), logs, stats, events, exit codes | `adapters::docker::DockerRuntime` (M1) |
| `ProxyGateway` | Host-based routes, atomic upstream switch, maintenance (503) | `adapters::caddy::CaddyGateway` (M1) |
| `ProjectRepository`, `ServiceRepository`, `DomainRepository` | Control Plane intent | `adapters::sqlite::Sqlite*Repository` (M1) |
| `ReleaseRepository`, `DeploymentRepository` | Releases, deployments (with the per-service and per-node deploy lock) and their events | `adapters::sqlite::Sqlite*Repository` (M2) |
| `NodeRepository` | The fleet's nodes: liveness, agent version, certificates, the local node (Control Plane side) | `adapters::sqlite::SqliteNodeRepository` (M6) |
| `EnrollTokenRepository` | One-time node enrollment tokens (hashed); redemption marks the token used and records the node in one transaction | `adapters::sqlite::SqliteEnrollTokenRepository` (M6b) |
| `CertificateIssuer` | The fleet's internal CA: signs node certificates from a CSR's public key, exposes the CA certificate and its fingerprint | `adapters::pki::CertificateAuthority`, loaded or generated by `adapters::sqlite::SqlitePkiStore` (key sealed with the master key, M6b) |
| `ApiTokenRepository`, `WebhookRepository` | Hashed API tokens; sealed per-service webhook secrets and replay nonces | `adapters::sqlite::Sqlite*Repository` (M2) |
| `InstanceRepository` | The live container of each service on a node (agent side) | `adapters::sqlite::SqliteInstanceRepository` (M2) |
| `SecretCipher` | Authenticated encryption of secrets at rest | `adapters::crypto::XChaChaCipher` (M2) |
| `SecretRepository` | Sealed secrets per project or service | `adapters::sqlite::SqliteSecretRepository` (M2) |
| `Prober` | One TCP / HTTP readiness probe against a container address | `adapters::probe::NetworkProber` (M2) |
| `MetricsSource` | Host CPU / RAM / disk / network / load | `adapters::host::ProcHostMetrics` (`/proc` + `statvfs`, M3) |
| `Notifier` | Alert delivery to a channel | `adapters::notify::HttpNotifier` (Telegram, Discord, Slack, M3) |
| `HeartbeatPinger` | External dead man's switch | `adapters::notify::HttpHeartbeatPinger` (M3) |
| `AlertRepository`, `AlertChannelRepository` | Alert history; channels with sealed configurations | `adapters::sqlite::Sqlite*Repository` (M3) |
| `MetricRollupRepository` | 1-minute metric rollups (agent side) | `adapters::sqlite::SqliteMetricRollupRepository` (M3) |
| `ShedStateRepository` | Priority Shedding state and API policy override (agent side) | `adapters::sqlite::SqliteShedStateRepository` (M4) |
| `Clock` | Current time; `ManualClock` for deterministic tests | system clock |
| `ContainerDiscovery` | Read-only listing and inspection of the containers Zefir does not manage, for the migration | `adapters::discovery::DockerDiscovery` (M6e) |
| `GithubApi` | The GitHub REST API as a GitHub App: manifest conversion, installations, repositories, branches, commits, source archives (RS256 JWTs, cached installation tokens) | `adapters::github::GithubClient` (plan 0009) |
| `ImageBuilder` | Builds an image from a source archive (BuildKit through the Engine API, build secrets over the session; or the classic builder with CPU/memory limits), prunes the build cache | `adapters::docker::DockerBuilder` (plan 0009) |
| `GithubRepository`, `GitSourceRepository`, `BuildRepository` | GitHub Apps (sealed key and secrets), installations, one-time `state` values and webhook delivery ids; the Git source of each service built on the server; builds and their stored log tails | `adapters::sqlite::Sqlite*Repository` (plan 0009) |
| `ContainerExec` | Runs a program inside a managed container: binary-safe streamed output, optional streamed input, exit code and the tail of its errors | `adapters::docker::DockerRuntime` (plan 0011) |
| `BackupJobRepository` | The node's record of its backup jobs, to clean up after a crash | `adapters::sqlite::SqliteBackupJobRepository` (plan 0011) |
| `BackupDestinationRepository`, `BackupPolicyRepository`, `BackupRepository` | Where backups go, what is backed up when, and the history of backups and restores | `adapters::sqlite` (`cp.db`, plan 0011) |
| `BackupStores`, `BackupStore`, `BackupUpload` | Stores, checks, reads and deletes database dumps (gzip and SHA-256 on the way); nothing is visible before it is complete | `adapters::backup::NodeBackupStores`: `LocalStore` (the node's disk) and `S3Store` (multipart uploads, `rusty-s3` signing over reqwest) (plan 0011) |
| `NginxConfigSource` | Read-only `nginx -T` dump of the host's or a container's nginx, for the migration | `adapters::discovery::HostNginx`, `adapters::discovery::ContainerNginx` (`docker exec`), parsed by `adapters::discovery::nginx::parse` (M6e) |

Async ports use `#[async_trait]` instead of native `async fn` in traits, because use
cases store them as trait objects (`Arc<dyn ContainerRuntime>`) and native async trait
methods are not object-safe yet. The cost (one boxed future per call) is negligible
next to the I/O behind each port. Enabling the `zefir-domain/mocks` feature generates
`mockall` mocks (`MockContainerRuntime`, `MockProxyGateway`, …) for tests.

## Agent vs Control Plane ownership

```
GitHub Actions ──HMAC webhook──▶ Control Plane (API · dashboard · cp.db)
                                       ▲  gRPC bidi stream over mTLS (agent dials out, M6)
                      ┌────────────────┴───────────────┐
                 Agent (node 1)                    Agent (node N)
          agent.db · Docker · Caddy Admin API · /proc
```

- **The Control Plane owns intent and history**: projects, services, domains,
  secrets, releases, deployments, users, alerts and audit log (`cp.db`).
- **The Agent owns runtime truth**: what actually runs on its node. It keeps a copy of
  the desired state it was given (`agent.db`) and keeps proxying, probing and
  shedding when the Control Plane is unreachable, buffering events in an outbox.
- Caddy is treated as a **cache** of the agent's desired state: routes are upserted
  idempotently and can be rebuilt with `ProxyGateway::reconcile`. Every agent's
  `RouteKeeper` compares Caddy's service routes with its own state at start and
  every 15 seconds and repairs only the ones that drifted (see
  [networking](networking.md#route-keeper)).
- The Control Plane reaches every node through the same `NodeAgent` seam: the
  agent embedded in-process (`zefir-control serve --with-agent`, all-in-one
  mode) or a remote `zefir-agent` over gRPC (see [The fleet](#the-fleet)), so a
  single server and a fleet differ in deployment, not in code paths.

## Monitoring seams

The agent's `zefir_agent::monitor::Monitor` runs the metrics, health, crash-loop,
heartbeat and cleanup loops (pure policies live in `zefir_domain::monitor` and
`zefir_domain::alert`). It depends on two traits that keep it transport-neutral:

- `WorkloadSource`: the services assigned to the node (in all-in-one mode
  `zefir_control::app::RepositoryWorkloads` reads the services placed on the
  local node from `cp.db`; remote agents read
  their `desired_services` through `zefir_agent::remote::LocalWorkloads`);
- `ControlLink`: heartbeats, events and metric snapshots sent upward
  (`zefir_control::monitoring::MonitoringHub` in-process; on a remote node
  `zefir_agent::remote::StreamLink`, which appends events to the outbox and keeps
  only the latest metrics in memory, while the session sends its own heartbeats).

In the other direction, `NodeAgent::{metrics, health, shedding}` lets the API
query the agent's runtime view, and `NodeAgent::{set_shed_policy,
release_all_shed, pause_shedding}` relays operator actions. The hub owns alert routing (dedupe, cooldown, rate limits,
delivery), node liveness and the live event bus behind `GET /api/v1/events`. See
[monitoring](monitoring.md).

The `zefir_agent::Shedder` consumes the monitor's samples in memory
(`Monitor::samples`, a `tokio::sync::watch` channel), so host metrics are read once
per interval. It wraps the `WorkloadSource` handed to the monitor
(`Shedder::workloads`) so that shed services look `shed` to health checks,
auto-restart and metrics; the agent, not `cp.db`, owns which services are shed. See
[shedding](shedding.md).

## Persistence

SQLite through `sqlx`, one database per role:

| Database | Migrations | Tables |
|---|---|---|
| `cp.db` | `crates/zefir-adapters/migrations/control` | `users`, `api_tokens`, `nodes`, `node_tags`, `projects`, `services`, `service_domains`, `service_probes`, `secrets`, `releases`, `deployments`, `deployment_events`, `shed_rules`, `alert_channels`, `alerts`, `metric_rollups`, `audit_log`, `webhook_nonces`, `enroll_tokens` (hashed enrollment tokens, M6b), `service_webhooks`, `pki` (the internal CA: certificate and sealed key, M6b), `github_apps`, `github_installations`, `github_states`, `github_deliveries`, `service_git_sources`, `builds`, `build_logs` (GitHub sources and server builds, plan 0009), `backup_destinations` (secret keys sealed), `backup_policies`, `backups` (history; no foreign keys, so it outlives services and nodes, plan 0011) |
| `agent.db` | `crates/zefir-adapters/migrations/agent` | `desired_services`, `secrets_cache` (sealed with the node key, with its `key_id`), `shed_state` (Priority Shedding state and policy override, M4), `applied_commands`, `outbox_events` (bounded), `metric_rollups`, `service_instances`, `releases`/`deployments`/`deployment_events` (a remote node's deployment history, M6), `identity` (node id, Control Plane URL, pinned CA fingerprint, M6), `backup_jobs` (backups and restores of this node, without credentials, plan 0011) |

On a remote node, `agent.db`'s `releases`, `deployments` and `deployment_events`
have the same columns as in `cp.db` but no foreign keys (`deployments.node_id`
and `deployments.rollout_id` stay NULL there: a node never records which node it
is, and rollouts are a Control Plane notion), so
`SqliteReleaseRepository` and `SqliteDeploymentRepository` work against either
database. The outbox keeps at most 10 000 entries; when it is full the oldest
monitor events are dropped first, deployment snapshots and backup reports only when
nothing else is left.

A remote agent writes its deployments through `OutboxDeploymentRepository`, which
appends a full deployment snapshot (deployment, events, release) to the outbox on
every insert, update and event, so the Control Plane catches up after an outage.
Its backup jobs are reported the same way (`OutboxBackupReporter`).
Every command it applies is recorded in `applied_commands` with its encoded reply
(failures included): a replayed command id gets that reply without running again.
Records are pruned after 7 days (hourly, by the session).

### The remote session

`zefir_agent::remote::Session` keeps one `AgentService.Connect` stream open
(the transport is a `Dial` implementation: `TlsDial`, TCP and mutual TLS with
HTTP/2 keepalive, for a real node; an in-memory duplex in tests). The
`zefir-agent run` binary wires a node in this order: the `StreamLink` over the
outbox, the deployment repository on the link's outbox, the node (monitor and
shedder reporting to the link), recovery of interrupted deployments, the
`CertificateRenewer` of an enrolled node (identity in `agent.db`), then the
session.

1. It sends `Hello` (agent version, desired-state revisions, outbox head, and
   its capabilities: `backups`, `path-routing`, and `self-update` when the node
   runs the updater units) and waits for `Welcome` (which carries the Control Plane's version, the ceiling
   of `UpdateAgent`); nothing else is sent before.
2. It flushes the outbox from its oldest entry, then sends new entries as they
   are appended (every writer uses `StreamLink::outbox`, which wakes the
   session); `Ack{up_to}` deletes them. Unacknowledged entries are sent again on
   the next session, and the Control Plane upserts them.
3. It sends a heartbeat every 5 s and the latest metrics as they change, applies
   `DesiredSnapshot`s, runs commands on the `CommandExecutor` (detached, so a
   command finishes and records its reply even if the stream drops) and answers
   queries from `NodeOps`.
4. Log streams (`OpenLogs`/`CloseLogs`, at most 32 per session) read into
   bounded per-stream buffers that drop their oldest lines on overflow; the next
   chunk reports the count (`LogChunk.dropped`). One writer feeds the stream with
   a biased `select!`: replies, outbox entries, heartbeats and metrics always go
   before log chunks (at most 64 KiB each, streams served in turn).
5. When the stream drops, queries and log streams are cancelled and the session
   re-dials with backoff (1 s doubling to 60 s, ±20 % jitter), reset once a
   session is welcomed.

### The fleet server

`zefir_control::fleet::FleetServer` is the other end of the session:

1. It identifies the node from the transport (an `Authenticate` implementation,
   never `Hello`: in production `grpc::CertificateAuthenticator` looks the
   SHA-256 fingerprint of the mTLS client certificate up in `nodes`), refuses unknown and
   revoked nodes (`PERMISSION_DENIED`) and agents of another major version
   (`FAILED_PRECONDITION`, before `Welcome`), and the local node (its agent is
   embedded), records the agent version from `Hello` (`nodes.agent_version`;
   the version and capabilities of the open session are kept in memory for the
   [self-update](updates.md#several-nodes)), then answers `Welcome` (with its
   own version) and, when a `DesiredSource` is configured (the
   Control Plane's: every service placed on the node), a complete
   `DesiredSnapshot`.
2. Liveness goes to `cp.db` through `NodeRepository`: `online` and
   `last_seen_at` (Control Plane clock) on `Hello` and every heartbeat,
   `offline` when the stream ends or stays silent past the idle timeout (30 s).
   A revoked node is never written back online. Heartbeats, metrics and monitor
   events are forwarded to the `MonitoringHub`.
3. Every outbox entry is acknowledged once handled. Backup jobs go to the
   `BackupSink`, which the embedded agent uses too (`LocalBackupReporter`). Deployment snapshots go to
   the `ProgressSink`, which upserts them (an unknown deployment or release is
   inserted, a finished deployment never changes, events are appended once —
   a unique index makes that hold even when two sessions of a node upsert the
   same snapshot — and a deployment keeps the rollout it was queued in) and
   raises the deploy alert, naming the node, when a snapshot finishes a
   deployment as failed. Every deployment is recorded on the node that sent
   it (the protocol carries no node); a snapshot of a deployment recorded on
   another node is rejected. A storage failure ends the session without the
   `Ack`, so the node sends the entry again on its next session.
4. A node holds one session; a new one closes the old. `FleetServer::agent`
   returns the node's `RemoteAgent`: commands carry a fresh command id and are
   re-sent with the same id on the node's next session when the stream drops
   before the reply (the agent runs an id once); `deploy` is not re-sent (its
   outcome arrives through the outbox); queries time out after 10 s.

### The fleet

The use cases reach nodes only through `ControlPlane::fleet()`, an
`AgentDirectory` (`NodeId` → `NodeAgent` plus the node's name and whether it is
local). Every node is a `nodes` row:

- **The local node** (all-in-one mode, `serve --with-agent`) is the row with
  `local = 1` and no certificate, named `node_name`. `ControlPlane::start_fleet`
  runs once at startup, before `recover` and before serving: it marks nodes
  left `online` by a previous process offline (no session is open yet), creates
  or renames the local row and marks it online, assigns deployments recorded
  before the fleet existed (`node_id` NULL) to it, and adds its
  `InProcessAgent` to the directory.
- **Remote nodes** enroll with a one-time token (`zefir-agent enroll` →
  `Enroll`: the internal CA signs the CSR of a key generated on the node and
  the node is recorded with its certificate while the token is marked used, in
  one transaction; the agent renews it with `RenewCertificate`) or are registered by the operator
  with their client certificate (`zefir-control node add`, manual PKI). With
  `[grpc]` configured, `ControlPlane::attach_remote_nodes` adds every one that
  is not revoked to the directory at startup with its `RemoteAgent` and keeps
  the `FleetServer`, so a node enrolled later joins at once; they stay in it
  while offline (their agent then answers `503`). `ControlPlane::revoke_node`
  marks a node revoked, removes it from the directory and closes its session;
  the fleet server also ends the session of a node it finds revoked at a
  heartbeat (a revocation by another process).

Service operations go to the nodes of the service's placement
(`services.placement`: `node:<name>` or `tags:<tag>,…`), resolved by the pure
`zefir_domain::resolve` over the `nodes` rows (the local row only while the
embedded agent runs): without a placement, the default node (the local node,
otherwise the only node; `409` "set a placement" with several remote nodes and
no local one). Node-level operations (host metrics, health, shedding) take an
optional node (`/nodes/{node}/…`, `?node=`, `app::nodes`); without one they
target `AgentDirectory::default_node` and answer `400` "specify a node" when it
is ambiguous. Service operations take one too (`ControlPlane::select_nodes`):
start/stop/restart go to every placed node or the named one (a shared
running/stopped intent cannot differ per node), metrics and health need a node
when the service runs on several, and logs merge every node's stream
(`futures::stream::SelectAll`), tagging each line with its node. `GET` of a
service asks each placed node for its health and shed list at once
(`ControlPlane::instances`). `ControlPlane::desired_source` is the
fleet server's `DesiredSource`, and `ControlPlane::push_desired` sends a remote
node a fresh complete `DesiredSnapshot` (`FleetServer::push_desired`) when a
service placed on it, a secret of such a service, or its tags change; nodes a
service leaves get a `Remove`. The embedded agent's `RepositoryWorkloads` lists
only the services placed on the local node. A deploy or rollback is a
**rollout** (`app::Rollout`): one deployment per node the placement selects
(narrowed by a webhook's `targets`), sharing a `deployments.rollout_id` and one
release, recorded together (`DeploymentRepository::insert_all`). Each
deployment records its node (`deployments.node_id`) and the deploy lock is one
active deployment per service and node. A node whose agent has no session
(`NodeAgent::is_connected`) gets a deployment that fails at once ("node
offline"); the others run in parallel. `GET /rollouts/{id}` aggregates them
with `RolloutStatus::aggregate`. The local node's deploy outcome comes back from
`NodeAgent::deploy` and raises its alert there; a remote node's comes through
the `ProgressSink`, which alone alerts; every deploy alert names its node. `recover` only recovers the local
node's interrupted deployments: a remote agent recovers its own at startup and
reports them through its outbox.

`nodes` columns (migration 0007): `local`, `agent_version`, the current
certificate (`cert_fingerprint`, `cert_not_after`) and the previous one still
accepted after a renewal (`prev_cert_fingerprint`, `prev_cert_not_after`);
fingerprints are unique, lowercase hex SHA-256 of the DER certificate.
Revocation is `status = 'revoked'`.

Connections use WAL journaling, `foreign_keys = ON`, `synchronous = NORMAL` and a busy
timeout. Timestamps are stored as integer Unix milliseconds and identifiers as UUID
text.

## Resource naming and ownership

Every Docker resource Zefir creates is named by `zefir_domain::naming::ResourceNaming`
and labeled `dev.zefir.managed=true`. The Docker adapter refuses to stop, remove or
reconfigure anything without that label, lists and streams events only for labeled
containers, and prunes images only with a label filter. Service volumes are the
exception to naming: they keep the literal name the service gives
(`zefir_domain::Volume`), so an existing volume is reused in place. The adapter
labels the volumes it creates and never removes any. See
[`networking.md`](networking.md) for the network layout.

## Migration planning (M6e)

`zefir_domain::migration` plans the import of an existing Docker + nginx host
(see plan 0002, "Interactive installer and migration"). It is pure: discovery
adapters produce `DiscoveredContainer`s (the containers without Zefir's managed
label) and an `NginxConfig` (the `server` and `upstream` blocks of `nginx -T`),
and `Planner::plan` returns a `MigrationPlan`:

- each container is a `Candidate` with its Compose project (or `imported`),
  service name, image, exposure (the container port nginx proxies to), domains
  (`server_name`s), environment (credential-looking values marked as secret
  candidates), volumes (reused in place, checked against the `BindPolicy`) and
  a `Cutover` (`StopFirst` for databases with read-write data, so their data is
  never mounted by two containers);
- each candidate is `ready` (one `location /` proxying to it and nothing else),
  `needs_review` (with every `Finding`: the exact nginx directives Caddy will
  not replicate, settings that change) or `unsupported` (no image reference,
  host network, privileged, a refused bind mount);
- each `server` block is a `SitePlan` (proxy, HTTPS redirect, other redirect,
  static, other) with the candidates it goes with and what to review if it
  stays in nginx behind Caddy.

Discovery never changes the host. `adapters::discovery::DockerDiscovery` lists
the containers without the managed label and inspects them and their images
(the environment loses the variables the image itself sets; command and
entrypoint are reported only when they override the image's). `nginx -T`
prints the main file and then each included file after a
`# configuration file <path>:` line, leaving the `include` directives in place:
`discovery::nginx::parse` splices every included file back (globs in sorted
order, relative paths from the main file's directory), keeps an include it
cannot resolve for the planner to report, and records each directive's
`file:line`. `discovery::ProcHost` (the `HostInspector` port) reads the host's
own addresses (for `Planner::with_host_addresses`) and its listening sockets
from `/proc`.

The installer (`zefir install`) finds nginx on the host or in a container
whose image is nginx (`migration::find_nginx_container`), lets the operator
pick candidates, and hands a `MigrationSelection` (plan, selected candidates,
where nginx runs, the loopback port for the sites it keeps) to the
`ports::MigrationExecutor`: `preflight` before the summary is confirmed (no
change), then `migrate` with progress events. `zefir_cli::migrate::Executor`
implements it (see [migration](migration.md)): it backs up, hands ports 80/443
over (nginx rebound to the edge network and reached through a Caddy route
outside the agents' route prefix, or a publishing nginx container stopped),
then imports each candidate through the Control Plane's API (a `stop-first`
deploy strategy for databases), stops the old container (restart policy
`no`), comments out its nginx sites (`discovery::nginx::rewrite`, rendered
from the originals each time) and verifies; a failed service is restored on
its own. `manifest.json` in the backup records each step for `zefir migrate
rollback` and `finalize`.

## Error handling

- Libraries use `thiserror` enums per port (`RuntimeError`, `ProxyError`,
  `RepositoryError`, …) plus `ValidationError` for domain rules.
- Binaries use `anyhow`.
- `unwrap()`/`expect()` are denied outside tests by workspace lints.
