# Zefir — Self-hosted Server Manager (Rust + SQLite + Caddy)

## Context

`zefir` is a greenfield repo (only `.agents/skills` and `skills-lock.json`). Goal: a lightweight PaaS-like manager for VPS fleets that replaces hand-written Caddyfiles, SSH deploys, and Prometheus/Grafana with one Rust tool:

- GitHub Actions → signed webhook → zero-downtime blue-green deploy with automatic rollback.
- Encrypted secrets, image pruning, Docker network isolation, Caddy-managed domains + TLS.
- Priority Shedding (tiered service stopping with hysteresis) to protect small VPSs.
- Native metrics, active healthchecks, heartbeat, Telegram/Discord/Slack alerts.
- Hub & Spoke: Control Plane (dashboard, API, history, alerts) + tiny autonomous Agent per VPS.
- Dashboard: **SvelteKit SPA (adapter-static) embedded in the Control Plane binary**.

Key principle: **the Agent owns runtime truth and keeps working alone; the Control Plane owns intent and history.** Phase 1 ships "all-in-one" mode (CP + embedded agent in one process) on the same protocol that Phase 2 uses remotely — so multi-server is a deployment change, not a rewrite.

## Architecture

### Hexagonal Cargo workspace

```
zefir/
├── Cargo.toml                    # workspace, shared lints (clippy pedantic), deps
├── crates/
│   ├── zefir-domain/             # pure: entities, state machines, policies (no I/O)
│   │   ├── deploy/               # DeployStateMachine, RollbackPolicy
│   │   ├── shedding/             # Tier, HysteresisController, ShedPlan
│   │   ├── health/               # Probe spec, CrashLoopDetector
│   │   └── ports.rs              # traits: ContainerRuntime, ProxyGateway, MetricsSource,
│   │                             #   SecretCipher, Notifier, Clock, Repositories
│   ├── zefir-proto/              # tonic/prost gRPC: AgentService (bidi stream), messages
│   ├── zefir-adapters/
│   │   ├── docker/  (bollard)    # ContainerRuntime: run/stop/networks/logs/stats/events/prune
│   │   ├── caddy/   (reqwest)    # ProxyGateway via Admin API (localhost:2019)
│   │   ├── procfs/  (procfs)     # host CPU/RAM/disk/net
│   │   ├── sqlite/  (sqlx)       # repositories + migrations
│   │   ├── crypto/               # XChaCha20-Poly1305 envelope encryption
│   │   └── notify/               # telegram, discord, slack, external heartbeat
│   ├── zefir-agent/              # lib + bin: reconcilers, deployer, shedder, prober, CP client
│   ├── zefir-control/            # lib + bin: axum API, webhooks, auth, agent registry, alerts,
│   │                             #   serves embedded dashboard (rust-embed); `--with-agent` mode
│   └── zefir-cli/                # clap: deploy, rollback, logs -f, ps, start/stop/restart, nodes
├── web/                          # SvelteKit + adapter-static → built into zefir-control
└── deploy/                       # install.sh (onboarding), systemd units, caddy bootstrap
```

Domain logic (deploy state machine, hysteresis, crash-loop detection) is pure and unit-tested with fake ports + injectable `Clock`. Adapters are thin and integration-tested.

### Runtime topology

```
GitHub Actions ──HMAC webhook──▶ Control Plane (axum :8443, SQLite cp.db, dashboard)
                                       ▲  gRPC bidi stream over mTLS (agent dials OUT)
                      ┌────────────────┴───────────────┐
                 Agent (VPS 1)                     Agent (VPS N)
          agent.db (local desired state,     Docker socket · Caddy Admin API
          encrypted secrets cache, rules)    (localhost only) · /proc
```

- **Agent ↔ CP**: single tonic bidi stream. CP → Agent: `Deploy`, `Rollback`, `ContainerAction`, `UpsertService`, `StreamLogs`, `UpdateShedRules`. Agent → CP: `Heartbeat` (5s), `MetricsSnapshot` (15s), `Event` (deploy progress, health change, shed on/off, crash loop), `LogChunk`. Commands carry an idempotency `command_id`; agent persists last-applied IDs.
- **Autonomy**: agent stores desired state + shed rules + encrypted secrets in `agent.db`; on CP loss it keeps proxying, probing, shedding, and buffers events (bounded queue in SQLite) to flush on reconnect.

## Feature design

### 1. Deploys & CI/CD
- **Webhook** `POST /api/v1/hooks/deploy/{service}`: HMAC-SHA256 over `timestamp + body` (`X-Zefir-Signature`, `X-Zefir-Timestamp`), 5-min window, nonce table for replay protection, constant-time compare (`subtle`). Payload: `image`, `tag`/`digest`, optional `targets` (tags/nodes). Ship a reusable GitHub Action / curl snippet in docs.
- **Deploy state machine** (domain, persisted per step so a crashed agent resumes/cleans up):
  `Queued → Pulling → Migrating? → StartingCandidate → Probing → CuttingOver → Draining → Succeeded`, any failure → `RollingBack → Failed`. One active deploy per service (lock row).
- **Blue-green**: candidate container `svc-<name>-<shortsha>` on the same networks, distinct name/IP; readiness = N consecutive successes (default 3) of HTTP/TCP probe within timeout.
- **Migrations**: optional ephemeral container (same image, `migrate_cmd`, same secrets/networks) run before cutover; non-zero exit aborts.
- **Atomic cutover**: Caddy route per service with `@id: zefir-svc-<name>`; `PATCH /id/zefir-svc-<name>/handle/0/upstreams` → new upstream. Caddy keeps in-flight connections on the old upstream.
- **Drain**: `docker stop` with configurable grace (SIGTERM, default 20s), then remove.
- **Rollback**: auto on probe failure (candidate discarded, old untouched). Manual: redeploy `previous_release` image digest (releases table keeps last K=5 per service).
- **Secrets**: stored encrypted (XChaCha20-Poly1305, per-row nonce, master key from `/etc/zefir/master.key` 0600 or env). Decrypted only at container-create time; never logged; API returns masked values. Sent to agents only over mTLS; agent cache re-encrypted with node key.
- **Prune**: after each successful deploy + daily cron: remove dangling images and images not referenced by the last K releases.

### 2. Priority Shedding
- `Tier::{Critical, Normal, Expendable}` per service.
- `HysteresisController` (pure): sliding window samples (1s) for RAM and CPU; states `Normal → SheddingT3 → SheddingT2 → Recovering`. Trigger: e.g. RAM > 85% sustained 60s → stop T3; > 95% sustained 30s after T3 shed → stop T2. Recover: < 65% sustained 5 min + cooldown since last action → restart T2 then T3, one service at a time with re-evaluation between steps (staggered to avoid re-triggering).
- Shed services are marked `shed=true` so reconcilers/healthchecks don't "fix" them and Caddy route returns 503 maintenance.
- Config per node (defaults) overridable in dashboard; runs fully on agent.

### 3. Monitoring & Alerts
- **Host metrics**: `procfs` (CPU from `/proc/stat` deltas, `/proc/meminfo`, `statvfs` for disk, `/proc/net/dev`). **Container metrics**: bollard stats stream. In-memory ring buffer (last 1h at 5s) + 1-min rollups in SQLite (7-day retention, configurable).
- **Healthchecks**: per-service HTTP (status/latency) or TCP probes with interval/timeout/threshold; 3 failures → `Unhealthy` event (optionally auto-restart).
- **Crash loop**: Docker events stream; ≥ N restarts in window → `CrashLoop` alert.
- **Heartbeat**: agent→CP every 5s (CP alerts after 3 missed). CP (or agent in all-in-one mode) pings external URL (Healthchecks.io / Cloudflare Worker) every 30s.
- **Notifiers**: `Notifier` port with Telegram, Discord, Slack adapters; dedupe + per-alert-key rate limit; alerts for: service down / crash loop, node heartbeat lost, disk > 85%, shedding on/off (listing paused services), deploy failed/rolled back.

### 4. Network, Domains, SSL
- Caddy runs as a container (`zefir-caddy`) on network `zefir-edge`, Admin API bound to `127.0.0.1:2019` only (or unix socket). Agent bootstraps base JSON config on startup and reconciles routes from desired state (idempotent, Caddy is a cache of agent state).
- Domains per service → Caddy route + automatic Let's Encrypt (ACME email config). Upstream by container name on `zefir-edge`.
- **Isolation**: per-project network `zefir-p-<project>` (bridge); services with `expose=false` (DBs) only join project network, never `zefir-edge`, never publish host ports. Option for `internal: true` networks (no egress).

### 5. Daily operations
- **Logs**: bollard `logs(follow)` → agent `LogChunk` stream → CP → WebSocket to dashboard / CLI (`zefir logs -f api --node prod-1`).
- **Control**: start/stop/restart/force-redeploy via API, CLI, dashboard.
- **Auth**: dashboard admin user (Argon2id + HttpOnly session cookie, CSRF token), scoped API tokens for CLI/CI; audit log table of all mutations.

### 6. Multi-server (Phase 2)
- **Onboarding**: dashboard generates single-use token (hashed, 15-min TTL). `curl https://cp/install.sh | sh -s -- --token=XYZ --cp=https://cp` installs binary + systemd unit; agent generates keypair + CSR, exchanges token for cert signed by CP's internal CA (`rcgen` + `rustls`), then all traffic uses mTLS. Cert rotation before expiry.
- **Placement**: nodes have tags (`prod`, `arm64`, …); services have `placement` (node id or tag selector); webhook `targets` override. CP fans out deploy commands and aggregates status.
- **Unified view**: fleet dashboard (CPU/RAM/disk per node), cross-node log streaming by service name.

## Data model (SQLite, sqlx migrations, WAL mode)
CP: `users, api_tokens, nodes, node_tags, projects, services, service_domains, service_probes, secrets, releases, deployments, deployment_events, shed_rules, alert_channels, alerts, metric_rollups, audit_log, webhook_nonces, enroll_tokens`.
Agent: `desired_services, secrets_cache, shed_state, applied_commands, outbox_events, metric_rollups`.

## Delivery roadmap
| Milestone | Scope |
|---|---|
| M0 | Workspace, lints, CI (fmt/clippy/test), domain crate skeleton + ports, sqlx migrations |
| M1 | Docker + Caddy adapters; manual service create/start/stop; domains + TLS; network isolation |
| M2 | Webhook + blue-green deploy + rollback + secrets + prune (all-in-one mode) |
| M3 | Metrics, healthchecks, crash loop, notifiers, external heartbeat |
| M4 | Priority Shedding |
| M5 | Dashboard (SvelteKit): services, deploys, secrets, logs, metrics, shedding, alerts; CLI |
| M6 | Phase 2: gRPC/mTLS remote agents, onboarding script, tags/placement, fleet view |

Each milestone is a separate work-unit/PR chain; M0–M5 run CP with embedded agent over an in-process channel implementing the same proto service.

## Key crates
`tokio, axum, tower-http, tonic/prost, rustls/rcgen, bollard, reqwest, sqlx (sqlite), procfs, chacha20poly1305, argon2, hmac/sha2/subtle, rust-embed, clap, tracing, serde, thiserror/anyhow`; tests: `mockall`, `proptest` (hysteresis), `testcontainers`/real Docker for adapters.

## Verification
- **Unit**: domain state machines with fake ports + fake clock (deploy success/failure/rollback paths, hysteresis no-flap property tests, crash-loop windows, HMAC replay rejection).
- **Integration** (requires Docker): spin Caddy + sample `traefik/whoami`-style image; assert route creation, TLS internal issuer, cutover.
- **Zero-downtime E2E**: run `hey`/`oha` load against the domain during a deploy → assert 0 non-2xx; deploy a broken image → assert auto-rollback and v1 still serving.
- **Shedding E2E**: memory-hog T3 container + lowered thresholds → assert T3 stopped, alert sent, restored after recovery window.
- **Autonomy**: kill CP mid-operation → traffic and shedding continue; events flushed on reconnect.
- **Security**: `cargo audit`, OWASP checklist on webhook/auth/secrets; verify secrets never appear in logs/API responses.

## Deviations

Recorded while implementing M0 and M1.

| # | Plan | Implemented | Why |
|---|---|---|---|
| 1 | Caddy route `@id: zefir-svc-<name>` | `zefir-svc-<project>--<service>` | Service names are only unique within a project. |
| 2 | Containers named `svc-<name>-<shortsha>` | `zefir-<project>--<service>[-<instance>]` | Project-scoped, prefixed names; the `-<instance>` suffix is reserved for blue-green candidates (M2). Names are built by `ResourceNaming`. |
| 3 | Free-form names | Slugs of at most 20 chars, `--` forbidden | `--` is the project/service separator, and container names must stay valid 63-char DNS labels because Caddy dials upstreams by container name. |
| 4 | `PATCH /id/zefir-svc-<name>/handle/0/upstreams` | Same path, verified against Caddy 2.11; preceded by `GET /id/<id>/handle/0` | The first handler is a `static_response` while a service is stopped or shed, which has no `upstreams`; the gateway reports that as a 409 instead of a confusing Caddy error. |
| 5 | Admin API on `127.0.0.1:2019` | TCP or Unix socket (`AdminEndpoint`); Unix socket recommended | When Caddy runs in a container, a TCP admin listener must bind `0.0.0.0` inside the container to be reachable through a published port, which also exposes it to every container on `zefir-edge`. See `docs/networking.md`. Packaging Caddy with a shared admin socket is installer work (M2). |
| 6 | `expose=false` flag | `Exposure::{Internal, Public { port }}` | Makes "a public service always has a port" and "internal services have no domains" type-level/validated invariants. |
| 7 | Caddy server listens on `:80/:443` | Listens on `:443` | Caddy's automatic HTTPS adds the `:80` HTTP→HTTPS redirect listener itself. |
| 8 | — | MSRV 1.94 | Required by `sqlx` 0.9. |
| 9 | — | Async ports use `async-trait` | Use cases hold ports as `Arc<dyn Port>`; native `async fn` in traits is not object-safe yet. |
| 10 | — | Plain env vars and secret references stored as JSON columns of `services` | Avoids two extra tables for small, always-loaded-together lists; the planned table list is otherwise unchanged. |
| 11 | — | `ServiceDefinition.secrets` carries decrypted values | The agent use cases never decrypt; the caller resolves secrets through `SecretCipher` (M2). |
| 12 | — | `ContainerRuntime::events` replays from the call time | Docker event streams start on first poll; `since` is pinned so no event is lost between subscribing and polling. |
| 13 | — | `zefir-adapters` feature `test-support` | Shares the Docker/Caddy test harness (scoped `zefir-test-*` resources, cleanup, HTTPS client) between crates. |

Recorded while implementing M2.

| # | Plan | Implemented | Why |
|---|---|---|---|
| 14 | Webhook `POST /api/v1/hooks/deploy/{service}` with a nonce table | `…/hooks/deploy/{project}/{service}`; the signature itself is the nonce; per-service secrets sealed in a new `service_webhooks` table | Service names are only unique per project. Signatures are unique per (timestamp, body), so no extra header is needed. HMAC needs the plaintext secret, so it is sealed (not hashed). |
| 15 | Blue-green candidate `svc-<name>-<shortsha>` | `zefir-<project>--<service>-<10 hex of the deployment id>`; the live container is recorded in a new agent table `service_instances` | Every container name is distinct, so the agent needs a record of which one is live (updated at cutover, used by recovery and start/stop/restart). |
| 16 | Agent `desired_services` holds the node's desired state | Not used yet: in all-in-one mode the agent receives definitions from the Control Plane in-process and persists deployment steps in `cp.db` through `DeploymentRepository` | Avoids duplicating intent while both run in one process. The agent-side copy and outbox arrive with remote agents (M6). |
| 17 | "Releases table keeps last K=5" | Releases are recorded when a deployment is queued; `deployed_at` and `digest` (new columns) mark rollback targets. The last K deployed releases are the rollback targets and their images are never pruned; release rows are kept as history | `deployments.release_id` references releases, so deleting rows would delete history. |
| 18 | `Queued` waits for the service's deploy lock | A second deployment while one is active is refused with `409` | Simpler and explicit for CI; queueing behind a running deploy can be added later. |
| 19 | Prune "images not referenced by the last K releases" via label filters | Release images are pruned by the exact references Zefir recorded (never forced, never in use, never retained by any service); dangling images are pruned with the `dev.zefir.managed=true` label filter | Registry images carry no Zefir labels; recorded references are the only safe ownership signal. |
| 20 | Deviation 11 (`ServiceDefinition.secrets` holds plaintext) | Reversed: definitions carry **sealed** secrets and the agent decrypts them only while building a container environment | Matches "decrypted only at container-create time" and keeps plaintext out of the Control Plane's request path. |
| 21 | Readiness = N successes of the service probe within a timeout | Same, but the probe *interval* during deploys is a deploy option (default 1 s); public services without a probe get a TCP probe on their port; internal services without a probe only need to keep running. A 2 s `drain_delay` precedes `SIGTERM` | The probe's own interval is the M3 health-check interval (default 5 s), too slow for deploys. The delay lets requests already proxied to the old container finish. |
| 22 | Agent ↔ CP over an in-process channel implementing the proto service (M0–M5) | A Rust trait seam, `zefir_control::agent::NodeAgent`, with `InProcessAgent` | `zefir-proto` is still a placeholder; the trait keeps use cases independent of transport until M6 maps it to gRPC. |
| 23 | Caddy Admin API on `127.0.0.1:2019` or a Unix socket | A Unix socket is the default (`/run/zefir/caddy/caddy-admin.sock`, integration-tested); a TCP admin URL is refused unless it is loopback `http://` | Closes the M1 gap: a TCP admin listener inside the Caddy container is reachable from `zefir-edge`. |
| 24 | Zero-downtime E2E with `hey`/`oha` | Rust test with concurrent HTTP/2 keep-alive clients asserting zero failed requests | Caddy 2.11 resets a few in-flight **HTTP/1.1** connections on every configuration reload (measured; unrelated to Zefir's switch). Documented in `docs/deployments.md`. |
| 25 | — | `ContainerSpec.mounts` (infrastructure only), `ContainerRuntime::{wait_container, image_digest, remove_image}`, `ContainerInfo.addresses`, and a `Prober` port | Needed for migrations, digest-pinned rollbacks, pruning, the Caddy socket, and probing candidates by address before they get traffic. |
| 26 | API with auth, users and audit log | Bearer API tokens (SHA-256 hashed, optional expiry) over plain HTTP on loopback by default | Users (Argon2id), sessions, scopes, the audit log and a TLS listener come with the dashboard (M5); until then the API is fronted by a TLS proxy. |
| 27 | — | The standalone `zefir-agent` binary stays a stub | All-in-one mode runs the agent inside `zefir-control serve --with-agent`; the standalone agent needs the M6 protocol. |

Recorded while implementing M3.

| # | Plan | Implemented | Why |
|---|---|---|---|
| 28 | `procfs` crate for host metrics | Direct `/proc` parsing (pure, fixture-tested parsers) plus `rustix::fs::statvfs`; the `/proc` root is configurable | Four small files need no extra dependency, and `rustix` keeps `unsafe` out of the workspace. A configurable root lets a containerized Zefir read the host's `/proc`. |
| 29 | `Notifier` port, one adapter per service, plus a `heartbeat` channel kind | `Notifier::send(&ChannelConfig, &Alert)` with one `HttpNotifier` for Telegram, Discord and Slack; the external heartbeat is configuration (`[heartbeat]`) behind a separate `HeartbeatPinger` port; channels gain `min_severity` and a non-secret `summary` | Channels are data (created through the API), so the adapter dispatches on the sealed configuration. A dead man's switch is not an alert destination. |
| 30 | M0 `alerts` / `alert_channels` tables | Replaced (never written to) by migration `0005_alerting.sql`: alerts carry kind, fingerprint, node **name**, denormalized service, notification and suppression state; channels carry `key_id`, severity and summary | History must survive service deletion, and the `nodes` table is only populated by enrollment (M6). |
| 31 | 1-minute rollups in `cp.db` and `agent.db` | Rollups only in `agent.db`; the API queries the agent (`NodeAgent::{metrics, health}`) | The agent owns runtime truth; `cp.db.metric_rollups` stays for fleet aggregation (M6). |
| 32 | Agent → CP `Heartbeat`, `MetricsSnapshot` (15 s), `Event` over the proto stream | Rust traits `ControlLink` (heartbeat, event, metrics) and `WorkloadSource` (services to run), implemented in-process by `MonitoringHub` and `RepositoryWorkloads`; snapshots are pushed every sample (5 s) | Same reasoning as deviation 22; M6 maps both traits onto the gRPC stream. Liveness is tracked in memory (`nodes.last_seen_at` is written with remote agents). |
| 33 | "≥ N restarts in window → CrashLoop" | ≥ N `die` events in the window that are **not** preceded by a `kill`/`stop` of the same container within 30 s; the loop ends after a full window without a crash | Docker emits no event for policy restarts, and Zefir's own stops, restarts and drains also produce `die`. |
| 34 | Dedupe and rate limits per alert key | `AlertManager` in memory (dedupe by fingerprint, cooldown, rate limit, resolution); on startup open alerts are closed instead of restoring that state | Conditions are re-detected from scratch after a restart (health starts `unknown`), so restored state could never resolve. |
| 35 | Alerts: service down / crash loop, heartbeat lost, disk, shedding, deploy failed/rolled back | Also `service_restarted` (auto-restart) and `test`; `deploy_failed` when nothing was live, `deploy_rolled_back` when a previous release kept serving; `shedding` and `MonitorEvent::Shedding` are defined for M4 | Distinguishes an outage from a harmless failed rollout. |
| 36 | Health checks on every service | Public services without a probe get a TCP probe on their port; internal services without a probe are not checked; services mid-deploy are skipped and start over from `unknown` | There is nothing to probe on an internal service without a port. |
| 37 | Live data for the dashboard (WebSocket) | Server-Sent Events at `GET /api/v1/events` (bearer token) | One-way push needs no WebSocket; browsers' `EventSource` cannot send headers, which dashboard sessions (M5) solve. |

Recorded while implementing M4.

| # | Plan | Implemented | Why |
|---|---|---|---|
| 38 | Sliding window of 1 s samples for RAM and CPU | The shedder consumes the monitor's samples (`sample_interval_secs`, 5 s) through an in-memory `watch` channel; "sustained" means every sample above the level since the first one (a single dip restarts the measurement) | No second poll of `/proc`; continuity is simpler to reason about and more conservative than an average. |
| 39 | Cooldown "since last action" before recovering | One `cooldown` between **any** two phase changes (escalation to tier 2 included) plus a separate `stagger` between restores; `Recovering → Normal` once nothing is shed and the cooldown elapsed; pressure above the recovery level halts restores, a sustained tier 3 trigger re-sheds | Makes "at most one transition per cooldown window" a provable property (`proptest`). Escalation is therefore delayed by the cooldown (documented in `docs/shedding.md`). |
| 40 | Shed services marked `shed=true` (the `services.shed` column of `cp.db`) and shed rules in `cp.db.shed_rules` | The agent owns the shed list, pins, pause flag and policy override in `agent.db.shed_state` (migration `0004` adds columns); `cp.db.services.shed` and `shed_rules` are not written. The API reports `shed` from the agent, and the monitor sees it through a shed-aware `WorkloadSource` | The agent owns runtime truth and must keep shedding without the Control Plane; a mirrored flag would race. `shed_rules` stays for fleet-wide defaults (M6). |
| 41 | Per-node defaults "overridable in dashboard" | `[shedding]` configuration (+ `ZEFIR_SHEDDING_*`) overridden by `PUT /api/v1/shedding/policy`, reverted by `DELETE`; also `POST /shedding/{release-all,pause,resume}` and `GET /shedding/status` | The dashboard (M5) will use these endpoints. `resume` and `DELETE` were added so every action can be undone. |
| 42 | Within a tier, "configured weight, then largest memory first" | Largest container memory (`memory_usage_bytes` from the latest sample) first, then project/service name | Services have no weight field; adding one needs a schema and API change without a concrete use yet. |
| 43 | Trigger on RAM and CPU | A tier triggers on memory **or** CPU above its level; calm needs memory **and** CPU below the recovery levels; tier 2's CPU level defaults to `100` (never) | CPU bursts are common and do not kill processes the way memory exhaustion does. |
| 44 | — | A deploy of a shed service is refused with `409` (the agent also fails such a deployment as a race guard); a manual start/restart releases the service and pins it until the controller is back to Normal; a manual stop or removal forgets it | Deploying would either resurrect the service behind shedding's back or silently not run it; the operator's explicit start wins over automation. |
| 45 | Alert "shedding on/off (listing paused services)" | `MonitorEvent::Shedding { active: true }` after every stop action (listing every shed service; escalation is deduplicated by the alert manager), `active: false` when the controller returns to Normal or after `release-all` (listing restored services); manual releases emit no event | One alert per shedding episode, resolved once it is over. |
| 46 | Shedding E2E with a memory-hog container and lowered thresholds | A scripted `MetricsSource` simulates pressure; the shedder only sees the test's in-memory Control Plane services | The test machine runs unrelated containers: real host pressure must never drive a test, and a memory hog could affect them. |

Recorded while implementing M5.

| # | Plan | Implemented | Why |
|---|---|---|---|
| 47 | Scoped API tokens for CLI/CI | `zefir-control token create --scope` is repeatable and defaults to `admin`; `POST /tokens` takes `scopes`; scopes are ordered `read` < `deploy` < `admin` | Tokens created before scopes existed were migrated to `admin`, so the existing command keeps its meaning; narrower tokens are one flag away. |
| 48 | Admin user with an HttpOnly session cookie | `[auth]` section: idle expiry 8 h (`session_idle_secs`), absolute expiry 7 days (`session_ttl_secs`), `cookie_secure = true` (`__Host-` cookie, `SameSite=Strict`), optional `public_url` | Sessions are bounded without a "remember me" option; `cookie_secure = false` only serves plain-HTTP local setups; `public_url` names the origin behind a proxy. |
| 49 | CSRF token | `X-CSRF-Token` plus an `Origin` check on cookie-authenticated unsafe requests (and login/setup): the origin must match `auth.public_url`, or the `Host` header when it is not set | Defense in depth that needs no configuration in the common case. |
| 50 | — | The client IP (login throttling, session list, audit) is the TCP peer; forwarded headers are never trusted | Trusting `X-Forwarded-For` without a configured proxy list would let clients pick their address and dodge throttling. |
| 51 | Argon2id passwords | At most 4 password hashes run at once (off the async executor); unknown usernames are verified against a dummy hash | Argon2id is memory-hard, so unbounded concurrent logins could exhaust memory; the dummy hash keeps timing equal so usernames cannot be enumerated. |
| 52 | — | `zefir-control user create` prompts for the password, or reads it with `--password-stdin` | Creates the first administrator without the setup token (provisioning scripts) and keeps passwords out of the process list. |
| 53 | — | `PUT /users/me/password` with a wrong `current_password` answers `400` and counts towards the username's login throttling (`429` once locked) | A stolen session cannot brute-force the password through this endpoint; a `401` would look like an expired session to the dashboard. |
| 54 | — | Token `ttl_days` is 1-3650 (no expiry when omitted); a token created with a token belongs to that token's user | Bounded input; deleting a user revokes every token derived from its credentials. |
| 55 | Audit log of all mutations | `GET /audit?limit&before` (limit 1-500, default 50, paged by id); `401`s, CSRF failures and rejected webhooks are only logged, not recorded | Unauthenticated traffic would otherwise let anyone fill the audit log. |
| 56 | — | Expired sessions are purged hourly | Keeps `cp.db` small; expiry is checked on every request regardless. |
| 57 | Scoped API tokens | Sessions hold every scope and every user is an administrator | There are no roles yet; scopes exist to restrict automation tokens. |
| 58 | Dashboard (SvelteKit) | Static build compiled into `zefir-control` with `rust-embed`; without `web/build`, `cargo build` still succeeds and dashboard paths answer a placeholder page | The Rust build never requires Node.js (see `docs/dashboard.md`). |
| 59 | — | Optional `[tls]` listener (rustls through `axum-server`); a non-loopback listen without TLS is refused unless `tls.allow_plain_http` | Session cookies and bearer tokens must not cross the network in clear text. |
| 60 | Logs over WebSocket to dashboard and CLI (`zefir logs -f api --node prod-1`) | Server-Sent Events (`GET …/logs?follow&tail&since`, `log`/`end` events, at most 32 streams) read by `EventSource` and the CLI; no `--node` | A one-way stream needs no WebSocket (as for `/events`, #37); nodes arrive with M6. |
| 61 | — | A service `GET` returns env variable names only; in a `PUT`, a variable set to `null` keeps its current value | The dashboard can edit a service without ever receiving plain values. |
| 62 | CLI: `deploy, rollback, logs -f, ps, start/stop/restart, nodes` | Also `login`/`logout`/`whoami`/`config`, `projects`, `services show`, `deployments`, `releases`, `secrets`, `health`, `metrics`, `alerts list`, `shedding`, `events`; no `nodes` | Day-to-day operations from a terminal, using only existing endpoints; remote nodes are M6. |
| 63 | — | CLI profiles in `~/.config/zefir/config.toml` (TOML, `$XDG_CONFIG_HOME`, `--config`/`ZEFIR_CLI_CONFIG`), mode `0600`; `--profile`, `--url`, `--token` and `ZEFIR_*` variables override them; `login` verifies the token before saving it | Several servers from one machine, and file-less use in CI. |
| 64 | — | `zefir deploy` without `--image` redeploys the configured image; `--follow` polls the deployment and exits `1` when it fails (including a rolled-back rollout) or `--timeout` elapses | Force-redeploy and CI-friendly exit codes without a new endpoint. |
| 65 | — | Secret values are read from standard input or a no-echo prompt, never from arguments; `--json` prints the raw API responses (`ps` adds `project`, `deployments show` wraps `{deployment, events}`) | Keeps secrets out of shell history and the process list; scriptable output tied to the documented API shapes. |
