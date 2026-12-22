# 0002 — Multi-server: remote agents over gRPC/mTLS (M6)

## Context

Plan 0001 promised that multi-server would be "a deployment change, not a rewrite". M0–M5 kept that promise with Rust trait seams instead of a wire protocol:

- `zefir_control::agent::NodeAgent` (`crates/zefir-control/src/agent.rs:36-96`): `deploy`, `recover`, `start`, `stop`, `restart`, `remove`, `sync_route`, `logs`, `metrics`, `health`, `shedding`, `set_shed_policy`, `reset_shed_policy`, `release_all_shed`, `pause_shedding`. Its only implementation is `InProcessAgent` (`:99-252`), which also holds the shed overlay/release/forget logic. `ControlPlane` holds a single `Option<Arc<dyn NodeAgent>>` (`app/mod.rs:201,290`). Call sites: `app/deploys.rs:94,309`, `catalog.rs:381-487`, `logs.rs:106`, `monitoring.rs:75-100`, `shedding.rs:128-177`.
- Agent → CP: `ControlLink` (heartbeat, event, metrics) and `WorkloadSource` (`zefir-agent/src/monitor/mod.rs:70-87`). Both are implemented in-process by `MonitoringHub` (`zefir-control/src/monitoring.rs:597`) and `RepositoryWorkloads` (`app/mod.rs:377-400`), which reads every service from `cp.db`.
- Service definitions are built by `app::definition` (`app/mod.rs:359-371`). They carry secrets sealed with the CP master key; the agent opens them only while building a container environment (`zefir-agent/src/spec.rs:75-82`, deviation #20).
- The embedded agent is wired in `main.rs:318-408` (`embedded_agent`). The `Deployer` writes `cp.db` through `SqliteDeploymentRepository` / `SqliteReleaseRepository` (#16): `update`, `append_event`, `mark_deployed`, `retained_images` and `images_of_service` (`zefir-agent/src/deploy/mod.rs`). A remote agent cannot write `cp.db`.
- The deploy lock is one active deployment per service: index `deployments_one_active_per_service` (`migrations/control/0001_control_schema.sql:151`) and the `409` check in `app/deploys.rs`. Fan-out needs it per (service, node).
- `zefir-agent` is a stub binary (#27). `zefir-proto` is an empty placeholder with no dependencies. `tonic`/`prost` are not in the lockfile; `rcgen` 0.14 is a dev-dependency only; `rustls` 0.23, `tokio-rustls` 0.26, `x509-parser` 0.18 and `aws-lc-rs` are already locked.
- Unused tables:
  - `cp.db`: `nodes`, `node_tags`, `enroll_tokens`, `metric_rollups`, `shed_rules`, `services.placement`; `deployments.node_id` is always NULL.
  - `agent.db`: `desired_services`, `secrets_cache` (no `key_id` column), `applied_commands`, `outbox_events`.
- `GET /nodes` (`http/monitoring.rs:259`) lists in-memory heartbeat liveness only. The dashboard has `NodeList.svelte` on the overview page. The CLI has no `nodes` command (#62). There is no `deploy/` directory.

Deviations #16, #22, #27, #31, #32 and #40 defer their remaining work to this plan.

## Design

### All-in-one mode: keep `InProcessAgent`

The local node stays in-process; it is not run over a loopback gRPC connection:

- A single-server install needs no PKI and no second listener.
- Plaintext secrets are never serialized inside one process.
- `cp.db` stays the only deployment store for the local node (#16).

Drift between the two paths is controlled by:

1. **Shared logic.** The shed-aware command logic moves out of `InProcessAgent` into `zefir_agent::node::NodeOps`; `InProcessAgent` and the remote command executor are thin wrappers over it.
2. **Shared tests.** One contract suite (`tests/node_agent_contract.rs`) runs every `NodeAgent` behavior against `InProcessAgent` and against `RemoteAgent` over an in-memory duplex.

`ControlPlane` replaces its `Option<Arc<dyn NodeAgent>>` with a `Fleet` (`AgentDirectory`: `NodeId` → `Arc<dyn NodeAgent>` plus node metadata). The local node is a `nodes` row with `local = 1` and no certificate.

### Layering (hexagonal)

| Crate | Owns in M6 |
|---|---|
| `zefir-domain` | `CommandId`, `NodeStatus`, `Placement` with its pure resolver, `RolloutStatus::aggregate`, `EnrollPolicy` (TTL, single use), ports `EnrollTokenRepository`, `NodeRepository`, `OutboxRepository`, `AppliedCommandRepository`, `DesiredStateRepository`, `CertificateIssuer`. No tonic or rustls types. |
| `zefir-proto` | `proto/zefir/agent/v1/agent.proto` and the generated tonic/prost code. No mapping, no domain dependency. |
| `zefir-adapters` | `sqlite` repositories for the new tables; a `pki` feature: internal CA (rcgen + `x509-parser`), CSR signing, fingerprints. |
| `zefir-agent` | `wire` (proto ↔ domain/app mapping, reused by the CP, which already depends on `zefir-agent`); `node` (`NodeOps`, `NodeRuntime::build`, `NodeConfig`); `remote` (session client, `StreamLink: ControlLink`, `LocalWorkloads: WorkloadSource`, command executor). Binary: `enroll` and `run`. |
| `zefir-control` | `fleet` (tonic `AgentService` server, `RemoteAgent: NodeAgent`, progress sink, enrollment use case, `AgentDirectory`), routes, placement and fan-out. |

### Agent autonomy (the agent owns runtime truth)

- **Desired state.** `desired_services` holds one row per service (definition spec, `revision` from `services.updated_at`). Secrets live in `secrets_cache`, re-sealed with the node key `/var/lib/zefir/node.key` (0600) and a new `key_id` column. `LocalWorkloads` builds `ServiceDefinition`s from both tables, so `Monitor`, `Shedder` and `Deployer` are unchanged.
- **Commands.** Every mutating command carries a `command_id` (UUIDv7). The executor records it in `applied_commands` with its serialized outcome; a replay returns the stored outcome without executing again. Rows are pruned after 7 days.
- **Outbox.** Monitor events and deployment snapshots go into `outbox_events` (bounded at 10 000 rows; oldest non-deployment rows dropped first), each with a `seq`. Flushed after `Hello`; deleted on `Ack{up_to_seq}`. Heartbeats and metric snapshots are lossy and in memory only.
- **Deployments on a remote node.**
  - `agent.db` gets `deployments`, `deployment_events` and `releases` tables with the columns `SqliteDeploymentRepository`/`SqliteReleaseRepository` query (`sqlite/deploys.rs`), without foreign keys, so those repositories are reused.
  - An `OutboxDeploymentRepository` decorator writes a **full deployment snapshot** into the outbox on every update or event; the CP upserts snapshots, so duplicates and reordering are harmless.
  - The agent recovers its own interrupted deployments at startup; CP `recover()` only handles the local node.
  - Deploy alerts for remote nodes come from the final snapshot in the progress sink, not from the return value of `NodeAgent::deploy`.
- **CP down.** Caddy routes, probes, auto-restart and shedding keep running from `agent.db`. Reconnects use `monitor::Backoff` (1 s doubling to 60 s, with jitter).

## Protocol (`zefir.agent.v1`)

```
service AgentService {
  rpc Enroll(EnrollRequest) returns (EnrollResponse);               // TLS, no client cert
  rpc RenewCertificate(RenewRequest) returns (RenewResponse);       // mTLS
  rpc Connect(stream AgentMessage) returns (stream ControlMessage); // mTLS, one per node
}
```

- **`AgentMessage` (oneof):** `Hello{agent_version, desired_revisions, outbox_head}`, `Heartbeat{at}` (5 s), `Metrics{snapshot}`, `Outbox{seq, oneof{MonitorEvent, DeploymentSnapshot}}`, `Reply{request_id, oneof{Ok, Deployment, ShedStatus, Health, MetricSeries, Error{kind, msg}}}`, `LogChunk{stream_id, lines[]}`, `LogEnd{stream_id, error?}`.
- **`ControlMessage` (oneof):** `Welcome{node_id, server_time}`, `Ack{up_to_seq}`, `DesiredSnapshot{services[], complete}` (after each `Hello` and on intent change; authoritative for `desired_services` only — containers are removed only by an explicit `Remove`), `Command{command_id, deadline, oneof{Deploy{deployment, release, definition}, Recover, Start, Stop, Restart, Remove, SyncRoute, SetShedPolicy, ResetShedPolicy, ReleaseAllShed, PauseShedding}}`, `Query{request_id, oneof{Metrics, Health, Shedding}}`, `OpenLogs{stream_id, definition_ref, options}`, `CloseLogs{stream_id}`.
- **Correlation.** `RemoteAgent` maps `request_id` (= `command_id` for commands) to a oneshot. Queries time out after 10 s. `deploy` waits for completion; if the stream drops it returns `AgentError::Unavailable("node disconnected; the outcome is reported on reconnect")`.
- **Head-of-line blocking.** The agent's writer task uses a biased `select!`: replies, outbox and heartbeats go before `LogChunk`. Chunks ≤ 64 KiB; each log stream has a bounded buffer that emits a "lagged" marker on overflow; at most 32 log streams per node (`MAX_LOG_STREAMS`).
- **Versioning.** Package `v1`; `Hello` carries `agent_version`; the CP refuses another major version with `FAILED_PRECONDITION` before `Welcome`.
- **Mapping.** `zefir_agent::wire` implements `TryFrom` both ways with a `WireError` for invalid fields. Secrets in `Deploy`/`DesiredSnapshot` travel as plaintext bytes **only** inside the mTLS stream, are wrapped in a zeroizing `SecretValue` immediately and re-sealed with the node key before any persistence. `Debug` redacts them.

## Security

- **Transport.** gRPC on its own listener `[grpc] listen` (default `:8444`), tonic with rustls/aws-lc, TLS 1.3 only. Client certificates are optional at the TLS layer so `Enroll` works without one; `Connect` and `RenewCertificate` require a peer certificate chaining to the internal CA whose SHA-256 fingerprint matches `nodes.cert_fingerprint` (or `prev_cert_fingerprint` until it expires) of a non-revoked node. Node identity comes **only** from the certificate, never from `Hello`. No plaintext mode.
- **Internal CA.** ECDSA P-256, generated on first `serve`, key sealed with the master key in a new `cp.db` table `pki`. Node certificates: SAN `urn:zefir:node:<id>`, CN = node name.
- **Enrollment.**
  - `POST /nodes/enroll-tokens` (admin) returns a 32-byte random token; only its SHA-256 is stored in `enroll_tokens`; 15-minute TTL; single use (`used_at` set in the same transaction as the node insert).
  - The response includes the install command, the CP gRPC URL and the CA SHA-256 fingerprint, which the agent pins on first contact (no trust-on-first-use).
  - The agent generates its keypair and CSR locally; the private key never leaves the node. Failed redemptions are rate-limited and audited.
- **Rotation.** 30-day certificates, renewed at 2/3 of the lifetime via `RenewCertificate` with a fresh CSR; the previous fingerprint stays valid until it expires. `DELETE /nodes/{node}` revokes: the stream closes at once and reconnects are refused.
- **Secrets at rest.** Encrypted on both sides (master key; node key). Never logged; a protocol e2e test greps captured logs for a canary secret.

## Data model

- **`cp.db` migration `0007_fleet.sql`:** `nodes` gains `local`, `agent_version`, `cert_not_after`, `prev_cert_fingerprint`, `prev_cert_not_after`; `enroll_tokens` gains `tags` (JSON) and `node_id`; new single-row table `pki` (sealed CA key, CA cert PEM); `deployments` gains `rollout_id`, `node_id` is backfilled to the local node at startup; the lock index becomes `deployments_one_active_per_service_node ON deployments(service_id, node_id)`; `services.placement` is used (`node:<name>` or `tags:a,b`).
- **Still unused:** `cp.db.metric_rollups` (history stays on agents and is queried live, #31; offline nodes answer `503` for history) and `shed_rules` (#40).
- **`agent.db` migration `0005_remote.sql`:** `secrets_cache` gains `key_id` and `scope`; new tables `deployments`, `deployment_events`, `releases` (mirrors, no foreign keys); index on `outbox_events(kind)`; new table `identity` (`node_id`, CP URL, CA fingerprint). Key and certificate files live under `/var/lib/zefir/tls`, mode 0600.

## Placement and fan-out

- **Placement.** `Placement::{Node(NodeName), Tags(BTreeSet<NodeTag>)}` (tags mean "all of"). `resolve(placement, targets, &[NodeView]) -> Result<Vec<NodeId>, PlacementError>` is pure, excludes revoked nodes and fails on an empty result.
- **Webhook `targets`.** `WebhookPayload` gains `targets: {nodes?, tags?}`, which **narrow** the placement (intersection) and never widen it, so a leaked per-service webhook secret cannot push a workload onto unintended nodes.
- **Rollout.** A deploy creates one `Deployment` per target node sharing a `rollout_id` and one release. The API response keeps the current deployment shape (first node) and adds `rollout{id, deployments[]}`. `GET /rollouts/{id}` returns `RolloutStatus::aggregate`: `running` | `succeeded` | `partial` | `failed`.
- **Placement changes.** The CP sends `DesiredSnapshot` to affected nodes and `Remove` to nodes that lose the service.

## Delivery

Each line is one atomic commit that builds with `CARGO_BUILD_JOBS=4` and passes fmt, clippy and tests. Four PR chains.

**M6a — Protocol and one remote node (operator-provided mTLS certificates)**
1. `build(proto)`: add `tonic` 0.14, `prost`, `tonic-prost` (+ codegen tooling, see open decision 4); `agent.proto` and generated code. Test: encode/decode round trip.
2. `refactor(agent)`: move `embedded_agent` wiring and node config sections (naming, caddy, monitoring, shedding, deploy) from `zefir-control/src/main.rs` and `config.rs` into `zefir_agent::node::{NodeRuntime, NodeConfig}`; move the shed overlay into `NodeOps`; `InProcessAgent` delegates to it. Export the test fakes behind a `test-support` feature. No behavior change.
3. `feat(domain)`: `CommandId`, `NodeStatus`, `OutboxEntry`, ports `OutboxRepository`, `AppliedCommandRepository`, `DesiredStateRepository`.
4. `feat(adapters)`: agent migration 0005 and sqlite repositories for desired state (re-sealed secrets), outbox (bounded), applied commands and mirrored deployments/releases.
5. `feat(agent)`: `wire` mapping with round-trip tests and proptests; `Debug` never prints secret bytes.
6. `feat(agent)`: `LocalWorkloads`, idempotent command executor, `OutboxDeploymentRepository`, local deploy recovery at startup; fakes + `ManualClock`.
7. `feat(agent)`: `remote::Session`: dial, `Hello`, outbox flush and `Ack`, dispatch, `StreamLink`, prioritized log streams, reconnect with backoff; tests against a scripted fake CP over `tokio::io::duplex`.
8. `feat(control)`: `fleet`: tonic server, `RemoteAgent`, progress sink (snapshot upsert into `cp.db` + deploy alerts), liveness written to `nodes.status`/`last_seen_at`; contract suite against both agents; CP restart mid-deploy then flush; duplicate `command_id` executed once.
9. `feat(control)`: `ControlPlane` uses `AgentDirectory`; cp migration 0007; the local node row is registered. With a single node every route behaves as today.
10. `feat(agent,control)`: `[grpc]` listener with mTLS from PEM files; `zefir-agent run --config /etc/zefir/agent.toml`; loopback TLS tests (no client cert refused, unknown fingerprint refused); `docs/multi-server.md` (manual PKI), `configuration.md`.

**M6b — Internal CA, enrollment, rotation**
11. `feat(domain)`: `EnrollPolicy`, `CertificateIssuer` port; `ManualClock` tests (expired, reused, wrong token).
12. `feat(adapters)`: `pki` feature: generate/load the CA (sealed in `pki`), sign CSRs, fingerprints, node CSR. `rcgen` becomes a regular dependency.
13. `feat(control)`: enroll-token API with audit; `zefir-control node token create`; `Enroll` RPC; revocation; fingerprint checks on `Connect`.
14. `feat(agent)`: `zefir-agent enroll --cp URL --token T --ca-sha256 H [--name] [--tags]`, node key generation, renewal loop; rotation tests with `ManualClock` and real rustls over loopback.

**M6c — Placement and fan-out**
15. `feat(domain)`: `Placement` parsing and resolver, `RolloutStatus::aggregate`; proptests (never revoked nodes; narrowing never widens).
16. `feat(control)`: placement in the service API; `PUT /nodes/{node}/tags`; desired-state push on intent change.
17. `feat(control)`: fan-out deploys and rollbacks, per-(service, node) lock, webhook `targets`, `GET /rollouts/{id}`, alerts naming the node.
18. `feat(control)`: per-node routes — `GET/DELETE /nodes/{node}`, `metrics`, `health`, `shedding/*` under `/nodes/{node}/…`; `?node=` on service start/stop/restart/metrics/health/logs; node-less routes target the single node or answer `400` "specify a node"; cross-node logs merged and tagged with `node`; service `GET` adds `instances[{node, state, health}]`.

**M6d — CLI, dashboard, onboarding**
19. `feat(cli)`: `zefir nodes {list, show, token create, tags set, revoke}`; `--node` on logs, start/stop/restart, metrics, health and shedding; `deploy --target`; `--follow` follows the rollout.
20. `feat(web)`: Fleet page (per-node CPU/RAM/disk, status, version, certificate expiry), node detail, enroll dialog with a copyable install command, placement field in the service form, node column in deployments, node filter in logs; vitest tests.
21. `feat(deploy)`: `deploy/install.sh` (POSIX sh: architecture detection, release download with SHA-256 verification, `zefir` system user, `/etc/zefir/agent.toml`, `zefir-agent enroll`, `systemctl enable --now`); `deploy/systemd/zefir-agent.service` hardened (`NoNewPrivileges`, `ProtectSystem=strict`, `ReadWritePaths=/var/lib/zefir /run/zefir`, `SupplementaryGroups=docker`); `GET /install.sh` served by the CP; shellcheck in CI.
22. `docs`: README, architecture, security, multi-server, cli, api, and the 0002 deviations table.

**M6e — Interactive installer and migration from Docker + nginx** (design in "Interactive installer and migration" below)
23. `feat(domain)`: `Volume` mounts on `Service` (named volumes and bind mounts, read-only flag) with validation; sqlite column, wire mapping, API and runtime adapter support. Prerequisite: migrated workloads keep their data.
24. `feat(domain)`: `migration` module: `DiscoveredContainer`, `NginxSite`, `MigrationPlan` and the pure planner that matches sites to containers and classifies each candidate as `ready`, `needs_review` or `unsupported`; exhaustive unit tests.
25. `feat(adapters)`: discovery: unmanaged containers via bollard (`docker inspect`: image, env, ports, mounts, networks, restart policy, compose labels) and an nginx configuration parser over `nginx -T` output (`server_name`, `listen`, `location`, `proxy_pass`, `upstream`, `ssl_certificate`); parser tests over fixture configs.
26. `feat(cli)`: `zefir install` interactive TUI (`ratatui` + `crossterm`): mode (all-in-one or agent), checks, configuration, enrollment and, when Docker and nginx are found, the migration flow; a non-interactive equivalent with flags; `install.sh` execs it when stdin is a TTY.
27. `feat(control)`: migration executor: import the plan as projects, services and domains, deploy each service, switch traffic from nginx to Caddy, verify, and `zefir migrate rollback`; Docker integration tests (`#[ignore]`, `zefir-test-` names) with an nginx container as the source.
28. `docs`: `docs/installation.md` and `docs/migration.md` (what is migrated, what needs review, rollback), README quick start.

## Interactive installer and migration

### Terminal interface

- `install.sh` stays POSIX `sh` and only downloads and verifies the binary (unit 21). When stdin is a TTY it hands over to `zefir install`; otherwise it runs the non-interactive path, so automation and `curl | sh` without a terminal keep working.
- `zefir install` is a full-screen TUI built with `ratatui` + `crossterm` (CLI crate only; no TUI dependency in the domain or the server binaries). Screens: welcome and mode (all-in-one or agent for an existing CP), system checks (architecture, Docker reachable, ports 80/443/8443/8444 free or owned by nginx, disk), configuration (domain, ACME email, data directory), migration (below), summary and confirmation, live progress with logs.
- Every screen has a flag equivalent (`--mode`, `--domain`, `--acme-email`, `--cp`, `--token`, `--ca-sha256`, `--migrate all|none|<name,...>`, `--yes`), and the TUI prints the equivalent command at the end so an install can be repeated without the interface.
- Nothing is changed on the host before the summary screen is confirmed.

### Migration from Docker + nginx

- **Detection.** The installer offers migration when it finds running containers not labeled by Zefir **and** nginx (binary on `PATH` or `nginx` container). Without nginx it still offers to migrate containers, with no domains.
- **Discovery (read-only).** Containers through the Docker API; nginx through `nginx -T` (the merged configuration as nginx sees it). For an nginx container, `docker exec <id> nginx -T`.
- **Matching.** A site maps to a container when its `proxy_pass` (directly or through an `upstream`) targets the container's published host port, its IP on a Docker network, or its name/alias. Compose projects (`com.docker.compose.project`) become Zefir projects; containers without one go to a project named `imported`.
- **Choice.** The TUI lists every candidate with its image, domains, ports, volumes and classification, and asks: **migrate all**, **choose services** (multi-select) or **skip**. A chosen service carries its nginx sites (domains and routes) with it.
- **Classification.**
  - `ready`: one `location /` proxying to the container; the service maps 1:1.
  - `needs_review`: other `location` blocks, rewrites, `auth_basic`, custom headers, websockets, static `root` files, several upstream servers. Shown with the exact unsupported directives; the operator can still import it, and the report lists what Caddy will not replicate.
  - `unsupported`: containers without an image reference (built locally with no tag), `network_mode: host`, or privileged containers. Listed, never migrated.
- **What is imported.** Image, env (values that look like credentials are offered as secrets), exposure, volumes (named volumes and bind mounts are reused in place, never copied), restart behavior, domains from `server_name`. Existing TLS certificates are not imported: Caddy issues new ones through ACME.
- **Cutover, per service.**
  1. Zefir deploys the new container (its own name and labels) attached to the same volumes, and probes it.
  2. The old container is stopped, not removed.
  3. Traffic moves to Caddy (ports 80/443 hand-over: decision 6).
  4. On failure the old container is started again and the nginx site is restored.
- **Rollback.** Before any change the installer writes a backup under `/var/lib/zefir/migration/<timestamp>/`: `nginx -T` output, the original files of every touched site, and `docker inspect` of every touched container. `zefir migrate rollback` restores them and restarts the old containers. Old containers are removed only by an explicit `zefir migrate finalize`.
- **Safety.** The migration never deletes volumes, images or nginx files, never touches containers the operator did not select, and records every step in the audit log.

## Verification

- **Unit:** placement and rollout aggregation (proptest), enroll policy, outbox bounds, command idempotency, wire round trips; `ManualClock`, no I/O.
- **Protocol without Docker:** tonic over `tokio::io::duplex` (`serve_with_incoming` / `connect_with_connector`) with fake `ContainerRuntime`, `ProxyGateway` and `Prober`. Scenarios: deploy success, rollback, disconnect mid-deploy, CP restart, outbox flush and ack, replayed command, log backpressure, query timeout.
- **mTLS without Docker:** `127.0.0.1:0` listeners with an rcgen PKI: no client certificate, foreign CA, revoked node, rotated certificate (previous still valid), expired certificate, wrong pinned CA fingerprint at enroll.
- **Docker (`#[ignore]`, `zefir-test-` names, `dev.zefir.test=true` labels):** two agents on one host with distinct naming prefixes (`zefir-test-a`, `zefir-test-b`) and their own Caddy harnesses, fan-out deploy to both; autonomy: kill the CP, probes and shedding continue, events arrive after restart.
- **Manual:** two VMs, `install.sh` enrollment, tag placement, `zefir logs -f api` across nodes, revoke.
- **Installer and migration:** planner and nginx parser unit tests over fixture configs (compose projects, upstreams, multiple locations, includes); TUI state machine tested without a terminal (`ratatui` `TestBackend`); Docker integration test with a `zefir-test-` nginx container proxying two `zefir-test-` apps: migrate one, check it serves through Caddy, roll back, check nginx serves again; manual run on a VM with a real nginx install.

## Risks

- **Build footprint.** tonic, hyper and codegen add compile time and disk on a machine where a cold build crashed WSL. Reuse `target/`, `CARGO_BUILD_JOBS=4`, enable only needed tonic features.
- **Two agent paths.** `InProcessAgent` and the remote path can diverge; mitigated by `NodeOps` and the shared contract suite.
- **Config refactor (unit 2).** Touches a large `config.rs`; keep it mechanical with `#[serde(flatten)]` so existing files and `ZEFIR_*` variables keep working.
- **nginx configurations vary widely.** The parser only needs the subset above; anything else marks the site `needs_review` instead of guessing.
- **Migration downtime.** Each service has a short gap between stopping the old container and the new one passing its probe; the summary screen states it.
- **Release history across nodes.** Rollback targets stay per service; a partially successful rollout marks the release deployed; the fleet view shows the image each node runs.

## Decisions

Approved defaults:

1. **Services without a placement:** the local node with `--with-agent`, otherwise the only enrolled node, otherwise `409` "set a placement".
2. **Public services with domains on several nodes:** allowed, with an API warning and docs: DNS round-robin or a load balancer is the operator's job (ACME HTTP-01 only succeeds on the node DNS points to).
3. **Deploys to an offline node:** that node's deployment fails immediately with "node offline"; other nodes proceed and the rollout reports `partial`.
4. **Protobuf codegen:** `build.rs` with `tonic-prost-build` + `protoc-bin-vendored` (hermetic, no `protoc` in CI).
5. **CA key storage:** sealed with the master key in `cp.db.pki`; 30-day node certificates renewed at 2/3. Backup stays "`cp.db` + master key".

6. **Ports 80/443 when only some services are migrated:** Caddy takes 80/443. nginx keeps the sites that were not migrated, rebound to loopback (`127.0.0.1:8080` by default, `--nginx-port` to change it): the installer rewrites their `listen` directives (backed up first; restored by `zefir migrate rollback`) and validates with `nginx -t` before reloading. Caddy gets a fallback route that forwards every domain it does not manage to nginx, preserving `Host` and adding `X-Forwarded-For`/`X-Forwarded-Proto`. TLS for those domains moves to Caddy (ACME); nginx serves them in plain HTTP on loopback only: `listen 443 ssl` becomes the loopback port without `ssl`, and server blocks that only redirect HTTP to HTTPS are disabled (Caddy redirects), since keeping them would loop. Sites whose config depends on `$scheme` or `$https` are marked `needs_review`. When nginx has no sites left, the installer offers to stop and disable it and removes the fallback route.

## Deviations

Recorded while implementing M6.

| # | Plan | Implemented | Why |
|---|---|---|---|
| 1 | Unit 2: embed `NodeConfig` with `#[serde(flatten)]`. | `Config` deserializes through a private flat `ConfigFile` with `#[serde(from)]`; `NodeConfig` has `deny_unknown_fields` itself. | `flatten` loses toml error positions (every error reported line 1, column 1) and the list of expected keys. Files, `ZEFIR_*` variables and error messages are unchanged. |
| 2 | Layering table does not list it. | `zefir-agent` depends on `zefir-adapters` and `serde` as regular dependencies. | `NodeRuntime::build` wires the concrete adapters. |
| 3 | Not mentioned. | `ShedPolicyInput`, `TriggerInput` and `RecoveryInput` moved from `zefir_control::app` to `zefir_agent::node`, re-exported at the old paths. | They are node configuration inputs used by `NodeConfig`. |
| 4 | "No behavior change." | With several invalid values at once, the alerts checks run after the shedding check and `ZEFIR_SHEDDING_*` is parsed before `ZEFIR_HEARTBEAT_INTERVAL_SECS`. | Validation is split per section; only the first reported error can differ. |
| 5 | Not mentioned. | `InProcessAgent::new` takes a `NodeOps`; `with_monitor`/`with_shedder` moved to `NodeOps`. | `InProcessAgent` is a thin wrapper over `NodeOps`. |
| 6 | `applied_commands` stores a "serialized outcome". | `AppliedCommand.outcome` is opaque bytes; migration 0005 changes the column to `BLOB`. | The agent stores the encoded proto `Reply`; the STRICT table's `TEXT` column cannot hold it. |
| 7 | Not specified. | `OutboxPayload` is typed (`Monitor` / `Deployment(DeploymentSnapshot)`); the sqlite adapter serializes it. | The domain has no serde; the bound policy (`OutboxBound`) needs the kind. |
| 8 | Not specified. | `DesiredStateRepository::apply` takes plaintext `DesiredSecret`s and the adapter re-seals them with the node key. | Keeps the node key out of the domain. |
| 9 | Skip unchanged revisions implicitly. | `apply` never skips a service because its revision is unchanged. | The revision comes from `services.updated_at`, which a secret rotation does not change. Units 8 and 16 must push on secret changes too. |
| 10 | Not mentioned. | Added `Timestamp::saturating_sub`, `OutboxSeq`, `OutboxKind`, `OutboxBound`, `DeploymentSnapshot`, `NodeStatus::{connected, disconnected}`. | Needed by the ports and the bounded-outbox rule. |
| 11 | `secrets_cache` gains `key_id` and `scope`. | Migration 0005 drops and recreates `secrets_cache` with primary key `(service_id, scope, key)`, `scope` = `project` \| `service` (the id comes from the stored spec), plus `id` and `key_id`; no `created_at` (`Secret.created_at` reads `updated_at`). | A project secret and a service secret may share a key; nothing wrote the old table. |
| 12 | Not specified. | `SqliteDesiredStateRepository::apply` validates the snapshot (`RepositoryError::Conflict` on failure) and deletes then re-inserts every listed service, so secrets get a new `SecretId` on each apply. It takes the node-key `SecretCipher` and a `Clock` (for `updated_at`). | The `scope` column relies on validated ownership; delete-then-insert lets one snapshot swap service names under the unique `(project_name, service_name)` index. |
| 13 | Not mentioned. | The `sqlite` feature of `zefir-adapters` depends on `serde` (derive) for private JSON DTOs (`desired_services.spec`, `outbox_events.payload`). | The domain has no serde; derived DTOs are less error-prone than hand-written `json!`. |
| 14 | Mirrors "without foreign keys". | `agent.db`'s `deployments` also has the `deployments_one_active_per_service` and `deployments_active` indexes; `outbox_events` gets an index on `(kind, seq)`. | Same lock semantics as `cp.db` on the node; eviction reads the oldest entries of each kind. |
| 15 | New table `identity`. | `SqliteIdentityStore` with an adapter-level `AgentIdentity` (no domain port). | Only the agent binary reads it at startup; a port can follow if unit 7 or 14 needs one. |
| 16 | `Secret` carries an id and timestamps. | The proto `Secret` drops `id`, `created_at` and `updated_at` (reserved); it maps to `zefir_domain::DesiredSecret`. | The agent assigns its own id and timestamps when it re-seals the value with the node key (#12). |
| 17 | `Outbox{seq, oneof}`. | `Outbox` also carries `created_at`. | `OutboxEntry` has it; the CP keeps the agent's time for events written while it was down. |
| 18 | `Reply.Error{kind, msg}`. | `AgentError::Remote(String)` for errors without a wire kind; `ValidationError.kind` is a `Cow<'static, str>`. | A decoded validation error carries an owned kind; other failures cross the wire as their message only. |
| 19 | Not mentioned. | The generated `Secret` and `EnrollRequest` skip prost's `Debug`; `zefir-proto` implements a redacting one. | Logging a protocol message must never print a secret or an enroll token. |
| 20 | Desired services come only from `DesiredSnapshot`. | The executor upserts every command's definition into the desired state (`complete: false`, revision = the service's `updated_at`) and builds the `ServiceDefinition` it runs from what it reads back; `Remove` also drops the service from the desired state once its containers are gone. | Plaintext secrets are re-sealed with the node key before anything uses them, and the node keeps running the latest definition it was given while the Control Plane is away. |
| 21 | "A replay returns the stored outcome." | Failures are replies too and are recorded like successes. Concurrent deliveries of one command id share a single in-memory execution; a reply that cannot be recorded is logged and returned, and a later replay runs again. | A replay must answer what the first delivery answered; a reconnect can redeliver a command that is still running. |
| 22 | Snapshot "on every update or event". | `OutboxDeploymentRepository` also writes a snapshot on `insert`, reads the release from the `ReleaseRepository` (so a deployment's release must be recorded first) and returns a failure to write the snapshot as the repository call's error. The snapshot is not in the same transaction as the write it follows. | The Control Plane learns about a deployment as soon as it is queued on the node; the ports have no cross-repository transaction, and the next change or recovery writes a fresh full snapshot anyway. |
| 23 | Not specified. | A `Deploy` of a deployment id the node already finished is answered with its record without running again (an active one is refused); `Recover` of a deployment the node does not know is refused with `Invalid`. When the node knows the deployment, its own record wins over the copy in the command. | Deployment-level idempotency beyond the 7-day command record; the node owns the runtime truth of its deployments. |
| 24 | Not specified. | `recover_interrupted` skips (and logs) a deployment whose service is no longer in the desired state or whose recovery fails, like the Control Plane's `recover`. | Startup must not stop on one bad record. |
| 25 | Unit 6: "fakes + `ManualClock`". | The `remote` tests run against the in-memory runtime/proxy/prober doubles of `testing`, a `ManualClock` and the real SQLite adapters on an in-memory `agent.db`; no new port fakes were added. `prost` became a regular dependency of `zefir-agent`. | The in-memory database exercises the real node-key re-sealing, outbox and applied-command adapters, like the existing `node` tests; the executor encodes and decodes the recorded `Reply`. |
| 26 | Heartbeats "(5 s)"; `StreamLink: ControlLink`. | The session sends its own heartbeats (`SessionConfig::heartbeat_interval`, 5 s); `StreamLink::heartbeat` ignores the monitor's. Metrics keep only the latest snapshot (a `watch`), sent while connected. | Liveness must not depend on the monitor, which a node may run without. |
| 27 | Not specified. | `StreamLink::outbox` decorates the outbox so every append wakes the session; the `OutboxDeploymentRepository` must be built on it. | The session flushes new entries at once without polling `agent.db`. |
| 28 | Not specified. | The session sends nothing but `Hello` until `Welcome`, and re-flushes the outbox from its oldest stored entry on every session. Commands run detached from the session (their reply is dropped if the stream is gone; the record answers the replay); queries and log readers are cancelled with it. | The Control Plane may refuse the session before `Welcome`; snapshots are upserted, so re-sending unacknowledged entries is harmless. |
| 29 | Lagged marker. | Each log stream buffers 256 KiB (`SessionConfig::log_buffer_bytes`) and drops its **oldest** lines on overflow; the next `LogChunk.dropped` carries the count. A line longer than a chunk is truncated to 64 KiB. Reusing an open `stream_id` ends both streams (`LogEnd` with `Invalid`); `CloseLogs` ends a stream without `LogEnd`; an `OpenLogs` beyond `MAX_LOG_STREAMS` gets `LogEnd` with `Unavailable`. | Dropped lines then always precede the chunk that reports them, and readers never wait for the transport. |
| 30 | Reconnect with `monitor::Backoff` "with jitter". | `Backoff` (domain) has no jitter; the session shifts each wait by up to ±20 % and resets the backoff once a session is welcomed. | Keeps the domain backoff deterministic. |
| 31 | `CommandExecutor::prune_periodically` (unit 6) unscheduled. | `Session::run` runs it beside the connection loop (`SessionConfig::prune_interval`, hourly). | The session lives as long as the remote agent. |
| 32 | Tests over `tokio::io::duplex` with paused time. | The dial is a `Dial` trait returning a tonic `Channel` (tests use `Endpoint::connect_with_connector` over a duplex; unit 10 plugs mTLS in the same way). `zefir-agent` enables tonic's `channel` feature (adds `hyper-timeout` to the lockfile); its tests also enable `server` and `router` and use `hyper-util` and `tempfile`. The session tests run in real time with millisecond intervals and bounded waits, on a file `agent.db` in a temporary directory with one connection. | sqlx's pool timeouts run on tokio time while SQLite works on its own thread, so paused time would fire them; a session that ends cancels its queries and sqlx discards the cancelled connection, which for an in-memory pool is the whole database. |
| 33 | Domain port `NodeRepository`; `nodes` changes in unit 9's migration 0007. | Unit 8 adds a minimal `NodeRepository` (`insert`, `get`, `record_seen`, `record_disconnected`) returning a new `NodeRecord` (node, status, `last_seen_at`), and `SqliteNodeRepository` over the existing `nodes`/`node_tags` tables of migration 0001; no migration. `record_seen`/`record_disconnected` are single `UPDATE … RETURNING` statements that mirror `NodeStatus::connected`/`disconnected`. | Liveness needs the table now and it already has `status` and `last_seen_at`; the atomic update never writes a concurrently revoked node back online. Unit 9 extends the port with the 0007 columns. |
| 34 | Node identity "only from the certificate". | `fleet::Authenticate` resolves the node from the connection's `tonic::Extensions` (the tests' duplex IO implements `Connected` with the node id); unknown and revoked nodes get `PERMISSION_DENIED`. The certificate-based implementation (fingerprint lookup) comes with units 10 and 13. | Keeps the server transport-neutral like the agent's `Dial` (#32); `Hello` still carries no identity. |
| 35 | `DesiredSnapshot` "after each `Hello` and on intent change". | An optional `fleet::DesiredSource` sends a complete snapshot right after each `Welcome`; none is wired yet. Pushes on intent and secret changes (#9) stay with unit 16. | Which services a node receives depends on placement (units 15–16). |
| 36 | Only `deploy`'s disconnect behavior is specified. | `RemoteAgent` fails every call at once while the node has no session ("node `<name>` is offline"). Other commands wait up to `FleetConfig::command_timeout` (2 min) and are re-sent with the same command id on the node's next session if the stream drops before the reply; `deploy` is never re-sent and waits up to `deploy_timeout` (1 h); queries wait `query_timeout` (10 s). `Command.deadline` carries these limits (the agent does not enforce it). | Puts the agent's at-most-once execution (#21) to use across reconnects; matches decision 3 for offline nodes. |
| 37 | Liveness written to `nodes.status`/`last_seen_at`. | `online` and `last_seen_at` on the Control Plane clock at `Hello` and every heartbeat; `offline` when the stream ends or sends nothing for `idle_timeout` (30 s). A new session of a node closes the old one, which then does not mark the node offline. Heartbeats, metrics and monitor events are also forwarded to the `MonitoringHub` under the node's name. Nodes left `online` by a crashed Control Plane stay so until unit 9 resets them at startup. | Agent clocks may be skewed; HTTP/2 keepalive comes with the listener (unit 10). |
| 38 | "The CP upserts snapshots." | `ProgressSink` uses the existing ports: an unknown release or deployment is inserted (`deployments.node_id` stays NULL until units 9/17), a finished deployment never changes, events are appended once (identified by status, message and time), `deployed_at` and the digest are set once. Only a storage-backend failure withholds the `Ack` (the session ends and the node re-sends); any other failure (a deleted service...) is logged and acknowledged (`SnapshotOutcome::Rejected`). The deploy alert is raised when a snapshot first shows the deployment failed, through the new `MonitoringHub::deploy_failed_on(node, …)`; it counts as rolled back when another release is live. | Duplicates and reordering stay harmless without a new upsert port; a snapshot that can never be recorded must not block the outbox. |
| 39 | Not specified. | Each remote log stream buffers 64 chunks for its reader; when full, chunks are dropped. Lines dropped on the node (`LogChunk.dropped`) or here become one stderr line `[zefir] N log lines dropped: …` before the next lines. Dropping the stream sends `CloseLogs`; a session drop ends it with `Unavailable`. | A slow HTTP client must never block the session; `LogLines` has no lag variant. |
| 40 | Refuse another major version. | The first component of `Hello.agent_version` must equal that of `FleetConfig::version` (the Control Plane crate version); an unparseable version is refused. `Hello` must arrive within 10 s (`DEADLINE_EXCEEDED`). `Enroll` and `RenewCertificate` answer `UNIMPLEMENTED` until M6b. `FleetServer::disconnect` (revocation, unit 13) and `shutdown` close sessions. | The protocol's versioning rule needs a comparable version; a stream that never says `Hello` must not hold a connection. |
| 41 | Contract suite runs "every `NodeAgent` behavior". | `tests/node_agent_contract.rs` covers deploy success and failure, start/stop/restart/sync_route, remove, `NotDeployed`, logs and the errors without monitor or shedder; `recover` is left out (the remote agent recovers only deployments it knows, #23, and the Control Plane only recovers the local node). The fleet tests share `tests/support`: `cp.db`/`agent.db` files in temporary directories (#32), gated proxy and prober doubles, and a duplex "network" whose connections carry the node id. `tonic` (no transport feature) becomes a regular dependency of `zefir-control`; its tests add `zefir-agent/test-support`, tonic `server`/`channel`/`router` and `hyper-util`. | The gates stop a deployment at its probe and a command at its route publication, so a Control Plane restart and a re-sent command are deterministic. |
| 42 | Migration `0007_fleet.sql` also covers `enroll_tokens` (`tags`, `node_id`), the `pki` table and `deployments.rollout_id`. | 0007 only changes `nodes` (`local`, `agent_version`, `cert_not_after`, `prev_cert_fingerprint`, `prev_cert_not_after`; unique indexes on one local node and on both fingerprints) and `deployments` (the lock index, an index on `(node_id, started_at)`). `enroll_tokens`, `pki` and `rollout_id` come in their own migrations with units 12/13 and 17. | Columns are designed with the code that writes them; sqlx migrations cannot be edited once applied. |
| 43 | `deployments.node_id` "backfilled to the local node". | The domain `Deployment` gains `node_id: Option<NodeId>`. It is not in the protocol nor in the outbox snapshot (decoded as `None`; the `ProgressSink` sets the sending node), and `agent.db` gets migration `0006_deployment_node.sql` (a NULL `node_id` column) so one `SqliteDeploymentRepository` still serves both databases. | A node is identified by its session, never by what it sends; the column keeps the shared repository. |
| 44 | Lock index `ON deployments(service_id, node_id)`. | `deployments_one_active_per_service_node ON deployments (service_id, ifnull(node_id, ''))`. The use case keeps its per-service `409` check until fan-out (unit 17). | NULLs are distinct in a unique index: deployments without a node (before the local node adopts them) keep one lock per service. |
| 45 | `NodeRepository` extended with the 0007 columns. | `NodeRecord` gains `local`, `agent_version`, `certificate` and `previous_certificate` (`NodeCertificate { fingerprint, not_after }`, both columns or neither); the port gains `record_version`, `reset_online` and `register_local`, which creates or renames the local row, marks it online with the Control Plane's version and, in the same transaction, assigns node-less deployments to it. `Repositories` gains `nodes`. | The backfill is atomic with the registration and needs no `DeploymentRepository` method the agent's decorator would have to forward. |
| 46 | `ControlPlane` replaces its `Option<Arc<dyn NodeAgent>>` with a `Fleet`. | `ControlPlane::new` takes no agent; `start_fleet(Option<LocalAgent>)` (startup, before `recover`) resets nodes left `online`, registers the local node and adds it to the `AgentDirectory` (`fleet()`). Every node-less operation targets `AgentDirectory::default_node` (decision 1: the local node, otherwise the only node); with several remote nodes and no local one it answers `409` "specify a node" until unit 18. Remote nodes join the directory in unit 10. | One startup step owns the order (reset, then register); tests attach their fake agent the same way. |
| 47 | Deploy alerts of remote nodes come from the sink. | The deploy task raises the alert from `NodeAgent::deploy`'s result only when the target is local. `ProgressSink::apply` takes the node id, records it on every deployment and rejects (logs, acknowledges) a snapshot of a deployment recorded on another node. | No double alert; a node cannot rewrite another node's history. |
| 48 | Not specified. | `FleetServer` refuses a stream authenticated as the local node (`PERMISSION_DENIED`) and records `Hello.agent_version` before the session is registered. The local node stays `online` after a clean shutdown until the next startup resets it. | The local node's agent is embedded; the version is visible as soon as the node is. |
| 49 | Not specified (known risk of unit 4). | `SqliteOutboxRepository::append` runs in a `BEGIN IMMEDIATE` transaction. | It reads the outbox size before writing: a deferred transaction failed with `SQLITE_BUSY` without waiting when another connection of the WAL `agent.db` wrote in between, and the monitor event being appended was lost. |
| 50 | `[grpc]` listener with tonic + rustls. | `zefir_control::grpc::serve_grpc` accepts TCP itself, runs each tokio-rustls handshake off the accept loop (at most 64 at once, 10 s each) and hands the streams to tonic's `serve_with_incoming_shutdown`; requests carry a `TlsConnectInfo` (peer address, leaf certificate). tonic's TLS features stay off; `zefir-control` gains tonic `server`/`router` and `tokio-rustls` as regular dependencies. Shutdown closes every session (`FleetServer::shutdown`); a listener failure shuts the Control Plane down. | TLS 1.3 only and the aws-lc-rs provider are set explicitly; the authenticator needs the certificate in the request; a silent client must not block other handshakes. |
| 51 | Certificate parsing and fingerprints in unit 12's `pki` feature. | A new default `tls` feature of `zefir-adapters` (`rustls`, `x509-parser`, `sha2`, `hex`): `TlsFiles` builds both ends' rustls configurations from PEM files (TLS 1.3, ALPN `h2`, only the fleet CA as trust anchor; client certificates optional at the TLS layer and verified against the CA when presented), plus `fingerprint`, `not_after` and `certificate_identity`. A private key file with any group or other permission is refused. `rustls`, `tokio-rustls` (aws-lc-rs) and `x509-parser` become workspace dependencies. | Manual PKI already needs the fingerprint and expiry of operator certificates; both binaries load the same files. Unit 12 adds CA generation and CSR signing next to it. |
| 52 | Certificate-based `Authenticate` with units 10 and 13. | `grpc::CertificateAuthenticator`: no client certificate → `UNAUTHENTICATED`; the leaf's SHA-256 is looked up with the new `NodeRepository::find_by_fingerprint` (current or previous certificate); unknown → `PERMISSION_DENIED`; `NodeRecord::authenticates(fingerprint, now)` (domain) refuses revoked nodes and expired certificates, the current one included (on the Control Plane clock). A fingerprint claimed by two nodes is `Corrupt`. | Identity only from the certificate; the expiry rule is pure and tested in the domain. |
| 53 | Operator registers a node (manual PKI); mechanism not specified. | `zefir-control node add --name N --cert node.pem [--tag T]…` → `ControlPlane::add_node` (refuses an expired certificate; `Conflict` on a taken name or certificate; audited `node.add`) → new `NodeRepository::insert_with_certificate`, reading the fingerprint and expiry from the PEM. Remote nodes join the `AgentDirectory` only at startup (`ControlPlane::attach_remote_nodes`, every non-local, non-revoked row, through the new `NodeRepository::list`): restart `serve` after `node add`. Renewal and revocation are manual SQL until M6b (`docs/multi-server.md`); a revoked node is refused on its next connection, but an open session lasts until the restart. | The smallest mechanism that keeps the private key on the node and needs no new API; enrollment, live attachment and `DELETE /nodes/{node}` come with unit 13. |
| 54 | `zefir-agent run --config /etc/zefir/agent.toml`. | `remote::AgentConfig`: the flat `zefir.toml` layout of the node keys plus `data_dir` and `[control_plane]` (`url`, required `https://host[:port]`, port 8444 by default; `ca_file`, `cert_file`, `key_file` defaulting to `<data_dir>/tls/{ca.pem,node.pem,node.key}`); `ZEFIR_DATA_DIR`, `ZEFIR_CONTROL_PLANE_URL` and the node variables. The node key is `<data_dir>/node.key` (master-key format, created `0600` on first start). The binary wires `StreamLink` → `OutboxDeploymentRepository` on `link.outbox()` → `NodeRuntime::build_on` (new: shares the opened `agent.db` pool; `AGENT_DB_CONNECTIONS` is public) → `recover_interrupted` → `Session` with `remote::TlsDial`. | One `agent.db` pool for every writer; the TLS files are loaded (and the certificate fingerprint logged) before Docker or the database are touched. |
| 55 | HTTP/2 keepalive on both sides. | Pings every 30 s with a 20 s timeout on both ends (`grpc::KEEPALIVE_*`, `remote::KEEPALIVE_*`), the agent's also while idle; `TCP_NODELAY` on both; a 10 s connect timeout on the agent. Not configurable. | Session heartbeats (5 s) already carry liveness; keepalive only drops half-open connections. |
| 56 | `[grpc] listen` (default `:8444`). | `Config.grpc: Option<GrpcSection>` (`listen` default `0.0.0.0:8444`, `cert_file`, `key_file`, `client_ca_file`, all files required, no plaintext mode); any `ZEFIR_GRPC_*` variable enables it. Without it nothing changes. The fleet server uses `FleetConfig::default()` and no `DesiredSource` yet. | Mirrors `[tls]`; the desired-state push stays with unit 16 (#35). |
| 57 | Verification: mTLS tests over `127.0.0.1:0` with an rcgen PKI. | `tests/grpc_tls.rs` covers a full session (real `Session` + `TlsDial`, a command answered by the node), no client certificate, an unknown fingerprint, a revoked node, the previous certificate until it expires, a foreign CA (handshake refused), an agent pinning another CA, and shutdown. Enrollment-related cases (wrong pinned CA fingerprint at enroll, rotation) stay with units 13–14. Test support gains `Cp::fleet_server` and `RemoteNode::start_with_dial`. | The rest of the list needs enrollment and rotation. |
