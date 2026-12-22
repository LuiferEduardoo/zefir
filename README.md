# Zefir

> A lightweight, self-hosted server manager for small VPS fleets — written in Rust, backed by SQLite, fronted by Caddy.

Zefir gives you the parts of a PaaS that actually matter on a $5–$40 VPS — **zero-downtime deploys from GitHub Actions, automatic HTTPS, encrypted secrets, native monitoring and alerts, and smart resource protection** — without Kubernetes, without Prometheus/Grafana, and without SSH-ing into servers.

> **Status:** early development. A single server can run Zefir in all-in-one mode
> today: Control Plane API, signed deploy webhook, zero-downtime blue-green deploys
> with rollback, encrypted secrets, image pruning, monitoring with alerts and
> Priority Shedding, the web dashboard and the `zefir` CLI work. Multi-server is in
> progress: a remote node can run `zefir-agent` over mutual TLS
> ([multi-server](docs/multi-server.md)); the Control Plane runs an internal CA,
> issues one-time enrollment tokens and revokes nodes, and agents enroll with
> `zefir-agent enroll` and renew their certificates on their own; services are
> placed on nodes by name or tags and deployed to all of their nodes at once
> (rollouts); every node has its own metrics, health and shedding routes, and
> service logs merge every node's output; the `zefir` CLI manages nodes and
> enrollment tokens, takes `--node` and `deploy --target`, and follows a
> rollout on every node; the dashboard has a Fleet page (per-node usage,
> versions, certificate expiry, enrollment with a copyable install command),
> a placement field, deploy targets, the node of every deployment and a node
> filter for logs; `install.sh`, served by the Control Plane, installs,
> enrolls and starts a node's agent as a hardened systemd service.
> See [Roadmap](#roadmap).

## Why Zefir?

Running a handful of Docker apps on a few VPSs usually means a pile of hand-edited Caddyfiles, `docker compose pull && up -d` over SSH, a monitoring stack heavier than the apps it watches, and a server that silently runs out of RAM or disk at 3 a.m. Zefir replaces all of that with two small binaries:

- **Control Plane** — dashboard, API, webhooks, credentials, deploy history, and alerts.
- **Agent** — runs on every VPS (~15–30 MB RAM), talks only to Docker, Caddy, and `/proc`, and **keeps working on its own** if the Control Plane goes away.

For a single server, run both in one process (`zefir-control --with-agent`).

## Features

### Deploys & CI/CD
- **Secure deploy webhook** for GitHub Actions (HMAC-SHA256 signature + replay protection).
- **Zero-downtime blue-green deploys**: start the new container, wait for it to be healthy, atomically switch traffic in Caddy, then gracefully drain the old one.
- **Automatic and manual rollback** to previous releases.
- **Optional migration step** (ephemeral container) before traffic is switched.
- **Persistent volumes**: named Docker volumes and bind mounts (read-only or not), reused in place and never deleted; bind mounts of the Docker socket, Zefir's state and system directories are refused.
- **Encrypted secrets** (`.env`) stored in SQLite with XChaCha20-Poly1305 and injected at container start.
- **Automatic image pruning** so the disk never fills up silently.

### Priority Shedding
- Tag services as **Tier 1 (critical)**, **Tier 2 (normal)**, or **Tier 3 (expendable)**.
- When RAM/CPU stays above a threshold, Zefir stops expendable services first (their domains answer `503`) — with **hysteresis and cooldowns** to avoid flapping — and brings them back one by one, tier 2 first, once the server has been calm for a while. Critical services are never touched.
- Runs entirely on the agent, survives restarts, alerts when services are paused and restored, and is tunable per node (config file or API) with manual **release-all** and **pause**.

### Monitoring & Alerts
- **Native metrics** for the host (CPU, RAM, disk, network, load from `/proc` and `statvfs`) and each container (Docker stats): the last hour in memory, 1-minute rollups kept 7 days.
- **Active health checks** (HTTP/TCP) per service with failure/recovery thresholds and optional **auto-restart** with backoff; **crash-loop detection** from Docker events; **disk alerts** with hysteresis.
- **Heartbeats** between agents and the Control Plane, plus an optional external heartbeat (Healthchecks.io, a Cloudflare Worker, …).
- **Notifications** via Telegram, Discord, and Slack, with deduplication, cooldowns, rate limits and "resolved" messages; an alert history; a live **Server-Sent Events** stream.

### Networking, Domains & TLS
- Domains assigned to services through the **Caddy Admin API**, with automatic Let's Encrypt certificates.
- **Network isolation**: databases and internal services never get exposed to the internet.

### Operations
- **Live logs**, start/stop/restart/force-redeploy from the dashboard or the `zefir` CLI.
- **Multi-server**: one-command agent onboarding, mTLS, outbound-only connections (no admin ports to open), server tags for deploy placement, and a unified fleet view.

## Architecture

```
GitHub Actions ──HMAC webhook──▶ Control Plane (API · dashboard · SQLite)
                                       ▲  gRPC over mTLS (agents dial out)
                      ┌────────────────┴───────────────┐
                 Agent (VPS 1)                     Agent (VPS N)
              Docker · Caddy · /proc           Docker · Caddy · /proc
```

The codebase is a hexagonal Cargo workspace. See [`docs/architecture.md`](docs/architecture.md) for details.

| Crate | Role |
|---|---|
| `zefir-domain` | Pure domain: entities, validation, policies, ports (traits) |
| `zefir-adapters` | Docker (bollard), Caddy Admin API, SQLite (sqlx), XChaCha20-Poly1305 secrets, network prober, host metrics (`/proc`), Telegram/Discord/Slack notifiers, mutual TLS material (rustls) |
| `zefir-proto` | Agent ↔ Control Plane gRPC protocol (`zefir.agent.v1`) |
| `zefir-agent` | Per-server agent: blue-green deployer, service lifecycle, crash recovery, monitoring loops (metrics, health, crash loops, heartbeats), Priority Shedding; `zefir-agent enroll` and `zefir-agent run` for a remote node |
| `zefir-control` | Control Plane: HTTP API, signed webhooks, tokens, deploy queue, alert routing, live events and shedding controls (`--with-agent` all-in-one mode), the mTLS gRPC listener of remote agents, the internal CA and node enrollment, placement and rollouts, and `GET /install.sh` |
| `zefir-cli` | `zefir` command-line client: profiles, services, deploys and rollbacks (following the rollout on every node), logs, secrets, health, metrics, alerts, shedding, nodes and enrollment tokens |
| `web/` | SvelteKit dashboard, embedded in `zefir-control` |
| `deploy/` | `install.sh` (node installer, POSIX `sh`) and the hardened `zefir-agent` systemd unit |

## Roadmap

| Milestone | Scope | Status |
|---|---|---|
| M0 | Workspace, lints, CI, domain model and ports, SQLite migrations | Done |
| M1 | Docker and Caddy adapters, service create/start/stop, domains + TLS, network isolation | Done |
| M2 | Deploy webhook, blue-green deploys, rollback, encrypted secrets, image pruning | Done |
| M3 | Metrics, health checks, crash-loop detection, notifiers, heartbeats | Done |
| M4 | Priority Shedding | Done |
| M5 | Dashboard and CLI | Done |
| M6 | Multi-server: remote agents over gRPC/mTLS, enrollment, placement and rollouts, node installer (M6a–M6d); interactive installer and migration from Docker + nginx (M6e) | In progress (M6e pending) |

The full plan lives in [`docs/plans/0001-zefir-architecture-and-roadmap.md`](docs/plans/0001-zefir-architecture-and-roadmap.md); multi-server in [`docs/plans/0002-multi-server.md`](docs/plans/0002-multi-server.md).

## Quick start

> No release binaries are published yet; build from source. The steps below
> run Zefir in all-in-one mode on one server. Remote nodes are installed with
> `install.sh` from a release ([multi-server](docs/multi-server.md#install-script)),
> or by hand with a locally built `zefir-agent`.

> With `zefir-control` copied to `/usr/local/bin`, `sudo zefir install`
> (interactive) or `sudo zefir install --mode all-in-one --domain cp.example.com --yes`
> does steps 1 and 2 as a systemd service (checks, Caddy, master key,
> configuration) and lists the Docker + nginx workloads it could migrate; see
> [installation](docs/installation.md) (a draft until M6e is done).

1. Run Caddy with its Admin API on a Unix socket (see
   [networking](docs/networking.md#admin-api-exposure)).
2. Create a master key, an API token, and start the Control Plane with the embedded
   agent:

   ```bash
   cargo build --release -p zefir-control
   sudo ./target/release/zefir-control keygen --out /etc/zefir/master.key
   ./target/release/zefir-control token create --name admin   # prints the token once
   ./target/release/zefir-control serve --with-agent
   ```

3. Create a project and a service, then deploy it:

   ```bash
   curl -H "Authorization: Bearer $TOKEN" -d '{"name":"shop"}' \
     -H 'content-type: application/json' http://127.0.0.1:8443/api/v1/projects
   curl -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
     -d '{"name":"api","image":"traefik/whoami:v1.10","port":80,"domains":["api.example.com"]}' \
     http://127.0.0.1:8443/api/v1/projects/shop/services
   curl -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
     -d '{"image":"traefik/whoami:v1.10"}' \
     http://127.0.0.1:8443/api/v1/projects/shop/services/api/deployments
   ```

   Or do it from a terminal with the [CLI](docs/cli.md):

   ```bash
   cargo build --release -p zefir-cli
   ./target/release/zefir login --url http://127.0.0.1:8443   # paste the token
   ./target/release/zefir deploy shop/api --follow
   ./target/release/zefir ps
   ./target/release/zefir logs -f shop/api
   ```

4. Deploy from CI with the signed webhook: see
   [deployments](docs/deployments.md#ci-github-actions).

5. Get alerted: add a Telegram, Discord or Slack channel and send a test
   notification (see [monitoring](docs/monitoring.md#notification-channels)):

   ```bash
   curl -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
     -d '{"name":"ops","config":{"kind":"slack","webhook_url":"https://hooks.slack.com/services/…"}}' \
     http://127.0.0.1:8443/api/v1/alert-channels
   curl -X POST -H "Authorization: Bearer $TOKEN" \
     http://127.0.0.1:8443/api/v1/alert-channels/<id>/test
   ```

6. Protect the node: mark low-priority services `"tier":"expendable"` and watch
   [shedding](docs/shedding.md) (defaults: stop tier 3 above 85 % RAM for 60 s):

   ```bash
   curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8443/api/v1/shedding/status
   ```

To build and test from source (Rust stable; Docker only for integration tests):

```bash
git clone https://github.com/LuiferEduardoo/zefir.git
cd zefir
cargo build --workspace
cargo test --workspace                 # unit + SQLite tests
cargo test --workspace -- --ignored    # Docker + Caddy integration tests
```

See [`docs/development.md`](docs/development.md) for details.

## Documentation

- [Installation](docs/installation.md) — `zefir install`: all-in-one or agent, checks, configuration, migration candidates, flags (draft)
- [Migration](docs/migration.md) — taking over a Docker + nginx server: backup, port hand-over to Caddy, per-service import, `zefir migrate rollback`/`finalize` (draft)
- [Architecture](docs/architecture.md) — crates, ports, dependency rule, ownership
- [Deployments](docs/deployments.md) — blue-green and stop-first pipelines, rollback, migrations, pruning, GitHub Actions
- [Monitoring & alerts](docs/monitoring.md) — metrics, health checks, crash loops, heartbeats, Telegram/Discord/Slack, alert catalog
- [Priority Shedding](docs/shedding.md) — tiers, hysteresis, defaults, interactions with deploys and health checks, tuning
- [Dashboard](docs/dashboard.md) — pages, sign-in, write-only values, building and serving
- [HTTP API](docs/api.md) — endpoints, authentication, webhook, live events
- [CLI](docs/cli.md) — profiles, deploys with follow, logs, secrets, health, alerts, shedding and nodes from a terminal
- [Configuration](docs/configuration.md) — file, environment variables, commands
- [Security](docs/security.md) — secrets, webhook signatures, tokens, notification credentials, Admin API exposure
- [Networking, domains & TLS](docs/networking.md) — isolation model and Caddy integration
- [Multi-server](docs/multi-server.md) — remote agents over mutual TLS, enrollment and certificate renewal, the `install.sh` node installer and its systemd unit, manual PKI walkthrough, `zefir-agent run`
- [Development](docs/development.md) — setup, commands, test conventions
- [Plans & roadmap](docs/plans/)

## Contributing

Contributions are welcome! Please read [`CLAUDE.md`](CLAUDE.md) for the project conventions (Conventional Commits, atomic commits, tests and docs alongside code, everything in English).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
