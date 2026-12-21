# Zefir

> A lightweight, self-hosted server manager for small VPS fleets — written in Rust, backed by SQLite, fronted by Caddy.

Zefir gives you the parts of a PaaS that actually matter on a $5–$40 VPS — **zero-downtime deploys from GitHub Actions, automatic HTTPS, encrypted secrets, native monitoring and alerts, and smart resource protection** — without Kubernetes, without Prometheus/Grafana, and without SSH-ing into servers.

> **Status:** early development — not usable yet. The foundation (domain model, SQLite
> schema, Docker and Caddy adapters, service lifecycle) is in place; deploys, the
> Control Plane API, the dashboard and the CLI are not. See [Roadmap](#roadmap).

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
- **Encrypted secrets** (`.env`) stored in SQLite with XChaCha20-Poly1305 and injected at container start.
- **Automatic image pruning** so the disk never fills up silently.

### Priority Shedding
- Tag services as **Tier 1 (critical)**, **Tier 2 (normal)**, or **Tier 3 (expendable)**.
- When RAM/CPU stays above a threshold, Zefir stops expendable services first — with **hysteresis and cooldowns** to avoid flapping — and brings them back in priority order once the server is stable.

### Monitoring & Alerts
- **Native metrics** for the host and each container (CPU, RAM, disk, network) read from `/proc` and the Docker API.
- **Active health checks** (HTTP/TCP) and **crash-loop detection**.
- **Heartbeats** between agents and the Control Plane, plus an optional external heartbeat (Healthchecks.io, a Cloudflare Worker, …).
- **Notifications** via Telegram, Discord, and Slack.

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
| `zefir-adapters` | Docker (bollard), Caddy Admin API, SQLite (sqlx); later procfs, crypto, notifiers |
| `zefir-proto` | Agent ↔ Control Plane protocol (placeholder until M6) |
| `zefir-agent` | Per-server agent: service lifecycle use cases |
| `zefir-control` | Control Plane: API, webhooks, embedded dashboard (placeholder) |
| `zefir-cli` | `zefir` command-line client (placeholder) |
| `web/` | SvelteKit dashboard, embedded in `zefir-control` (M5) |

## Roadmap

| Milestone | Scope | Status |
|---|---|---|
| M0 | Workspace, lints, CI, domain model and ports, SQLite migrations | Done |
| M1 | Docker and Caddy adapters, service create/start/stop, domains + TLS, network isolation | Done |
| M2 | Deploy webhook, blue-green deploys, rollback, encrypted secrets, image pruning | Planned |
| M3 | Metrics, health checks, crash-loop detection, notifiers, heartbeats | Planned |
| M4 | Priority Shedding | Planned |
| M5 | Dashboard and CLI | Planned |
| M6 | Multi-server: remote agents over gRPC/mTLS, onboarding, placement | Planned |

The full plan lives in [`docs/plans/0001-zefir-architecture-and-roadmap.md`](docs/plans/0001-zefir-architecture-and-roadmap.md).

## Quick start

> There is nothing to install yet: the binaries are placeholders until the Control
> Plane and agent are wired up (M2). Installation instructions will be published with
> the first release.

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

- [Architecture](docs/architecture.md) — crates, ports, dependency rule, ownership
- [Networking, domains & TLS](docs/networking.md) — isolation model and Caddy integration
- [Development](docs/development.md) — setup, commands, test conventions
- [Plans & roadmap](docs/plans/)

## Contributing

Contributions are welcome! Please read [`CLAUDE.md`](CLAUDE.md) for the project conventions (Conventional Commits, atomic commits, tests and docs alongside code, everything in English).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
