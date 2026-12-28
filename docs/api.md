# HTTP API

The Control Plane serves a JSON API under `/api/v1` (default listen address
`127.0.0.1:8443`, see [configuration](configuration.md)) and the
[dashboard](dashboard.md) at `/`. It speaks plain HTTP unless `[tls]` is
configured: put it behind TLS (for example a Caddy route with a domain, see
[security](security.md#transport)) before exposing it, because session cookies and
bearer tokens travel in headers.

## Conventions

- Bodies are JSON (`Content-Type: application/json`); unknown fields are rejected.
- Timestamps are Unix **milliseconds**.
- Errors are `{"error": "<message>"}` with these statuses:

  | Status | Meaning |
  |---|---|
  | `400` | Invalid input (bad name, image, key, probe, missing secret value…), or a request that must name a node and does not ("specify a node", see [nodes](#choosing-a-node)) |
  | `401` | Missing/invalid/expired credentials, bad login, or a rejected webhook (no detail is given) |
  | `403` | Authenticated, but the token lacks the [scope](#scopes), or a cookie-authenticated request failed the [CSRF check](#csrf) |
  | `404` | Unknown project, service, secret, deployment or release |
  | `409` | Duplicate name or domain, a deployment already running on one of the service's nodes, nothing to roll back to, service not deployed yet, a revoked node, a service not placed on the requested node |
  | `429` | Too many failed logins: retry after the `Retry-After` header (seconds) |
  | `502` | A notification channel rejected a test notification (the message never contains credentials) |
  | `503` | No agent attached (`serve` without `--with-agent`), a node offline or not reachable, or monitoring disabled |
  | `500` | Internal error (details are only logged) |

## Authentication

Every endpoint except `GET /healthz`, [`GET /install.sh`](#node-installer),
`GET /api/v1/auth/status`, `POST /api/v1/auth/{login,setup}` and the deploy
webhook requires a principal, either:

- a **session** (the dashboard): the `__Host-zefir_session` cookie (or
  `zefir_session` when `auth.cookie_secure = false`) set by `login`/`setup`;
  sessions act with the scope of their user's [role](#users). Mutating requests also need the
  [CSRF token](#csrf).
- an **API token** (CLI, scripts):

  ```http
  Authorization: Bearer zft_…
  ```

  The [`zefir` CLI](cli.md) is such a client.

  When an `Authorization` header is present the cookie is ignored.

### Scopes

Tokens carry one or more scopes, and a user's role is one of them. Each scope
includes the ones before it:

| Scope | Allows |
|---|---|
| `read` | Every `GET` except the admin listings below, including `/events`, logs and `/nodes` |
| `deploy` | `read` + `POST …/deployments`, `…/builds`, `…/rollback`, `…/start`, `…/stop`, `…/restart`, `/backup-policies/{id}/run` |
| `admin` | Everything: catalog, Compose import, secrets, registry credentials, webhook secrets, alert channels, backup policies and destinations, restoring and deleting backups, shedding (of every node), nodes (tags, revocation, enrollment tokens), tokens, users, `GET /tokens`, `GET /users`, `GET /audit` |

A request whose token or user lacks the scope gets `403 {"error": "insufficient scope: <scope> required"}`.
Tokens created before scopes existed were migrated to `admin`.

### CSRF

A cookie-authenticated `POST`, `PUT`, `PATCH` or `DELETE` must:

- send `X-CSRF-Token: <csrf_token>`, the token returned by `login`, `setup` and
  `GET /auth/session` (bound to the session, compared in constant time);
- if it sends an `Origin` header, match the server's own origin (the `Host`
  header, or `auth.public_url` when configured).

Otherwise it gets `403 {"error": "csrf check failed"}`. Login and setup only accept
`Content-Type: application/json` (which a cross-site form cannot send) and are also
checked against `Origin`.

### Auth endpoints

| Method | Path | Auth | Body | Response |
|---|---|---|---|---|
| `GET` | `/auth/status` | none | | `200` `{"setup_required": bool}` |
| `POST` | `/auth/setup` | setup token | `{"setup_token", "username", "password"}` | `201` session (below) + cookie; `409` once a user exists, `401` bad setup token |
| `POST` | `/auth/login` | none | `{"username", "password"}` | `200` session + cookie; `401` bad credentials; `429` locked out |
| `POST` | `/auth/logout` | session | | `204`; revokes the session and clears the cookie |
| `GET` | `/auth/session` | any | | `200` the current principal |
| `GET` | `/auth/sessions` | session | | `200` the user's active sessions |
| `DELETE` | `/auth/sessions/{id}` | session | | `204`; revokes one of the user's sessions |

A session response / principal:

```json
{
  "kind": "user",                       // or "token"
  "user": { "id": "…", "username": "admin", "role": "admin", "created_at": 1767225600000 },
  "token": null,                        // {"id", "name"} for tokens
  "scopes": ["admin"],
  "csrf_token": "…",                    // sessions only
  "expires_at": 1767312000000           // session or token expiry, or null
}
```

A session listing item: `{"id", "created_at", "last_seen_at", "expires_at",
"ip", "user_agent", "current": bool}`. The `id` is a public identifier, never the
cookie value.

Endpoints marked *session* answer `403` to API tokens. The `ip` of a session and
the address used for login throttling are the TCP peer's, except on the
[proxy listener](security.md#transport), where they are the last
`X-Forwarded-For` entry set by Zefir's Caddy (the header is never trusted on
`listen`).

**First run.** While no user exists, `zefir-control serve` writes a one-time
**setup token** to `<data_dir>/setup-token` (mode `0600`, `sudo cat
/var/lib/zefir/setup-token`); the dashboard asks for it to create the first
admin. It is never logged. It is valid until a user exists or the process
restarts (a new one replaces the file); the file is removed once a user
exists. `zefir-control user create --username admin` creates a user from the
command line instead (it prompts for the password, or reads it from stdin with
`--password-stdin`).

**Login throttling.** After 5 consecutive failures for a username or a client IP,
further attempts are refused with `429` and `Retry-After` for 1 s, doubling per
failure up to 15 minutes, without checking the password. A success resets the
username's counter.

### Users

Each user has one **role**, the [scope](#scopes) their sessions hold: `read`
(Viewer in the dashboard), `deploy` (Operator) or `admin` (Administrator). Roles
are global: there are no per-project permissions.

| Method | Path | Scope | Body | Response |
|---|---|---|---|---|
| `GET` | `/users` | `admin` | | `200` `[{"id", "username", "role", "created_at", "updated_at"}]` |
| `POST` | `/users` | `admin` | `{"username", "password", "role"?}` | `201` user; `role` defaults to `admin` |
| `PATCH` | `/users/{id}` | `admin` | `{"role"}` | `200` user; `409` for yourself or the last administrator |
| `DELETE` | `/users/{id}` | `admin` | | `204`; `409` for yourself or the last administrator; revokes their sessions and tokens |
| `PUT` | `/users/me/password` | session | `{"current_password", "new_password"}` | `204`; revokes the user's other sessions |

A role change applies from the user's next request, to the sessions already open
and to the [API tokens](#api-tokens) they own. The first user is always an
administrator.

Usernames are 1-64 characters of `[A-Za-z0-9._-]`; passwords 12-1024 characters.
Passwords are hashed with Argon2id. A wrong `current_password` is `400` and counts
towards the username's [login throttling](#auth-endpoints) (`429` once locked).

### API tokens

| Method | Path | Scope | Body | Response |
|---|---|---|---|---|
| `GET` | `/tokens` | `admin` | | `200` list |
| `POST` | `/tokens` | `admin` | `{"name", "scopes": ["deploy"], "ttl_days"?: 90}` | `201` token with `"token": "zft_…"`, shown **once** |
| `DELETE` | `/tokens/{id}` | `admin` | | `204` |

A token: `{"id", "name", "scopes", "created_at", "expires_at", "last_used_at",
"user_id"}` (`user_id`: who created it, `null` for `zefir-control token create`).
`scopes` must not be empty and `ttl_days` is `1`-`3650` (no expiry when omitted). A
token created with another token belongs to that token's user, so deleting the user
revokes both.
A token never exceeds its user's current role: with a user lowered to `read`, their
`deploy` token can only read (its `scopes` still list what it was created with, and
work again if the role is restored). Tokens without a user are not limited.
Only the SHA-256 of a token is stored. On the server:

```bash
zefir-control token create --name ci --scope deploy [--ttl-days 90]
```

`--scope` defaults to `admin` and can be repeated.

### Audit log

Every mutating request (`POST`, `PUT`, `PATCH`, `DELETE`) by a session or token
is recorded with its outcome, as are logins (successful or not), setup, logout,
accepted webhooks, node enrollments and certificate renewals, and
`zefir-control user create`/`token create`/`node token create`/`node revoke`.
Bodies, tokens and secret values are never recorded.

| Method | Path | Scope | Response |
|---|---|---|---|
| `GET` | `/audit?limit=50&before=<id>` | `admin` | `200` newest first |

`limit` is `1`-`500` (default `50`); pass the last `id` of a page as `before` to get
the next one.

```json
{
  "id": 42, "at": 1767225600000,
  "actor": { "kind": "user", "id": "…", "name": "admin" },   // user | token | webhook | system | anonymous
  "action": "service.update",
  "target": "/api/v1/projects/shop/services/api",
  "ip": "203.0.113.7",                 // null when unknown
  "status": 200,                        // HTTP status of the request
  "details": {}
}
```

Actions are `<resource>.<verb>` (`project.create`, `service.deploy`,
`secret.set`, `token.create`, `auth.login`, `auth.login_failed`, …); see
`docs/security.md#audit-log`.

## Deploy webhook

```http
POST /api/v1/hooks/deploy/{project}/{service}
X-Zefir-Timestamp: 1767225600
X-Zefir-Signature: sha256=<hex HMAC-SHA256 of "<timestamp>.<raw body>">
Content-Type: application/json

{"image": "ghcr.io/acme/api:sha-4f2a9c1", "targets": {"nodes": ["edge-1"], "tags": ["eu"]}}
```

- The signing secret is per service: `POST …/services/{service}/webhook-secret`.
- The timestamp must be within **5 minutes** of the server clock.
- Each signature is accepted **once** (replay protection).
- Unknown services, missing secrets, bad or expired signatures and replays all
  answer `401` without detail.
- `targets` is optional (both lists too). It **narrows** the nodes the
  service's [placement](multi-server.md#placement) selects and never widens it:
  `nodes` keeps the nodes with one of these names, `tags` the nodes carrying
  all of these tags. Targets that select none of the placed nodes answer `409`;
  an invalid name or tag, or an unknown key, `400`. The targets are part of the
  signed body, and a leaked webhook secret still cannot push the service onto a
  node its placement does not select.
- On success: `202 Accepted` with the [rollout](#deployments-and-releases)
  (`{"deployment_id", "status", "url", "rollout"}`).

See [deployments](deployments.md#ci-github-actions) for a complete GitHub Actions
step.

## Projects

| Method | Path | Body | Response |
|---|---|---|---|
| `GET` | `/projects` | | `200` list |
| `POST` | `/projects` | `{"name": "shop", "display_name"?: "Online Shop", "internal_network": false}` | `201` project |
| `GET` | `/projects/{project}` | | `200` project |
| `PATCH` | `/projects/{project}` | `{"display_name": "Online Shop"}` or `{"display_name": null}` | `200` project (audited as `project.update`) |
| `DELETE` | `/projects/{project}` | | `204`; removes every service's containers and routes first, then the project network on every node (see [networking](networking.md#network-cleanup)) |

A project: `{"id", "name", "display_name", "internal_network", "created_at"}`.

`name` is the project's immutable slug: it is part of container names
(`zefir-<project>--…`), the project network (`zefir-p-<project>`), webhook
URLs, `project/service` targets and dashboard links, so it never changes.
`display_name` is an optional label for people (`null` when unset; show `name`
then). It is trimmed and must be 1-64 characters without control characters
(`400` otherwise). In a `PATCH`, an absent `display_name` keeps the current one
and `null` removes it; `name` cannot be patched. Display names live in the
Control Plane only: agents, container names and listings that name a service
as `{"id", "project", "name"}` keep using the slug.

## Services

| Method | Path | Body | Response |
|---|---|---|---|
| `GET` | `/projects/{project}/services` | | `200` list |
| `POST` | `/projects/{project}/services` | service (with `name`) | `201` service |
| `GET` | `/projects/{project}/services/{service}` | | `200` service, with `instances` |
| `PUT` | `/projects/{project}/services/{service}` | service (full replacement) | `200` service |
| `DELETE` | `/projects/{project}/services/{service}` | | `204`; removes containers and route (and the project network when it was the last service on the node) |
| `POST` | `…/{service}/start?node=` | | `204`; a [shed](shedding.md) service is released and pinned until shedding ends |
| `POST` | `…/{service}/stop?node=` | | `204`; domains answer `503` (a shed service is no longer restored) |
| `POST` | `…/{service}/restart?node=` | | `204`; like `start` for a shed service |
| `POST` | `…/{service}/webhook-secret` | | `200` `{"secret": "<64 hex>"}`, shown once; rotates |
| `GET` | `…/{service}/logs?follow=&tail=&since=&node=` | | `200` `text/event-stream` of [log lines](#logs) |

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
  "command": ["./api", "serve", "--port", "8080"],
  "domains": ["api.example.com"],
  "placement": "tags:prod",
  "volumes": [
    { "source": "api-data", "target": "/var/lib/api" },
    { "source": "/srv/acme/uploads", "target": "/app/uploads", "read_only": true }
  ],
  "deploy_strategy": "blue-green"
}
```

| Field | Default | Notes |
|---|---|---|
| `image` | required | Default image; each deployment records the image it deployed. Optional with a GitHub `source` (it becomes `zefir-build/<project>/<service>`); empty or absent in a `PUT` keeps the current image. |
| `source` | image | Where the image comes from: `null` or `{"type": "image"}` (built elsewhere), or `{"type": "github", "app_id", "installation_id", "repository": "owner/name", "repository_id", "branch", "dockerfile"?, "context"?, "build_args"?, "build_secrets"?, "auto_deploy"?}` (built on the server, see [GitHub sources](github.md) and [builds](#github-sources-and-builds)). `app_id` is Zefir's id of the App (`id` in `GET /github`), not GitHub's numeric `app_id`. `dockerfile` defaults to `Dockerfile` in the `context` (default the repository root) and must be inside it; paths are relative, without `..`. `build_args` are plain configuration; `build_secrets` are secret keys mounted with `RUN --mount=type=secret,id=<key>`. `auto_deploy` (default `true`) builds and deploys every push. The installation must belong to the App and not be suspended, and the placement must select only this Control Plane's node (`409` for a placement on another node, `404` unknown installation). **Absent in a `PUT` keeps the current source.** |
| `tier` | `normal` | `critical` (tier 1, never shed), `normal` (tier 2), `expendable` (tier 3, shed first); see [shedding](shedding.md). Takes effect at the next shedding decision. |
| `port` | none | Public port reached through Caddy. Omit for internal services (databases, workers): they never join the edge network and cannot have domains. |
| `secrets` | `[]` | Keys of secrets injected as environment variables. Every key must be set (service or project scope) before deploying. |
| `probe` | TCP on `port` | Readiness check for deployments: `kind` is `http` (2xx/3xx on `path`) or `tcp`. `healthy_threshold` consecutive successes are required. |
| `migrate_cmd` | none | Argument vector run in an ephemeral container of the new image before each deployment; a non-zero exit aborts it. One argument per element: `["npm", "run", "migrate"]`, never `["npm run migrate"]` (a program containing whitespace is refused with `400`, for this field and `command`). |
| `command` | none | Argument vector of the service's containers, replacing the image's `CMD` (the image's entrypoint still runs). It is plain configuration returned by the API: never put a secret in it; read one from an environment variable instead, e.g. `["sh", "-c", "exec redis-server --requirepass \"$REDIS_PASSWORD\""]` with the secret `REDIS_PASSWORD`. **Absent (or `null`) in a `PUT` keeps the current command**; `[]` removes it. Takes effect at the next deployment. |
| `domains` | `[]` | Hostnames, or paths of them (`shop.example/api`), served with automatic HTTPS. Each is unique across the Control Plane; returned normalized (lowercase, no trailing slash) and without repetitions. The path is not removed from the request. `409` when it belongs to another service, when it is on the dashboard's host, when a service on the same hostname has another placement, or, with a path, when the agent of a node of the service is too old. See [sharing a hostname by path](networking.md#sharing-a-hostname-by-path). |
| `volumes` | `[]` | Storage mounted into the service's containers, in order: `source` is a Docker **volume name** (`[A-Za-z0-9][A-Za-z0-9_.-]+`, 2-128 characters) or, when it starts with `/`, an existing **host path** (bind mount); `target` is an absolute container path other than `/`, unique per service; `read_only` defaults to `false`. Paths must be normalized (no `//`, `.`, `..` or trailing `/`). Bind mounts are refused for the Docker socket, Zefir's own state and the kernel interfaces, and allowed read-only only inside system directories (see [security](security.md#volumes-and-bind-mounts)). Missing named volumes are created at deploy time; existing ones are reused in place; Zefir never deletes a volume. **Absent (or `null`) in a `PUT` keeps the current volumes**; `[]` removes them. A change takes effect at the next deployment. See [deployments](deployments.md#volumes). |
| `deploy_strategy` | `blue-green` | `blue-green` (start the new container first, no downtime) or `stop-first` (stop the live container before starting the new one: for exclusive state such as a database's data directory; the service is down until the new container is ready). **Absent (or `null`) in a `PUT` keeps the current strategy.** See [deployments](deployments.md#deploy-strategies). |
| `placement` | none | The nodes the service runs on: `node:<name>` or `tags:<tag>,<tag>` (every node carrying **all** the tags; returned sorted). `null` (or none on creation) means the default node: the local node with `serve --with-agent`, otherwise the only node. **Absent in a `PUT` keeps the current placement**; `null` removes it. See [multi-server](multi-server.md#placement). |

The service response echoes these fields, plus `id`, `project_id`,
`desired_state`, `shed` (whether the agent of a node it is placed on has it
[shed](shedding.md) right now; `false` without an agent), `created_at`,
`updated_at` and `connection`: how other services of the project connect to it,
for databases created from the [catalog](catalog.md) (`null` otherwise):
`{scheme, host, port, username, database, params, url, password_secret,
url_secret}`, where `url` shows `<password>` instead of the password,
`password_secret` names the service secret holding it and `url_secret` the
project secret holding the full URL. It is set by the catalog only (not part of
the request body) and survives a `PUT`. `source` is `{"type": "image"}` or
the GitHub source, and `last_build` the service's last [build](#builds)
(`null` for image services). Plain `env` is returned as
variable **names** only; in a `PUT`, a variable set to `null` keeps its current
value (so a client can edit a service without knowing every value; `400` if it
has none).

`GET` of one service adds `instances`, each placed node's view of it, by node
name (the nodes are asked at once; each answers within 10 s or counts as
`unknown`):

```json
"instances": [
  { "node": "edge-1", "state": "running", "health": "healthy" },
  { "node": "edge-2", "state": "offline", "health": null }
]
```

| `state` | Meaning |
|---|---|
| `running` | The node's monitor watches it; `health` is `unknown`, `healthy` or `unhealthy`. |
| `unmonitored` | The node answered and does not watch it: stopped, not deployed there yet, being deployed, or internal without a probe. |
| `shed` | The node's [Priority Shedding](shedding.md) stopped it. |
| `offline` | The node has no session (or this Control Plane does not reach it). |
| `unknown` | The node answered neither (monitoring and shedding off, or an error). |

Deploys, rollbacks, start, stop, restart, logs, metrics and health of a service
go to the nodes its placement selects (a deploy or rollback is a
[rollout](#deployments-and-releases) with one deployment per node). They
answer `409` when the placement selects no node (an unknown or revoked node,
tags no node carries, or no placement on a fleet of several remote nodes and no
local node: "set a placement"). Changing a placement removes the service from
the nodes that no longer match (best effort; an offline node removes it when it
reconnects); nodes that start matching run it after the next deploy.

`?node=<name>` narrows an operation to one of the service's nodes (`404`
unknown node, `409` revoked or not one of the service's nodes, `503` offline):

- `start`, `stop`, `restart`: without it, every placed node (each is tried;
  the first failure is returned). The running/stopped intent is shared by all
  of a service's nodes, so `stop?node=` of a running service (or `start?node=`
  of a stopped one) placed on several nodes is `409`; `restart?node=` of a
  running service, `start?node=` to revive one node's container, or any of
  them on a single-node service, are fine.
- `metrics`, `health`: without it, the only node the service runs on; a
  service on several nodes answers `400` "service `api` runs on 2 nodes
  (edge-1, edge-2): specify a node".
- `logs`: without it, every node's output, merged (see [logs](#logs)).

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

## Registry credentials

Credentials of private container registries (`admin` scope for every route,
reads included: the list names accounts). One credential per registry host,
used by every project; the password (or token) is sealed like a secret and
never returned. See [deployments](deployments.md#private-registries).

| Method | Path | Body | Response |
|---|---|---|---|
| `GET` | `/registries` | | `200` list, sorted by host |
| `PUT` | `/registries/{host}` | `{"username": "…", "password": "…"}` | `200` credential; creates or replaces |
| `DELETE` | `/registries/{host}` | | `204`; `404` when unknown |

A credential: `{"host": "ghcr.io", "username": "acme-bot", "created_at",
"updated_at"}` (no password field). `{host}` is normalized: lowercase, an
`https://` scheme or a path is dropped, and `index.docker.io`,
`registry-1.docker.io` and `registry.hub.docker.com` become `docker.io`.
`400` for an invalid host, an empty username or one containing `:`, or an empty
password. Changes apply at the next deployment (or rollback) of an image of
that registry. Audited as `registry.set` and `registry.delete`.

## Backups

See [backups](backups.md) for what is saved and how a restore works.

| Method | Path | Scope | Body | Response |
|---|---|---|---|---|
| `GET` | `/backup-destinations` | `read` | | `200` list by name, without secrets |
| `POST` | `/backup-destinations` | `admin` | a destination | `201`; `409` when the name exists |
| `PUT` | `/backup-destinations/{id}` | `admin` | a destination | `200`; without `secret_access_key` the stored one is kept, and `400` if the endpoint, bucket or access key id changed; `409` when backups are recorded there and the endpoint or bucket changed |
| `DELETE` | `/backup-destinations/{id}` | `admin` | | `204`; `409` while a policy or a recorded backup uses it |
| `GET` | `/projects/{p}/services/{s}/backup-policies` | `read` | | `200` list |
| `GET` | `/projects/{p}/services/{s}/backup-suggestion` | `read` | | `200` `{"engine", "database", "username", "password_key"}` guessed from the image and variables, each possibly `null` |
| `POST` | `/projects/{p}/services/{s}/backup-policies` | `admin` | a policy | `201` |
| `PUT` | `/backup-policies/{id}` | `admin` | a policy | `200` |
| `DELETE` | `/backup-policies/{id}` | `admin` | | `204`; its backups stay |
| `POST` | `/backup-policies/{id}/run` | `deploy` | | `202` list of the backups started, one per node; `409` when one is running or the agent is too old; `503` when a node is offline |
| `GET` | `/backups?project=&service=&limit=` | `read` | | `200` backups and restores, newest first (`limit` 1-500, default 100); names of deleted services work |
| `GET` | `/backups/{id}` | `read` | | `200` |
| `DELETE` | `/backups/{id}?forget=` | `admin` | | `204` once deleted; `202` with the backup when its file could not be deleted yet (it is tried again); `409` while it runs or is being restored. `forget=true` removes only the record |
| `POST` | `/backups/{id}/restore` | `admin` | `{"target": "project/service", "confirm": "project/service", "safety_backup": true}` | `202` the restore; `400` unless `confirm` equals `target`; `409` for another engine, a node without the file or a running job; `503` when the node is offline |

```json
// a destination
{
  "name": "offsite",
  "endpoint": "https://s3.eu-central-1.amazonaws.com", // https, no path
  "region": "eu-central-1",                            // "auto" when the provider has none
  "bucket": "my-backups",
  "prefix": "zefir",                                   // optional
  "access_key_id": "…",
  "secret_access_key": "…",                            // never returned
  "addressing": "path"                                 // or "virtual_host"
}

// a policy
{
  "engine": "postgres",               // postgres | mysql | mariadb | mongodb
  "database": "app",                  // null: every database (mongodb only)
  "username": "app",
  "password_key": "POSTGRES_PASSWORD",
  "destination": "local",             // or a destination's id
  "schedule": "daily 03:00",          // UTC; manual | daily HH:MM | weekly sunday HH:MM
  "keep": 7                           // scheduled backups kept per node, 1-365
}

// a backup (responses)
{
  "id": "…", "kind": "scheduled",     // scheduled | manual | pre_restore | restore
  "policy_id": "…", "project": "shop", "service": "db", "service_id": "…", "node": "edge-1",
  "engine": "postgres", "database": "app",
  "destination": "local", "destination_name": null, "key": "shop/db/app/…pgdump.gz",
  "status": "succeeded",              // queued | running | succeeded | failed
  "phase": null, "size": 1048576, "sha256": "…", "error": null,
  "source_id": null,                  // the backup a restore reads, or the restore a pre_restore belongs to
  "requested_by": "admin", "restorable": true,
  "created_at": 1767225600000, "started_at": 1767225601000, "finished_at": 1767225630000,
  "deleting": false, "delete_error": null
}
```

Audited as `backup.run`, `backup.restore`, `backup.delete`, `backup_policy.*` and
`backup_destination.*`, without bodies.

## Docker Compose import

See [Docker Compose import](compose.md). Both routes need `admin` and answer with
`Cache-Control: no-store`.

| Method | Path | Body | Success |
|---|---|---|---|
| `POST` | `/compose/preview` | below | `200` preview, also if the file has problems |
| `POST` | `/compose/import` | the same with the preview's `digest` | `201` `{ project, services, deploy_order }` |

```json
{
  "project": "shop",
  "file": "services:\n  web:\n    image: …",
  "env": "DB_PASSWORD=…",
  "env_files": { "./web.env": "LOG_LEVEL=info" },
  "profiles": [],
  "services": {
    "web": { "domains": ["shop.example"], "port": 3000, "secrets": { "BANNER_KEY": false } },
    "db": { "probe_port": 5432 }
  },
  "empty_volumes": ["./media"],
  "host_paths": ["/srv/media"]
}
```

Only `project` and `file` are required; `display_name` and `node` are optional.
`secrets` says for a variable whether it is stored sealed, `probe_port: 0` is no
probe, and `host_paths` confirms paths of the server one by one. A decision about
something that is not in the file is a blocker.

The preview:

- `digest`: names the plan. `null` if there is a blocker or a conflict.
- `findings`: `{ level, code, service, line, params, message }`, blockers first.
  `level` is `blocker`, `warning` or `note`; `code` is stable, `message` is English.
  At most 200; `hidden_findings` counts the rest.
- `conflicts`: what is in the way outside of the file: the project exists, the node
  does not, a domain is taken.
- `services`: what would be created. The `value` of a variable is `null` if it is
  `secret` or looks like a credential (`detected`); `command_hidden` says the same of a
  command.
- `env_files`, `profiles`, `empty_volumes`, `host_paths`: what the file asks for and
  whether it was given or chosen.

Errors of the import: `400` with the `findings` if the file has blockers; `409` if this
is not what was previewed (preview it again) or something is in the way; `503` if a
service could not be created and the project could not be removed again, with its name.
`400` answers never repeat the request, and `413` means more than 1 MiB.

## Service catalog

One-click templates (`admin` scope for every route). See [catalog](catalog.md).

| Method | Path | Body | Response |
|---|---|---|---|
| `GET` | `/templates` | | `200` list, sorted by name |
| `GET` | `/templates/{id}` | | `200` template; `404` when unknown |
| `GET` | `/templates/{id}/logo` | | `200` the template's logo (`image/svg+xml`); `404` when unknown |
| `POST` | `/templates/{id}/instantiate` | see below | `201` instantiation |

A template:

```json
{
  "id": "wordpress", "name": "WordPress", "category": "cms",
  "description": { "en": "…", "es": "…" },
  "notes": { "en": "…", "es": "…" },
  "website": "https://wordpress.org", "docs": "https://hub.docker.com/_/wordpress",
  "logo_url": "/api/v1/templates/wordpress/logo",
  "tags": ["blog", "php"],
  "needs_domain": true,
  "inputs": [{ "key": "admin_email", "kind": "email", "label": { "en": "…", "es": "…" },
               "required": true, "default": null }],
  "secrets": ["db_password", "…"],
  "services": [
    { "name": "db", "image": "mysql:8.4.13", "port": 3306, "public": false,
      "depends_on": [], "connection": "mysql" },
    { "name": "web", "image": "wordpress:7.2.0-php8.3-apache", "port": 80,
      "public": true, "depends_on": ["db"], "connection": null }
  ]
}
```

`needs_domain` is `true` when the template has a public service; `secrets` are
the names of the values generated at instantiation (never values);
`connection` is the URL scheme of a service clients connect to.

Instantiation body:

```json
{ "project": "blog", "display_name": "My blog", "domain": "blog.example.com",
  "node": "edge-1", "inputs": { "admin_email": "ops@example.com" } }
```

`project` is required and must not exist (`409`); `display_name` defaults to
the template's name; `domain` is required when `needs_domain` and refused
otherwise (`400`); `node` places every service on that node (`404` if
unknown; default node otherwise); `inputs` gives a value for each required
input (`400` for a missing, unknown or invalid one). A domain routed elsewhere
answers `409` and leaves nothing behind.

Response (`201`, `Cache-Control: no-store`):

```json
{
  "project": { "name": "blog", "display_name": "My blog", "…": "…" },
  "services": [ { "name": "db", "…": "…" }, { "name": "web", "…": "…" } ],
  "secrets": [
    { "name": "db_password", "value": "q8T…",
      "used_by": ["db/MYSQL_PASSWORD", "web/WORDPRESS_DB_PASSWORD"] }
  ],
  "deploy_order": [["db"], ["web"]]
}
```

`services` are service objects as returned by `GET` (with `connection` for
databases). **`secrets` holds the generated values in plaintext: this response
is the only place they ever appear** (they are stored sealed, as service
secrets and in each database's `<SERVICE>_URL` project secret). The
deployments run in the background, level by level in `deploy_order`; follow
them with `GET /projects/{project}/services/{service}/deployments`. See
[catalog](catalog.md#using-the-catalog).

## Deployments and releases

| Method | Path | Body | Response |
|---|---|---|---|
| `POST` | `/projects/{project}/services/{service}/deployments` | `{"image": "…", "targets"?: {"nodes"?: […], "tags"?: […]}}` | `202` the rollout (below) |
| `GET` | `/projects/{project}/services/{service}/deployments?limit=20` | | `200` list, newest first |
| `GET` | `/deployments?limit=20` | | `200` recent deployments of every service, newest first; each item also has `"service": {"id", "project", "name"}` |
| `GET` | `/deployments/{id}` | | `200` deployment |
| `GET` | `/deployments/{id}/events` | | `200` progress events, oldest first: `{"status", "message", "output", "at"}`; `output` is the redacted tail of a failed container's output (see [deployments](deployments.md#output-of-a-failed-step)), `null` otherwise |
| `GET` | `/rollouts/{id}` | | `200` rollout status and its deployments; `404` unknown |
| `GET` | `/projects/{project}/services/{service}/releases` | | `200` rollback targets, newest (live) first |
| `POST` | `/projects/{project}/services/{service}/rollback` | optional `{"release_id"?: "…", "targets"?: {…}}` | `202` the rollout; default target: the previous release |

A deployment:

```json
{
  "id": "…", "service_id": "…", "release_id": "…",
  "node_id": "…", "node": "edge-1", "rollout_id": "…",
  "status": "draining",
  "trigger": "webhook",
  "started_at": 1767225600123, "finished_at": null, "error": null,
  "image": "ghcr.io/acme/api@sha256:…"
}
```

`node_id` is `null` only for deployments recorded before the fleet existed and
never adopted by a local node; `node` is its node's name (absent without one).

`targets` narrows the rollout to some of the service's nodes, exactly like a
[webhook's](#deploy-webhook): `nodes` keeps the placed nodes with one of these
names, `tags` the placed nodes carrying all of these tags; it never adds a
node the placement does not select. Targets that select none of them answer
`409`; an invalid name or tag `400`; an unknown key is refused like any unknown
field. Without `targets`, every placed node.

A deploy, rollback or webhook is a **rollout**: one deployment per node the
service is placed on, sharing one release and a `rollout_id`. The `202` answer
keeps the shape of a single deployment (the one on the first node, by name) and
adds the rollout:

```json
{
  "deployment_id": "…", "status": "queued", "url": "/api/v1/deployments/…",
  "rollout": {
    "id": "…", "status": "running", "url": "/api/v1/rollouts/…",
    "deployments": [
      { "deployment_id": "…", "node": "edge-1", "status": "queued", "error": null, "url": "/api/v1/deployments/…" },
      { "deployment_id": "…", "node": "edge-2", "status": "failed", "error": "node offline", "url": "/api/v1/deployments/…" }
    ]
  }
}
```

`GET /rollouts/{id}`:

```json
{
  "id": "…", "status": "partial",
  "service": { "id": "…", "project": "shop", "name": "api" },
  "release_id": "…", "image": "ghcr.io/acme/api@sha256:…", "trigger": "manual",
  "started_at": 1767225600123, "finished_at": 1767225631456,
  "deployments": [ { "…deployment…": "", "node": "edge-1" } ]
}
```

A rollout's `status` is `running` while any deployment is active, then
`succeeded` (all succeeded), `partial` (some succeeded, some failed) or `failed`
(all failed); `finished_at` is the last deployment's, once every one finished.
Deployments are listed by node name, each with its `node`.

`status` is one of `queued`, `pulling`, `migrating`, `starting_candidate`,
`probing`, `cutting_over`, `draining`, `succeeded`, `rolling_back`, `failed`
([state machine](deployments.md#the-state-machine)); `trigger` is `manual`,
`webhook` or `rollback`. An event is `{"status", "message", "at"}`. A release is
`{"id", "image", "digest", "created_at", "deployed_at"}`.

Only one deployment per service and node runs at a time: a rollout is refused
with `409` (naming the node) while a deployment of the service is still active
on one of its reachable nodes, and nothing of it is recorded. A node that is
**offline** when the rollout is queued gets a deployment that fails at once
with `"error": "node offline"` (it takes no lock); the other nodes proceed and
the rollout ends `partial`.
Deploying a stopped service starts it. Deploying a service **shed** on one of
its nodes gets `409`
(it would bring back a service stopped to protect the node): start it (it is then
pinned) or `POST /shedding/release-all` first.

## GitHub sources and builds

Services built on the server from a GitHub repository (see
[GitHub sources](github.md)). Answers `503` "GitHub sources are not enabled"
with `[builds] enabled = false`.

### Webhook

```http
POST /api/v1/hooks/github
X-GitHub-Event: push
X-GitHub-Delivery: 72d3162e-cc78-11e3-81ab-4c9367dc0958
X-GitHub-Hook-Installation-Target-ID: 123456
X-Hub-Signature-256: sha256=<hex HMAC-SHA256 of the raw body with the App's webhook secret>
```

Public; set up by the App manifest, never by hand. The App is found by
`X-GitHub-Hook-Installation-Target-ID`; an unknown App, a missing or bad
signature or a missing delivery id answer `401` without detail. Bodies over
5 MiB answer `413`. Each delivery id is handled once (kept 30 days): a repeat
answers `200` `{"status": "duplicate"}`. A delivery whose handling fails with
a `5xx` is forgotten, so GitHub's retry runs.

| Event | Answer |
|---|---|
| `ping` | `200` `{"status": "pong"}` |
| `push` to a branch | `202` `{"status": "queued", "builds": [build…]}`: one build per service whose source has this repository (by id), branch and App, with "deploy on push" on (possibly none); tags and deleted branches `204` |
| `installation`, `installation_repositories` | `200` `{"status": "synced"}`: the installation is recorded, updated (suspended, repository selection) or forgotten (`deleted`) |
| anything else | `204` |

Accepted pushes are audited as `github.push` (actor `webhook`).

### Connecting an App (admin)

| Method | Path | Body | Response |
|---|---|---|---|
| `GET` | `/github` | | `200` `{"enabled", "builds", "public_url", "webhook_url", "apps": [app…]}` (`enabled: false` instead of `503`) |
| `POST` | `/github/apps/manifest` | `{"organization"?: "acme"}` | `200` `{"post_url", "manifest", "state"}`; needs a dashboard session (`403` for API tokens), `409` without `auth.public_url` |
| `POST` | `/github/apps/{id}/install` | | `200` `{"url": "<web_url>/apps/<slug>/installations/new?state=…"}`; dashboard session |
| `POST` | `/github/apps/{id}/sync` | | `200` app: installations replaced by GitHub's list |
| `DELETE` | `/github/apps/{id}` | | `200` `{"removed", "note"}`; `409` while a service builds from it |
| `GET` | `/github/installations/{id}/repositories` | | `200` `[{"id", "full_name", "default_branch", "private"}]` (up to 1000) |
| `GET` | `/github/installations/{id}/branches?repository=owner/name` | | `200` `["main", …]` (up to 1000) |

An app: `{"id", "app_id", "slug", "name", "owner", "html_url", "created_at",
"installations": [{"id", "account", "account_type", "repository_selection",
"suspended", "updated_at"}]}`. The private key, webhook secret and client
secret are never returned.

The dashboard submits `manifest` as the `manifest` field of a form `POST` to
`post_url`. GitHub then sends the browser to these **public** endpoints, which
answer `303` to `/settings/git-sources?github=…`:

| Path | Effect |
|---|---|
| `GET /github/callback?code&state` | With a valid manifest `state` (single use, 10 minutes, its session still active): converts `code` into the App's credentials and stores them sealed → `connected`; otherwise `error&reason=invalid-state\|github-refused\|already-connected\|missing-code`. Audited as `github.app_connected`. |
| `GET /github/setup?installation_id&setup_action&state` | With a valid install `state`: checks the installation with the App's JWT (it must belong to the App) and records it → `installed`; otherwise nothing is recorded → `unverified`. Audited as `github.installation_added`. |

### Builds

| Method | Path | Scope | Body | Response |
|---|---|---|---|---|
| `POST` | `/projects/{project}/services/{service}/builds` | `deploy` | `{"commit"?: "<sha or ref>", "deploy"?: true}` | `202` build; without `commit`, the source branch's head. `409` for a service without a GitHub source, `404` for an unknown commit |
| `GET` | `/projects/{project}/services/{service}/builds?limit=20` | `read` | | `200` builds, newest first |
| `GET` | `/builds?limit=20` | `read` | | `200` builds of every service |
| `GET` | `/builds/{id}` | `read` | | `200` build |
| `GET` | `/builds/{id}/logs` | `read` | | `200` `text/event-stream` |

A build:

```json
{
  "id": "…", "service_id": "…",
  "status": "queued|fetching|building|succeeded|failed|cancelled",
  "trigger": "push|manual",
  "commit": {"sha": "…", "short_sha": "0123456789ab", "message": "feat: …", "author": "Ada"},
  "branch": "main", "deploy": true,
  "image": "zefir-build/shop/web:0123456789ab",
  "image_id": "sha256:…",
  "release_id": "…", "rollout_id": "…",
  "error": null,
  "created_at": 1767225600000, "started_at": …, "finished_at": …
}
```

`rollout_id` is the [rollout](#deployments-and-releases) that deploys the
image; `error` on a succeeded build says why its deployment could not be
queued (another deployment running, the service shed). The build log stream
sends `log` events `{"line": "…"}` (the stored lines, then new ones while the
build runs; secret values are already `***`) and one `end` event
`{"status", "error", "rollout_id"}`. A manual build is audited as
`service.build`.

## Logs

`GET /api/v1/projects/{project}/services/{service}/logs` streams the output of the
service's live containers as Server-Sent Events (scope `read`; a session works with
`EventSource`), from one node (`?node=`) or merged from every node the service
is placed on.

| Query | Default | Meaning |
|---|---|---|
| `follow` | `false` | Keep streaming new output until the container stops or the client disconnects. |
| `tail` | `200` | Only the last `n` existing lines (`0`-`10000`). |
| `since` | none | Only output after this time (ms). |
| `node` | every node | Only this node's output. |

| `event` | `data` |
|---|---|
| `log` | `{"node": "edge-1", "stream": "stdout"\|"stderr", "line": "…", "at": 1767225600123}` (`at`: Docker's timestamp, or `null`) |
| `end` | `{"reason": "eof"\|"error", "error"?: "…"}`; the server then closes the stream |

Lines longer than 16 KiB are truncated (`…` appended). The stream is pulled from
Docker only as fast as the client reads it (bounded buffer, backpressure), and it
is dropped, closing the Docker request, as soon as the client disconnects. At most
32 node streams run at once (a merged stream holds one per node; `503` beyond). A
service that was never deployed gets `409`. A shutdown of the server ends every
stream (with `end` `eof`).

Merged, the lines of different nodes interleave as they arrive (each node's
stay in order; sort by `at` for a timeline), and the stream ends once every
node's ended. A node that is offline, cannot open its stream (never deployed
there…) or fails midway does not fail the others: it gets one `log` line on
`stderr` tagged with its node, such as `[zefir] the node is offline: its lines
are missing`. The request fails only when no node can be read (`503` when they
are all offline, otherwise the first node's error). With one node (`?node=` or
a single-node service) errors behave as above: an `end` `error` event.

## Monitoring

See [monitoring](monitoring.md) for what is measured and when alerts fire.

| Method | Path | Response |
|---|---|---|
| `GET` | `/metrics/host?from=&to=&resolution=&node=` | `200` metric series of a node |
| `GET` | `/nodes/{node}/metrics?from=&to=&resolution=` | `200` the same, for `{node}` |
| `GET` | `/projects/{project}/services/{service}/metrics?from=&to=&resolution=&node=` | `200` metric series of the service's live container on a node |
| `GET` | `/health?node=` | `200` health of every service a node monitors |
| `GET` | `/nodes/{node}/health` | `200` the same, for `{node}` |
| `GET` | `/projects/{project}/services/{service}/health?node=` | `200` one service on a node (`{"state": "unknown", "monitored": false}` when not monitored there) |
| `GET` | `/alerts?limit=50&before=<ms>&open=true` | `200` alert history, newest first (`open=true`: still firing) |
| `GET` | `/events` | `200` `text/event-stream` ([live events](#live-events-sse)) |

Without `node`, host metrics and health go to the default node and a
service's metrics and health to the only node it runs on ([choosing a
node](#choosing-a-node)). Metric ranges: `from`/`to` in milliseconds (default: the last 15 minutes, at most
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

## Nodes

Remote nodes join by [enrollment](multi-server.md#enrollment). The enrollment
token routes answer `503` without the `[grpc]` listener.

| Method | Path | Scope | Body | Response |
|---|---|---|---|---|
| `GET` | `/nodes` | `read` | | `200` every node (revoked ones included), by name |
| `GET` | `/nodes/{node}` | `read` | | `200` the node and the services placed on it; `404` unknown |
| `GET` | `/nodes/{node}/metrics?from=&to=&resolution=` | `read` | | `200` its host [metrics](#monitoring) |
| `GET` | `/nodes/{node}/health` | `read` | | `200` the health of every service it monitors |
| `GET`, … | `/nodes/{node}/shedding/…` | | | its [Priority Shedding](#priority-shedding) |
| `GET` | `/nodes/enroll-tokens` | `admin` | | `200` list, newest first |
| `POST` | `/nodes/enroll-tokens` | `admin` | `{"name"?: "edge-1", "tags"?: ["prod"], "ttl_secs"?: 900}` (or no body) | `201` token with `"token": "zfe_…"`, shown **once** |
| `DELETE` | `/nodes/enroll-tokens/{id}` | `admin` | | `204`; `404` if no unused token has this id |
| `DELETE` | `/nodes/{node}` | `admin` | | `200` the revoked node; `404` unknown, `409` the local node |
| `PUT` | `/nodes/{node}/tags` | `admin` | `{"tags": ["prod", "arm64"]}` | `200` the node; `404` unknown, `409` revoked |

An enrollment token: `{"id", "node_name", "tags", "created_by", "created_at",
"expires_at", "used_at", "node_id"}`. `node_name` and `tags` are what the
enrolled node gets (`null`/empty lets the agent choose); `created_by` is the
user who created it (`null` for `zefir-control node token create`); `used_at`
and `node_id` are set once it enrolled a node. `ttl_secs` is `60`-`86400`
(default `900`). A name already taken by a node is `409`. The creation response
adds:

```json
{
  "token": "zfe_…",                                  // shown only here
  "ca_sha256": "3b1f…",                              // the internal CA, pinned by the agent
  "grpc_url": "https://cp.example.com:8444",         // null without grpc.server_names
  "install_command": "curl -fsSL https://zefir.example.com/install.sh | ZEFIR_ENROLL_TOKEN=zfe_… sh -s -- --cp https://cp.example.com:8444 --ca-sha256 3b1f…",
  "note": "the token is shown only once; it enrolls one node before it expires"
}
```

`install_command` runs the [node installer](#node-installer) from
`auth.public_url`, the token passed in the environment rather than on a command
line. When `auth.public_url` is not an `https://` URL it is
`zefir-agent enroll --cp … --token zfe_… --ca-sha256 …` (for a node where the
agent is installed), and it is `null` without `grpc.server_names`.

### Node installer

`GET /install.sh` (no authentication) serves `deploy/install.sh`, compiled into
`zefir-control`, as `text/plain; charset=utf-8` (`Cache-Control: no-cache`,
`X-Content-Type-Options: nosniff`). It holds no secret; it installs the agent,
enrolls the node and starts its service (see
[multi-server](multi-server.md#install-script)).

Only the SHA-256 of a token is stored. `DELETE /nodes/{node}` revokes a remote
node: it leaves the fleet, its session is closed and its certificates are
refused from then on (terminal). The response is the node:

```json
{
  "id": "…", "name": "edge-1", "tags": ["prod"],
  "status": "revoked",                               // pending | online | offline | revoked
  "local": false, "agent_version": "0.1.0",
  "last_seen_at": 1767225600000,
  "cert_fingerprint": "9c0e…", "cert_not_after": 1769817600000,
  "created_at": 1767225000000
}
```

`GET /nodes` lists the same object per node, plus what the Control Plane sees
now:

```json
{
  "id": "…", "name": "edge-1", "tags": ["prod"], "status": "online",
  "local": false, "agent_version": "0.1.0", "last_seen_at": 1767225600000,
  "cert_fingerprint": "9c0e…", "cert_not_after": 1769817600000,
  "created_at": 1767225000000,
  "connected": true,                                 // reached right now (embedded agent, or a session)
  "heartbeat": { "status": "online", "last_seen": 1767225600000 }   // or "lost"; null without monitoring
}
```

`status` is the session as `cp.db` records it (`pending` until the first
connection; the local node is `online` while the Control Plane runs);
`connected` is whether this process reaches the node now (`false` for the local
node without `--with-agent`); `heartbeat` is the [monitoring](monitoring.md)
hub's view, which also sees an embedded agent whose monitor stopped. The
certificate fields are `null` for the local node. `GET /nodes/{node}` adds
`"services": [{"id", "project", "name"}]`, the services placed on the node
(none for a revoked node).

### Choosing a node

Node-level routes without a node (`/metrics/host`, `/health`, `/shedding/…`)
go to the **default node**: the local node with `serve --with-agent`,
otherwise the only node. With several remote nodes and no local one they answer
`400` "N nodes are attached and none runs the Control Plane: specify a node":
add `?node=<name>` (metrics, health) or use `/nodes/{node}/…`. A named node
that is unknown is `404`, revoked `409`, offline (or not reachable by this
Control Plane) `503`. A `/nodes/{node}/…` route refuses a `?node=` query
(`400`).

`PUT /nodes/{node}/tags` replaces every tag of a node (the local node
included) and answers the node. Services placed by tag follow at once: the
services the node no longer matches are removed from it (best effort), and a
remote node's cached desired state is updated; services it starts matching run
there after their next deploy. Audited as `node.tags_set`.

On the server: `zefir-control node token create [--name N] [--tag T]…
[--ttl-mins M]` and `zefir-control node revoke --name N`.

## Self-update

See [updates](updates.md). Every endpoint answers `503` when the self-update
is not enabled.

| Method | Path | Scope | Body | Response |
|---|---|---|---|---|
| `GET` | `/update` | `read` | | `200` status |
| `POST` | `/update/check` | `admin` | | `200` status after asking GitHub; a failed check is reported in `check_error`, not as an error. Audited as `update.check`. |
| `PUT` | `/update/settings` | `admin` | `{"mode": "automatic"\|"notify"\|"off", "window": {"start": "HH:MM", "end": "HH:MM"}}` (UTC, may wrap midnight, start ≠ end) | `200` the settings; `400` when invalid. Audited as `update.settings_set`. |
| `POST` | `/update/apply` | `admin` | | `202` status once this host's updater is asked for the latest release, or, when the Control Plane is up to date, once the agents that lag are being updated ([several nodes](updates.md#several-nodes)); `409` when everything is up to date, on a major upgrade, a release without `SHA256SUMS`, a pending request or a running deployment; `503` when the updater is not installed on this host. Audited as `update.apply`. |

```json
{
  "current_version": "0.2.0",
  "status": "available",          // up_to_date | available | major_upgrade | not_installable
  "available": true,              // an update can be applied from Zefir now
  "latest": {
    "version": "0.3.0", "name": "Zefir 0.3.0",
    "notes": "## What's Changed …",   // Markdown source: show it as text
    "url": "https://github.com/LuiferEduardoo/zefir/releases/tag/v0.3.0",
    "published_at": "2027-01-05T10:00:00Z",
    "installable": true           // the release has SHA256SUMS
  },
  "checked_at": 1767225600000, "check_error": null, "check_enabled": true,
  "settings": { "mode": "notify", "window": { "start": "03:00", "end": "05:00" } },
  "next_window_at": null,         // automatic mode with an update available: when it may start
  "updater_installed": true,      // zefir-updater.path exists on this host
  "request": null,                // { "version", "requested_at" } while an update is pending
  "last_run": {                   // the updater's last run on this host (status.json)
    "id": "1767225600000-812", "from": "0.1.0", "to": "0.2.0",
    "phase": "succeeded",         // requested | downloading | installing | restarting | checking
                                  // | succeeded | rolling_back | rolled_back | failed
    "error": null, "started_at": 1767225600000, "updated_at": 1767225660000
  },
  "skipped_version": null,        // rolled back here: automatic mode does not retry it
  "agents": [                     // the remote nodes' agents
    { "node": "edge-1", "version": "0.2.0",
      "state": "updated",         // up_to_date | behind | unsupported | offline
                                  // | updating | updated | failed
      "error": null }
  ],
  "agents_updating": false        // the agent rollout runs
}
```

The scheduler also records, as the `system` actor, `update.request` (an
automatic request) and the outcome of every updater run: `update.succeeded`,
`update.rolled_back` or `update.failed` (`details`: `run`, `from`, `to`,
`error`), and `update.agents` after an agent rollout (`details`: `version`,
`nodes` with each node's `state` and `error`).

## Priority Shedding

See [shedding](shedding.md). Each node runs its own shedder: every route exists
for the default node (`/shedding/…`, see [choosing a node](#choosing-a-node))
and for one node (`/nodes/{node}/shedding/…`, same methods, bodies and
responses; reads need `read`, the rest `admin`, audited like the node-less
routes). Every endpoint answers `503` when the node is offline or runs no
shedder.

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

`GET /api/v1/events` (scope `read`) is a Server-Sent Events stream. Each message
has an `event:` name and a JSON `data:` line; a comment is sent every 15 s to keep
the connection open, and the stream ends when the server shuts down. The dashboard
consumes it with `EventSource` and its session cookie; token clients send the
`Authorization` header (`curl -N`, `zefir` CLI).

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
| `backup` | a [backup](#backups) or restore that started or changed (`destination_name` is always `null` here) |
| `node_liveness` | `{"node", "status": "lost"\|"online", "at"}` |
| `lagged` | `{"skipped": n}`: the client fell behind and missed `n` events |

`service` objects are `{"id", "project", "name"}`.

```text
event: health_changed
data: {"node":"local","at":1767225600000,"service":{"id":"…","project":"shop","name":"api"},"from":"healthy","to":"unhealthy","reason":"HTTP 500 Internal Server Error"}
```
