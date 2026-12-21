# HTTP API

The Control Plane serves a JSON API under `/api/v1` (default listen address
`127.0.0.1:8443`, see [configuration](configuration.md)). It speaks plain HTTP:
put it behind TLS (for example a Caddy route) before exposing it, because bearer
tokens travel in headers.

## Conventions

- Bodies are JSON (`Content-Type: application/json`); unknown fields are rejected.
- Timestamps are Unix **milliseconds**.
- Errors are `{"error": "<message>"}` with these statuses:

  | Status | Meaning |
  |---|---|
  | `400` | Invalid input (bad name, image, key, probe, missing secret value…) |
  | `401` | Missing/invalid token, or a rejected webhook (no detail is given) |
  | `404` | Unknown project, service, secret, deployment or release |
  | `409` | Duplicate name or hostname, a deployment already running, nothing to roll back to, service not deployed yet |
  | `503` | No agent attached (`serve` without `--with-agent`) |
  | `500` | Internal error (details are only logged) |

## Authentication

Every endpoint except `GET /healthz` and the deploy webhook requires an API token:

```http
Authorization: Bearer zft_…
```

Create one on the server; it is printed once and only its SHA-256 is stored:

```bash
zefir-control token create --name github-actions [--ttl-days 90]
```

## Deploy webhook

```http
POST /api/v1/hooks/deploy/{project}/{service}
X-Zefir-Timestamp: 1767225600
X-Zefir-Signature: sha256=<hex HMAC-SHA256 of "<timestamp>.<raw body>">
Content-Type: application/json

{"image": "ghcr.io/acme/api:sha-4f2a9c1"}
```

- The signing secret is per service: `POST …/services/{service}/webhook-secret`.
- The timestamp must be within **5 minutes** of the server clock.
- Each signature is accepted **once** (replay protection).
- Unknown services, missing secrets, bad or expired signatures and replays all
  answer `401` without detail.
- On success: `202 Accepted` with `{"deployment_id", "status": "queued", "url"}`.

See [deployments](deployments.md#ci-github-actions) for a complete GitHub Actions
step.

## Projects

| Method | Path | Body | Response |
|---|---|---|---|
| `GET` | `/projects` | | `200` list |
| `POST` | `/projects` | `{"name": "shop", "internal_network": false}` | `201` project |
| `GET` | `/projects/{project}` | | `200` project |
| `DELETE` | `/projects/{project}` | | `204`; removes every service's containers and routes first |

A project: `{"id", "name", "internal_network", "created_at"}`.

## Services

| Method | Path | Body | Response |
|---|---|---|---|
| `GET` | `/projects/{project}/services` | | `200` list |
| `POST` | `/projects/{project}/services` | service (with `name`) | `201` service |
| `GET` | `/projects/{project}/services/{service}` | | `200` service |
| `PUT` | `/projects/{project}/services/{service}` | service (full replacement) | `200` service |
| `DELETE` | `/projects/{project}/services/{service}` | | `204`; removes containers and route |
| `POST` | `…/{service}/start` | | `204` |
| `POST` | `…/{service}/stop` | | `204`; domains answer `503` |
| `POST` | `…/{service}/restart` | | `204` |
| `POST` | `…/{service}/webhook-secret` | | `200` `{"secret": "<64 hex>"}`, shown once; rotates |

Service body:

```json
{
  "name": "api",
  "image": "ghcr.io/acme/api:1.4.0",
  "tier": "normal",
  "port": 8080,
  "env": { "RUST_LOG": "info" },
  "secrets": ["DATABASE_URL"],
  "probe": { "kind": "http", "path": "/healthz", "port": 8080,
             "interval_ms": 5000, "timeout_ms": 2000,
             "healthy_threshold": 3, "unhealthy_threshold": 3 },
  "stop_grace_secs": 20,
  "migrate_cmd": ["./api", "migrate"],
  "domains": ["api.example.com"]
}
```

| Field | Default | Notes |
|---|---|---|
| `image` | required | Default image; each deployment records the image it deployed. |
| `tier` | `normal` | `critical`, `normal`, `expendable` (Priority Shedding, M4). |
| `port` | none | Public port reached through Caddy. Omit for internal services (databases, workers): they never join the edge network and cannot have domains. |
| `secrets` | `[]` | Keys of secrets injected as environment variables. Every key must be set (service or project scope) before deploying. |
| `probe` | TCP on `port` | Readiness check for deployments: `kind` is `http` (2xx/3xx on `path`) or `tcp`. `healthy_threshold` consecutive successes are required. |
| `migrate_cmd` | none | Run in an ephemeral container of the new image before each deployment; a non-zero exit aborts it. |
| `domains` | `[]` | Hostnames, unique across the Control Plane, served with automatic HTTPS. |

The service response echoes these fields, plus `id`, `project_id`,
`desired_state`, `shed`, `created_at` and `updated_at`. Plain `env` is returned as
variable **names** only.

## Secrets

Secrets are encrypted at rest (XChaCha20-Poly1305) and write-only: the API never
returns a value.

| Method | Path | Body | Response |
|---|---|---|---|
| `GET` | `/projects/{project}/secrets` | | `200` masked list |
| `PUT` | `/projects/{project}/secrets/{KEY}` | `{"value": "…"}` | `200` masked secret |
| `DELETE` | `/projects/{project}/secrets/{KEY}` | | `204` |
| `GET` | `/projects/{project}/services/{service}/secrets` | | `200` masked list |
| `PUT` | `/projects/{project}/services/{service}/secrets/{KEY}` | `{"value": "…"}` | `200` masked secret |
| `DELETE` | `/projects/{project}/services/{service}/secrets/{KEY}` | | `204` |

A masked secret: `{"key", "scope": "project"|"service", "value": "********",
"created_at", "updated_at"}`. Service secrets override project secrets with the same
key. New values take effect at the next deployment.

## Deployments and releases

| Method | Path | Body | Response |
|---|---|---|---|
| `POST` | `/projects/{project}/services/{service}/deployments` | `{"image": "…"}` | `202` `{"deployment_id", "status", "url"}` |
| `GET` | `/projects/{project}/services/{service}/deployments?limit=20` | | `200` list, newest first |
| `GET` | `/deployments/{id}` | | `200` deployment |
| `GET` | `/deployments/{id}/events` | | `200` progress events |
| `GET` | `/projects/{project}/services/{service}/releases` | | `200` rollback targets, newest (live) first |
| `POST` | `/projects/{project}/services/{service}/rollback` | optional `{"release_id": "…"}` | `202`; default target: the previous release |

A deployment:

```json
{
  "id": "…", "service_id": "…", "release_id": "…",
  "status": "draining",
  "trigger": "webhook",
  "started_at": 1767225600123, "finished_at": null, "error": null,
  "image": "ghcr.io/acme/api@sha256:…"
}
```

`status` is one of `queued`, `pulling`, `migrating`, `starting_candidate`,
`probing`, `cutting_over`, `draining`, `succeeded`, `rolling_back`, `failed`
([state machine](deployments.md#the-state-machine)); `trigger` is `manual`,
`webhook` or `rollback`. An event is `{"status", "message", "at"}`. A release is
`{"id", "image", "digest", "created_at", "deployed_at"}`.

Only one deployment per service runs at a time; a second request gets `409`.
Deploying a stopped service starts it.
