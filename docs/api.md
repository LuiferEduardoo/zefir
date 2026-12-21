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
  | `403` | Authenticated, but the token lacks the [scope](#scopes) |
  | `404` | Unknown project, service, secret, deployment or release |
  | `409` | Duplicate name or hostname, a deployment already running, nothing to roll back to, service not deployed yet |
  | `502` | A notification channel rejected a test notification (the message never contains credentials) |
  | `503` | No agent attached (`serve` without `--with-agent`), or monitoring disabled |
  | `500` | Internal error (details are only logged) |

## Authentication

Every endpoint except `GET /healthz` and the deploy webhook requires an API token:

```http
Authorization: Bearer zft_…
```

Create one on the server; it is printed once and only its SHA-256 is stored:

```bash
zefir-control token create --name ci --scope deploy [--ttl-days 90]
```

`--scope` defaults to `admin` and can be repeated.

### Scopes

Tokens carry one or more scopes. Each scope includes the ones before it:

| Scope | Allows |
|---|---|
| `read` | Every `GET`, including `/events` |
| `deploy` | `read` + `POST …/deployments`, `…/rollback`, `…/start`, `…/stop`, `…/restart` |
| `admin` | Everything: catalog, secrets, webhook secrets, alert channels, shedding |

A request whose token lacks the scope gets `403 {"error": "insufficient scope: <scope> required"}`.
Tokens created before scopes existed were migrated to `admin`.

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
| `POST` | `…/{service}/start` | | `204`; a [shed](shedding.md) service is released and pinned until shedding ends |
| `POST` | `…/{service}/stop` | | `204`; domains answer `503` (a shed service is no longer restored) |
| `POST` | `…/{service}/restart` | | `204`; like `start` for a shed service |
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
| `tier` | `normal` | `critical` (tier 1, never shed), `normal` (tier 2), `expendable` (tier 3, shed first); see [shedding](shedding.md). Takes effect at the next shedding decision. |
| `port` | none | Public port reached through Caddy. Omit for internal services (databases, workers): they never join the edge network and cannot have domains. |
| `secrets` | `[]` | Keys of secrets injected as environment variables. Every key must be set (service or project scope) before deploying. |
| `probe` | TCP on `port` | Readiness check for deployments: `kind` is `http` (2xx/3xx on `path`) or `tcp`. `healthy_threshold` consecutive successes are required. |
| `migrate_cmd` | none | Run in an ephemeral container of the new image before each deployment; a non-zero exit aborts it. |
| `domains` | `[]` | Hostnames, unique across the Control Plane, served with automatic HTTPS. |

The service response echoes these fields, plus `id`, `project_id`,
`desired_state`, `shed` (whether the node's agent has it [shed](shedding.md)
right now; `false` without an agent), `created_at` and `updated_at`. Plain `env` is returned as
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
Deploying a stopped service starts it. Deploying a **shed** service gets `409`
(it would bring back a service stopped to protect the node): start it (it is then
pinned) or `POST /shedding/release-all` first.

## Monitoring

See [monitoring](monitoring.md) for what is measured and when alerts fire.

| Method | Path | Response |
|---|---|---|
| `GET` | `/metrics/host?from=&to=&resolution=` | `200` metric series of the node |
| `GET` | `/projects/{project}/services/{service}/metrics?from=&to=&resolution=` | `200` metric series of the service's live container |
| `GET` | `/health` | `200` health of every monitored service |
| `GET` | `/projects/{project}/services/{service}/health` | `200` one service (`{"state": "unknown", "monitored": false}` when not monitored) |
| `GET` | `/nodes` | `200` `[{"name", "status": "online"\|"lost", "last_seen"}]` |
| `GET` | `/alerts?limit=50&before=<ms>&open=true` | `200` alert history, newest first (`open=true`: still firing) |
| `GET` | `/events` | `200` `text/event-stream` ([live events](#live-events-sse)) |

Metric ranges: `from`/`to` in milliseconds (default: the last 15 minutes, at most
31 days); `resolution` is `raw` (ring buffer, last hour) or `1m` (rollups); by
default ranges starting within the last hour are raw. A series:

```json
{
  "subject": "host",                  // or "service:<id>"
  "resolution": "raw",
  "points": [
    { "at": 1767225600000,
      "values": { "cpu_percent": { "avg": 12.5, "min": 12.5, "max": 12.5, "samples": 1 },
                  "disk_used_percent:/": { "avg": 61.2, "min": 61.2, "max": 61.2, "samples": 1 } } }
  ]
}
```

Raw points have `min == avg == max` and `samples: 1`; rollup points aggregate one
minute (`at` is the start of the minute). Metric names are listed in
[monitoring](monitoring.md#metrics).

A service's health:

```json
{
  "service": { "id": "…", "project": "shop", "name": "api" },
  "state": "unhealthy",               // unknown | healthy | unhealthy
  "since": 1767225600000, "last_checked": 1767225605000,
  "last_error": "HTTP 500 Internal Server Error",
  "consecutive_failures": 4, "restarts": 1, "crash_looping": false
}
```

An alert:

```json
{
  "id": "…", "kind": "service_down", "severity": "critical",
  "status": "firing",                 // or "resolved"
  "fingerprint": "service-down:local:<service id>",
  "node": "local", "service": { "id": "…", "project": "shop", "name": "api" },
  "title": "Service shop/api is down", "message": "Health checks keep failing: …",
  "created_at": 1767225600000, "resolved_at": null,
  "notified_at": 1767225600000,       // null if not delivered to any channel
  "suppressed": null                  // or cooldown | rate_limited | unnotified
}
```

### Alert channels

| Method | Path | Body | Response |
|---|---|---|---|
| `GET` | `/alert-channels` | | `200` list, by name |
| `POST` | `/alert-channels` | `{"name", "config", "enabled"?, "min_severity"?}` | `201` channel |
| `GET` | `/alert-channels/{id}` | | `200` channel |
| `PATCH` | `/alert-channels/{id}` | any of `name`, `config`, `enabled`, `min_severity` | `200` channel |
| `DELETE` | `/alert-channels/{id}` | | `204` |
| `POST` | `/alert-channels/{id}/test` | | `204`, or `502` with the delivery error |

`config` is one of `{"kind": "telegram", "bot_token", "chat_id"}`,
`{"kind": "discord", "webhook_url"}` or `{"kind": "slack", "webhook_url"}`; it is
sealed at rest and **never returned**. `min_severity` is `info`, `warning`
(default) or `critical`. A channel:

```json
{ "id": "…", "name": "ops", "kind": "telegram", "enabled": true,
  "min_severity": "warning", "target": "chat -1001234567890",
  "created_at": 1767225600000, "updated_at": 1767225600000 }
```

## Priority Shedding

See [shedding](shedding.md). Every endpoint answers `503` when no agent (or no
shedder) is attached.

| Method | Path | Body | Response |
|---|---|---|---|
| `GET` | `/shedding/status` | | `200` status |
| `GET` | `/shedding/policy` | | `200` `{"source": "config"\|"api", "policy": {…}}` |
| `PUT` | `/shedding/policy` | policy (absent fields take their defaults) | `200` same as `GET`; `400` when incoherent |
| `DELETE` | `/shedding/policy` | | `200`; drops the override, the configuration applies again |
| `POST` | `/shedding/release-all` | | `200` status; restores every shed service now and returns to `normal` |
| `POST` | `/shedding/pause` | | `200` status; no automatic action until resumed (shed services stay shed) |
| `POST` | `/shedding/resume` | | `200` status |

A policy (the same shape as the [`[shedding]`](configuration.md#priority-shedding)
configuration):

```json
{
  "enabled": true,
  "expendable": { "memory_percent": 85, "cpu_percent": 95, "sustain_secs": 60 },
  "normal":     { "memory_percent": 95, "cpu_percent": 100, "sustain_secs": 30 },
  "recovery":   { "memory_percent": 65, "cpu_percent": 80, "sustain_secs": 300 },
  "cooldown_secs": 120,
  "stagger_secs": 30
}
```

A status:

```json
{
  "enabled": true, "paused": false,
  "phase": "shedding_t3",             // normal | shedding_t3 | shedding_t2 | recovering
  "since": 1767225600000,             // when the phase began
  "last_transition_at": 1767225600000,
  "last_action": { "kind": "stop",    // stop | restore | release
                   "at": 1767225600000,
                   "services": [{ "id": "…", "project": "shop", "name": "batch" }] },
  "shed": [{ "id": "…", "project": "shop", "name": "batch",
             "tier": "expendable", "since": 1767225600000 }],   // in shed order
  "pinned": ["<service id>"],         // started by an operator while shed
  "restored": [],                     // restored since the cycle began
  "policy_source": "config"
}
```

### Live events (SSE)

`GET /api/v1/events` (authenticated) is a Server-Sent Events stream. Each message
has an `event:` name and a JSON `data:` line; a comment is sent every 15 s to keep
the connection open, and the stream ends when the server shuts down. Browsers'
`EventSource` cannot send an `Authorization` header: until dashboard sessions
arrive (M5), consume it with `fetch` streaming or a proxy that adds the header.

| `event` | `data` |
|---|---|
| `metrics` | `{"node", "at", "host": {"<metric>": value, …} \| null, "services": [{"service": {…}, "values": {…}}]}` (every sample, 5 s) |
| `health_changed` | `{"node", "at", "service": {…}, "from", "to", "reason"}` |
| `crash_loop` | `{"node", "at", "service": {…}, "crashes", "window_secs"}` |
| `crash_loop_recovered` | `{"node", "at", "service": {…}}` |
| `disk_usage` | `{"node", "at", "mount", "used_percent", "threshold", "raised"}` |
| `auto_restarted` | `{"node", "at", "service": {…}, "attempt", "error"}` |
| `shedding` | `{"node", "at", "active", "services": [{…}]}`: `active: true` when services were stopped (lists every shed service), `false` when shedding ended (lists the restored ones) |
| `alert` | an alert (above); `status` is `firing` or `resolved` for this transition |
| `node_liveness` | `{"node", "status": "lost"\|"online", "at"}` |
| `lagged` | `{"skipped": n}`: the client fell behind and missed `n` events |

`service` objects are `{"id", "project", "name"}`.

```text
event: health_changed
data: {"node":"local","at":1767225600000,"service":{"id":"…","project":"shop","name":"api"},"from":"healthy","to":"unhealthy","reason":"HTTP 500 Internal Server Error"}
```
