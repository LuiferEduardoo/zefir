# Zefir

> A lightweight, self-hosted server manager for small VPS fleets — written in Rust, backed by SQLite, fronted by Caddy.

Zefir gives you the parts of a PaaS that actually matter on a $5–$40 VPS — **zero-downtime deploys from GitHub Actions, automatic HTTPS, encrypted secrets, native monitoring and alerts, and smart resource protection** — without Kubernetes, without Prometheus/Grafana, and without SSH-ing into servers.

> **Status:** early development, not yet released. Everything below is
> implemented and tested, but the release workflow has not published a release
> yet and the installer has not been validated on a real VM. Until the first
> release, build from source. See [Roadmap](#roadmap) and the
> [known limitations](docs/installation.md#known-limitations).

## Why Zefir?

Running a handful of Docker apps on a few VPSs usually means a pile of hand-edited Caddyfiles, `docker compose pull && up -d` over SSH, a monitoring stack heavier than the apps it watches, and a server that silently runs out of RAM or disk at 3 a.m. Zefir replaces all of that with two small binaries:

- **Control Plane** — dashboard, API, webhooks, credentials, deploy history, and alerts.
- **Agent** — runs on every VPS (~15–30 MB RAM), talks only to Docker, Caddy, and `/proc`, and **keeps working on its own** if the Control Plane goes away.

For a single server, run both in one process (`zefir-control --with-agent`).

## Features

### One-click service catalog

- **42 templates** for databases (PostgreSQL, MySQL, MariaDB, Redis, Valkey, MongoDB, ClickHouse) and popular self-hosted apps (WordPress, Ghost, n8n, Nextcloud, Gitea, Grafana, Uptime Kuma, Vaultwarden, Open WebUI, Keycloak, Plausible, …), written from each project's official docs with images pinned to exact versions.
- **New service → From image, Database or Catalog** in the dashboard, or `zefir catalog deploy wordpress blog --domain blog.example.com`: a new project with every service, generated passwords and keys sealed as secrets (shown once), deployed in dependency order.
- **Databases ready to use**: a copyable connection URL (password hidden) and the full URL as a project secret other services of the project can receive.
- Templates never need the Docker socket, privileged containers or host paths. See [docs/catalog.md](docs/catalog.md).

### Docker Compose import

- **Paste a `docker-compose.yml`** in the dashboard, or `zefir compose import compose.yml shop --domain web=shop.example`: a preview shows every service, image, volume and variable it becomes, then a new project is created and deployed in dependency order.
- **Nothing is dropped in silence**: what Zefir cannot do the same way (configuration files next to the file, `entrypoint`, `privileged`, …) stops the import with its line and the reason, so many published files need an edit first.
- **Credentials are found and sealed**, also when `${…}` puts them into a URL; host paths need a confirmation each and no port is opened on the server. See [docs/compose.md](docs/compose.md).

### Deploys & CI/CD
- **Build from GitHub, like Coolify**: connect GitHub once (a private GitHub App created for you), pick a repository and a branch, and every `git push` is built on the server with BuildKit (build arguments, build secrets) and deployed blue-green; live build logs with secrets redacted, "Deploy latest commit", rollback to any previous build. See [docs/github.md](docs/github.md).
- **Secure deploy webhook** for GitHub Actions (HMAC-SHA256 signature + replay protection).
- **Zero-downtime blue-green deploys**: start the new container, wait for it to be healthy, atomically switch traffic in Caddy, then gracefully drain the old one.
- **Automatic and manual rollback** to previous releases.
- **Optional migration step** (ephemeral container) before traffic is switched.
- **Persistent volumes**: named Docker volumes and bind mounts (read-only or not), reused in place and never deleted; bind mounts of the Docker socket, Zefir's state and system directories are refused.
- **Encrypted secrets** (`.env`) stored in SQLite with XChaCha20-Poly1305 and injected at container start.
- **Private registries**: per-registry credentials (a `ghcr.io` token, a self-hosted registry), sealed like secrets, write-only, and handed to the node only for the pull of a deployment (`zefir registries add`).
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
- **Path routing**: several services share a hostname (`shop.example` and `shop.example/api`), the most specific one wins. See [docs/networking.md](docs/networking.md#sharing-a-hostname-by-path).
- **Network isolation**: databases and internal services never get exposed to the internet.

### Backups
- **Database backups** of PostgreSQL, MySQL, MariaDB and MongoDB, by hand or on a schedule, kept on the node or in any **S3-compatible bucket**, with retention and alerts when one fails.
- **Restores that check first**: size, checksum and gzip are verified and the current data is backed up before anything changes; PostgreSQL is swapped in only when the restore is complete. Restore into another service to test a backup.
- Only databases: volumes, Redis, ClickHouse and Zefir's own `cp.db` are not covered, and backups are not encrypted. See [docs/backups.md](docs/backups.md).

### Multi-server
- **Remote agents over gRPC with mutual TLS 1.3**: agents dial out to the Control Plane (only its gRPC port is open) and keep running their services while it is away.
- **Built-in CA and one-time enrollment tokens**: a node trades a token for a certificate, renews it on its own, and can be revoked.
- **Placement** by node name or tags; **rollouts** deploy a service to all of its nodes at once, with per-node results.
- **Unified fleet view**: per-node metrics, health, shedding and logs, in the dashboard and the CLI (`--node`, `deploy --target`).

### Users
- **Roles**: viewer, operator (deploys, restarts and backs up) or administrator, for every project; a user's API tokens never exceed their role. See [docs/dashboard.md](docs/dashboard.md#roles).

### Self-update
- **Updates itself like Coolify**: the Control Plane watches the GitHub releases, shows the new version and its notes in the dashboard (`notify`, the default), or applies it inside a daily maintenance window (`automatic`).
- **Privilege-separated**: the hardened services only write the requested version to a file; a small root oneshot unit re-downloads the release, verifies `SHA256SUMS`, swaps the binaries atomically, restarts Zefir and **rolls back automatically** if it is not healthy. Your containers keep running.
- **Fleet-wide**: the nodes follow one at a time over the mutual-TLS link, never past the Control Plane's version; offline nodes are skipped and reported. See [docs/updates.md](docs/updates.md).

### Installation & migration
- **One-line install**: `curl … | sudo sh -s -- --domain …` installs Docker when missing, verifies the static binaries against `SHA256SUMS`, checks the domain's DNS, and ends with the dashboard on `https://<domain>/` (Let's Encrypt) and a one-time setup token.
- **`zefir install`**: a full-screen installer (or flags for automation) for all-in-one or agent mode: system checks, Caddy, configuration and hardened systemd units.
- **`install.sh`** also installs and enrolls a node with the command the Control Plane prints.
- **Migration from Docker + nginx**: takes over existing containers (env, secrets, volumes, domains, `docker login` registry credentials), hands ports 80/443 from nginx to Caddy service by service, backs everything up, and `zefir migrate rollback` undoes it.

### Operations
- **Live logs**, start/stop/restart/force-redeploy from the dashboard or the `zefir` CLI.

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
| `zefir-cli` | `zefir` command-line client: profiles, services, deploys and rollbacks (following the rollout on every node), logs, secrets, registry credentials, backups, health, metrics, alerts, shedding, nodes and enrollment tokens; `zefir install` (installer TUI) and the Docker + nginx migration (`zefir migrate rollback`/`finalize`) |
| `web/` | SvelteKit dashboard, embedded in `zefir-control` |
| `deploy/` | `install.sh` (node installer, POSIX `sh`) and the hardened `zefir-agent` and `zefir-control` systemd units |

## Roadmap

| Milestone | Scope | Status |
|---|---|---|
| M0 | Workspace, lints, CI, domain model and ports, SQLite migrations | Done |
| M1 | Docker and Caddy adapters, service create/start/stop, domains + TLS, network isolation | Done |
| M2 | Deploy webhook, blue-green deploys, rollback, encrypted secrets, image pruning | Done |
| M3 | Metrics, health checks, crash-loop detection, notifiers, heartbeats | Done |
| M4 | Priority Shedding | Done |
| M5 | Dashboard and CLI | Done |
| M6 | Multi-server: remote agents over gRPC/mTLS, enrollment, placement and rollouts, node installer (M6a–M6d); interactive installer and migration from Docker + nginx (M6e) | Done (not yet released; [open follow-ups](docs/plans/0002-multi-server.md#open-follow-ups)) |

The full plan lives in [`docs/plans/0001-zefir-architecture-and-roadmap.md`](docs/plans/0001-zefir-architecture-and-roadmap.md); multi-server in [`docs/plans/0002-multi-server.md`](docs/plans/0002-multi-server.md).

## Quick start

> **You need:** a Linux server with systemd and root (Ubuntu 22.04/24.04 or
> Debian 12/13 tested), a DNS A record for the dashboard domain pointing to it
> **before** you install, and ports 80 and 443 open (also in the cloud
> provider's firewall). Docker is installed if missing.
>
> Server already running nginx in front of Docker apps? Follow
> [installation: server with nginx and Docker apps](docs/installation.md#server-with-nginx-and-docker-apps)
> instead.

### Single server

1. Install Zefir (all-in-one):

   ```bash
   curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh \
     | sudo sh -s -- --domain zefir.example.com --acme-email ops@example.com
   ```

   It checks the host and the domain's DNS, starts Caddy and
   `zefir-control.service`, waits for the certificate and prints:

   ```text
   Zefir is running.

     Dashboard:    https://zefir.example.com/
     Setup token:  Jq3…
   ```

2. Open the dashboard: it sends you to `/setup`. Paste the setup token and
   create the first administrator (lost it? `sudo cat /var/lib/zefir/setup-token`).

3. Create an API token (**Settings** → API tokens, shown once;
   `export TOKEN=zft_…`), then create a service and deploy it:

   ```bash
   curl -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
     -d '{"name":"shop"}' https://zefir.example.com/api/v1/projects
   curl -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
     -d '{"name":"api","image":"traefik/whoami:v1.10","port":80,"domains":["api.example.com"]}' \
     https://zefir.example.com/api/v1/projects/shop/services

   zefir login --url https://zefir.example.com  # paste the token
   zefir deploy shop/api --follow
   ```

4. Next: private registries, CI deploys and CLI profiles in
   [after installing](docs/installation.md#after-installing). Something
   failed? See [troubleshooting](docs/installation.md#troubleshooting).

### Several servers

1. Install the first server as above: its domain also enables the gRPC
   listener (port 8444) that agents dial. Open that port to your nodes only.
2. Create an enrollment token (CLI, or the dashboard's **Fleet** page):

   ```bash
   zefir nodes token create --name edge-1 --tag prod
   ```

   It prints the token (once), the CA fingerprint and the install command.
3. Run that command on the new server, as root; it downloads the agent from
   the Control Plane's domain and enrolls it:

   ```bash
   curl -fsSL https://zefir.example.com/install.sh \
     | ZEFIR_ENROLL_TOKEN=zfe_… sh -s -- --cp https://zefir.example.com:8444 --ca-sha256 3b1f…
   ```
4. Place services on nodes and deploy to all of them at once:

   ```bash
   zefir nodes list
   curl -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
     -d '{"name":"web","image":"traefik/whoami:v1.10","port":80,"placement":"tags:prod"}' \
     http://127.0.0.1:8443/api/v1/projects/shop/services
   zefir deploy shop/web --follow                # one rollout, every prod node
   ```

   See [multi-server](docs/multi-server.md#placement).

### From source, for development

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

- [Installation](docs/installation.md) — `install.sh` and `zefir install`: all-in-one or agent, flags, systemd units, enrollment tokens, uninstall, known limitations
- [Backups](docs/backups.md) — database backups and restores: what is saved, destinations, schedules and retention, restoring with and without Zefir
- [Migration](docs/migration.md) — taking over a Docker + nginx server: what is migrated and what needs review, port hand-over to Caddy, per-service cutover, backups, `zefir migrate rollback`/`finalize`
- [Architecture](docs/architecture.md) — crates, ports, dependency rule, ownership
- [Deployments](docs/deployments.md) — sources, blue-green and stop-first pipelines, rollback, migrations, pruning, GitHub Actions
- [GitHub sources](docs/github.md) — connect GitHub (App manifest), install, build on push with BuildKit, build logs, limits, cleanup, security
- [Monitoring & alerts](docs/monitoring.md) — metrics, health checks, crash loops, heartbeats, Telegram/Discord/Slack, alert catalog
- [Priority Shedding](docs/shedding.md) — tiers, hysteresis, defaults, interactions with deploys and health checks, tuning
- [Service catalog](docs/catalog.md) — one-click templates: using them, generated secrets, networking between services, the template format and how to add one
- [Docker Compose import](docs/compose.md) — what is accepted, how to solve each problem, secrets, volumes, names and order
- [Updates](docs/updates.md) — self-update: detection, modes and maintenance window, the privileged updater and its rollback, fleet rollout, recovering by hand
- [Dashboard](docs/dashboard.md) — pages, sign-in, write-only values, building and serving
- [HTTP API](docs/api.md) — endpoints, authentication, webhook, live events
- [CLI](docs/cli.md) — profiles, deploys with follow, logs, secrets, registry credentials, health, alerts, shedding and nodes from a terminal
- [Configuration](docs/configuration.md) — file, environment variables, commands
- [Security](docs/security.md) — secrets, registry credentials, webhook signatures, tokens, notification credentials, Admin API exposure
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
